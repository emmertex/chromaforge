//! Taking one file out of a `.zip` (a `.dtmodel` is one), the little of the format a model download needs: stored and
//! deflated entries, found by name, checked against their CRC-32 and a size limit, written next to where they are
//! going and moved into place. It is a stranger's file, so every length and offset in it is checked, a name is only
//! ever compared (never used as a path), and zip64, encrypted and multi-disk archives are refused, as is an archive
//! whose end-of-central-directory record is not the last thing in it or that lists a name twice.
//!
//! The entry is inflated a buffer at a time straight into the temporary file ([`crate::staging`]), so memory does not
//! grow with the model; the only size limit is the caller's `max_bytes` (a manifest's largest model is
//! [`crate::manifest::MAX_MODEL_BYTES`]), applied to the entry's stored and extracted sizes alike.

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use miniz_oxide::inflate::stream::{InflateState, inflate};
use miniz_oxide::{DataFormat, MZError, MZFlush, MZStatus};

/// Bytes in the end-of-central-directory record, without its comment.
const EOCD_SIZE: usize = 22;
/// How far from the end the end-of-central-directory record can start (a 22-byte record and a 64 KiB comment).
const EOCD_SEARCH: u64 = EOCD_SIZE as u64 + 65535;
/// Largest central directory we read.
const MAX_DIRECTORY: u64 = 1 << 20;
/// Bytes read from the archive and written out at a time.
const CHUNK: usize = 64 * 1024;
const SIG_EOCD: u32 = 0x0605_4b50;
const SIG_CENTRAL: u32 = 0x0201_4b50;
const SIG_LOCAL: u32 = 0x0403_4b50;

#[derive(Debug, PartialEq, thiserror::Error)]
pub enum ArchiveError {
    #[error("the archive could not be read: {0}")]
    Io(String),
    #[error("not a usable archive: {0}")]
    Format(String),
    #[error("the archive has no file called `{0}`")]
    Missing(String),
}

impl From<std::io::Error> for ArchiveError {
    fn from(e: std::io::Error) -> Self {
        ArchiveError::Io(e.to_string())
    }
}

fn format<T>(why: &str) -> Result<T, ArchiveError> {
    Err(ArchiveError::Format(why.into()))
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at.checked_add(2)?)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

struct Entry {
    method: u16,
    crc: u32,
    compressed: u64,
    size: u64,
    local_header: u64,
    /// Length of the whole archive file.
    archive_len: u64,
}

/// One central-directory record, as far as it is read.
struct Record {
    flags: u16,
    method: u16,
    crc: u32,
    compressed: u32,
    size: u32,
    name_len: usize,
    extra_len: usize,
    comment_len: usize,
    disk: u16,
    local: u32,
}

fn record(dir: &[u8], at: usize) -> Option<Record> {
    Some(Record {
        flags: u16_at(dir, at.checked_add(8)?)?,
        method: u16_at(dir, at.checked_add(10)?)?,
        crc: u32_at(dir, at.checked_add(16)?)?,
        compressed: u32_at(dir, at.checked_add(20)?)?,
        size: u32_at(dir, at.checked_add(24)?)?,
        name_len: usize::from(u16_at(dir, at.checked_add(28)?)?),
        extra_len: usize::from(u16_at(dir, at.checked_add(30)?)?),
        comment_len: usize::from(u16_at(dir, at.checked_add(32)?)?),
        disk: u16_at(dir, at.checked_add(34)?)?,
        local: u32_at(dir, at.checked_add(42)?)?,
    })
}

