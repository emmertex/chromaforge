//! Detecting files still being copied (#123):
//! 1. `temp_name`: hidden/temp filenames (`.part`, `.crdownload`, etc.).
//! 2. `writer_active`: macOS/BSD `O_SHLOCK | O_NONBLOCK` (`EAGAIN`) or Windows deny-write sharing violation.
//! 3. `declared_end_past`: TIFF IFD strip/tile/JPEG end > `file_len`. It takes no clock: the caller
//!    combines it with [`recently_modified`] (a short file that has not changed for `SETTLE` is
//!    corrupt, not being copied).
//!
//! Sources: issue #123 (SMB shared-lock open); TIFF 6.0 spec (IFD, StripOffsets/TileOffsets, SubIFDs).

use std::path::Path;

pub const STILL_BEING_WRITTEN: &str = "still being copied";

pub fn is_still_being_written(error: &str) -> bool {
    error.ends_with(STILL_BEING_WRITTEN)
}

pub fn still_being_written(path: &Path) -> bool {
    temp_name(path) || writer_active(path)
}

pub fn temp_name(path: &Path) -> bool {
    let Some(name) = path.file_name() else { return false };
    let name = name.to_string_lossy().to_lowercase();
    if name.starts_with('.') || name.starts_with("~$") {
        return true;
    }
    const SUFFIXES: [&str; 8] = [".part", ".partial", ".crdownload", ".download", ".tmp", ".temp", ".filepart", ".!sync"];
    SUFFIXES.iter().any(|s| name.ends_with(s))
}

#[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd", target_os = "dragonfly"))]
pub fn writer_active(path: &Path) -> bool {
    use std::os::unix::fs::OpenOptionsExt;
    // Darwin/BSD <fcntl.h>: O_SHLOCK 0x10, O_NONBLOCK 0x4; <errno.h>: EAGAIN 35.
    const O_SHLOCK: i32 = 0x0010;
    const O_NONBLOCK: i32 = 0x0004;
    const EAGAIN: i32 = 35;
    match std::fs::OpenOptions::new().read(true).custom_flags(O_SHLOCK | O_NONBLOCK).open(path) {
        Ok(_) => false,
        Err(e) => e.raw_os_error() == Some(EAGAIN),
    }
}

#[cfg(windows)]
pub fn writer_active(path: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 0x1;
    const FILE_SHARE_DELETE: u32 = 0x4;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    match std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE).open(path) {
        Ok(_) => false,
        Err(e) => e.raw_os_error() == Some(ERROR_SHARING_VIOLATION),
    }
}

#[cfg(not(any(
    windows,
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
)))]
pub fn writer_active(_path: &Path) -> bool {
    false
}

pub const SETTLE: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// True if mtime is within `SETTLE` or in the future (skewed NAS clock); `false` if unavailable.
pub fn recently_modified(path: &Path) -> bool {
    let Ok(t) = std::fs::metadata(path).and_then(|m| m.modified()) else { return false };
    #[allow(clippy::disallowed_methods)] // after a successful std::fs call: never reached in the browser
    modified_recently(std::time::SystemTime::now(), t)
}

/// `modified` is recent at `now` when its age is strictly under `SETTLE` (exactly `SETTLE` old is
/// settled) or when it lies in the future (a skewed NAS clock: it cannot be called settled).
fn modified_recently(now: std::time::SystemTime, modified: std::time::SystemTime) -> bool {
    now.duration_since(modified).map_or(true, |age| age < SETTLE)
}

/// Classic TIFF 32-bit offset/count limit (4 GiB).
const MAX_TIFF_END: u64 = 1 << 32;
/// BigTIFF offsets are 64-bit: an end past this (16 TiB) is taken for garbage, not for a file still arriving.
const MAX_BIGTIFF_END: u64 = 1 << 44;

const MAX_IFDS: usize = 64;
const MAX_ENTRIES: usize = 512;
const MAX_VALUES: usize = 1 << 16;

pub fn declared_end_past(head: &[u8], file_len: u64) -> bool {
    declared_end(head).is_some_and(|end| end > file_len)
}

/// Largest offset + byte_count across strips, tiles, and JPEG thumbnail in IFD0 chain + SubIFDs.
pub fn declared_end(head: &[u8]) -> Option<u64> {
    declared_end_walk(head).0
}

/// [`declared_end`] plus the longest the IFD work queue ever got (a hostile file must not grow it
/// past about `MAX_IFDS`; pinned by a test).
fn declared_end_walk(head: &[u8]) -> (Option<u64>, usize) {
    let mut peak = 0;
    (walk(head, &mut peak), peak)
}

