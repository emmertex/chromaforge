//! Reading a whole file a user, a preset or another program named, with a size cap that holds.
//!
//! `metadata().len()` then `fs::read` is not a cap: a FIFO, a device or a `/proc` file reports 0 bytes, so opening a FIFO
//! hangs the caller and reading `/dev/zero` grows until the process aborts; and a file that grows between the check and
//! the read is read whole. The places the app reads a file it did not write itself, or must not trust, go through
//! here instead (a few stay as they are, each where it says why: a file read in pieces by a program's own library, `/proc`,
//! a user's model streamed through a hash):
//!
//! - the name must be a **plain file** (not a folder, FIFO, device or socket) when looked at, and the file opened must
//!   still be a plain file (and, where a link is refused, the very file that was looked at: a swap between the look and
//!   the open is caught, on Unix by device and inode). A name swapped for a FIFO in that instant can still block the
//!   open: the window is the one between two calls, not a path left open;
//! - a **link** is followed only where the caller says so ([`Follow::Links`]: a photo a user keeps behind a link) and is
//!   refused where it must not be ([`Follow::Never`]: the app's own files, where a link is planted);
//! - at most `max + 1` bytes are ever read, so a file that grew past the check is refused too, and nothing larger than
//!   the file is reserved up front.
//!
//! Also here, for the callers that read an open handle (a locked marker file): [`read_prefix_from`] and
//! [`read_to_end_at_most`].
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::path::Path;

/// Why a file was not read.
#[derive(Debug)]
pub enum ReadError {
    /// The file can't be found, opened or read.
    Io(io::Error),
    /// A folder, FIFO, device or socket (or a link, where links are refused), not a plain file.
    NotAFile,
    /// Larger than the cap; the size is the length the file reports, or the bytes read before stopping.
    TooLarge(u64),
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReadError::Io(e) => write!(f, "{e}"),
            ReadError::NotAFile => f.write_str("not a regular file"),
            ReadError::TooLarge(n) => write!(f, "{n} bytes is too large"),
        }
    }
}

impl std::error::Error for ReadError {}

/// The error as an `io::Error` for a caller whose own error type is that (a refused name or a file past the cap has no OS
/// error of its own: its kind is `InvalidInput`, and its message says which).
impl From<ReadError> for io::Error {
    fn from(e: ReadError) -> Self {
        match e {
            ReadError::Io(e) => e,
            ReadError::NotAFile => io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"),
            ReadError::TooLarge(n) => io::Error::new(io::ErrorKind::InvalidInput, format!("{n} bytes is too large")),
        }
    }
}

impl From<io::Error> for ReadError {
    fn from(e: io::Error) -> Self {
        ReadError::Io(e)
    }
}

/// Whether a link is followed to the plain file it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Follow {
    /// A link to a plain file is that file (a photo, a preset a user keeps behind a link).
    Links,
    /// A link is not a plain file: the app's own files are never read through one.
    Never,
}

/// Windows: open the link itself, not what it points to.
#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

/// Why [`open_inner`] did not give a file.
enum Failure {
    /// The look or the open failed (`NotFound` among them).
    Io(io::Error),
    /// The name is not a plain file.
    NotPlain,
    /// The name turned into something else between the look and the open.
    Swapped,
}

impl From<io::Error> for Failure {
    fn from(e: io::Error) -> Self {
        Failure::Io(e)
    }
}

