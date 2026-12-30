//! Scratch files for a print too large to hold in memory: each rendered photo is written to disk and read back
//! when its page is made.
//!
//! One folder per job under the root (the app's cache folder; never the library, which people back up), locked for
//! as long as the job runs. It is removed when the job ends however it ends; what a killed process leaves behind is
//! removed by the sweep at the start of a later spill.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use lcc_raster::Rgba8;

/// What a job's folder is called, before the process id: only folders named so are ever swept.
const PREFIX: &str = "spill-";
const LOCK: &str = "lock";
/// A folder without a lock file (its process died between making the two) is removed once this old.
const ABANDONED_AFTER: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// Where jobs keep their scratch files, under the app's cache folder; `None` where there is none.
pub fn default_root() -> Option<PathBuf> {
    if cfg!(target_arch = "wasm32") { None } else { lcc_brand::cache_dir().map(|d| d.join("spill")) }
}

/// One job's scratch folder.
pub struct Scratch {
    dir: PathBuf,
    /// Held locked while the job runs, so that a sweep leaves the folder alone.
    lock: Option<File>,
    next: AtomicU64,
}

/// A picture written to a [`Scratch`].
pub struct Stored {
    path: PathBuf,
    width: usize,
    height: usize,
}

impl Scratch {
    /// Makes a job's folder under `root`, for this user only.
    pub fn create(root: &Path) -> Result<Self, String> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let why = |e: std::io::Error| format!("could not make a scratch folder in {}: {e}", root.display());
        std::fs::create_dir_all(root).map_err(why)?;
        let dir = root.join(format!("{PREFIX}{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        if let Err(e) = builder.create(&dir) {
            // left by an earlier process that had this id
            if e.kind() != std::io::ErrorKind::AlreadyExists || !remove_if_stale(&dir) {
                return Err(why(e));
            }
            builder.create(&dir).map_err(why)?;
        }
        let mut scratch = Scratch { dir, lock: None, next: AtomicU64::new(0) };
        let lock = File::create(scratch.dir.join(LOCK)).map_err(why)?;
        lock.try_lock().map_err(|e| format!("could not lock the scratch folder: {e}"))?;
        scratch.lock = Some(lock);
        Ok(scratch)
    }

    /// Removes what jobs that are over left beside this one ([`sweep`]).
    pub fn sweep_others(&self) {
        if let Some(root) = self.dir.parent() {
            sweep(root);
        }
    }

    /// Writes `image`.
    pub fn store(&self, image: &Rgba8) -> Result<Stored, String> {
        let path = self.dir.join(format!("{}.rgba", self.next.fetch_add(1, Ordering::Relaxed)));
        std::fs::write(&path, image.data.as_flattened())
            .map_err(|e| format!("could not write a scratch file in {} (is the disk full?): {e}", self.dir.display()))?;
        Ok(Stored { path, width: image.width, height: image.height })
    }
}

impl Stored {
    /// Reads the picture back.
    pub fn load(&self) -> Result<Rgba8, String> {
        let bytes = std::fs::read(&self.path).map_err(|e| format!("could not read a scratch file back: {e}"))?;
        let (pixels, rest) = bytes.as_chunks::<4>();
        if !rest.is_empty() || Some(pixels.len()) != self.width.checked_mul(self.height) {
            return Err(format!("a scratch file is not the size it was written ({} bytes)", bytes.len()));
        }
        Ok(Rgba8 { width: self.width, height: self.height, data: pixels.to_vec() })
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // (let go first: a locked file can't be removed everywhere)
        drop(self.lock.take());
        if let Err(e) = std::fs::remove_dir_all(&self.dir) {
            log::warn!("could not remove the scratch folder {}: {e}", self.dir.display());
        }
    }
}

/// Removes the folders under `root` that no running job holds; returns how many.
pub fn sweep(root: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(root) else { return 0 };
    entries
        .filter_map(std::result::Result::ok)
        // (the entry's own type: a link is not followed)
        .filter(|e| e.file_name().to_str().is_some_and(is_job_folder) && e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| remove_if_stale(&e.path()))
        .count()
}

/// `spill-<process id>-<number>`, as [`Scratch::create`] names a job's folder; nothing else is touched.
fn is_job_folder(name: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    name.strip_prefix(PREFIX).and_then(|rest| rest.split_once('-')).is_some_and(|(process, number)| digits(process) && digits(number))
}

/// Removes a job's folder, saying so where it can't.
fn remove(dir: &Path) -> bool {
    std::fs::remove_dir_all(dir).inspect_err(|e| log::warn!("could not remove old scratch files in {}: {e}", dir.display())).is_ok()
}