fn walk(head: &[u8], peak: &mut usize) -> Option<u64> {
    let le = match head.get(0..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let mut r = Reader { b: head, le, big: false };
    // 42 = TIFF; 43 = BigTIFF; 0x4f52/0x5352 = ORF; 0x55 = RW2.
    let magic = r.u16(2)?;
    if !matches!(magic, 42 | 43 | 0x4f52 | 0x5352 | 0x55) {
        return None;
    }
    // BigTIFF: the offset size (8) and a zero, then a 64-bit first IFD offset
    r.big = magic == 43;
    if r.big && (r.u16(4)? != 8 || r.u16(6)? != 0) {
        return None;
    }
    let max_end = if r.big { MAX_BIGTIFF_END } else { MAX_TIFF_END };
    // bytes of an IFD's entry count, and of one entry
    let (count_len, entry_len) = if r.big { (8, 20) } else { (2, 12) };
    // RW2 (0x55) may set StripOffsets=0xFFFFFFFF and store real offset in tag 0x0118 (MinSampleValue in plain TIFF).
    let panasonic = magic == 0x55;
    let mut queue = vec![r.offset(if r.big { 8 } else { 4 })?];
    let mut seen = std::collections::HashSet::new();
    let mut end: Option<u64> = None;
    while let Some(ifd) = queue.pop() {
        *peak = (*peak).max(queue.len() + 1);
        if ifd == 0 || seen.len() >= MAX_IFDS || !seen.insert(ifd) {
            continue;
        }
        let Ok(at) = usize::try_from(ifd) else { continue };
        let Some(n) = (if r.big { r.u64(at) } else { r.u16(at).map(u64::from) }) else { continue };
        let Ok(n) = usize::try_from(n) else { continue };
        let mut tags: [(Vec<u64>, Vec<u64>); 3] = Default::default(); // strips, tiles, JPEG
        let mut raw_data_offset = None;
        for i in 0..n.min(MAX_ENTRIES) {
            let Some(e) = i.checked_mul(entry_len).and_then(|o| o.checked_add(at)).and_then(|o| o.checked_add(count_len)) else { break };
            let Some(tag) = r.u16(e) else { continue };
            // (only the tags used below are decoded; the queue itself never holds more than MAX_IFDS SubIFDs)
            let cap = match tag {
                0x0111 | 0x0117 | 0x0144 | 0x0145 | 0x0201 | 0x0202 => MAX_VALUES,
                0x014a => MAX_IFDS,
                0x0118 if panasonic => 1,
                _ => continue,
            };
            let Some(vals) = r.values(e, cap) else { continue };
            match tag {
                0x0111 => tags[0].0 = vals,
                0x0117 => tags[0].1 = vals,
                0x0144 => tags[1].0 = vals,
                0x0145 => tags[1].1 = vals,
                0x0201 => tags[2].0 = vals,
                0x0202 => tags[2].1 = vals,
                0x014a => queue.extend(vals.into_iter().take(MAX_IFDS.saturating_sub(queue.len()))),
                0x0118 if panasonic => raw_data_offset = vals.first().copied(),
                _ => {}
            }
        }
        for (offsets, counts) in &tags {
            for (o, c) in offsets.iter().zip(counts) {
                let o = match (*o == u64::from(u32::MAX), raw_data_offset) {
                    (false, _) => *o,
                    (true, Some(raw)) => raw,
                    (true, None) => continue,
                };
                if let Some(e) = o.checked_add(*c).filter(|e| *e <= max_end) {
                    end = Some(end.map_or(e, |m| m.max(e)));
                }
            }
        }
        let next = n.checked_mul(entry_len).and_then(|x| x.checked_add(at)).and_then(|x| x.checked_add(count_len));
        if let Some(next) = next.and_then(|x| r.offset(x)) {
            queue.push(next);
        }
    }
    end
}

struct Reader<'a> {
    b: &'a [u8],
    le: bool,
    /// BigTIFF: 64-bit counts and offsets.
    big: bool,
}

impl Reader<'_> {
    fn u16(&self, at: usize) -> Option<u16> {
        let s: [u8; 2] = self.b.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if self.le { u16::from_le_bytes(s) } else { u16::from_be_bytes(s) })
    }

    fn u32(&self, at: usize) -> Option<u32> {
        let s: [u8; 4] = self.b.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(if self.le { u32::from_le_bytes(s) } else { u32::from_be_bytes(s) })
    }

    fn u64(&self, at: usize) -> Option<u64> {
        let s: [u8; 8] = self.b.get(at..at.checked_add(8)?)?.try_into().ok()?;
        Some(if self.le { u64::from_le_bytes(s) } else { u64::from_be_bytes(s) })
    }

    /// A file offset (or, in an entry, a value count): 4 bytes, 8 in a BigTIFF.
    fn offset(&self, at: usize) -> Option<u64> {
        if self.big { self.u64(at) } else { self.u32(at).map(u64::from) }
    }

    /// SHORT / LONG / IFD (and BigTIFF LONG8 / IFD8) values of entry `e`.
    fn values(&self, e: usize, cap: usize) -> Option<Vec<u64>> {
        let ty = self.u16(e.checked_add(2)?)?;
        let declared = usize::try_from(self.offset(e.checked_add(4)?)?).ok()?;
        let count = declared.min(cap);
        let size = match ty {
            3 => 2,
            4 | 13 => 4,
            16 | 18 if self.big => 8,
            _ => return None,
        };
        // (inline-or-offset follows the declared count, not the capped one)
        let (field, room) = if self.big { (12, 8) } else { (8, 4) };
        let field = e.checked_add(field)?;
        let inline = declared.saturating_mul(size) <= room;
        let base = if inline { field } else { usize::try_from(self.offset(field)?).ok()? };
        (0..count)
            .map(|i| {
                let at = i.checked_mul(size)?.checked_add(base)?;
                match size {
                    2 => self.u16(at).map(u64::from),
                    4 => self.u32(at).map(u64::from),
                    _ => self.u64(at),
                }
            })
            .collect()
    }
}

#[cfg(test)]
#[path = "tests_incoming.rs"]
mod tests;
