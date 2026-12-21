//! The one reader of zip archives: its directory, and a stored or deflated file out of it, bounded by what the caller
//! allows. The places the app takes a file out of a zip (a model, a preset pack, a place-name download, a control
//! surface profile, a face model bundle) go through here, and a browser backup's directory is parsed here, so they are
//! all as strict as the strictest of the readers this replaced was.
//!
//! What is refused, with an error that says what is wrong (never a panic; the unpacked output of a file is held to the
//! caller's limit, and what is reserved before the archive's own words are checked is a few 64 KiB buffers):
//! - a file that does not end with a well-formed end record: the record must be the last thing in the file, its comment
//!   included, so bytes after it that its comment length does not account for are refused, and a signature in the
//!   middle of a comment is not a record;
//! - an archive in several parts, a zip64 archive or file, an encrypted file;
//! - a directory larger than the limit, not where it says, or not as long as its count says (a count below the real one
//!   would hide the entries after it);
//! - two files of the name asked for (which one is meant would depend on their order) when a file is looked up by name;
//!   a caller that lists every entry sees them all;
//! - a local header that is not where the directory says, or that disagrees with it about the method;
//! - a file whose data runs past the end of the archive, whose unpacked size differs from the directory's, or whose
//!   CRC-32 does;
//! - a deflate stream that unpacks to more than the directory says it does (a zip bomb stops at the claimed size).
//!
//! The bytes of the archive are read through [`Read`] and [`Seek`], so a file on disk is never read whole; an archive
//! in memory is a [`std::io::Cursor`] (the `*_slice` functions do that).
//!
//! # What of the format is read, and what is not
//! Read (in [`End`] and [`Entry`]): the end record's disk numbers, entry counts, directory size and offset and its
//! comment length (to find it); each central record's flags, method, CRC-32, both sizes, name, disk and local header
//! offset; each local header's signature, method and name and extra lengths.
//! Not read, and why: version made by and needed, times and dates, internal and external attributes (a symlink entry is
//! returned as the bytes of its target path, as any entry is: nothing here creates files, so a caller that does must
//! choose its own paths), and the comments (nothing depends on them); the extra fields (the zip64 and Unicode-path
//! extras are not parsed: zip64 is refused by its marker values, and a name that is not UTF-8 is decoded lossily, which
//! can make it match nothing); the local header's flags, CRC, sizes and name (the central record is the authority: a
//! file written with a data descriptor, flag bit 3, has its sizes and CRC in the central record, which is where they are
//! read from); the data descriptor itself.
//!
//! Own design from the PKWARE APPNOTE; the bounded, checked reading follows the archive readers this replaces.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use std::io::{Cursor, Read, Seek, SeekFrom, Write};

use miniz_oxide::inflate::stream::{InflateState, inflate};
use miniz_oxide::{DataFormat, MZError, MZFlush, MZStatus};

/// Bytes in the end-of-central-directory record, without its comment.
pub const EOCD_SIZE: usize = 22;
/// How far from the end the end record can start: the record and a comment of up to 64 KiB.
pub const EOCD_SEARCH: u64 = EOCD_SIZE as u64 + 65535;
/// The central directory most callers read (1 MiB: some 10 000 files).
pub const MAX_DIRECTORY: u64 = 1 << 20;
/// Bytes read from the archive and written out at a time.
const CHUNK: usize = 64 * 1024;
const SIG_EOCD: u32 = 0x0605_4b50;
const SIG_CENTRAL: u32 = 0x0201_4b50;
const SIG_LOCAL: u32 = 0x0403_4b50;
/// Bytes in a central-directory record before the name, and in a local header.
const CENTRAL_SIZE: usize = 46;
const LOCAL_SIZE: u64 = 30;

/// Why a zip could not be read.
#[derive(Debug, PartialEq, Eq, Clone)]
pub enum ZipError {
    /// The archive could not be read.
    Io(String),
    /// The caller's writer refused the unpacked bytes (a full disk).
    Write(String),
    /// Not a usable zip, or a file in it that is not usable; the text says why, for the person.
    Format(String),
    /// The archive has no file of the name asked for.
    Missing(String),
}

