//! A TIFF-based file read without the inside of its image data (issue #2522): what a header probe
//! needs, for a fraction of the bytes.
//!
//! CR2, NEF, ARW, DNG, ORF, PEF and the other TIFF-based raws list where their image data lies
//! (strips, tiles, the embedded JPEG) in their image file directories. Everything else in the
//! file (the directories, Exif, maker notes, an embedded XMP packet, private data such as Sony's
//! SR2) is tag data, wherever it is in the file. [`read`] reads the whole file except the inside
//! of each image: of an image's first strip or tile it keeps the first [`BLOCK_HEAD`] bytes (a
//! lossless JPEG's or an embedded JPEG's own header lives there), and the rest is left zero. A probe, which describes
//! a file from its headers and decompresses no pixels ([`crate::files::probe_bytes`]), gives the
//! same answer from that buffer as from the whole file: on a 24 MB Canon EOS 6D CR2 about 0.3 MB
//! is read.
//!
//! Only the image blocks are skipped, so a directory the walk doesn't follow just means more is
//! read, never less. Anything that isn't a classic TIFF (BigTIFF, CR3, RAF, JPEG, HEIF, video) or
//! whose directories don't parse is not read here (`None`): the caller reads the whole file.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Bytes kept at the start of each image block.
pub const BLOCK_HEAD: u64 = 64 * 1024;

/// Directories followed at most (a loop or a damaged file stops the walk).
const MAX_IFDS: usize = 256;

/// Entries in one directory at most.
const MAX_ENTRIES: u64 = 4096;

/// Values (directory offsets, block offsets and byte counts) read in one walk at most, all
/// directories together: what the walk holds and reads is bounded by this, not by what a file
/// claims. A raw lists a few thousand; a file that lists more is read whole.
const MAX_VALUES: u64 = 1 << 18;

/// A file smaller than this is read whole: skipping saves nothing worth the extra reads.
const MIN_SIZE: u64 = 2 * 1024 * 1024;

/// What [`read`] gives: the file's bytes at their offsets, the inside of its image blocks zero.
pub struct Sparse {
    pub bytes: Vec<u8>,
    /// How many bytes were read from the file.
    pub read: u64,
}

/// Read the file at `path` without the inside of its image blocks, when it is a classic TIFF whose
/// directories parse. `None`: not one (read the whole file instead). `max` bounds the file's size,
/// as [`crate::bounded_read::read_bounded`] does.
pub fn read(path: &Path, max: u64) -> Result<Option<Sparse>, std::io::Error> {
    read_from(path, max, MIN_SIZE)
}

/// [`read`] for a file of at least `min` bytes.
fn read_from(path: &Path, max: u64, min: u64) -> Result<Option<Sparse>, std::io::Error> {
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    if len < min || len > max {
        return Ok(None);
    }
    let head_len = len.min(BLOCK_HEAD);
    let mut head = vec![0u8; usize::try_from(head_len).unwrap_or(0)];
    f.read_exact(&mut head)?;
    let Some(blocks) = image_blocks(&mut f, &head, len)? else { return Ok(None) };
    let Ok(size) = usize::try_from(len) else { return Ok(None) };
    let mut bytes = vec![0u8; size];
    let mut read = 0;
    for (start, end) in kept_ranges(len, &blocks) {
        let (Ok(s), Ok(e)) = (usize::try_from(start), usize::try_from(end)) else { return Ok(None) };
        let Some(dst) = bytes.get_mut(s..e) else { return Ok(None) };
        f.seek(SeekFrom::Start(start))?;
        f.read_exact(dst)?;
        read += end - start;
    }
    Ok(Some(Sparse { bytes, read }))
}

/// The parts of a `len`-byte file to read: all of it but the image blocks of `blocks`, each
/// `(offset, byte count, head)` with its first `head` bytes kept, as sorted, disjoint
/// `start..end` ranges.
fn kept_ranges(len: u64, blocks: &[(u64, u64, u64)]) -> Vec<(u64, u64)> {
    // the skipped parts: each block past its head, merged where they overlap
    let mut skip: Vec<(u64, u64)> = blocks
        .iter()
        .filter_map(|&(off, n, head)| {
            let start = off.saturating_add(head);
            let end = off.saturating_add(n).min(len);
            (start < end).then_some((start, end))
        })
        .collect();
    skip.sort_unstable();
    let mut keep: Vec<(u64, u64)> = Vec::with_capacity(skip.len() + 1);
    let mut at = 0;
    for (s, e) in skip {
        if at < s {
            keep.push((at, s));
        }
        at = at.max(e);
    }
    if at < len {
        keep.push((at, len));
    }
    // a block's head is read even where another block's inside overlaps it
    keep.extend(blocks.iter().filter(|b| b.2 > 0).map(|&(off, n, head)| (off.min(len), off.saturating_add(head.min(n)).min(len))));
    keep.retain(|(s, e)| s < e);
    keep.sort_unstable();
    let mut merged: Vec<(u64, u64)> = Vec::with_capacity(keep.len());
    for (s, e) in keep {
        match merged.last_mut() {
            Some(last) if s <= last.1 => last.1 = last.1.max(e),
            _ => merged.push((s, e)),
        }
    }
    merged
}

