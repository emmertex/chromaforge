//! Serialize `cargo xtask ci` per machine via lock files (`<PREFIX>_CI_SLOTS`, `<PREFIX>_CI_LOCK=off|<dir>`).

use std::fs::{File, OpenOptions, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_secs(2);

pub struct Held {
    file: File,
    owner: PathBuf,
}

impl Drop for Held {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.owner);
        // closing alone isn't enough: a program being started meanwhile holds a copy of the file,
        // and the lock would stay with it until that program has started
        let _ = self.file.unlock();
    }
}

fn lock_dir() -> Option<PathBuf> {
    match std::env::var_os(crate::env_name("CI_LOCK")) {
        Some(v) if matches!(v.to_str(), Some("off" | "0" | "false" | "no")) => return None,
        Some(v) if !v.is_empty() => return Some(PathBuf::from(v)),
        _ => {}
    }
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(PathBuf::from))
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .unwrap_or_else(std::env::temp_dir);
    Some(cache.join("app-ci"))
}

fn slots() -> usize {
    std::env::var(crate::env_name("CI_SLOTS")).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(1).clamp(1, 64)
}

fn slot_path(dir: &Path, slot: usize) -> PathBuf {
    if slot == 0 { dir.join("ci.lock") } else { dir.join(format!("ci-{}.lock", slot + 1)) }
}

fn owner_path(lock: &Path) -> PathBuf {
    lock.with_extension("lock.owner")
}

fn lock_hint() -> String {
    let v = crate::env_name("CI_LOCK");
    format!("set {v}=off to run without the lock, or {v}=<dir> to keep it elsewhere")
}

pub fn try_acquire(dir: &Path, slots: usize, owner: &str) -> Result<Option<Held>, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("ci lock: {}: {e} ({})", dir.display(), lock_hint()))?;
    for slot in 0..slots.max(1) {
        let path = slot_path(dir, slot);
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|e| format!("ci lock: {}: {e} ({})", path.display(), lock_hint()))?;
        match file.try_lock() {
            Ok(()) => {
                // a sidecar file, not the lock file: Windows locks are mandatory, so others couldn't read it
                let owner_file = owner_path(&path);
                // a new file: an entry left under the name (a link planted in a shared lock folder)
                // is removed, never written through
                let removed = std::fs::remove_file(&owner_file);
                let written = OpenOptions::new().write(true).create_new(true).open(&owner_file).and_then(|mut f| f.write_all(owner.as_bytes()));
                if let (Err(e), Err(w)) = (&removed, &written)
                    && e.kind() != std::io::ErrorKind::NotFound
                {
                    eprintln!("ci lock: could not record the owner in {} ({e}; {w}): waiting runs may show a stale owner", owner_file.display());
                }
                return Ok(Some(Held { file, owner: owner_file }));
            }
            Err(TryLockError::WouldBlock) => continue,
            Err(TryLockError::Error(e)) => return Err(format!("ci lock: {}: {e} ({})", path.display(), lock_hint())),
        }
    }
    Ok(None)
}

fn holders(dir: &Path, slots: usize) -> Vec<String> {
    (0..slots.max(1))
        .filter_map(|slot| std::fs::read_to_string(owner_path(&slot_path(dir, slot))).ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

pub fn acquire(root: &Path, command: &str) -> Result<Option<Held>, String> {
    let Some(dir) = lock_dir() else {
        return Ok(None);
    };
    let slots = slots();
    let owner = format!("pid {} in {}: {command}", std::process::id(), root.display());
    if let Some(held) = try_acquire(&dir, slots, &owner)? {
        return Ok(Some(held));
    }
    let waiting = Instant::now();
    eprintln!("=== ci: waiting for another CI run to finish ({slots} at a time; <PREFIX>_CI_SLOTS changes it) ===");
    for h in holders(&dir, slots) {
        eprintln!("  running: {h}");
    }
    loop {
        std::thread::sleep(POLL);
        if let Some(held) = try_acquire(&dir, slots, &owner)? {
            eprintln!("=== ci: waited {:.0} s for a CI slot ===", waiting.elapsed().as_secs_f64());
            return Ok(Some(held));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("xtask-ci-lock-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn slots_are_exclusive_until_dropped() {
        {
            let dir = scratch("one");
            let first = try_acquire(&dir, 1, "first").unwrap().expect("free slot");
            assert!(try_acquire(&dir, 1, "second").unwrap().is_none());
            assert_eq!(holders(&dir, 1), ["first"]);
            drop(first);
            assert!(holders(&dir, 1).is_empty());
            assert!(try_acquire(&dir, 1, "third").unwrap().is_some());
            let _ = std::fs::remove_dir_all(&dir);
        }
        {
            let dir = scratch("two");
            let a = try_acquire(&dir, 2, "a").unwrap();
            let b = try_acquire(&dir, 2, "b").unwrap();
            assert!(a.is_some() && b.is_some());
            assert!(try_acquire(&dir, 2, "c").unwrap().is_none());
            assert_eq!(holders(&dir, 2), ["a", "b"]);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn a_dropped_lock_is_free_while_a_copy_of_its_file_is_still_open() {
        let dir = scratch("copy");
        let held = try_acquire(&dir, 1, "first").unwrap().expect("free slot");
        // a program another thread is starting holds such a copy until it has started
        let copy = held.file.try_clone().unwrap();
        drop(held);
        assert!(try_acquire(&dir, 1, "second").unwrap().is_some(), "the dropped lock is free");
        drop(copy);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
