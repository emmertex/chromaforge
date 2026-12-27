//! A crash, simulated. [`step`] is called (from `#[cfg(test)]` lines) before each file operation of work that a crash must
//! not spoil; a [`Crash`] watching a folder takes a picture of it at the `n`th of those calls. The work then runs on, and
//! [`Crash::strike`] puts the picture back: the folder is as a process killed at that point would have left it, whatever
//! cleanup ran after it. (A kill of the process, not a power cut: what was written and not flushed is in the picture.)

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

struct Watch {
    id: u64,
    base: PathBuf,
    image: PathBuf,
    at: u64,
    seen: u64,
    /// `None` until the picture is taken; then whether it could be.
    taken: Option<Result<(), String>>,
}

static WATCHES: Mutex<(u64, Vec<Watch>)> = Mutex::new((0, Vec::new()));

/// A file operation on `path` is about to happen. Counted by every [`Crash`] whose folder holds `path`.
pub fn step(path: &Path) {
    let mut watches = WATCHES.lock().unwrap_or_else(PoisonError::into_inner);
    for w in watches.1.iter_mut().filter(|w| path.starts_with(&w.base)) {
        w.seen = w.seen.saturating_add(1);
        if w.seen == w.at {
            w.taken = Some(copy_tree(&w.base, &w.image).map_err(|e| e.to_string()));
        }
    }
}

/// A folder watched for its `at`th [`step`]; dropped, the watch ends and an unused picture is removed.
#[derive(Debug)]
pub struct Crash {
    id: u64,
}

impl Crash {
    /// Watch `base`; `at == 0` only counts the steps. The picture is kept beside `base`, so `base` must have a parent.
    pub fn at(base: &Path, at: u64) -> Crash {
        let mut watches = WATCHES.lock().unwrap_or_else(PoisonError::into_inner);
        watches.0 = watches.0.saturating_add(1);
        let id = watches.0;
        let mut name = base.file_name().map(|n| n.to_os_string()).unwrap_or_default();
        name.push(format!(".crash-{}-{id}", std::process::id()));
        let image = base.with_file_name(name);
        let _ = std::fs::remove_dir_all(&image);
        watches.1.push(Watch { id, base: base.to_path_buf(), image, at, seen: 0, taken: None });
        Crash { id }
    }

    /// The steps counted so far.
    pub fn steps(&self) -> u64 {
        let watches = WATCHES.lock().unwrap_or_else(PoisonError::into_inner);
        watches.1.iter().find(|w| w.id == self.id).map_or(0, |w| w.seen)
    }

    /// The crash happens: the watched folder becomes its picture. `Ok(false)` when the work had fewer steps than asked
    /// for, so nothing changed. The caller has dropped whatever holds a file or a lock in the folder.
    pub fn strike(self) -> io::Result<bool> {
        let (base, image, taken) = {
            let watches = WATCHES.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(w) = watches.1.iter().find(|w| w.id == self.id) else { return Ok(false) };
            (w.base.clone(), w.image.clone(), w.taken.clone())
        };
        match taken {
            None => Ok(false),
            Some(Err(e)) => Err(io::Error::other(format!("no picture of {} could be taken: {e}", base.display()))),
            Some(Ok(())) => {
                std::fs::remove_dir_all(&base)?;
                std::fs::rename(&image, &base)?;
                Ok(true)
            }
        }
    }
}

impl Drop for Crash {
    fn drop(&mut self) {
        let mut watches = WATCHES.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(i) = watches.1.iter().position(|w| w.id == self.id) {
            let w = watches.1.swap_remove(i);
            let _ = std::fs::remove_dir_all(&w.image);
        }
    }
}

/// `from`, copied to `to`: files with their bytes and modification times, folders, and links as links. What goes away
/// while it is copied (another thread renaming it) is left out, as a kill just after would have.
fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let (a, b) = (entry.path(), to.join(entry.file_name()));
        match copy_entry(&a, &b) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            r => r?,
        }
    }
    Ok(())
}

fn copy_entry(a: &Path, b: &Path) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(a)?;
    if meta.is_dir() {
        return copy_tree(a, b);
    }
    #[cfg(unix)]
    if meta.file_type().is_symlink() {
        return std::os::unix::fs::symlink(std::fs::read_link(a)?, b);
    }
    // Windows refuses to read a file locked through another handle, as the library's lock file is while the library is
    // open. That one is empty, and an empty file needs no read.
    if cfg!(windows) && meta.len() == 0 {
        std::fs::File::create(b)?;
    } else {
        std::fs::copy(a, b)?;
    }
    let modified = meta.modified()?;
    std::fs::OpenOptions::new().write(true).open(b)?.set_modified(modified)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(p: &Path) -> Option<String> {
        std::fs::read_to_string(p).ok()
    }

    /// The picture is of the folder as it was just before the step asked for, and only steps under the folder count.
    #[test]
    fn a_crash_leaves_the_folder_as_it_was_at_its_step() {
        for at in 0..4 {
            let dir = crate::TempDir::new(&format!("lc-crash-{at}"));
            let base = dir.join("work");
            std::fs::create_dir_all(base.join("sub")).unwrap();
            let crash = Crash::at(&base, at);
            step(&dir.join("elsewhere"));
            step(&base.join("sub/a"));
            std::fs::write(base.join("sub/a"), "one").unwrap();
            step(&base.join("b"));
            std::fs::write(base.join("b"), "two").unwrap();
            assert_eq!(crash.steps(), 2);
            assert_eq!(crash.strike().unwrap(), at == 1 || at == 2, "step {at}");
            let want = match at {
                1 => (None, None),
                2 => (Some("one"), None),
                _ => (Some("one"), Some("two")),
            };
            assert_eq!((read(&base.join("sub/a")).as_deref(), read(&base.join("b")).as_deref()), want, "step {at}");
            assert_eq!(std::fs::read_dir(&*dir).unwrap().count(), 1, "step {at}: no picture is left");
        }
    }
}