/// Byte order of a TIFF file.
#[derive(Clone, Copy)]
enum Order {
    Little,
    Big,
}

impl Order {
    fn u16(self, b: &[u8]) -> Option<u16> {
        let a: [u8; 2] = b.get(..2)?.try_into().ok()?;
        Some(match self {
            Order::Little => u16::from_le_bytes(a),
            Order::Big => u16::from_be_bytes(a),
        })
    }
    fn u32(self, b: &[u8]) -> Option<u32> {
        let a: [u8; 4] = b.get(..4)?.try_into().ok()?;
        Some(match self {
            Order::Little => u32::from_le_bytes(a),
            Order::Big => u32::from_be_bytes(a),
        })
    }
}

/// Tags whose values are offsets of more directories.
const SUB_IFD_TAGS: [u16; 4] = [
    330,   // SubIFDs
    34665, // Exif
    34853, // GPS
    40965, // Interoperability
];

/// (offsets tag, byte counts tag) of image data.
const BLOCK_TAGS: [(u16, u16); 3] = [
    (273, 279), // StripOffsets, StripByteCounts
    (324, 325), // TileOffsets, TileByteCounts
    (513, 514), // JPEGInterchangeFormat, JPEGInterchangeFormatLength
];

/// One directory entry.
struct Entry {
    tag: u16,
    kind: u16,
    count: u32,
    /// The four value bytes as they stand (the value itself, or its offset).
    value: [u8; 4],
}

/// The image blocks (offset, byte count, bytes of it to keep) a classic TIFF's directories list, following the next
/// directory chain and the sub-directory tags. `None`: not a classic TIFF, or a directory that
/// doesn't parse.
fn image_blocks(f: &mut std::fs::File, head: &[u8], len: u64) -> Result<Option<Vec<(u64, u64, u64)>>, std::io::Error> {
    let order = match head.get(..2) {
        Some(b"II") => Order::Little,
        Some(b"MM") => Order::Big,
        _ => return Ok(None),
    };
    // 42 is TIFF; ORF ("RO", "RS") and RW2 (0x55) put their own magic here, with the same layout;
    // 43 (BigTIFF) has another layout
    match order.u16(head.get(2..).unwrap_or_default()) {
        Some(43) | None => return Ok(None),
        Some(_) => {}
    }
    let Some(first) = order.u32(head.get(4..).unwrap_or_default()) else { return Ok(None) };
    let mut todo = vec![u64::from(first)];
    let mut seen = std::collections::HashSet::new();
    let mut blocks = Vec::new();
    // one budget for the whole walk (a crafted file may point every entry at one long list)
    let mut budget = MAX_VALUES;
    while let Some(off) = todo.pop() {
        if off == 0 {
            continue;
        }
        if !seen.insert(off) || seen.len() > MAX_IFDS {
            return Ok(None);
        }
        let Some(entries) = read_ifd(f, order, off, len)? else { return Ok(None) };
        let (list, next) = entries;
        for e in &list {
            if SUB_IFD_TAGS.contains(&e.tag) {
                let Some(subs) = values(f, order, e, len, &mut budget)? else { return Ok(None) };
                // no more directories waiting than the walk would ever follow
                if todo.len().saturating_add(subs.len()) > MAX_IFDS {
                    return Ok(None);
                }
                todo.extend(subs);
            }
        }
        for (off_tag, count_tag) in BLOCK_TAGS {
            let (Some(o), Some(c)) = (list.iter().find(|e| e.tag == off_tag), list.iter().find(|e| e.tag == count_tag)) else { continue };
            let (Some(offs), Some(counts)) = (values(f, order, o, len, &mut budget)?, values(f, order, c, len, &mut budget)?) else {
                return Ok(None);
            };
            if offs.len() != counts.len() {
                return Ok(None);
            }
            // only an image's first block carries a header a probe reads (a lossless JPEG's, an
            // embedded JPEG's); the others are image data only
            blocks.extend(offs.into_iter().zip(counts).enumerate().map(|(i, (o, n))| (o, n, if i == 0 { BLOCK_HEAD } else { 0 })));
        }
        todo.push(next);
    }
    Ok(Some(blocks))
}

