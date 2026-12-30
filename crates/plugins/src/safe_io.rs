//! File access for plug-ins and the plug-in store that a symbolic link swapped in after the path
//! check can't redirect, and writes that are durable (synced file and folder) and atomic.
//!
//! - [`write_atomic`]: a new temp file (exclusive create, so it never follows a link planted at its
//!   name) in the target's folder, synced, renamed over the target (a rename replaces a link
//!   itself, never what it points to), then the folder synced.
//! - [`write_checked`]: the same, after checking that the temp file really landed in the folder
//!   the permission check resolved (a folder swapped for a link in between is refused).
//! - [`read_checked`]: opens, then checks that the opened file is the regular file at the checked
//!   path (not a link swapped in) before reading; [`read_range_checked`] reads part of it.
//! - [`ChunkedWrite`]: [`write_checked`] in pieces (`fs.writeBegin` / `fs.writeChunk` /
//!   `fs.writeEnd`): the temp file is checked as `write_checked` checks it, renamed over the target
//!   only at the end, and removed when the write is dropped unfinished.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

fn pid() -> u32 {
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::process::id()
    }
    #[cfg(target_arch = "wasm32")]
    {
        0
    }
}

/// Sync a folder so a rename in it is durable ([`lcc_sysmem::sync_folder`]; nothing to do on
/// Windows, where NTFS journals the rename). The write has already happened, so errors are ignored.
pub(crate) fn sync_dir(dir: &Path) {
    let _ = lcc_sysmem::sync_folder(dir);
}

/// A new temp file next to `path`.
fn create_temp(path: &Path) -> std::io::Result<(PathBuf, File)> {
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    for _ in 0..1000 {
        let tmp = dir.join(format!(".{name}.{}.{}.tmp", pid(), N.fetch_add(1, Ordering::Relaxed)));
        match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(f) => return Ok((tmp, f)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, format!("no free temp file name in {}", dir.display())))
}

/// Temp file + sync + `verify(temp path)` + rename + folder sync. Any failure removes the temp
/// file and leaves `path` as it was.
fn replace(path: &Path, bytes: &[u8], verify: &dyn Fn(&Path) -> std::io::Result<()>) -> std::io::Result<()> {
    let (tmp, mut f) = create_temp(path)?;
    let r = (|| {
        verify(&tmp)?;
        f.write_all(bytes)?;
        lcc_sysmem::sync_file(&f, false)?;
        std::fs::rename(&tmp, path)
    })();
    drop(f);
    if let Err(e) = r {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        sync_dir(dir);
    }
    Ok(())
}

/// Replace (or create) `path` with `bytes` atomically and durably; see the module docs.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    replace(path, bytes, &|_| Ok(()))
}

/// [`write_atomic`] to a path a permission check resolved (its folder canonical): refused when
/// the temp file did not land in that very folder.
pub(crate) fn write_checked(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let want = path.parent().map(Path::to_path_buf);
    replace(path, bytes, &|tmp| {
        let got = tmp.canonicalize()?;
        if got.parent().map(Path::to_path_buf) != want {
            return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "the folder changed while writing (a symbolic link?)"));
        }
        Ok(())
    })
}

/// Read at most `max` bytes of the app's own file at `path` (no link check: the path is the app's,
/// not one a plug-in named, and needn't be canonical, e.g. `/var` vs `/private/var` on macOS).
pub(crate) fn read_capped(path: &Path, max: u64) -> std::io::Result<Vec<u8>> {
    // (a FIFO or a device named for the file is not opened)
    lcc_readcap::read(path, max).map_err(|e| match e {
        lcc_readcap::ReadError::TooLarge(_) => std::io::Error::new(std::io::ErrorKind::InvalidData, format!("larger than {max} bytes")),
        e => e.into(),
    })
}

/// Opens the regular file at the resolved `path`, refusing a link swapped in after the check (the
/// opened file must be the very file at `path`, not reached through a link). → the file and its
/// length. Public for the host's `fs.copy` ([`crate::HostApi::copy_file`]), which must open its
/// source the same way.
pub fn open_checked(path: &Path) -> std::io::Result<(File, u64)> {
    fn moved(_: &Path) -> std::io::Error {
        std::io::Error::new(std::io::ErrorKind::PermissionDenied, "the file changed while opening it (a symbolic link?)")
    }
    fn not_plain(_: &Path) -> std::io::Error {
        std::io::Error::new(std::io::ErrorKind::PermissionDenied, "not a plain file (a folder, pipe, device or symbolic link)")
    }
    // the name must be a plain file, not a link, before it is opened (a FIFO or a device named for a file in a folder a
    // plug-in may read would block the host thread at the open), and the file opened must be that very file
    let f = lcc_readcap::open_plain(path, std::fs::OpenOptions::new().read(true), lcc_readcap::Follow::Never, not_plain, moved)?;
    let len = f.metadata()?.len();
    if path.canonicalize()? != path {
        return Err(moved(path));
    }
    Ok((f, len))
}