/// Find the entry called `name` (exactly, or as the last part of a longer name: `folder/name`) in the central
/// directory. Two entries that both match are an error: which one is meant would depend on their order.
fn find(f: &mut (impl Read + Seek), name: &str) -> Result<Entry, ArchiveError> {
    let len = f.seek(SeekFrom::End(0))?;
    let tail_len = len.min(EOCD_SEARCH);
    f.seek(SeekFrom::Start(len - tail_len))?;
    let mut tail = vec![0u8; tail_len as usize];
    f.read_exact(&mut tail)?;
    // The record is the last thing in the file, its comment included: a signature inside a comment is not a record.
    let ends_the_file =
        |i: usize| u32_at(&tail, i) == Some(SIG_EOCD) && u16_at(&tail, i + 20).is_some_and(|c| i + EOCD_SIZE + usize::from(c) == tail.len());
    let eocd = tail.len().checked_sub(EOCD_SIZE).and_then(|last| (0..=last).rev().find(|&i| ends_the_file(i)));
    let Some(e) = eocd else { return format("this is not a zip file (it does not end with the list of its files)") };
    let (disk, dir_disk, here, entries) = (u16_at(&tail, e + 4), u16_at(&tail, e + 6), u16_at(&tail, e + 8), u16_at(&tail, e + 10));
    let (size, offset) = (u32_at(&tail, e + 12), u32_at(&tail, e + 16));
    let (Some(disk), Some(dir_disk), Some(here), Some(entries), Some(size), Some(offset)) = (disk, dir_disk, here, entries, size, offset) else {
        return format("the end of the archive is cut short");
    };
    if disk != 0 || dir_disk != 0 || here != entries {
        return format("multi-disk archives are not supported");
    }
    if entries == 0xffff || size == u32::MAX || offset == u32::MAX {
        return format("zip64 archives are not supported");
    }
    if u64::from(size) > MAX_DIRECTORY {
        return format("the list of files is larger than the 1 MiB that is read");
    }
    if u64::from(offset) + u64::from(size) > len {
        return format("the list of files is not where it says");
    }
    f.seek(SeekFrom::Start(u64::from(offset)))?;
    let mut dir = vec![0u8; size as usize];
    f.read_exact(&mut dir)?;
    let mut at = 0usize;
    let mut found: Option<Record> = None;
    for _ in 0..entries {
        if u32_at(&dir, at) != Some(SIG_CENTRAL) {
            return format("the list of files is damaged");
        }
        let Some(r) = record(&dir, at) else { return format("the list of files is cut short") };
        let start = at + 46;
        let Some(entry_name) = dir.get(start..start + r.name_len) else { return format("a file name is cut short") };
        let matches = entry_name == name.as_bytes() || entry_name.strip_suffix(name.as_bytes()).is_some_and(|p| p.ends_with(b"/"));
        at = start + r.name_len + r.extra_len + r.comment_len;
        if matches {
            if found.is_some() {
                return format(&format!("the archive lists more than one file called `{name}`"));
            }
            found = Some(r);
        }
    }
    // an entry count below the real one would hide the entries after it (and a second file of the same name)
    if at != dir.len() {
        return format("the list of files is not as long as its count says");
    }
    let Some(r) = found else { return Err(ArchiveError::Missing(name.into())) };
    // bit 0 is encryption, bit 6 strong encryption
    if r.flags & 0x41 != 0 {
        return format("encrypted files are not supported");
    }
    if r.disk != 0 {
        return format("multi-disk archives are not supported");
    }
    if r.compressed == u32::MAX || r.size == u32::MAX || r.local == u32::MAX {
        return format("zip64 files are not supported");
    }
    Ok(Entry {
        method: r.method,
        crc: r.crc,
        compressed: u64::from(r.compressed),
        size: u64::from(r.size),
        local_header: u64::from(r.local),
        archive_len: len,
    })
}

/// Bytes on their way into the extracted file: counted, checksummed and held to the entry's size.
struct Sink<'a, W: Write> {
    out: &'a mut W,
    crc: crc32fast::Hasher,
    written: u64,
    limit: u64,
}

impl<W: Write> Sink<'_, W> {
    fn put(&mut self, bytes: &[u8]) -> Result<(), ArchiveError> {
        self.written = self.written.saturating_add(bytes.len() as u64);
        if self.written > self.limit {
            return format("the file in the archive is longer than the list of files says");
        }
        self.crc.update(bytes);
        self.out.write_all(bytes)?;
        Ok(())
    }
}

