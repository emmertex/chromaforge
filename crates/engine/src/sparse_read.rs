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
/// The compression code of an Epson ERF's raw strip.
const ERF_COMPRESSED: u16 = 32769;

/// Directories followed at most (a loop or a damaged file stops the walk).
const MAX_IFDS: usize = 256;

/// Entries in one directory at most.
const MAX_ENTRIES: u64 = 4096;

/// Values (directory offsets, block offsets and byte counts) read in one walk at most, all
/// directories together: what the walk holds and reads is bounded by this, not by what a file
/// claims. A raw lists a few thousand; a file that lists more is read whole.
const MAX_VALUES: u64 = 1 << 18;

/// Rows of a Nikon compressed raw's image kept at its start: its header probe decodes the first rows of the frame
/// (`lcc_raw`'s `MASK_ROWS`, 128) to tell masked columns from live ones, and one Huffman stream has no row index, so
/// four times as many rows' share of the image's bytes is kept (rows of sky and of detail differ in size).
const NIKON_HEAD_ROWS: u64 = 512;

/// TIFF Compression of a Nikon compressed NEF.
const NIKON_COMPRESSED: u16 = 34713;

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
///
/// The file is opened as [`crate::bounded_read::read_bounded`] opens one (a plain file, a link followed) and its reads
/// are counted for the thread's I/O job the same way, so the scheduler sees a long sparse read make progress
/// instead of a volume that stopped answering.
fn read_from(path: &Path, max: u64, min: u64) -> Result<Option<Sparse>, std::io::Error> {
    read_with_head(path, max, min, BLOCK_HEAD)
}