/// The entries of the directory at `off`, and the offset of the next one.
fn read_ifd(f: &mut std::fs::File, order: Order, off: u64, len: u64) -> Result<Option<(Vec<Entry>, u64)>, std::io::Error> {
    if off.saturating_add(2) > len {
        return Ok(None);
    }
    let mut n = [0u8; 2];
    f.seek(SeekFrom::Start(off))?;
    f.read_exact(&mut n)?;
    let Some(count) = order.u16(&n).map(u64::from) else { return Ok(None) };
    if count == 0 || count > MAX_ENTRIES || off + 2 + count * 12 + 4 > len {
        return Ok(None);
    }
    let mut raw = vec![0u8; usize::try_from(count * 12 + 4).unwrap_or(0)];
    f.read_exact(&mut raw)?;
    let mut list = Vec::with_capacity(raw.len() / 12);
    for chunk in raw.as_chunks::<12>().0 {
        let (Some(tag), Some(kind), Some(count)) =
            (order.u16(chunk), order.u16(chunk.get(2..).unwrap_or_default()), order.u32(chunk.get(4..).unwrap_or_default()))
        else {
            return Ok(None);
        };
        let Some(value) = chunk.get(8..12).and_then(|v| <[u8; 4]>::try_from(v).ok()) else { return Ok(None) };
        list.push(Entry { tag, kind, count, value });
    }
    let next = raw.get(raw.len() - 4..).and_then(|b| order.u32(b)).map(u64::from).unwrap_or(0);
    Ok(Some((list, next)))
}