/// The entry's bytes (`e.compressed` of them, from `src`) into `out`, inflated when deflated; the size and CRC-32 are
/// checked at the end.
fn copy_entry<W: Write>(src: &mut impl Read, e: &Entry, out: &mut W) -> Result<(), ArchiveError> {
    let mut sink = Sink { out, crc: crc32fast::Hasher::new(), written: 0, limit: e.size };
    let mut input = vec![0u8; CHUNK];
    let mut remaining = e.compressed;
    match e.method {
        0 => {
            if e.compressed != e.size {
                return format("the file in the archive is damaged");
            }
            while remaining > 0 {
                let want = remaining.min(CHUNK as u64) as usize;
                let Some(buf) = input.get_mut(..want) else { return format("the file in the archive is damaged") };
                src.read_exact(buf)?;
                sink.put(buf)?;
                remaining -= want as u64;
            }
        }
        8 => {
            let mut state = InflateState::new_boxed(DataFormat::Raw);
            let mut output = vec![0u8; CHUNK];
            let (mut have, mut used) = (0usize, 0usize);
            loop {
                if used == have && remaining > 0 {
                    let want = remaining.min(CHUNK as u64) as usize;
                    let Some(buf) = input.get_mut(..want) else { return format("the file in the archive is damaged") };
                    src.read_exact(buf)?;
                    remaining -= want as u64;
                    (have, used) = (want, 0);
                }
                let r = inflate(&mut state, input.get(used..have).unwrap_or(&[]), &mut output, MZFlush::None);
                used += r.bytes_consumed;
                sink.put(output.get(..r.bytes_written).unwrap_or(&[]))?;
                match r.status {
                    Ok(MZStatus::StreamEnd) => break,
                    // no input used and none given: the stream stops short of its end
                    Ok(_) | Err(MZError::Buf) if r.bytes_consumed == 0 && r.bytes_written == 0 => return format("the compressed file ends early"),
                    Ok(_) => {}
                    Err(_) => return format("the file in the archive is damaged"),
                }
            }
        }
        m => return format(&format!("compression method {m} is not supported")),
    }
    if sink.written != e.size || sink.crc.finalize() != e.crc {
        return format("the file in the archive is damaged");
    }
    Ok(())
}