/// [`read_from`], keeping the first `head` bytes of each image's first block.
fn read_with_head(path: &Path, max: u64, min: u64, head: u64) -> Result<Option<Sparse>, std::io::Error> {
    crate::bounded_read::on(crate::io_sched::job::ByteKind::Read.side());
    let (file, len) = lcc_readcap::open_read(path, lcc_readcap::Follow::Links)?;
    if len < min || len > max {
        return Ok(None);
    }
    let mut f = crate::bounded_read::counting(file);
    let head_len = len.min(BLOCK_HEAD);
    let mut head_bytes = vec![0u8; usize::try_from(head_len).unwrap_or(0)];
    f.read_exact(&mut head_bytes)?;
    let Some(blocks) = image_blocks(&mut f, &head_bytes, len, head)? else { return Ok(None) };
    let Ok(size) = usize::try_from(len) else { return Ok(None) };
    let mut bytes = zeroed(size)?;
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

/// `size` zero bytes; too little memory is an error, as for the full read, never an abort.
fn zeroed(size: usize) -> Result<Vec<u8>, std::io::Error> {
    let mut bytes = Vec::new();
    if bytes.try_reserve_exact(size).is_err() {
        return Err(std::io::Error::new(std::io::ErrorKind::OutOfMemory, "not enough memory to read the file"));
    }
    bytes.resize(size, 0);
    Ok(bytes)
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
/// directory chain and the sub-directory tags. `None`: not a classic TIFF, a directory that
/// doesn't parse, or a raw whose header probe decodes far into its image (read whole).
fn image_blocks<F: Read + Seek>(f: &mut F, head: &[u8], len: u64, keep: u64) -> Result<Option<Vec<(u64, u64, u64)>>, std::io::Error> {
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
    // a raw whose header probe decodes far into its image (`lcc_raw::sparse` keeps that list): read whole
    let mut format = lcc_raw::probe(head);
    if lcc_raw::sparse::header_probe_decodes_image(format, None).is_some() {
        return Ok(None);
    }
    let mut todo = vec![u64::from(first)];
    let mut seen = std::collections::HashSet::new();
    let mut blocks = Vec::new();
    // one budget for the whole walk (a crafted file may point every entry at one long list)
    let mut budget = MAX_VALUES;
    // the camera's maker (IFD0 comes first): a Nikon compressed raw keeps more of its image ([`NIKON_HEAD_ROWS`]); a
    // Samsung one is an SRW for [`lcc_raw::sparse::header_probe_decodes_image`]
    let mut nikon = false;
    let mut epson = false;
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
            if e.tag == 271 {
                let make = ascii(f, order, e, len)?.map(|m| m.trim_start().to_ascii_uppercase()).unwrap_or_default();
                nikon |= make.starts_with("NIKON");
                // (the format probe sees only the head, where an SRW's raw directory may not be, and an ERF's or MEF's
                // strip doesn't fit: it then says a plain TIFF, or nothing. The Make says enough)
                if matches!(format, None | Some(lcc_raw::RawFormat::OtherTiff)) {
                    if make.starts_with("SAMSUNG") {
                        format = Some(lcc_raw::RawFormat::Srw);
                    } else if make.starts_with("MAMIYA") {
                        format = Some(lcc_raw::RawFormat::Mef);
                    }
                    // (Epson also makes scanners: only its raw coding, below, says ERF)
                    epson = make.contains("EPSON");
                }
            }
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
            // only an image's first block carries a header a probe reads (a lossless JPEG's, an embedded JPEG's), and
            // a Nikon compressed raw's first rows: kept from the start of its blocks (one stream across them)
            let scalar = |tag: u16, f: &mut F, budget: &mut u64| -> Result<Option<u64>, std::io::Error> {
                match list.iter().find(|e| e.tag == tag) {
                    Some(e) if e.count == 1 => Ok(values(f, order, e, len, budget)?.and_then(|v| v.first().copied())),
                    _ => Ok(None),
                }
            };
            let compression = scalar(259, f, &mut budget)?.and_then(|c| u16::try_from(c).ok());
            if epson && compression == Some(ERF_COMPRESSED) {
                format = Some(lcc_raw::RawFormat::Erf);
            }
            if compression.is_some_and(|c| lcc_raw::sparse::header_probe_decodes_image(format, Some(c)).is_some()) {
                return Ok(None);
            }
            let mut want = keep;
            if nikon && off_tag == 273 && compression == Some(NIKON_COMPRESSED) {
                let height = scalar(257, f, &mut budget)?.filter(|h| *h > 0);
                let total: u64 = counts.iter().fold(0u64, |a, n| a.saturating_add(*n));
                if let Some(h) = height {
                    want = want.max((total / h.max(1)).saturating_mul(NIKON_HEAD_ROWS.min(h)));
                }
            }
            let mut left = want;
            for (i, (o, n)) in offs.into_iter().zip(counts).enumerate() {
                let head = if i == 0 || left < want { left.min(n) } else { 0 };
                left -= head;
                blocks.push((o, n, head));
            }
        }
        todo.push(next);
    }
    Ok(Some(blocks))
}