impl std::fmt::Display for ZipError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ZipError::Io(e) => write!(f, "the archive could not be read: {e}"),
            ZipError::Write(e) => write!(f, "the file could not be written: {e}"),
            ZipError::Format(e) => write!(f, "not a usable archive: {e}"),
            ZipError::Missing(n) => write!(f, "the archive has no file called `{n}`"),
        }
    }
}

impl ZipError {
    /// What is wrong, without the fixed lead of [`Display`](std::fmt::Display): for a caller that words its own error
    /// (`Missing` gives the name asked for).
    pub fn why(&self) -> &str {
        match self {
            ZipError::Io(e) | ZipError::Write(e) | ZipError::Format(e) | ZipError::Missing(e) => e,
        }
    }
}

impl std::error::Error for ZipError {}

impl From<std::io::Error> for ZipError {
    fn from(e: std::io::Error) -> Self {
        ZipError::Io(e.to_string())
    }
}

fn format<T>(why: &str) -> Result<T, ZipError> {
    Err(ZipError::Format(why.into()))
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at.checked_add(2)?)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

/// One file of the archive, as its directory record says. Nothing here has been checked against the file's data:
/// [`extract`] and [`stored`] do that.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The path inside the archive, as written (not changed in any way; a name that is not UTF-8 has U+FFFD in it).
    pub name: String,
    /// General-purpose flag bits (bit 0: encrypted).
    pub flags: u16,
    /// 0 stored, 8 deflated.
    pub method: u16,
    /// CRC-32 of the unpacked bytes.
    pub crc: u32,
    /// Bytes in the archive.
    pub compressed: u64,
    /// Bytes once unpacked.
    pub size: u64,
    /// Where the file's local header starts.
    pub local_header: u64,
    /// The disk the file starts on (0 in a single archive).
    pub disk: u16,
    /// A size or the offset says "see the zip64 record" (it is 0xFFFFFFFF).
    pub zip64: bool,
}

/// The end record of an archive: where its directory is and how many files it lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct End {
    pub entries: usize,
    pub dir_offset: u64,
    pub dir_size: u64,
}

/// How many bytes from the end of an archive of `file_len` bytes [`find_end`] needs.
pub fn tail_len(file_len: u64) -> u64 {
    file_len.min(EOCD_SEARCH)
}

/// The end record in `tail`, the last bytes of the archive (at least [`tail_len`] of them: the whole archive when it is
/// shorter). The record must end the archive: a signature inside its comment is not it. Several parts and zip64 are
/// refused.
pub fn find_end(tail: &[u8]) -> Result<End, ZipError> {
    let ends_the_file = |i: usize| {
        u32_at(tail, i) == Some(SIG_EOCD)
            && u16_at(tail, i.saturating_add(20)).is_some_and(|c| i.saturating_add(EOCD_SIZE).saturating_add(usize::from(c)) == tail.len())
    };
    let eocd = tail.len().checked_sub(EOCD_SIZE).and_then(|last| (0..=last).rev().find(|&i| ends_the_file(i)));
    let Some(e) = eocd else { return format("this is not a zip file (it does not end with the list of its files)") };
    let at16 = |off: usize| e.checked_add(off).and_then(|i| u16_at(tail, i));
    let at32 = |off: usize| e.checked_add(off).and_then(|i| u32_at(tail, i));
    let (Some(disk), Some(dir_disk), Some(here), Some(entries), Some(size), Some(offset)) = (at16(4), at16(6), at16(8), at16(10), at32(12), at32(16))
    else {
        return format("the end of the archive is cut short");
    };
    if disk != 0 || dir_disk != 0 || here != entries {
        return format("multi-disk archives are not supported");
    }
    if entries == 0xffff || size == u32::MAX || offset == u32::MAX {
        return format("zip64 archives are not supported");
    }
    Ok(End { entries: usize::from(entries), dir_offset: u64::from(offset), dir_size: u64::from(size) })
}