/// Take the file called `name` out of the archive at `archive` and write it to `dest` (through a temporary file next
/// to it, [`crate::staging`]; `dest` is untouched when this fails); `max_bytes` bounds its stored and its extracted
/// size. Returns the number of bytes written.
pub fn extract(archive: &Path, name: &str, dest: &Path, max_bytes: u64) -> Result<u64, ArchiveError> {
    let mut f = std::io::BufReader::new(std::fs::File::open(archive)?);
    let e = find(&mut f, name)?;
    if e.size > max_bytes || e.compressed > max_bytes {
        return format("the file in the archive is larger than allowed");
    }
    if !matches!(e.method, 0 | 8) {
        return format(&format!("compression method {} is not supported", e.method));
    }
    if e.local_header.checked_add(30).is_none_or(|end| end > e.archive_len) {
        return format("the file's header is not where it says");
    }
    f.seek(SeekFrom::Start(e.local_header))?;
    let mut head = [0u8; 30];
    f.read_exact(&mut head)?;
    if u32_at(&head, 0) != Some(SIG_LOCAL) {
        return format("the file's header is not where it says");
    }
    if u16_at(&head, 8) != Some(e.method) {
        return format("the file's header does not agree with the list of files");
    }
    let skip = u64::from(u16_at(&head, 26).unwrap_or(0)) + u64::from(u16_at(&head, 28).unwrap_or(0));
    // the claimed length is compared with the real file before anything is read or reserved for it
    let data = e.local_header + 30 + skip;
    if data.checked_add(e.compressed).is_none_or(|end| end > e.archive_len) {
        return format("the file's data runs past the end of the archive");
    }
    f.seek(SeekFrom::Start(data))?;
    crate::staging::write_through_temp(dest, |out| copy_entry(&mut f, &e, out))?;
    Ok(e.size)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crc32(bytes: &[u8]) -> u32 {
        crc32fast::hash(bytes)
    }

    /// A zip with the given (name, bytes, deflate) entries, written by hand.
    pub(crate) fn make_zip(files: &[(&str, &[u8], bool)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut dir = Vec::new();
        for (name, data, deflate) in files {
            let packed = if *deflate { miniz_oxide::deflate::compress_to_vec(data, 6) } else { data.to_vec() };
            let offset = out.len() as u32;
            let method: u16 = if *deflate { 8 } else { 0 };
            out.extend_from_slice(&SIG_LOCAL.to_le_bytes());
            out.extend_from_slice(&[20, 0, 0, 0]);
            out.extend_from_slice(&method.to_le_bytes());
            out.extend_from_slice(&[0, 0, 0, 0]);
            out.extend_from_slice(&crc32(data).to_le_bytes());
            out.extend_from_slice(&(packed.len() as u32).to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&[0, 0]);
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(&packed);
            dir.extend_from_slice(&SIG_CENTRAL.to_le_bytes());
            dir.extend_from_slice(&[20, 0, 20, 0, 0, 0]);
            dir.extend_from_slice(&method.to_le_bytes());
            dir.extend_from_slice(&[0, 0, 0, 0]);
            dir.extend_from_slice(&crc32(data).to_le_bytes());
            dir.extend_from_slice(&(packed.len() as u32).to_le_bytes());
            dir.extend_from_slice(&(data.len() as u32).to_le_bytes());
            dir.extend_from_slice(&(name.len() as u16).to_le_bytes());
            dir.extend_from_slice(&[0; 12]);
            dir.extend_from_slice(&offset.to_le_bytes());
            dir.extend_from_slice(name.as_bytes());
        }
        let cd_offset = out.len() as u32;
        out.extend_from_slice(&dir);
        out.extend_from_slice(&SIG_EOCD.to_le_bytes());
        out.extend_from_slice(&[0, 0, 0, 0]);
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        out.extend_from_slice(&(dir.len() as u32).to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&[0, 0]);
        out
    }

    /// Where the central directory and the end record of a zip from [`make_zip`] start.
    fn places(zip: &[u8]) -> (usize, usize) {
        let eocd = zip.len() - EOCD_SIZE;
        (u32_at(zip, eocd + 16).unwrap() as usize, eocd)
    }

    fn set16(zip: &mut [u8], at: usize, v: u16) {
        zip[at..at + 2].copy_from_slice(&v.to_le_bytes());
    }

    fn set32(zip: &mut [u8], at: usize, v: u32) {
        zip[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }

    /// A scratch folder for one test; the archive is `a.zip` in it and the files go beside it.
    struct Scratch(std::path::PathBuf);
    impl Scratch {
        fn new(name: &str) -> Scratch {
            static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let d = std::env::temp_dir().join(format!("lc-denoise-zip-{name}-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            Scratch(d)
        }
        fn zip(&self, bytes: &[u8]) -> std::path::PathBuf {
            let p = self.0.join("a.zip");
            std::fs::write(&p, bytes).unwrap();
            p
        }
        fn out(&self) -> std::path::PathBuf {
            self.0.join("out.onnx")
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn format_err(r: Result<u64, ArchiveError>) -> String {
        match r {
            Err(ArchiveError::Format(why)) => why,
            other => panic!("expected a format error, got {other:?}"),
        }
    }

    #[test]
    fn a_stored_and_a_deflated_file_come_out_whole() {
        let big: Vec<u8> = (0..200_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let zip = make_zip(&[("m/config.json", b"{}", false), ("m/model.onnx", &big, true), ("m/other.onnx", b"zz", true)]);
        let s = Scratch::new("whole");
        let (a, out) = (s.zip(&zip), s.out());
        assert_eq!(extract(&a, "model.onnx", &out, 1 << 20).unwrap(), big.len() as u64);
        assert_eq!(std::fs::read(&out).unwrap(), big);
        assert_eq!(extract(&a, "m/config.json", &out, 1 << 20).unwrap(), 2);
        assert_eq!(std::fs::read(&out).unwrap(), b"{}");
        // a name must match whole path parts: `del.onnx` is not `model.onnx`
        assert!(matches!(extract(&a, "del.onnx", &out, 1 << 20), Err(ArchiveError::Missing(_))));
        assert!(matches!(extract(&a, "nothing", &out, 1 << 20), Err(ArchiveError::Missing(_))));
    }

    /// A zip written by Python's `zipfile` (one stored and one deflated entry), so that the reader and the writer
    /// above do not share their idea of the format or of the CRC-32.
    #[test]
    fn a_zip_from_another_writer_is_read() {
        let hex = "504b03041400000000000000215086a6103605000000050000000e000000706b672f726561646d652e74787468656c6c6f504b0304140000000800000021504f26c2970e000000400100000e000000706b672f6d6f64656c2e6f6e6e784b4c4a4e494d4bcf481ca5c9a201504b010214031400000000000000215086a6103605000000050000000e0000000000000000000000800100000000706b672f726561646d652e747874504b01021403140000000800000021504f26c2970e000000400100000e0000000000000000000000800131000000706b672f6d6f64656c2e6f6e6e78504b05060000000002000200780000006b0000000000";
        let zip: Vec<u8> = (0..hex.len() / 2).map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap()).collect();
        let s = Scratch::new("python");
        let (a, out) = (s.zip(&zip), s.out());
        assert_eq!(extract(&a, "readme.txt", &out, 1 << 20).unwrap(), 5);
        assert_eq!(std::fs::read(&out).unwrap(), b"hello");
        assert_eq!(extract(&a, "model.onnx", &out, 1 << 20).unwrap(), 320);
        assert_eq!(std::fs::read(&out).unwrap(), b"abcdefgh".repeat(40));
        // and the standard check value of the checksum both ends rely on
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    }

    /// The size limit is the caller's: at it the file comes out, one under it does not (`>` not `>=`), for the extracted
    /// size and for the stored size alike.
    #[test]
    fn the_size_limit_is_inclusive_and_applies_to_both_sizes() {
        let s = Scratch::new("limit");
        let (out, flat) = (s.out(), vec![9u8; 5000]);
        let a = s.zip(&make_zip(&[("model.onnx", &flat, false)]));
        assert_eq!(extract(&a, "model.onnx", &out, 5000).unwrap(), 5000);
        assert!(format_err(extract(&a, "model.onnx", &out, 4999)).contains("larger than allowed"));
        assert!(format_err(extract(&a, "model.onnx", &out, 5001 - 2)).contains("larger than allowed"));
        // deflated and well compressed: the extracted size decides
        let a = s.zip(&make_zip(&[("model.onnx", &flat, true)]));
        assert_eq!(extract(&a, "model.onnx", &out, 5000).unwrap(), 5000);
        assert!(format_err(extract(&a, "model.onnx", &out, 4999)).contains("larger than allowed"));
        // deflated but not compressible: the stored size is larger than the extracted one, and is limited too
        let mut x = 0x2545_f491u32;
        let noise: Vec<u8> = (0..3000)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                (x >> 11) as u8
            })
            .collect();
        let zip = make_zip(&[("model.onnx", &noise, true)]);
        let stored = u32_at(&zip, places(&zip).0 + 20).unwrap() as u64;
        assert!(stored > 3000, "the fixture must not compress ({stored})");
        let a = s.zip(&zip);
        assert_eq!(extract(&a, "model.onnx", &out, stored).unwrap(), 3000);
        assert!(format_err(extract(&a, "model.onnx", &out, stored - 1)).contains("larger than allowed"));
    }

    /// The limit the caller passes is the only one: an entry the archive claims is bigger than any fixed cap of ours
    /// (a manifest takes models up to `MAX_MODEL_BYTES`) is refused only because the file is not that long, with no
    /// memory reserved for the claim first.
    #[test]
    fn no_hidden_cap_and_a_claimed_length_is_checked_against_the_real_file() {
        let s = Scratch::new("claim");
        let mut zip = make_zip(&[("model.onnx", &[7u8; 100], false)]);
        let (cd, _) = places(&zip);
        let big = 300 * 1024 * 1024u32;
        set32(&mut zip, cd + 20, big);
        set32(&mut zip, cd + 24, big);
        let a = s.zip(&zip);
        let why = format_err(extract(&a, "model.onnx", &s.out(), crate::manifest::MAX_MODEL_BYTES));
        assert!(why.contains("runs past the end"), "{why}");
        assert!(!s.out().exists());
        // and with the manifest's own limit, a claim just over it is refused as too large
        let over = u32::try_from(crate::manifest::MAX_MODEL_BYTES + 1).unwrap();
        set32(&mut zip, cd + 24, over);
        let a = s.zip(&zip);
        assert!(format_err(extract(&a, "model.onnx", &s.out(), crate::manifest::MAX_MODEL_BYTES)).contains("larger than allowed"));
    }

    #[test]
    fn a_destination_that_already_ends_in_part_is_staged_under_another_name() {
        let s = Scratch::new("part");
        let zip = make_zip(&[("m/model.onnx", &[5u8; 3000], true)]);
        let a = s.zip(&zip);
        let dest = s.0.join("model.onnx.part");
        std::fs::write(&dest, b"an earlier staging file").unwrap();
        assert_eq!(extract(&a, "model.onnx", &dest, 1 << 20).unwrap(), 3000);
        assert_eq!(std::fs::read(&dest).unwrap(), vec![5u8; 3000]);
        let mut left: Vec<String> = std::fs::read_dir(&s.0).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, ["a.zip", "model.onnx.part"], "no temporary file is left");
    }

    #[test]
    fn a_failed_extraction_leaves_the_destination_alone() {
        let s = Scratch::new("failed");
        let dest = s.out();
        std::fs::write(&dest, b"the model that works").unwrap();
        let mut zip = make_zip(&[("model.onnx", &[3u8; 4000], true)]);
        let n = zip.len();
        // damage the deflated bytes (after the 30 + 10 byte local header): the CRC or the stream notices
        zip[40 + 2] ^= 0xff;
        let a = s.zip(&zip);
        assert!(extract(&a, "model.onnx", &dest, 1 << 20).is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), b"the model that works");
        assert_eq!(std::fs::read_dir(&s.0).unwrap().count(), 2, "only the archive and the destination remain ({n} bytes)");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_planted_where_the_file_is_staged_is_not_written_through() {
        let s = Scratch::new("planted");
        let (victim, dest) = (s.0.join("victim"), s.out());
        std::fs::write(&victim, b"keep").unwrap();
        std::os::unix::fs::symlink(&victim, crate::staging::temp_name(&dest)).unwrap();
        let a = s.zip(&make_zip(&[("model.onnx", &[1u8; 100], true)]));
        extract(&a, "model.onnx", &dest, 1 << 20).unwrap();
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
        assert_eq!(std::fs::read(&dest).unwrap(), vec![1u8; 100]);
    }

    /// The engine stages the model as `model.onnx.part` and passes that as the destination: a link planted at that name
    /// is replaced by the finished file, never written through.
    #[cfg(unix)]
    #[test]
    fn a_link_planted_at_a_part_destination_is_replaced_not_written_through() {
        let s = Scratch::new("planted-dest");
        let (victim, dest) = (s.0.join("victim"), s.0.join("model.onnx.part"));
        std::fs::write(&victim, b"keep").unwrap();
        std::os::unix::fs::symlink(&victim, &dest).unwrap();
        let a = s.zip(&make_zip(&[("model.onnx", &[1u8; 100], true)]));
        extract(&a, "model.onnx", &dest, 1 << 20).unwrap();
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
        assert_eq!(std::fs::read(&dest).unwrap(), vec![1u8; 100]);
        assert!(!std::fs::symlink_metadata(&dest).unwrap().file_type().is_symlink());
    }

    /// Opt-in: `LC_DENOISE_DTMODEL=<rawdenoise-nind.dtmodel> cargo test -p lcc-denoise -- --ignored archive`
    #[test]
    #[ignore = "needs the real download: set LC_DENOISE_DTMODEL"]
    fn the_real_download_gives_the_model_it_should() {
        let Some(path) = std::env::var_os("LC_DENOISE_DTMODEL") else { return };
        let known = crate::known::find("rawnind-bayer").unwrap();
        let (d, entry) = (known.download.unwrap(), known.entry.unwrap());
        assert_eq!(crate::hash::sha256_file(Path::new(&path)).unwrap(), d.sha256);
        let s = Scratch::new("real");
        let out = s.out();
        let n = extract(Path::new(&path), entry, &out, crate::manifest::MAX_MODEL_BYTES).unwrap();
        assert_eq!(Some(n), known.manifest.size_bytes);
        assert_eq!(Some(crate::hash::sha256_file(&out).unwrap()), known.manifest.sha256);
    }

    #[test]
    fn damaged_and_hostile_archives_are_errors_not_panics() {
        let zip = make_zip(&[("m/model.onnx", &vec![9u8; 5000], true)]);
        let s = Scratch::new("hostile");
        let (a, out) = (s.0.join("a.zip"), s.out());
        // cut at every length
        for n in 0..zip.len() {
            std::fs::write(&a, &zip[..n]).unwrap();
            assert!(extract(&a, "model.onnx", &out, 1 << 20).is_err(), "cut at {n}");
        }
        // one byte changed anywhere, by values that set and clear every bit (flags and the 0xff.. sentinels among them):
        // an error, or (when it falls in an unused field) the right file, never a panic or another file
        for mask in [0x5au8, 0xff, 0x01, 0x80] {
            for at in 0..zip.len() {
                let mut bad = zip.clone();
                bad[at] ^= mask;
                std::fs::write(&a, &bad).unwrap();
                let _ = std::fs::remove_file(&out);
                if extract(&a, "model.onnx", &out, 1 << 20).is_ok() {
                    assert_eq!(std::fs::read(&out).unwrap(), vec![9u8; 5000], "a changed byte at {at} (^{mask:#x}) gave another file");
                }
            }
        }
        // not a zip at all, and an empty file
        for junk in [Vec::new(), b"PK".to_vec(), vec![0u8; 100_000]] {
            std::fs::write(&a, junk).unwrap();
            assert!(extract(&a, "model.onnx", &out, 1 << 20).is_err());
        }
        assert!(extract(&s.0.join("missing.zip"), "model.onnx", &out, 1 << 20).is_err());
    }

    fn one() -> (Vec<u8>, usize, usize) {
        let zip = make_zip(&[("m/model.onnx", &[9u8; 600], true)]);
        let (cd, eocd) = places(&zip);
        (zip, cd, eocd)
    }

    fn try_extract(zip: &[u8]) -> Result<u64, ArchiveError> {
        let s = Scratch::new("try");
        let a = s.zip(zip);
        extract(&a, "model.onnx", &s.out(), 1 << 20)
    }

    #[test]
    fn multi_disk_encrypted_and_zip64_archives_are_refused_by_name() {
        let (zip, cd, eocd) = one();
        assert_eq!(try_extract(&zip).unwrap(), 600);
        for (what, edit, say) in [
            ("this disk is not the first", (eocd + 4, 1u16), "multi-disk"),
            ("the directory starts on another disk", (eocd + 6, 2), "multi-disk"),
            ("not every entry is on this disk", (eocd + 8, 0), "multi-disk"),
            ("the entry starts on another disk", (cd + 34, 1), "multi-disk"),
            ("the entry is encrypted", (cd + 8, 1), "encrypted"),
            ("the entry is strongly encrypted", (cd + 8, 0x40), "encrypted"),
            ("zip64 entry count", (eocd + 10, 0xffff), "zip64"),
        ] {
            let mut z = zip.clone();
            set16(&mut z, edit.0, edit.1);
            if what.contains("count") {
                set16(&mut z, eocd + 8, 0xffff);
            }
            let why = format_err(try_extract(&z));
            assert!(why.contains(say), "{what}: {why}");
        }
        for (what, at) in [("the compressed size", cd + 20), ("the size", cd + 24), ("the local header's offset", cd + 42)] {
            let mut z = zip.clone();
            set32(&mut z, at, u32::MAX);
            let why = format_err(try_extract(&z));
            assert!(why.contains("zip64"), "{what}: {why}");
        }
    }

    #[test]
    fn the_end_record_must_end_the_archive_and_a_comment_cannot_stand_in_for_it() {
        let (zip, _, eocd) = one();
        // a comment of any length up to 65535 is fine, up to the longest the search reaches
        for len in [0usize, 1, 100, 65535] {
            let mut z = zip.clone();
            set16(&mut z, eocd + 20, len as u16);
            z.extend(std::iter::repeat_n(b'c', len));
            assert_eq!(try_extract(&z).unwrap(), 600, "a {len}-byte comment");
        }
        // bytes after the record that its comment length does not cover: not an archive
        let mut z = zip.clone();
        z.extend_from_slice(b"trailing");
        assert!(format_err(try_extract(&z)).contains("not a zip file"));
        // a comment that holds an end record of its own, followed by more comment: that record does not end the file,
        // so the real one is read
        let mut fake = Vec::new();
        fake.extend_from_slice(&SIG_EOCD.to_le_bytes());
        fake.extend_from_slice(&[0; 16]);
        fake.extend_from_slice(&[0, 0]);
        let mut z = zip.clone();
        set16(&mut z, eocd + 20, fake.len() as u16 + 3);
        z.extend_from_slice(&fake);
        z.extend_from_slice(b"abc");
        assert_eq!(try_extract(&z).unwrap(), 600);
        // the same record with nothing after it is the last record that ends the file: it lists no files
        let mut z = zip[..eocd].to_vec();
        z.extend_from_slice(&fake);
        assert!(matches!(try_extract(&z), Err(ArchiveError::Missing(_))), "an empty directory has no model");
    }

    #[test]
    fn the_directory_cap_and_the_directory_not_being_where_it_says_are_told_apart() {
        let (zip, _, eocd) = one();
        let mut z = zip.clone();
        set32(&mut z, eocd + 12, (1 << 20) + 1);
        assert!(format_err(try_extract(&z)).contains("larger than the 1 MiB"));
        let mut z = zip.clone();
        set32(&mut z, eocd + 12, zip.len() as u32);
        assert!(format_err(try_extract(&z)).contains("not where it says"));
        // exactly at the cap is not the cap's error (it is a directory that is not as long as its count says)
        let mut z = zip.clone();
        set32(&mut z, eocd + 12, 1 << 20);
        let why = format_err(try_extract(&z));
        assert!(!why.contains("1 MiB"), "{why}");
    }

    #[test]
    fn two_files_of_a_name_or_a_count_that_hides_one_are_refused() {
        let zip = make_zip(&[("a/model.onnx", &[1u8; 50], false), ("model.onnx", &[2u8; 50], false)]);
        assert!(format_err(try_extract(&zip)).contains("more than one"));
        let (_, eocd) = places(&zip);
        // the count says one entry, the directory holds two
        let mut z = zip.clone();
        set16(&mut z, eocd + 8, 1);
        set16(&mut z, eocd + 10, 1);
        assert!(format_err(try_extract(&z)).contains("count"));
        // a name that matches once, beside others that do not
        let ok = make_zip(&[("model.onnx.bak", &[1u8; 50], false), ("x/model.onnx", &[2u8; 50], false), ("mymodel.onnx", &[3u8; 50], false)]);
        assert_eq!(try_extract(&ok).unwrap(), 50);
    }

    #[test]
    fn a_header_that_disagrees_or_an_entry_whose_sizes_do_not_fit_is_damaged() {
        let (zip, cd, _) = one();
        // the local header says stored, the directory deflated
        let mut z = zip.clone();
        set16(&mut z, 8, 0);
        assert!(format_err(try_extract(&z)).contains("does not agree"));
        // a stored entry whose stored size differs from its size
        let stored = make_zip(&[("model.onnx", &[4u8; 100], false)]);
        let mut z = stored.clone();
        let (scd, _) = places(&z);
        set32(&mut z, scd + 24, 99);
        assert!(format_err(try_extract(&z)).contains("damaged"));
        // an entry that inflates past the size it claims (the real stream is 600 bytes)
        let mut z = zip.clone();
        set32(&mut z, cd + 24, 599);
        assert!(format_err(try_extract(&z)).contains("longer than"));
        // and one that inflates to less
        let mut z = zip.clone();
        set32(&mut z, cd + 24, 601);
        assert!(format_err(try_extract(&z)).contains("damaged"));
        // a wrong checksum
        let mut z = zip.clone();
        set32(&mut z, cd + 16, 0x1234_5678);
        assert!(format_err(try_extract(&z)).contains("damaged"));
        // a local header offset beyond the file, and one at the very end where no header fits
        for at in [zip.len() as u32, zip.len() as u32 - 29, 0x7fff_fff0] {
            let mut z = zip.clone();
            set32(&mut z, cd + 42, at);
            assert!(format_err(try_extract(&z)).contains("header is not where it says"), "offset {at}");
        }
        // a method that is neither stored nor deflated
        let mut z = zip.clone();
        set16(&mut z, cd + 10, 14);
        assert!(format_err(try_extract(&z)).contains("method 14"));
        // a deflate stream cut short inside the entry (its length shrunk to half)
        let mut z = zip.clone();
        let packed = u32_at(&z, cd + 20).unwrap();
        set32(&mut z, cd + 20, packed / 2);
        assert!(try_extract(&z).is_err());
    }

    /// A deflated entry that inflates to many times its size is stopped at the size the directory claims, not after it.
    #[test]
    fn a_deflate_bomb_is_stopped_at_its_claimed_size() {
        let zip = make_zip(&[("model.onnx", &vec![0u8; 8 << 20], true)]);
        let (cd, _) = places(&zip);
        assert!(u32_at(&zip, cd + 20).unwrap() < 20_000, "the bomb is small");
        let mut z = zip.clone();
        set32(&mut z, cd + 24, 1000);
        assert!(format_err(try_extract(&z)).contains("longer than"));
        let s = Scratch::new("bomb");
        let a = s.zip(&zip);
        assert_eq!(extract(&a, "model.onnx", &s.out(), 8 << 20).unwrap(), 8 << 20);
        assert_eq!(std::fs::metadata(s.out()).unwrap().len(), 8 << 20);
    }
}