/// The entries of the directory at `off`, and the offset of the next one.
fn read_ifd<F: Read + Seek>(f: &mut F, order: Order, off: u64, len: u64) -> Result<Option<(Vec<Entry>, u64)>, std::io::Error> {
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

/// An ASCII entry's text (at most 64 bytes read), read from the file when it doesn't fit in the entry. `None`:
/// another type, or outside the file.
fn ascii<F: Read + Seek>(f: &mut F, order: Order, e: &Entry, len: u64) -> Result<Option<String>, std::io::Error> {
    if e.kind != 2 || e.count == 0 {
        return Ok(None);
    }
    let n = u64::from(e.count).min(64);
    let data = if n <= 4 {
        e.value.get(..n as usize).map(<[u8]>::to_vec).unwrap_or_default()
    } else {
        let Some(at) = order.u32(&e.value).map(u64::from) else { return Ok(None) };
        if at.saturating_add(n) > len {
            return Ok(None);
        }
        let mut buf = vec![0u8; n as usize];
        f.seek(SeekFrom::Start(at))?;
        f.read_exact(&mut buf)?;
        buf
    };
    Ok(Some(String::from_utf8_lossy(&data).trim_end_matches('\0').to_string()))
}

/// An entry's values as unsigned integers (SHORT, LONG or IFD), read from the file when they
/// don't fit in the entry, and taken from the walk's `budget` before anything is read. `None`:
/// another type, values outside the file, or more than the budget has left.
fn values<F: Read + Seek>(f: &mut F, order: Order, e: &Entry, len: u64, budget: &mut u64) -> Result<Option<Vec<u64>>, std::io::Error> {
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

    /// A little-endian TIFF of `len` bytes like a Nikon compressed NEF: IFD0 with Make "NIKON CORPORATION",
    /// Compression 34713, ImageLength `height`, and the strips `strips` (offset, byte count).
    fn nikon_tiff(len: usize, height: u32, strips: &[(u32, u32)]) -> Vec<u8> {
        maker_tiff(len, b"NIKON CORPORATION\0", 34713, height, strips)
    }

    /// A TIFF of `len` bytes from the camera maker `make` (NUL-ended), whose one image is coded `compression`.
    fn maker_tiff(len: usize, make: &[u8], compression: u32, height: u32, strips: &[(u32, u32)]) -> Vec<u8> {
        let mut b = vec![0u8; len];
        b[..8].copy_from_slice(&[b'I', b'I', 42, 0, 8, 0, 0, 0]);
        let n = strips.len() as u32;
        let (make_at, offs_at, counts_at) = (512u32, 1024u32, 1024 + 4 * n);
        b[make_at as usize..make_at as usize + make.len()].copy_from_slice(make);
        let entries: [(u16, u16, u32, u32); 5] = [
            (257, 4, 1, height),
            (259, 3, 1, compression),
            (271, 2, make.len() as u32, make_at),
            (273, 4, n, if n == 1 { strips[0].0 } else { offs_at }),
            (279, 4, n, if n == 1 { strips[0].1 } else { counts_at }),
        ];
        b[8..10].copy_from_slice(&(entries.len() as u16).to_le_bytes());
        for (i, (tag, kind, count, value)) in entries.iter().enumerate() {
            let at = 10 + i * 12;
            b[at..at + 2].copy_from_slice(&tag.to_le_bytes());
            b[at + 2..at + 4].copy_from_slice(&kind.to_le_bytes());
            b[at + 4..at + 8].copy_from_slice(&count.to_le_bytes());
            b[at + 8..at + 12].copy_from_slice(&value.to_le_bytes());
        }
        for (i, (o, c)) in strips.iter().enumerate() {
            let (oa, ca) = (offs_at as usize + 4 * i, counts_at as usize + 4 * i);
            b[oa..oa + 4].copy_from_slice(&o.to_le_bytes());
            b[ca..ca + 4].copy_from_slice(&c.to_le_bytes());
        }
        b
    }

    /// A Nikon compressed raw keeps [`NIKON_HEAD_ROWS`] rows' share of its image from the start of its strips, carried
    /// across strips as one stream (its header probe decodes the first rows); the rest of the image is skipped.
    #[test]
    fn a_nikon_compressed_raw_keeps_its_first_rows_across_its_strips() {
        let dir = lcc_testkit::TempDir::new("lc-sparse-read-nikon");
        let path = dir.path().join("x.nef");
        let mb = 1024 * 1024;
        // 4096 rows in three strips of 2 + 2 + 4 MiB from 1 MiB on: 512 rows are 1 MiB of the 8, so the first strip is
        // kept whole up to 1 MiB, nothing of the others
        let file = nikon_tiff(10 * mb, 4096, &[(mb as u32, 2 * mb as u32), (3 * mb as u32, 2 * mb as u32), (5 * mb as u32, 4 * mb as u32)]);
        std::fs::write(&path, &file).unwrap();
        let s = read(&path, u64::MAX).unwrap().expect("a classic TIFF");
        assert_eq!(s.read, (10 * mb - (8 * mb - mb)) as u64, "the first 512 rows' share and everything outside the image");
        // strips smaller than that share: the head runs on into the next one
        let file = nikon_tiff(10 * mb, 4096, &[(mb as u32, 256 * 1024), (mb as u32 + 256 * 1024, 7 * mb as u32 + 768 * 1024)]);
        std::fs::write(&path, &file).unwrap();
        let s = read(&path, u64::MAX).unwrap().expect("a classic TIFF");
        assert_eq!(s.read, (10 * mb - (8 * mb - mb)) as u64, "the head carried into the second strip");
    }

    /// A raw whose header probe decodes far into its image ([`lcc_raw::sparse::header_probe_decodes_image`]: Sony's
    /// Compressed RAW 2, Samsung's compressed strips) is left to a whole read, so the probe never sees zeros for its
    /// samples; an uncompressed Samsung strip is still read sparsely.
    #[test]
    fn a_raw_whose_probe_decodes_its_image_is_left_to_a_whole_read() {
        let dir = lcc_testkit::TempDir::new("lc-sparse-read-whole-image");
        let path = dir.path().join("x.raw");
        let mb = 1024 * 1024;
        let strip = [(mb as u32, 8 * mb as u32)];
        for (make, compression) in [(&b"SONY\0"[..], 32766), (&b"SAMSUNG\0"[..], 32770), (&b"SAMSUNG\0"[..], 32772), (&b"SAMSUNG\0"[..], 32773)] {
            std::fs::write(&path, maker_tiff(10 * mb, make, compression, 4096, &strip)).unwrap();
            assert!(read(&path, u64::MAX).unwrap().is_none(), "compression {compression}");
        }
        std::fs::write(&path, maker_tiff(10 * mb, b"SAMSUNG\0", 32769, 4096, &strip)).unwrap();
        assert!(read(&path, u64::MAX).unwrap().is_some_and(|s| s.read < 3 * mb as u64), "an uncompressed Samsung strip");
    }

    /// ERF and MEF probes measure their white balance over the whole strip, so a browse reads them whole. Their raw
    /// directory lies beyond what the format probe of the head accepts, so the Make says which they are.
    #[test]
    fn an_erf_or_mef_is_left_to_a_whole_read() {
        let dir = lcc_testkit::TempDir::new("lc-sparse-read-erf-mef");
        let path = dir.path().join("x.raw");
        let mb = 1024 * 1024;
        let strip = [(mb as u32, 8 * mb as u32)];
        for (make, compression) in [(&b"SEIKO EPSON CORP.\0"[..], 32769), (&b"Mamiya-OP Co.,Ltd.\0"[..], 1)] {
            std::fs::write(&path, maker_tiff(10 * mb, make, compression, 4096, &strip)).unwrap();
            assert!(read(&path, u64::MAX).unwrap().is_none(), "{}", String::from_utf8_lossy(make));
        }
    }

    /// A Samsung raw whose raw directory lies past the head (an NX3000's, NX500's, NX mini's layout), where the format
    /// probe of the head can't see it, is still known as an SRW by its Make: compressed, it is left to a whole read.
    #[test]
    fn a_samsung_raw_directory_past_the_head_is_still_known_by_its_make() {
        let dir = lcc_testkit::TempDir::new("lc-sparse-read-samsung-sub");
        let path = dir.path().join("x.srw");
        let mb = 1024 * 1024;
        let file = |compression: u32| {
            let mut b = vec![0u8; 10 * mb];
            b[..8].copy_from_slice(&[b'I', b'I', 42, 0, 8, 0, 0, 0]);
            let make = b"SAMSUNG\0";
            b[512..512 + make.len()].copy_from_slice(make);
            let sub = 128 * 1024u32;
            let put = |b: &mut Vec<u8>, at: usize, entries: &[(u16, u16, u32, u32)]| {
                b[at..at + 2].copy_from_slice(&(entries.len() as u16).to_le_bytes());
                for (i, (tag, kind, count, value)) in entries.iter().enumerate() {
                    let e = at + 2 + i * 12;
                    b[e..e + 2].copy_from_slice(&tag.to_le_bytes());
                    b[e + 2..e + 4].copy_from_slice(&kind.to_le_bytes());
                    b[e + 4..e + 8].copy_from_slice(&count.to_le_bytes());
                    b[e + 8..e + 12].copy_from_slice(&value.to_le_bytes());
                }
            };
            put(&mut b, 8, &[(271, 2, make.len() as u32, 512), (330, 4, 1, sub)]);
            put(&mut b, sub as usize, &[(257, 4, 1, 4096), (259, 3, 1, compression), (273, 4, 1, mb as u32), (279, 4, 1, 8 * mb as u32)]);
            b
        };
        std::fs::write(&path, file(32772)).unwrap();
        assert!(read(&path, u64::MAX).unwrap().is_none(), "a compressed strip");
        std::fs::write(&path, file(32769)).unwrap();
        assert!(read(&path, u64::MAX).unwrap().is_some_and(|s| s.read < 3 * mb as u64), "an uncompressed strip");
    }

    /// Hostile Nikon values (a height of one, byte counts at their largest) keep at most the whole file: no overflow,
    /// no panic.
    #[test]
    fn hostile_nikon_values_read_at_most_the_whole_file() {
        let dir = lcc_testkit::TempDir::new("lc-sparse-read-nikon-hostile");
        let path = dir.path().join("x.nef");
        let len = 3 * 1024 * 1024;
        for height in [1u32, u32::MAX] {
            let file = nikon_tiff(len, height, &[(1024 * 1024, u32::MAX), (2 * 1024 * 1024, u32::MAX)]);
            std::fs::write(&path, &file).unwrap();
            if let Some(s) = read(&path, u64::MAX).unwrap() {
                assert!(s.read <= len as u64, "height {height}: {}", s.read);
            }
        }
    }

    /// The sparse buffer is reserved, not allocated outright: a size the computer can't hold is an error.
    #[test]
    fn a_buffer_too_large_for_memory_is_an_error_not_an_abort() {
        let e = zeroed(usize::MAX).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::OutOfMemory);
        assert_eq!(zeroed(16).unwrap(), vec![0u8; 16]);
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

    /// The raws of the corpus (when it is there): a sparse read never describes a raw differently from the whole file.
    /// Its probe gives the same facts, or refuses and the browse reads the whole file
    /// ([`crate::files::fs_browse_probe`]); some raws' header probes decode the whole image (a Pentax K-3 PEF, a
    /// Samsung NX1 SRW, a Sony ARW 6), so a sparse read can't describe them. A Nikon compressed NEF (its probe decodes
    /// the first rows, [`NIKON_HEAD_ROWS`]) and the other raws of the corpus read sparsely give the same facts.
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
        // raws the walk finds no image blocks worth leaving out of (Panasonic's and Leica's RW2 and RWL, whose raw data
        // is not a strip; Sony's SRF, whose raw is in its own blocks), read nearly whole as before; and the Nikon D2H,
        // a small file whose 512 kept rows (`NIKON_HEAD_ROWS`) are 31% of its 1648, 35% with its headers and preview
        const READ_MOST: [&str; 4] = [".rw2", ".rwl", ".srf", "nef-nikon-d2h.nef"];
        let mut checked = 0;
        // every failing raw, so one run names them all
        let mut failures = Vec::new();
        let mut whole = 0;
        let mut paths: Vec<_> = dir.filter_map(Result::ok).map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            let Ok(Some(s)) = read(&path, u64::MAX) else {
                // not TIFF-based, or a raw read whole by design (`lcc_raw::sparse::header_probe_decodes_image`)
                whole += 1;
                continue;
            };
            let file = std::fs::read(&path).unwrap();
            let name = path.to_string_lossy();
            let sparse = crate::files::probe_bytes_hashed(&name, &s.bytes, false);
            let file_name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            checked += 1;
            if let Err(e) = &sparse {
                failures.push(format!("{file_name}: the sparse read was refused: {e}"));
                continue;
            }
            let probe = |r: &Result<crate::media::ProbeInfo, String>| format!("{r:?}");
            let full = crate::files::probe_bytes_hashed(&name, &file, false);
            if probe(&sparse) != probe(&full) {
                failures.push(format!("{file_name}: the sparse read probes differently: {} vs {}", probe(&sparse), probe(&full)));
            } else if s.read >= file.len() as u64 / 3 && !READ_MOST.iter().any(|suffix| file_name.ends_with(suffix)) {
                failures.push(format!("{file_name}: {} of {} bytes read", s.read, file.len()));
            }
        }
        assert!(failures.is_empty(), "{} of {checked} raws failed ({whole} more read whole):\n{}", failures.len(), failures.join("\n"));
        if checked == 0 {
            lcc_testkit::skip!(Corpus, "no TIFF-based raw in {}", root.display());
        }
    }
}