/// Read at most `max` bytes of the regular file at the resolved `path`, refusing a link swapped
/// in after the check ([`open_checked`]).
pub(crate) fn read_checked(path: &Path, max: u64) -> std::io::Result<Vec<u8>> {
    let (mut f, len) = open_checked(path)?;
    // (one cap policy, with a file that grew refused and a memory shortage an error)
    lcc_readcap::read_opened(len, max, |out, limit| lcc_readcap::read_to_end_at_most(&mut f, out, limit)).map_err(|e| match e {
        lcc_readcap::ReadError::TooLarge(_) => std::io::Error::new(std::io::ErrorKind::InvalidData, format!("larger than {max} bytes")),
        e => e.into(),
    })
}

/// At most `len` bytes of the regular file at the resolved `path` from byte `offset` on (none past
/// its end), checked as [`read_checked`] checks it. → the bytes and the file's whole length.
pub(crate) fn read_range_checked(path: &Path, offset: u64, len: u64) -> std::io::Result<(Vec<u8>, u64)> {
    let (mut f, size) = open_checked(path)?;
    let mut out = Vec::new();
    if offset < size {
        f.seek(SeekFrom::Start(offset))?;
        f.take(len.min(size - offset)).read_to_end(&mut out)?;
    }
    Ok((out, size))
}

/// A file written in pieces, then put in place at once ([`ChunkedWrite::finish`]): until then the
/// bytes go to a temp file next to the target, which dropping the write removes.
pub(crate) struct ChunkedWrite {
    target: PathBuf,
    tmp: PathBuf,
    file: Option<File>,
    written: u64,
    overwrite: bool,
}

impl ChunkedWrite {
    /// Starts writing `path` (resolved by a permission check: its folder canonical). Refused when
    /// the temp file did not land in that very folder (a folder swapped for a link), or when
    /// something is at `path` and `overwrite` is off ([`exists_check`]).
    pub(crate) fn begin(path: &Path, overwrite: bool) -> std::io::Result<ChunkedWrite> {
        exists_check(path, overwrite)?;
        let (tmp, file) = create_temp(path)?;
        // from here on, dropping `w` removes the temp file
        let w = ChunkedWrite { target: path.to_path_buf(), tmp, file: Some(file), written: 0, overwrite };
        let got = w.tmp.canonicalize()?;
        if got.parent() != path.parent() {
            return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "the folder changed while writing (a symbolic link?)"));
        }
        Ok(w)
    }

    /// Appends `bytes`. → the bytes written so far.
    pub(crate) fn write(&mut self, bytes: &[u8]) -> std::io::Result<u64> {
        let f = self.file.as_mut().ok_or_else(|| std::io::Error::other("the write has ended"))?;
        f.write_all(bytes)?;
        self.written = self.written.saturating_add(bytes.len() as u64);
        Ok(self.written)
    }

    /// Syncs the temp file and renames it over the target (checked again: a file that appeared
    /// meanwhile is not replaced unless `overwrite`), then syncs the folder. → the file's size.
    /// On an error the temp file goes and the target is as it was.
    pub(crate) fn finish(mut self) -> std::io::Result<u64> {
        let f = self.file.take().ok_or_else(|| std::io::Error::other("the write has ended"))?;
        lcc_sysmem::sync_file(&f, false)?;
        drop(f);
        exists_check(&self.target, self.overwrite)?;
        std::fs::rename(&self.tmp, &self.target)?;
        // (renamed: nothing left for drop to remove)
        self.tmp = PathBuf::new();
        if let Some(dir) = self.target.parent().filter(|d| !d.as_os_str().is_empty()) {
            sync_dir(dir);
        }
        Ok(self.written)
    }
}

impl Drop for ChunkedWrite {
    fn drop(&mut self) {
        self.file = None;
        if !self.tmp.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.tmp);
        }
    }
}