impl End {
    /// Whether the directory is where it says in an archive of `archive_len` bytes and no larger than `max_directory`.
    pub fn check_fits(&self, archive_len: u64, max_directory: u64) -> Result<(), ZipError> {
        if self.dir_size > max_directory {
            let limit =
                if max_directory.is_multiple_of(1 << 20) { format!("{} MiB", max_directory >> 20) } else { format!("{} KiB", max_directory >> 10) };
            return format(&format!("the list of files is larger than the {limit} that is read"));
        }
        if self.dir_offset.saturating_add(self.dir_size) > archive_len {
            return format("the list of files is not where it says");
        }
        Ok(())
    }
}

/// Where a file's data starts, from the first 30 bytes of its local header (`head`, read at `local_header`): the header
/// must be one (its signature), and the name and extra field it states are skipped.
pub fn data_start(local_header: u64, head: &[u8]) -> Result<u64, ZipError> {
    let (Some(SIG_LOCAL), Some(name_len), Some(extra_len)) = (u32_at(head, 0), u16_at(head, 26), u16_at(head, 28)) else {
        return format("the file's header is not where it says");
    };
    let skip = u64::from(name_len) + u64::from(extra_len);
    Ok(local_header.saturating_add(LOCAL_SIZE).saturating_add(skip))
}

/// The `entries` records of a central directory, `dir` being all of it. Every record must be whole, and together they
/// must be as long as the directory: a count below the real one would hide the entries after it.
pub fn parse_directory(dir: &[u8], entries: usize) -> Result<Vec<Entry>, ZipError> {
    let mut out = Vec::with_capacity(entries.min(dir.len() / CENTRAL_SIZE));
    let mut at = 0usize;
    for _ in 0..entries {
        if u32_at(dir, at) != Some(SIG_CENTRAL) {
            return format("the list of files is damaged");
        }
        let at16 = |off: usize| at.checked_add(off).and_then(|i| u16_at(dir, i));
        let at32 = |off: usize| at.checked_add(off).and_then(|i| u32_at(dir, i));
        let (
            Some(flags),
            Some(method),
            Some(crc),
            Some(compressed),
            Some(size),
            Some(name_len),
            Some(extra_len),
            Some(comment_len),
            Some(disk),
            Some(local),
        ) = (at16(8), at16(10), at32(16), at32(20), at32(24), at16(28), at16(30), at16(32), at16(34), at32(42))
        else {
            return format("the list of files is cut short");
        };
        let start = at.saturating_add(CENTRAL_SIZE);
        let Some(name) = dir.get(start..start.saturating_add(usize::from(name_len))) else { return format("a file name is cut short") };
        out.push(Entry {
            name: String::from_utf8_lossy(name).into_owned(),
            flags,
            method,
            crc,
            compressed: u64::from(compressed),
            size: u64::from(size),
            local_header: u64::from(local),
            disk,
            zip64: compressed == u32::MAX || size == u32::MAX || local == u32::MAX,
        });
        at = start.saturating_add(usize::from(name_len)).saturating_add(usize::from(extra_len)).saturating_add(usize::from(comment_len));
    }
    if at != dir.len() {
        return format("the list of files is not as long as its count says");
    }
    Ok(out)
}

/// The files of an archive and its length.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Directory {
    pub entries: Vec<Entry>,
    /// Length of the whole archive.
    pub archive_len: u64,
}

/// Read the directory of the archive `f`; a directory over `max_directory` bytes is refused (see [`MAX_DIRECTORY`]).
pub fn read_directory(f: &mut (impl Read + Seek), max_directory: u64) -> Result<Directory, ZipError> {
    let len = f.seek(SeekFrom::End(0))?;
    let tail_len = tail_len(len);
    f.seek(SeekFrom::Start(len - tail_len))?;
    let Ok(tail_size) = usize::try_from(tail_len) else { return format("the end of the archive is out of reach") };
    let mut tail = vec![0u8; tail_size];
    f.read_exact(&mut tail)?;
    let end = find_end(&tail)?;
    end.check_fits(len, max_directory)?;
    f.seek(SeekFrom::Start(end.dir_offset))?;
    let Ok(dir_size) = usize::try_from(end.dir_size) else { return format("the list of files is too large to read here") };
    let mut dir = vec![0u8; dir_size];
    f.read_exact(&mut dir)?;
    Ok(Directory { entries: parse_directory(&dir, end.entries)?, archive_len: len })
}

