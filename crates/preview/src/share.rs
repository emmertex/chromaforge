//! One stored picture under two names (issue #2295): a photo's latest view or thumbnail is the
//! same picture as the one kept under its settings, so the second name is a hard link to the file
//! of the first. Whenever linking is not certain to be right, or not possible, an ordinary copy
//! is written.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::SystemTime;

use lcc_raster::Rgba8;

/// The most files remembered at once (the oldest is forgotten first). A burst of the writer's
/// queue is a few hundred thumbnails.
pub(crate) const MAX_RECENT: usize = 1024;

/// What a file looked like when it held its picture.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stamp {
    pub(crate) len: u64,
    modified: Option<SystemTime>,
}

impl Stamp {
    pub(crate) fn of(m: &std::fs::Metadata) -> Stamp {
        Stamp { len: m.len(), modified: m.modified().ok() }
    }

    /// The stamp of the regular file at `path` (never of what a link points to).
    pub(crate) fn at(path: &Path) -> Option<Stamp> {
        std::fs::symlink_metadata(path).ok().filter(std::fs::Metadata::is_file).map(|m| Stamp::of(&m))
    }
}

struct Entry {
    /// The picture the file holds. Weak: no pixels are kept alive by it, and while it is here no
    /// other picture can be given its address.
    img: Weak<Rgba8>,
    path: PathBuf,
    stamp: Stamp,
}

/// Which files hold which pictures, for the pictures written or read lately.
#[derive(Default)]
pub(crate) struct Recent(Mutex<VecDeque<Entry>>);

impl Recent {
    /// The file at `path`, as `stamp` says it was, holds `img`.
    pub(crate) fn remember(&self, img: &Arc<Rgba8>, path: &Path, stamp: Stamp) {
        let mut list = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        list.retain(|e| e.path != path);
        while list.len() >= MAX_RECENT {
            list.pop_front();
        }
        list.push_back(Entry { img: Arc::downgrade(img), path: path.to_path_buf(), stamp });
    }

    /// The file at `path` was replaced or removed.
    pub(crate) fn forget(&self, path: &Path) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).retain(|e| e.path != path);
    }

    pub(crate) fn forget_all(&self) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).clear();
    }

    /// A file that still holds exactly `img`, the latest first. One that no longer looks as it did
    /// is forgotten.
    pub(crate) fn holding(&self, img: &Arc<Rgba8>) -> Option<PathBuf> {
        let mut list = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        while let Some(i) = list.iter().rposition(|e| std::ptr::eq(e.img.as_ptr(), Arc::as_ptr(img))) {
            let e = list.get(i)?;
            if e.path.parent().is_some_and(is_real_dir) && Stamp::at(&e.path) == Some(e.stamp) {
                return Some(e.path.clone());
            }
            list.remove(i);
        }
        None
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).len()
    }
}

/// Whether `p` is a directory itself, not a symlink or Windows reparse point to one.
pub(crate) fn is_real_dir(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir())
}

/// Which file a name is of, and how many names that file has.
#[derive(Clone, Copy)]
pub(crate) struct Identity {
    pub(crate) file: (u64, u64),
    pub(crate) names: u64,
}

#[cfg(unix)]
pub(crate) fn identity(f: &std::fs::File) -> Option<Identity> {
    use std::os::unix::fs::MetadataExt;
    let m = f.metadata().ok()?;
    Some(Identity { file: (m.dev(), m.ino()), names: m.nlink() })
}

#[cfg(windows)]
pub(crate) fn identity(f: &std::fs::File) -> Option<Identity> {
    let h = winapi_util::Handle::from_file(f.try_clone().ok()?);
    let i = winapi_util::file::information(&h).ok()?;
    // (file index 0 is no identity)
    (i.file_index() != 0).then(|| Identity { file: (i.volume_serial_number(), i.file_index()), names: i.number_of_links() })
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn identity(_: &std::fs::File) -> Option<Identity> {
    None
}

/// The file at `path`, opened to ask about it.
pub(crate) fn open_to_ask(path: &Path) -> Option<std::fs::File> {
    let mut open = std::fs::File::options();
    // (on Windows for its attributes only: it needs no access to the contents)
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::access_mode(&mut open, 0x80);
    #[cfg(not(windows))]
    open.read(true);
    open.open(path).ok()
}

/// [`identity`] of the file at `path`; `None` where it can't be asked.
pub(crate) fn identity_at(path: &Path) -> Option<Identity> {
    identity(&open_to_ask(path)?)
}

/// Make `dst` a second name of the file `src`, replacing what is at `dst`: a link under a
/// temporary name first, then renamed over, so `dst` holds a whole picture at every moment.
/// The temporary name has the shape of the cache's own temp files, so one a crash leaves behind is
/// counted, pruned and cleared with the rest; `put` never writes to it. False (and nothing
/// changed) where that is not possible.
pub(crate) fn link_over(src: &Path, dst: &Path) -> bool {
    let tmp = dst.with_extension(format!("tmplink{:?}", std::thread::current().id()).replace(['(', ')'], ""));
    if std::fs::symlink_metadata(&tmp).is_ok() && std::fs::remove_file(&tmp).is_err() {
        return false;
    }
    if std::fs::hard_link(src, &tmp).is_err() {
        return false;
    }
    let renamed = std::fs::rename(&tmp, dst).is_ok();
    // (renaming one name of a file over another name of the same file succeeds on Linux and macOS
    // and does nothing: the temporary name is still there)
    if std::fs::symlink_metadata(&tmp).is_ok() {
        let _ = std::fs::remove_file(&tmp);
    }
    renamed
}

/// Bring the file's date to now, as a write would have.
pub(crate) fn touch(path: &Path) {
    if let Ok(f) = std::fs::File::options().write(true).open(path) {
        #[allow(clippy::disallowed_methods)] // after a successful std::fs call: never reached in the browser
        let now = SystemTime::now();
        let _ = f.set_modified(now);
    }
}