/// Removes one job's folder if its job is over.
fn remove_if_stale(dir: &Path) -> bool {
    match File::options().read(true).write(true).open(dir.join(LOCK)) {
        // (a lock another handle holds, in this process or another, can't be taken; ours is kept until the folder
        // is gone, so that a job just making it can't take it in between)
        Ok(lock) => lock.try_lock().is_ok() && remove(dir),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            #[allow(clippy::disallowed_methods)] // after a successful std::fs call: never reached in the browser
            let old = std::fs::metadata(dir).and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|age| age > ABANDONED_AFTER));
            old && remove(dir)
        }
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture() -> Rgba8 {
        Rgba8 { width: 3, height: 2, data: (0..6).map(|i| [i, i + 1, i + 2, 255]).collect() }
    }

    #[test]
    fn a_picture_reads_back_and_the_folder_goes_with_the_job() {
        let tmp = lcc_testkit::TempDir::new("lc-spill");
        let root = tmp.join("root");
        let (dir, stored) = {
            let s = Scratch::create(&root).unwrap();
            let stored = s.store(&picture()).unwrap();
            assert_eq!(stored.load().unwrap(), picture());
            (s.dir.clone(), stored)
        };
        assert!(!dir.exists(), "removed with the job");
        assert!(stored.load().is_err());
    }

    #[test]
    fn a_damaged_file_is_an_error_not_a_picture() {
        let tmp = lcc_testkit::TempDir::new("lc-spill-damaged");
        let s = Scratch::create(&tmp.join("root")).unwrap();
        let stored = s.store(&picture()).unwrap();
        for len in [0, 23, 25, 20] {
            std::fs::write(&stored.path, vec![0u8; len]).unwrap();
            assert!(stored.load().is_err(), "{len} bytes");
        }
    }

    #[test]
    fn a_sweep_takes_what_a_dead_job_left_and_nothing_else() {
        let tmp = lcc_testkit::TempDir::new("lc-spill-sweep");
        let root = tmp.join("root");
        let live = Scratch::create(&root).unwrap();
        // a killed process: its folder and lock file are there and nobody holds the lock
        let dead = root.join("spill-999999999-0");
        std::fs::create_dir(&dead).unwrap();
        std::fs::write(dead.join(LOCK), b"").unwrap();
        std::fs::write(dead.join("0.rgba"), b"1234").unwrap();
        // just made, lock not yet there; and things that are not ours
        let young = root.join("spill-999999999-1");
        std::fs::create_dir(&young).unwrap();
        let other = root.join("keep");
        std::fs::create_dir(&other).unwrap();
        std::fs::write(other.join(LOCK), b"").unwrap();
        std::fs::write(root.join("spill-file"), b"x").unwrap();

        assert_eq!(sweep(&root), 1);
        assert!(!dead.exists());
        assert!(live.dir.exists() && young.exists() && other.exists() && root.join("spill-file").exists());
        assert_eq!(sweep(&tmp.join("nowhere")), 0);
    }

    #[test]
    fn only_folders_named_as_jobs_name_them_are_jobs() {
        for job in ["spill-1-0", "spill-999999999-12"] {
            assert!(is_job_folder(job), "{job}");
        }
        for other in ["spill-", "spill-1", "spill-1-", "spill--1", "spill-1-2-3", "spill-old-project", "spill-1-a", "keep", "xspill-1-0"] {
            assert!(!is_job_folder(other), "{other}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_sweep_follows_no_link_and_takes_a_lockless_folder_only_once_old() {
        let tmp = lcc_testkit::TempDir::new("lc-spill-links");
        let root = tmp.join("root");
        std::fs::create_dir(&root).unwrap();
        let elsewhere = tmp.join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::write(elsewhere.join(LOCK), b"").unwrap();
        std::os::unix::fs::symlink(&elsewhere, root.join("spill-1-0")).unwrap();
        let old = root.join("spill-1-1");
        std::fs::create_dir(&old).unwrap();
        let past = std::time::SystemTime::now() - ABANDONED_AFTER - std::time::Duration::from_secs(60);
        File::open(&old).unwrap().set_modified(past).unwrap();
        assert_eq!(sweep(&root), 1);
        assert!(!old.exists());
        assert!(elsewhere.join(LOCK).exists() && root.join("spill-1-0").exists());
    }

    #[cfg(unix)]
    #[test]
    fn the_folder_is_for_this_user_only() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = lcc_testkit::TempDir::new("lc-spill-mode");
        let s = Scratch::create(&tmp.join("root")).unwrap();
        assert_eq!(std::fs::metadata(&s.dir).unwrap().permissions().mode() & 0o777, 0o700);
    }
}