fn open_inner(path: &Path, opts: &OpenOptions, follow: Follow) -> Result<File, Failure> {
    let before = match follow {
        Follow::Never => std::fs::symlink_metadata(path)?,
        Follow::Links => std::fs::metadata(path)?,
    };
    if !before.file_type().is_file() {
        return Err(Failure::NotPlain);
    }
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut opts = opts.clone();
    #[cfg(windows)]
    if follow == Follow::Never {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let f = opts.open(path)?;
    let after = f.metadata()?;
    // The same file as was looked at is checked where a link is refused (the app's own files, where a planted link or a
    // swap is the attack). Where a link is followed (a person's photos, on any volume) the opened file need only be a
    // plain file: some network and FUSE mounts report one file's inode differently by name and by handle, and such a
    // read must not fail for it.
    if !still_the_file(&before, &after, follow) {
        return Err(Failure::Swapped);
    }
    Ok(f)
}

/// Whether the file opened (`after`) is the file looked at (`before`): a plain file in any case, and where a link is
/// refused the very same one (Unix: same device and inode; elsewhere a plain file is all that can be asked).
fn still_the_file(before: &std::fs::Metadata, after: &std::fs::Metadata, follow: Follow) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        after.file_type().is_file() && (follow == Follow::Links || (after.dev() == before.dev() && after.ino() == before.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = (before, follow);
        after.file_type().is_file()
    }
}

/// The one "open a plain file": the name must be a plain file when looked at (a link counts as the file it names only
/// with [`Follow::Links`]), and the file opened must still be the same one (Unix: same device and inode; elsewhere: a
/// plain file still), so a swap between the look and the open is caught too. `refused` is the error for a name that is
/// not a plain file, `swapped` the one for a name that turned into something else while it was opened; `NotFound` and
/// the other errors of the look and the open pass through. `opts` must not create or truncate.
pub fn open_plain(
    path: &Path,
    opts: &OpenOptions,
    follow: Follow,
    refused: fn(&Path) -> io::Error,
    swapped: fn(&Path) -> io::Error,
) -> io::Result<File> {
    open_inner(path, opts, follow).map_err(|f| match f {
        Failure::Io(e) => e,
        Failure::NotPlain => refused(path),
        Failure::Swapped => swapped(path),
    })
}

/// Open `path` to read, as a plain file ([`open_plain`]), with the length it reports.
pub fn open_read(path: &Path, follow: Follow) -> Result<(File, u64), ReadError> {
    let file = open_inner(path, OpenOptions::new().read(true), follow).map_err(|f| match f {
        Failure::Io(e) => ReadError::Io(e),
        Failure::NotPlain => ReadError::NotAFile,
        Failure::Swapped => ReadError::Io(io::Error::other("the file changed while it was being opened; try again")),
    })?;
    let len = file.metadata()?.len();
    Ok((file, len))
}

/// Read `r` to its end into `out`, at most `limit` bytes; returns how many were read. (`Read::take(limit).read_to_end`,
/// named for what it is used for.)
pub fn read_to_end_at_most(r: &mut impl Read, out: &mut Vec<u8>, limit: u64) -> io::Result<usize> {
    r.take(limit).read_to_end(out)
}

/// The bytes of the plain file at `path`, at most `max` of them: a link is followed or refused as `follow` says; a file
/// that reports more than `max` is refused without being read, and one that turns out longer (it grew, or reports no
/// length) is refused after `max + 1` bytes.
pub fn read_with(path: &Path, max: u64, follow: Follow) -> Result<Vec<u8>, ReadError> {
    let (mut file, len) = open_read(path, follow)?;
    read_opened(len, max, |out, limit| read_to_end_at_most(&mut file, out, limit))
}

/// The cap policy of every read of an open file, for a caller that reads it its own way (the engine counts the bytes it
/// reads for its I/O jobs): `len` is the length the file reports, `read(out, limit)` appends at most `limit` bytes of it
/// to `out`. A length over `max` is refused unread; the memory for what it reports is reserved up front, and a computer
/// that cannot spare it is an error, not an abort; at most `max + 1` bytes are asked for, so a file that grew, or that
/// reports no length, is refused after `max + 1` bytes.
pub fn read_opened(len: u64, max: u64, read: impl FnOnce(&mut Vec<u8>, u64) -> io::Result<usize>) -> Result<Vec<u8>, ReadError> {
    if len > max {
        return Err(ReadError::TooLarge(len));
    }
    let mut out = Vec::new();
    // (what the file reports is a hint: a lie about it only costs the reserve, which is bounded by the cap)
    let hint = usize::try_from(len.min(max.saturating_add(1))).unwrap_or(0);
    if out.try_reserve_exact(hint).is_err() {
        return Err(ReadError::Io(io::Error::new(io::ErrorKind::OutOfMemory, "not enough memory to read the file")));
    }
    read(&mut out, max.saturating_add(1))?;
    if out.len() as u64 > max {
        return Err(ReadError::TooLarge(out.len() as u64));
    }
    Ok(out)
}

/// [`read_with`] following links ([`Follow::Links`]).
pub fn read(path: &Path, max: u64) -> Result<Vec<u8>, ReadError> {
    read_with(path, max, Follow::Links)
}

/// [`read_with`] refusing a link ([`Follow::Never`]).
pub fn read_no_follow(path: &Path, max: u64) -> Result<Vec<u8>, ReadError> {
    read_with(path, max, Follow::Never)
}

/// [`read_with`] as text: the bytes must be UTF-8 (a file that is not is an `InvalidData` error).
pub fn read_text(path: &Path, max: u64, follow: Follow) -> Result<String, ReadError> {
    String::from_utf8(read_with(path, max, follow)?).map_err(|e| ReadError::Io(io::Error::new(io::ErrorKind::InvalidData, e.utf8_error())))
}

/// The first `max` bytes of the plain file at `path` (all of it when it is shorter): a file larger than `max` is not an
/// error, it is cut. For the formats whose start says all that is wanted (a media file's Exif).
pub fn read_prefix(path: &Path, max: u64, follow: Follow) -> Result<Vec<u8>, ReadError> {
    let (mut file, len) = open_read(path, follow)?;
    let mut out = Vec::new();
    // (best effort, and what it reserves is at most the cap: a failed reserve only means `read_to_end` grows the buffer)
    let _ = out.try_reserve_exact(usize::try_from(len.min(max)).unwrap_or(0));
    read_to_end_at_most(&mut file, &mut out, max)?;
    Ok(out)
}

/// The first `max` bytes of what `r` gives (an open file, a locked marker): never more, however long it goes on.
pub fn read_prefix_from(mut r: impl Read, max: u64) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    read_to_end_at_most(&mut r, &mut out, max)?;
    Ok(out)
}

/// A folder's entries, at most as many as the caller allows.
#[derive(Debug)]
pub struct Listing {
    /// The entries that were read, in the order the file system gave them.
    pub entries: Vec<std::fs::DirEntry>,
    /// Entries that could not be read (they count toward the cap).
    pub unreadable: usize,
    /// The folder holds more than the cap: the rest were not looked at, so what is wanted (the newest backup, a file that
    /// has just arrived) may be among them. A caller says so rather than present the listing as the folder.
    pub truncated: bool,
}

/// The entries of the folder `dir`, at most `cap` of them (one that cannot be read counts as one): a folder of millions of
/// entries cannot grow the listing, or the time spent on it, without bound. Not recursive; a link is an entry like any
/// other (the caller looks at what it needs of it). The error is the folder's own (it is missing, or cannot be read).
pub fn list_dir_capped(dir: &Path, cap: usize) -> io::Result<Listing> {
    let mut read = std::fs::read_dir(dir)?;
    let mut listing = Listing { entries: Vec::new(), unreadable: 0, truncated: false };
    for entry in read.by_ref().take(cap) {
        match entry {
            Ok(e) => listing.entries.push(e),
            Err(_) => listing.unreadable += 1,
        }
    }
    listing.truncated = read.next().is_some();
    Ok(listing)
}

#[cfg(test)]
mod tests;