/// Whether the archive path `entry` is the file `name`: equal to it, or `name` inside folders (`x/name`, not `xname`).
/// An empty name is no file.
fn is_entry(entry: &str, name: &str) -> bool {
    !name.is_empty() && (entry == name || entry.strip_suffix(name).is_some_and(|dir| dir.ends_with('/')))
}

/// How a name asked for is matched against the paths in an archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Matching {
    /// The path is the name, byte for byte (an archive whose layout is fixed: a profile's `ProfileInfo.json`).
    Exact,
    /// The path is the name, or the name inside folders (`x/name`, not `xname`): an archive a person packed.
    InFolders,
}

impl Directory {
    /// The file called `name`, matched as [`Matching::InFolders`]. See [`Self::find_with`].
    pub fn find(&self, name: &str) -> Result<&Entry, ZipError> {
        self.find_with(name, Matching::InFolders)
    }

    /// The file called `name`. Two files that both match are an error: which one is meant would depend on their order.
    /// An empty name is no file.
    pub fn find_with(&self, name: &str, matching: Matching) -> Result<&Entry, ZipError> {
        let mut found: Option<&Entry> = None;
        for e in &self.entries {
            let hit = match matching {
                Matching::Exact => !name.is_empty() && e.name == name,
                Matching::InFolders => is_entry(&e.name, name),
            };
            if hit {
                if found.is_some() {
                    return format(&format!("the archive lists more than one file called `{name}`"));
                }
                found = Some(e);
            }
        }
        found.ok_or_else(|| ZipError::Missing(name.into()))
    }
}

/// Bytes on their way into the extracted file: counted, checksummed and held to the entry's size.
struct Sink<'a, W: Write> {
    out: &'a mut W,
    crc: crc32fast::Hasher,
    written: u64,
    limit: u64,
}

impl<W: Write> Sink<'_, W> {
    fn put(&mut self, bytes: &[u8]) -> Result<(), ZipError> {
        self.written = self.written.saturating_add(bytes.len() as u64);
        if self.written > self.limit {
            return format("the file in the archive is longer than the list of files says");
        }
        self.crc.update(bytes);
        self.out.write_all(bytes).map_err(|e| ZipError::Write(e.to_string()))?;
        Ok(())
    }
}

