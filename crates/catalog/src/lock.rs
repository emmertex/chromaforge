//! Exclusive OS lock on `<library>/catalog.lock` (#99).
//! Prevents concurrent writers from clobbering `seq`/snapshots.
//! - Uses `std::fs::File::try_lock` (`flock` / `LockFileEx`); released on drop or process exit.
//! - `Drop` calls `unlock()` explicitly: on Unix `flock` persists across `dup`ped descriptors
//!   in forked children until `execve` (#680).
//! - `catalog.lock.owner` is a best-effort JSON hint (separate file because Windows locks block reads).
//! - Unsupported FS (some network shares) or non-regular `catalog.lock` (#2552): opens unlocked with warning.
//! - Web/OPFS uses its own host guard.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub const LOCK: &str = "catalog.lock";
pub const OWNER: &str = "catalog.lock.owner";
pub(crate) const MAX_OWNER_BYTES: u64 = 64 << 10;

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct LockOwner {
    pub pid: u32,
    pub host: String,
    pub program: String,
    pub version: String,
    /// Seconds since UNIX_EPOCH.
    pub since: u64,
}

impl LockOwner {
    pub fn this_process(program: &str) -> LockOwner {
        LockOwner {
            pid: std::process::id(),
            host: host_name(),
            program: program.to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            since: web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
        }
    }

    pub fn describe(&self) -> String {
        let program = if self.program.is_empty() { "another program" } else { self.program.as_str() };
        let version = if self.version.is_empty() { String::new() } else { format!(" {}", self.version) };
        let host = if self.host.is_empty() {
            String::new()
        } else if self.host == host_name() {
            " on this computer".to_string()
        } else {
            format!(" on {}", self.host)
        };
        format!("{program}{version} (process {}{host})", self.pid)
    }
}

fn host_name() -> String {
    let env = ["COMPUTERNAME", "HOSTNAME"].iter().find_map(|k| std::env::var(k).ok().filter(|h| !h.trim().is_empty()));
    env.or_else(|| lcc_readcap::read_text(std::path::Path::new("/etc/hostname"), 4096, lcc_readcap::Follow::Links).ok())
        .map(|h| h.trim().to_string())
        .filter(|h| !h.is_empty())
        .unwrap_or_default()
}

#[derive(Debug, thiserror::Error)]
pub enum LockError {
    #[error("This catalog is already open in {}. Close it there first.", .0.as_ref().map(LockOwner::describe).unwrap_or_else(|| "another program".into()))]
    InUse(Option<LockOwner>),
}

#[derive(Debug)]
pub struct LibraryLock {
    dir: PathBuf,
    /// `None` when FS cannot lock (opened unlocked).
    file: Option<File>,
    held: bool,
    owner: LockOwner,
}

impl LibraryLock {
    pub fn acquire(dir: &Path, program: &str) -> Result<LibraryLock, LockError> {
        let unlocked = |why: io::Error| {
            log::warn!("library {}: can't lock {LOCK} ({why}); opening it without protection against a second program", dir.display());
            LibraryLock { dir: dir.to_path_buf(), file: None, held: false, owner: LockOwner::default() }
        };
        // Never follow symlinks (#2552).
        let file = match crate::safe_file::open_or_create_regular(&dir.join(LOCK), OpenOptions::new().read(true).write(true)) {
            Ok((f, _)) => f,
            Err(e) => return Ok(unlocked(e)),
        };
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                let owner = crate::safe_file::read_no_follow_max(&dir.join(OWNER), MAX_OWNER_BYTES)
                    .ok()
                    .and_then(|b| serde_json::from_slice::<LockOwner>(&b).ok());
                return Err(LockError::InUse(owner));
            }
            Err(TryLockError::Error(e)) => return Ok(unlocked(e)),
        }
        // Staging replaces any pre-existing symlink (#1502).
        let owner = LockOwner::this_process(program);
        if let Ok(json) = serde_json::to_vec_pretty(&owner)
            && let Err(e) = crate::store::create_staging(&dir.join(OWNER)).and_then(|mut f| f.write_all(&json))
        {
            log::warn!("library {}: can't write {OWNER}: {e}", dir.display());
        }
        Ok(LibraryLock { dir: dir.to_path_buf(), file: Some(file), held: true, owner })
    }

    pub fn held(&self) -> bool {
        self.held
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Cloned fd for Unix `flock` fork-exec tests.
    #[cfg(all(test, unix))]
    pub(crate) fn descriptor_copy(&self) -> Option<File> {
        self.file.as_ref().and_then(|f| f.try_clone().ok())
    }
}

/// A shared hold on a library's lock, from [`hold_for_reading`].
#[derive(Debug)]
pub struct ReadHold {
    dir: PathBuf,
    file: File,
}

impl ReadHold {
    /// Cloned fd for Unix `flock` fork-exec tests.
    #[cfg(all(test, unix))]
    pub(crate) fn descriptor_copy(&self) -> Option<File> {
        self.file.try_clone().ok()
    }
}

impl Drop for ReadHold {
    /// Explicitly `unlock()`, as [`LibraryLock`] does (#680): a program being started at this moment holds a copy of the
    /// descriptor until it runs, and closing ours alone would leave the library held until then.
    fn drop(&mut self) {
        if let Err(e) = self.file.unlock() {
            log::warn!("library {}: can't release {LOCK}: {e}", self.dir.display());
        }
    }
}

/// A shared hold on a library's lock while it is read without being opened (an import from it): refused while a program
/// has the library open, and keeping one from opening it until dropped. Writes nothing. A library with no lock file, or
/// on a file system that cannot lock, is read unprotected, as it is opened.
pub fn hold_for_reading(dir: &Path) -> Result<Option<ReadHold>, LockError> {
    let unprotected = |why: io::Error| {
        log::warn!("library {}: can't lock {LOCK} ({why}); reading it without protection against a second program", dir.display());
        None
    };
    let file = match crate::safe_file::open_regular(&dir.join(LOCK), OpenOptions::new().read(true)) {
        Ok(Some(f)) => f,
        Ok(None) => return Ok(None),
        Err(e) => return Ok(unprotected(e)),
    };
    match file.try_lock_shared() {
        Ok(()) => Ok(Some(ReadHold { dir: dir.to_path_buf(), file })),
        Err(TryLockError::WouldBlock) => {
            let owner = crate::safe_file::read_no_follow_max(&dir.join(OWNER), MAX_OWNER_BYTES)
                .ok()
                .and_then(|b| serde_json::from_slice::<LockOwner>(&b).ok());
            Err(LockError::InUse(owner))
        }
        Err(TryLockError::Error(e)) => Ok(unprotected(e)),
    }
}

impl Drop for LibraryLock {
    /// Remove owner file only if it still matches ours (#3240), then explicitly `unlock()` (#680).
    fn drop(&mut self) {
        if self.held {
            let path = self.dir.join(OWNER);
            let ours = crate::safe_file::read_no_follow_max(&path, MAX_OWNER_BYTES)
                .ok()
                .and_then(|b| serde_json::from_slice::<LockOwner>(&b).ok())
                .is_some_and(|o| o == self.owner);
            if ours {
                let _ = std::fs::remove_file(&path);
            }
            if let Some(f) = &self.file
                && let Err(e) = f.unlock()
            {
                log::warn!("library {}: can't release {LOCK}: {e}", self.dir.display());
            }
        }
    }
}
