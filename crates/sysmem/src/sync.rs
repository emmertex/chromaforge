//! Flushing files and folders to disk on volumes that refuse the full flush.
//!
//! macOS makes `File::sync_all`/`sync_data` a full flush (`F_FULLFSYNC`), which an SMB share refuses with `ENOTSUP`
//! (issues #1407, #1671). Every durable write that can land in a folder the user chose goes through here instead.

use std::cell::Cell;
use std::fs::File;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

static NO_FULL_SYNC: AtomicUsize = AtomicUsize::new(0);
static PLAIN_FSYNCS_ALL: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static PLAIN_FSYNCS: Cell<u64> = const { Cell::new(0) };
}

/// Flush `f` (`sync_data` with `data_only`, else `sync_all`), falling back to plain [`crate::fsync`] when the volume
/// refuses the full flush. Any other failure is returned.
pub fn sync_file(f: &File, data_only: bool) -> io::Result<()> {
    let r = if NO_FULL_SYNC.load(Ordering::Relaxed) > 0 {
        Err(enotsup())
    } else if data_only {
        f.sync_data()
    } else {
        f.sync_all()
    };
    match r {
        Err(e) if flush_unsupported(&e) => {
            PLAIN_FSYNCS.with(|c| c.set(c.get() + 1));
            PLAIN_FSYNCS_ALL.fetch_add(1, Ordering::Relaxed);
            crate::fsync(f)
        }
        r => r,
    }
}

/// Make a rename or new name in the folder `dir` survive a power cut, or say why it may not: [`sync_folder_with`] with
/// [`sync_file`] as the flush.
pub fn sync_folder(dir: &Path) -> io::Result<()> {
    sync_folder_with(dir, |d| sync_file(d, false))
}

/// The one rule for which folder-flush failures are errors; `flush` flushes the opened folder.
///
/// - Opening fails `PermissionDenied` (folder writable and enterable but unreadable, mode `0o300`): it can't be flushed
///   or verified, as on Windows. Not an error.
/// - `flush` fails `Unsupported`/`ENOTSUP`/`InvalidInput` (`EINVAL`): the volume can't flush folders, and
///   [`sync_file`]'s fallback couldn't either. Not an error.
/// - Anything else (folder gone, `EIO`, a dropped share, ...) is an error: the rename may be lost, and a caller that
///   reports durability must not claim it.
///
/// Windows opens no directory (NTFS journals the rename), so nothing is done there.
/// Untested against a real SMB share or external volume (only injected errors and a removed folder).
pub fn sync_folder_with(dir: &Path, flush: impl FnOnce(&File) -> io::Result<()>) -> io::Result<()> {
    if cfg!(windows) {
        return Ok(());
    }
    match File::open(dir) {
        Ok(d) => folder_outcome(Step::Flush, flush(&d)),
        Err(e) => folder_outcome(Step::Open, Err(e)),
    }
}

/// The two folder-durability steps; which one failed decides what failure means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Open,
    Flush,
}

fn folder_outcome(step: Step, r: io::Result<()>) -> io::Result<()> {
    match r {
        Err(e) if step == Step::Open && e.kind() == io::ErrorKind::PermissionDenied => Ok(()),
        Err(e) if step == Step::Flush && (flush_unsupported(&e) || e.kind() == io::ErrorKind::InvalidInput) => Ok(()),
        r => r,
    }
}

fn flush_unsupported(e: &io::Error) -> bool {
    // (macOS `ENOTSUP`, which std does not report as `Unsupported`)
    const ENOTSUP: i32 = 45;
    e.kind() == io::ErrorKind::Unsupported || (cfg!(target_vendor = "apple") && e.raw_os_error() == Some(ENOTSUP))
}

fn enotsup() -> io::Error {
    if cfg!(target_vendor = "apple") { io::Error::from_raw_os_error(45) } else { io::Error::from(io::ErrorKind::Unsupported) }
}

/// (tests) How often [`sync_file`] fell back to plain `fsync` on the calling thread.
#[doc(hidden)]
pub fn plain_fsyncs_on_this_thread() -> u64 {
    PLAIN_FSYNCS.with(Cell::get)
}

/// (tests) How often [`sync_file`] fell back to plain `fsync`, on any thread.
#[doc(hidden)]
pub fn plain_fsyncs_in_process() -> u64 {
    PLAIN_FSYNCS_ALL.load(Ordering::Relaxed)
}

/// Test fault injection (any crate): while the guard lives, every [`sync_file`] in the process gets the refusal an SMB
/// share gives the full flush.
#[doc(hidden)]
pub fn full_sync_unsupported() -> NoFullSync {
    NO_FULL_SYNC.fetch_add(1, Ordering::Relaxed);
    NoFullSync(())
}

/// Ends a [`full_sync_unsupported`] when dropped.
#[doc(hidden)]
pub struct NoFullSync(());

impl Drop for NoFullSync {
    fn drop(&mut self) {
        NO_FULL_SYNC.fetch_sub(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use io::ErrorKind::{InvalidInput, NotFound, PermissionDenied, StorageFull, Unsupported};

    fn scratch(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("lc-sysmem-sync-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn only_a_refused_full_flush_falls_back() {
        assert!(flush_unsupported(&enotsup()));
        assert!(flush_unsupported(&io::Error::from(Unsupported)));
        assert!(!flush_unsupported(&io::Error::from(StorageFull)));
        assert!(!flush_unsupported(&io::Error::from_raw_os_error(5)), "an I/O error is still one");
    }

    #[test]
    fn a_refused_full_flush_becomes_a_plain_fsync() {
        let d = scratch("file");
        let f = File::create(d.join("a")).unwrap();
        let _smb = full_sync_unsupported();
        for data_only in [false, true] {
            let before = plain_fsyncs_on_this_thread();
            sync_file(&f, data_only).unwrap();
            assert_eq!(plain_fsyncs_on_this_thread() - before, 1, "data_only: {data_only}");
        }
        let before = plain_fsyncs_on_this_thread();
        sync_folder(&d).unwrap();
        assert_eq!(plain_fsyncs_on_this_thread() - before, u64::from(!cfg!(windows)), "the folder");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_is_gone_is_an_error() {
        let d = scratch("gone");
        std::fs::remove_dir_all(&d).unwrap();
        assert_eq!(sync_folder(&d).unwrap_err().kind(), NotFound);
    }

    #[test]
    fn which_folder_flush_failures_are_errors() {
        let fail = |k: io::ErrorKind| Err(io::Error::from(k));
        for step in [Step::Open, Step::Flush] {
            assert!(folder_outcome(step, Ok(())).is_ok());
        }
        assert!(folder_outcome(Step::Open, fail(PermissionDenied)).is_ok());
        assert!(folder_outcome(Step::Flush, fail(Unsupported)).is_ok());
        assert!(folder_outcome(Step::Flush, fail(InvalidInput)).is_ok());
        assert!(folder_outcome(Step::Flush, Err(enotsup())).is_ok(), "the fallback fsync refused too");
        assert_eq!(folder_outcome(Step::Flush, fail(PermissionDenied)).unwrap_err().kind(), PermissionDenied);
        assert_eq!(folder_outcome(Step::Open, fail(Unsupported)).unwrap_err().kind(), Unsupported);
        assert_eq!(folder_outcome(Step::Open, fail(InvalidInput)).unwrap_err().kind(), InvalidInput);
        for step in [Step::Open, Step::Flush] {
            for k in [NotFound, StorageFull] {
                assert_eq!(folder_outcome(step, fail(k)).unwrap_err().kind(), k, "{step:?}");
            }
        }
    }
}