/// `AlreadyExists` when something is at `path` and `overwrite` is off; a folder is never replaced.
pub(crate) fn exists_check(path: &Path, overwrite: bool) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "a folder is there")),
        Ok(_) if !overwrite => {
            Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "a file is already there (pass overwrite: true to replace it)"))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lcc-plugins-safe-io-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.canonicalize().unwrap()
    }

    #[test]
    fn atomic_writes_replace_and_leave_no_temp() {
        let d = tmp("atomic");
        let p = d.join("plugins.json");
        write_atomic(&p, b"one").unwrap();
        write_checked(&p, b"two").unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"two");
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1);
        assert_eq!(read_checked(&p, 10).unwrap(), b"two");
        assert!(read_checked(&p, 2).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn ranges_and_chunked_writes() {
        let d = tmp("chunks");
        let p = d.join("big.bin");
        let mut w = ChunkedWrite::begin(&p, false).unwrap();
        assert_eq!(w.write(b"hello ").unwrap(), 6);
        assert_eq!(w.write(b"world").unwrap(), 11);
        assert!(!p.exists(), "nothing at the target before the end");
        assert_eq!(w.finish().unwrap(), 11);
        assert_eq!(std::fs::read(&p).unwrap(), b"hello world");
        assert_eq!(read_range_checked(&p, 6, 100).unwrap(), (b"world".to_vec(), 11));
        assert_eq!(read_range_checked(&p, 0, 5).unwrap(), (b"hello".to_vec(), 11));
        assert_eq!(read_range_checked(&p, u64::MAX, u64::MAX).unwrap(), (Vec::new(), 11));
        // no overwrite unless asked; a dropped write leaves nothing behind
        assert!(ChunkedWrite::begin(&p, false).is_err());
        let mut w = ChunkedWrite::begin(&p, true).unwrap();
        w.write(b"x").unwrap();
        drop(w);
        assert_eq!(std::fs::read(&p).unwrap(), b"hello world");
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1, "no temp file left");
        let mut w = ChunkedWrite::begin(&p, true).unwrap();
        w.write(b"new").unwrap();
        assert_eq!(w.finish().unwrap(), 3);
        assert_eq!(std::fs::read(&p).unwrap(), b"new");
        assert!(ChunkedWrite::begin(&d, true).is_err(), "a folder is never replaced");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn links_never_redirect_reads_or_writes() {
        let d = tmp("links");
        let inside = d.join("root");
        let outside = d.join("outside");
        std::fs::create_dir_all(&inside).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let secret = outside.join("secret.txt");
        std::fs::write(&secret, b"secret").unwrap();
        // a file swapped for a link after the check: not read through
        let p = inside.join("a.txt");
        std::os::unix::fs::symlink(&secret, &p).unwrap();
        assert!(read_checked(&p, 100).is_err());
        // a write replaces the link itself, never the file it points to
        write_checked(&p, b"mine").unwrap();
        assert_eq!(std::fs::read(&secret).unwrap(), b"secret");
        assert!(std::fs::symlink_metadata(&p).unwrap().is_file());
        // a folder swapped for a link after the check: the write is refused
        let sub = inside.join("sub");
        std::os::unix::fs::symlink(&outside, &sub).unwrap();
        assert!(write_checked(&sub.join("x.txt"), b"x").is_err());
        assert!(!outside.join("x.txt").exists());
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1, "no temp file left outside");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_in_a_granted_folder_is_not_opened_by_any_of_the_readers() {
        let d = tmp("fifo");
        let fifo = d.join("pipe.json");
        if !lcc_testkit::make_fifo(&fifo) {
            lcc_testkit::skip!(System, "mkfifo is not available");
            return;
        }
        let f = fifo.clone();
        let results = lcc_testkit::within(10, move || {
            (
                open_checked(&f).map(|_| ()).is_err(),
                read_checked(&f, 100).is_err(),
                read_range_checked(&f, 0, 10).is_err(),
                read_capped(&f, 100).is_err(),
                crate::manager::read_module(&f, &crate::Limits::default()).is_err(),
            )
        })
        .expect("a FIFO must not be opened");
        assert_eq!(results, (true, true, true, true, true));
        // (a plugins.json that is a FIFO is a state file that can't be used: opened, nothing loaded, nothing hung)
        let dir = tmp("fifo-state");
        assert!(lcc_testkit::make_fifo(&dir.join("plugins.json")));
        let again = dir.clone();
        let m = lcc_testkit::within(10, move || crate::Manager::open_with_features(&again, &[]).map(|_| ())).expect("a FIFO must not be opened");
        assert!(m.is_ok());
        assert!(std::fs::symlink_metadata(dir.join("plugins.json")).is_ok_and(|m| !m.is_file()), "left where it was");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_file_at_the_cap_is_read_and_one_byte_over_is_refused_by_the_capped_readers() {
        let d = tmp("caps");
        let p = d.join("f.bin");
        std::fs::write(&p, [7u8; 10]).unwrap();
        assert_eq!(read_capped(&p, 10).unwrap().len(), 10, "at");
        assert_eq!(read_capped(&p, 11).unwrap().len(), 10, "below");
        assert_eq!(read_capped(&p, 9).unwrap_err().kind(), std::io::ErrorKind::InvalidData, "above");
        assert_eq!(read_capped(&d.join("none"), 9).unwrap_err().kind(), std::io::ErrorKind::NotFound);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A writable root on an SMB share (issue #1407) refuses the full flush: both kinds of write go through.
    #[test]
    fn writes_go_through_where_the_full_flush_is_refused() {
        let d = tmp("smb");
        let _smb = lcc_sysmem::full_sync_unsupported();
        let file_and_folder = if cfg!(windows) { 1 } else { 2 };
        let before = lcc_sysmem::plain_fsyncs_on_this_thread();
        write_atomic(&d.join("a.json"), b"one").unwrap();
        assert_eq!(lcc_sysmem::plain_fsyncs_on_this_thread() - before, file_and_folder, "write_atomic");
        let before = lcc_sysmem::plain_fsyncs_on_this_thread();
        let mut w = ChunkedWrite::begin(&d.join("b.bin"), false).unwrap();
        w.write(b"two").unwrap();
        assert_eq!(w.finish().unwrap(), 3);
        assert_eq!(lcc_sysmem::plain_fsyncs_on_this_thread() - before, file_and_folder, "chunked write");
        let _ = std::fs::remove_dir_all(&d);
    }
}