/// The entry's bytes (`e.compressed` of them, from `src`, which is at the start of the data) into `out`, inflated when
/// deflated; the size and CRC-32 are checked at the end. `out` has what was unpacked so far when this fails.
fn copy_entry<W: Write>(src: &mut impl Read, e: &Entry, out: &mut W) -> Result<(), ZipError> {
    let mut sink = Sink { out, crc: crc32fast::Hasher::new(), written: 0, limit: e.size };
    let mut input = vec![0u8; CHUNK];
    let mut remaining = e.compressed;
    match e.method {
        0 => {
            if e.compressed != e.size {
                return format("the file in the archive is damaged");
            }
            while remaining > 0 {
                let want = usize::try_from(remaining.min(CHUNK as u64)).unwrap_or(CHUNK);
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
                    let want = usize::try_from(remaining.min(CHUNK as u64)).unwrap_or(CHUNK);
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
    if sink.written != e.size {
        return format("the file in the archive is damaged (its size differs from the list of files)");
    }
    if sink.crc.finalize() != e.crc {
        return format("the file in the archive is damaged (its checksum differs from the list of files)");
    }
    Ok(())
}

/// Leave `f` at the first byte of `e`'s data after checking the entry against its local header and the archive, and
/// return where that is. `max_bytes` bounds its unpacked size (and its stored size, for a stored file).
fn locate(f: &mut (impl Read + Seek), dir: &Directory, e: &Entry, max_bytes: u64) -> Result<u64, ZipError> {
    // bit 0 is encryption, bit 6 strong encryption
    if e.flags & 0x41 != 0 {
        return format("encrypted files are not supported");
    }
    if e.disk != 0 {
        return format("multi-disk archives are not supported");
    }
    if e.zip64 {
        return format("zip64 files are not supported");
    }
    // (only the unpacked size is the caller's to limit: a deflated file's packed size is bounded by the archive itself, a
    // stored file's is its size or the file is damaged)
    if e.size > max_bytes {
        return format(&format!("the file in the archive is larger than allowed ({max_bytes} bytes)"));
    }
    if !matches!(e.method, 0 | 8) {
        return format(&format!("compression method {} is not supported", e.method));
    }
    if e.local_header.checked_add(LOCAL_SIZE).is_none_or(|end| end > dir.archive_len) {
        return format("the file's header is not where it says");
    }
    f.seek(SeekFrom::Start(e.local_header))?;
    let mut head = [0u8; LOCAL_SIZE as usize];
    f.read_exact(&mut head)?;
    let data = data_start(e.local_header, &head)?;
    if u16_at(&head, 8) != Some(e.method) {
        return format("the file's header does not agree with the list of files");
    }
    // the claimed length is compared with the real file before anything is read or reserved for it
    if data.checked_add(e.compressed).is_none_or(|end| end > dir.archive_len) {
        return format("the file's data runs past the end of the archive");
    }
    f.seek(SeekFrom::Start(data))?;
    Ok(data)
}

/// Unpack `e` from the archive `f` into `out`, checking it against the directory (see the module's list); `max_bytes`
/// bounds its unpacked size. Returns the bytes written (`e.size`). `out` is not rolled back when this fails: it has what
/// was unpacked before the fault, which is not verified (a caller that must not keep it writes through a temporary file,
/// and one that charges for it counts what `out` holds).
pub fn extract_to(f: &mut (impl Read + Seek), dir: &Directory, e: &Entry, max_bytes: u64, out: &mut impl Write) -> Result<u64, ZipError> {
    locate(f, dir, e, max_bytes)?;
    copy_entry(f, e, out)?;
    Ok(e.size)
}

/// The file called `name` out of the archive `bytes`, at most `max_bytes` of it: found as [`Directory::find`] finds it,
/// checked, and unpacked into memory.
pub fn extract_slice(bytes: &[u8], name: &str, max_bytes: u64) -> Result<Vec<u8>, ZipError> {
    extract_slice_with(bytes, name, max_bytes, Matching::InFolders)
}

/// [`extract_slice`] with the name matched as `matching` says.
pub fn extract_slice_with(bytes: &[u8], name: &str, max_bytes: u64, matching: Matching) -> Result<Vec<u8>, ZipError> {
    let mut f = Cursor::new(bytes);
    let dir = read_directory(&mut f, MAX_DIRECTORY)?;
    let e = dir.find_with(name, matching)?;
    // (the vector is not reserved up front: the size is the archive's word until the bytes arrive)
    let mut out = Vec::new();
    extract_to(&mut f, &dir, e, max_bytes, &mut out)?;
    Ok(out)
}

/// The *stored* (uncompressed) file whose path in the archive `bytes` is exactly `name` ([`Matching::Exact`]), borrowed
/// from it, checked as [`extract_to`] checks (its CRC-32 included). A deflated file is an error: nothing here unpacks it,
/// and a copy would be wasted on the caller that asked for a slice. Nothing is allocated, so there is no size limit.
pub fn stored_slice<'a>(bytes: &'a [u8], name: &str) -> Result<&'a [u8], ZipError> {
    let mut f = Cursor::new(bytes);
    let dir = read_directory(&mut f, MAX_DIRECTORY)?;
    let e = dir.find_with(name, Matching::Exact)?;
    if e.method != 0 {
        return format(&format!("`{name}` is compressed, and is wanted as it is stored"));
    }
    let at = usize::try_from(locate(&mut f, &dir, e, u64::MAX)?).map_err(|_| ZipError::Format("the file's data is out of reach".into()))?;
    let len = usize::try_from(e.compressed).map_err(|_| ZipError::Format("the file's data is out of reach".into()))?;
    let Some(data) = bytes.get(at..at.saturating_add(len)) else { return format("the file's data runs past the end of the archive") };
    if e.compressed != e.size {
        return format("the file in the archive is damaged (its size differs from the list of files)");
    }
    if crc32fast::hash(data) != e.crc {
        return format("the file in the archive is damaged (its checksum differs from the list of files)");
    }
    Ok(data)
}

/// Zip archives built in memory, for the tests of this crate and of the code that reads zips through it.
pub mod fixtures;

#[cfg(test)]
mod tests;