/// An entry's values as unsigned integers (SHORT, LONG or IFD), read from the file when they
/// don't fit in the entry, and taken from the walk's `budget` before anything is read. `None`:
/// another type, values outside the file, or more than the budget has left.
fn values(f: &mut std::fs::File, order: Order, e: &Entry, len: u64, budget: &mut u64) -> Result<Option<Vec<u64>>, std::io::Error> {
    let size: u64 = match e.kind {
        3 => 2,      // SHORT
        4 | 13 => 4, // LONG, IFD
        _ => return Ok(None),
    };
    let count = u64::from(e.count);
    if count == 0 || count > *budget {
        return Ok(None);
    }
    *budget -= count;
    let total = size * count;
    let data = if total <= 4 {
        e.value.to_vec()
    } else {
        let Some(at) = order.u32(&e.value).map(u64::from) else { return Ok(None) };
        if at.saturating_add(total) > len {
            return Ok(None);
        }
        let mut buf = vec![0u8; usize::try_from(total).unwrap_or(0)];
        f.seek(SeekFrom::Start(at))?;
        f.read_exact(&mut buf)?;
        buf
    };
    let step = usize::try_from(size).unwrap_or(4);
    let out = data
        .chunks_exact(step)
        .take(usize::try_from(count).unwrap_or(0))
        .map(|c| if size == 2 { order.u16(c).map(u64::from) } else { order.u32(c).map(u64::from) })
        .collect::<Option<Vec<u64>>>();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kept_ranges_skip_only_the_inside_of_each_block() {
        let len = 1_000_000;
        // a block at 100 000 of 500 000 bytes, and one inside it (overlapping)
        let keep = kept_ranges(len, &[(100_000, 500_000, BLOCK_HEAD), (200_000, 100_000, 0)]);
        assert_eq!(keep, vec![(0, 100_000 + BLOCK_HEAD), (600_000, len)]);
    }

    #[test]
    fn a_block_shorter_than_its_head_is_read_whole() {
        assert_eq!(kept_ranges(10_000_000, &[(1_000, 20_000, BLOCK_HEAD)]), vec![(0, 10_000_000)]);
    }

    #[test]
    fn an_images_later_blocks_are_skipped_whole_and_its_first_keeps_its_head() {
        let len = 1_000_000;
        let keep = kept_ranges(len, &[(100_000, 10_000, BLOCK_HEAD), (110_000, 10_000, 0), (120_000, 10_000, 0)]);
        assert_eq!(keep, vec![(0, 110_000), (130_000, len)]);
        // a later block overlapping the first one's head leaves the head read
        let keep = kept_ranges(len, &[(100_000, 200_000, BLOCK_HEAD), (90_000, 50_000, 0)]);
        assert_eq!(keep, vec![(0, 90_000), (100_000, 100_000 + BLOCK_HEAD), (300_000, len)]);
    }

    #[test]
    fn a_block_past_the_end_is_cut_at_the_end() {
        let keep = kept_ranges(3_000_000, &[(1_000_000, 9_000_000, BLOCK_HEAD)]);
        assert_eq!(keep, vec![(0, 1_000_000 + BLOCK_HEAD)]);
    }

    /// A little-endian TIFF of `len` bytes: one directory with a strip at `strip` of `n` bytes,
    /// the strip's bytes 0xAB.
    fn tiff_with_strip(len: usize, strip: u32, n: u32) -> Vec<u8> {
        let mut b = vec![0u8; len];
        b[..8].copy_from_slice(&[b'I', b'I', 42, 0, 8, 0, 0, 0]);
        let mut at = 8;
        b[at..at + 2].copy_from_slice(&2u16.to_le_bytes());
        at += 2;
        for (tag, value) in [(273u16, strip), (279u16, n)] {
            b[at..at + 2].copy_from_slice(&tag.to_le_bytes());
            b[at + 2..at + 4].copy_from_slice(&4u16.to_le_bytes());
            b[at + 4..at + 8].copy_from_slice(&1u32.to_le_bytes());
            b[at + 8..at + 12].copy_from_slice(&value.to_le_bytes());
            at += 12;
        }
        let (s, e) = (strip as usize, (strip + n) as usize);
        b[s..e].fill(0xAB);
        // tag data after the strip: must be read
        b[len - 16..].copy_from_slice(b"tag data at end!");
        b
    }

    #[test]
    fn a_tiff_is_read_but_for_the_inside_of_its_strip() {
        let dir = lcc_testkit::TempDir::new("lc-sparse-read-strip");
        let path = dir.path().join("x.tif");
        let len = 4 * 1024 * 1024;
        let file = tiff_with_strip(len, 1024 * 1024, 2 * 1024 * 1024);
        std::fs::write(&path, &file).unwrap();
        let s = read(&path, u64::MAX).unwrap().expect("a classic TIFF");
        assert_eq!(s.bytes.len(), len);
        let head_end = 1024 * 1024 + BLOCK_HEAD as usize;
        assert_eq!(&s.bytes[..head_end], &file[..head_end], "everything up to the strip's head");
        assert!(s.bytes[head_end..3 * 1024 * 1024].iter().all(|b| *b == 0), "the strip's inside is left zero");
        assert_eq!(&s.bytes[3 * 1024 * 1024..], &file[3 * 1024 * 1024..], "what follows the strip");
        assert_eq!(s.read, (len - (2 * 1024 * 1024 - BLOCK_HEAD as usize)) as u64);
    }

    #[test]
    fn what_is_not_a_classic_tiff_is_left_to_a_whole_read() {
        let dir = lcc_testkit::TempDir::new("lc-sparse-read-not-tiff");
        let path = dir.path().join("x.jpg");
        let mut b = vec![0u8; 3 * 1024 * 1024];
        b[..3].copy_from_slice(&[0xFF, 0xD8, 0xFF]);
        std::fs::write(&path, &b).unwrap();
        assert!(read(&path, u64::MAX).unwrap().is_none());
        // BigTIFF
        b[..4].copy_from_slice(&[b'I', b'I', 43, 0]);
        std::fs::write(&path, &b).unwrap();
        assert!(read(&path, u64::MAX).unwrap().is_none());
    }

    #[test]
    fn a_directory_loop_is_left_to_a_whole_read() {
        let dir = lcc_testkit::TempDir::new("lc-sparse-read-loop");
        let path = dir.path().join("loop.tif");
        let mut b = tiff_with_strip(3 * 1024 * 1024, 1024 * 1024, 1024 * 1024);
        // the directory's next pointer points back at itself
        let next = 8 + 2 + 2 * 12;
        b[next..next + 4].copy_from_slice(&8u32.to_le_bytes());
        std::fs::write(&path, &b).unwrap();
        assert!(read(&path, u64::MAX).unwrap().is_none());
    }

    /// A little-endian TIFF of `len` bytes, one directory at 8 whose `n` entries (tag `tag`, LONG)
    /// each point at the same list of `count` values at `list`, the values all `value`.
    fn tiff_pointing_at_one_list(len: usize, tag: u16, n: u16, count: u32, list: u32, value: u32) -> Vec<u8> {
        let mut b = vec![0u8; len];
        b[..8].copy_from_slice(&[b'I', b'I', 42, 0, 8, 0, 0, 0]);
        b[8..10].copy_from_slice(&n.to_le_bytes());
        for i in 0..usize::from(n) {
            let at = 10 + i * 12;
            b[at..at + 2].copy_from_slice(&tag.to_le_bytes());
            b[at + 2..at + 4].copy_from_slice(&4u16.to_le_bytes());
            b[at + 4..at + 8].copy_from_slice(&count.to_le_bytes());
            b[at + 8..at + 12].copy_from_slice(&list.to_le_bytes());
        }
        let (s, e) = (list as usize, list as usize + count as usize * 4);
        for c in b[s..e].as_chunks_mut::<4>().0 {
            c.copy_from_slice(&value.to_le_bytes());
        }
        b
    }

    /// A crafted file whose every entry names one long list (the review of #2536: gigabytes before
    /// the directory limit was looked at) is left to a whole read, with bounded work: each list is
    /// taken from one budget for the whole walk, and no more directories wait than are followed.
    #[test]
    fn a_hostile_tiff_is_left_to_a_whole_read_without_a_large_allocation() {
        let dir = lcc_testkit::TempDir::new("lc-sparse-read-hostile");
        let path = dir.path().join("hostile.tif");
        let list = 64 * 1024;
        // 4096 SubIFDs entries, each a list of 2^20 directory offsets (all one directory)
        let b = tiff_pointing_at_one_list(list as usize + (4 << 20), 330, 4096, 1 << 20, list, 8);
        std::fs::write(&path, &b).unwrap();
        let t = std::time::Instant::now();
        assert!(read(&path, u64::MAX).unwrap().is_none(), "sub-directory lists past the budget");
        // a list within the budget that names more directories than are ever followed
        let b = tiff_pointing_at_one_list(4 << 20, 330, 1, (MAX_IFDS + 1) as u32, list, 8);
        std::fs::write(&path, &b).unwrap();
        assert!(read(&path, u64::MAX).unwrap().is_none(), "more waiting directories than are followed");
        // strips: offsets and byte counts past the budget across the walk
        let mut b = tiff_pointing_at_one_list(list as usize + (2 << 20), 273, 2, (MAX_VALUES / 2) as u32 + 1, list, 0);
        b[10 + 12..10 + 14].copy_from_slice(&279u16.to_le_bytes());
        std::fs::write(&path, &b).unwrap();
        assert!(read(&path, u64::MAX).unwrap().is_none(), "block lists past the budget");
        assert!(t.elapsed() < std::time::Duration::from_secs(10), "{:?}", t.elapsed());
    }

    /// A probe sees the same file in a sparse read as in the whole file: a DNG with an XMP packet,
    /// its raw strip far longer than the head kept of it.
    #[test]
    fn a_dng_probes_the_same_from_its_sparse_read() {
        let dir = lcc_testkit::TempDir::new("lc-sparse-read-dng");
        let path = dir.path().join("x.dng");
        let (w, h) = (512usize, 384usize);
        let data: Vec<u16> = (0..w * h).map(|i| 256 + ((i % w) * 7 + (i / w) * 5) as u16 % 4000).collect();
        let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="4"/></rdf:RDF></x:xmpmeta>"#;
        let file = crate::tests_xmp::synthetic_dng_of(w, h, "RGGB", data, Some(xmp), Default::default());
        std::fs::write(&path, &file).unwrap();
        let s = read_from(&path, u64::MAX, 0).unwrap().expect("a classic TIFF");
        assert!(s.read < file.len() as u64 / 2, "the strip's inside is skipped: {} of {}", s.read, file.len());
        let probe = |b: &[u8]| format!("{:?}", crate::files::probe_bytes_hashed("x.dng", b, false));
        let whole = probe(&file);
        assert!(whole.contains("rating: 4"), "the XMP was read: {whole}");
        assert_eq!(probe(&s.bytes), whole);
    }

    /// The raws of the corpus (when it is there): each probes the same from its sparse read as
    /// from the whole file.
    #[test]
    fn corpus_raws_probe_the_same_from_their_sparse_reads() {
        let root = lcc_brand::env_os("CORPUS")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../corpus"))
            .join("raw");
        let Ok(dir) = std::fs::read_dir(&root) else {
            lcc_testkit::skip!(Corpus, "{} absent", root.display());
            return;
        };
        let mut checked = 0;
        for path in dir.filter_map(Result::ok).map(|e| e.path()) {
            let Ok(Some(s)) = read(&path, u64::MAX) else { continue };
            let file = std::fs::read(&path).unwrap();
            let name = path.to_string_lossy();
            let probe = |b: &[u8]| format!("{:?}", crate::files::probe_bytes_hashed(&name, b, false));
            assert_eq!(probe(&s.bytes), probe(&file), "{name}");
            checked += 1;
        }
        if checked == 0 {
            lcc_testkit::skip!(Corpus, "no TIFF-based raw in {}", root.display());
        }
    }
}
