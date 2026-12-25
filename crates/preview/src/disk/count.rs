//! The cache's size. A picture kept under several names (issue #2295) is one file and counts
//! once; only taking its last name away frees its bytes. A file that can't be asked how many
//! names it has counts in full.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::PoisonError;
use std::sync::atomic::Ordering;
use std::time::SystemTime;

use super::{DATA_EXT, DiskCache};
use crate::share::{self, Identity};

/// One name in the cache.
pub(super) struct Name {
    pub(super) path: PathBuf,
    pub(super) len: u64,
    pub(super) modified: SystemTime,
    /// The file it is a name of, when that file has other names too.
    pub(super) file: Option<(u64, u64)>,
}

impl DiskCache {
    fn ask(&self, path: &Path) -> Option<Identity> {
        #[cfg(test)]
        if self.cannot_ask.load(Ordering::Relaxed) {
            return None;
        }
        share::identity_at(path)
    }

    /// Bytes that writing a name at `path` adds (nothing for one more name of a file), and that
    /// taking it away frees (nothing while the file has other names).
    pub(super) fn weight(&self, path: &Path) -> u64 {
        let Some(m) = std::fs::symlink_metadata(path).ok().filter(std::fs::Metadata::is_file) else { return 0 };
        if self.ask(path).is_some_and(|i| i.names > 1) { 0 } else { m.len() }
    }

    /// Under the writes' lock: take `freed` off the size and put `added` on, once it is known.
    pub(super) fn account(&self, total: &mut Option<u64>, freed: u64, added: u64) {
        if let Some(total) = total {
            *total = total.saturating_sub(freed).saturating_add(added);
            self.known.store(*total, Ordering::Relaxed);
        }
    }

    /// Under the writes' lock: the name at `path` changed, so a walk in progress looks at it again.
    pub(super) fn note(&self, path: &Path) {
        if let Some(changed) = self.changed.lock().unwrap_or_else(PoisonError::into_inner).as_mut() {
            changed.insert(path.to_path_buf());
        }
    }

    fn name(&self, path: PathBuf, len: u64, modified: SystemTime) -> Name {
        // (records are never linked: not asked)
        let file = if path.extension().is_some_and(|x| x == DATA_EXT) { None } else { self.ask(&path).filter(|i| i.names > 1).map(|i| i.file) };
        Name { path, len, modified, file }
    }

    /// Walk the folder and publish its size. The walk itself takes no lock, so pictures are saved
    /// and removed meanwhile; what changed is looked at again under the writes' lock. The caller
    /// holds `counting`.
    pub(super) fn walk(&self) -> (Vec<Name>, u64) {
        {
            let _writes = self.total.lock().unwrap_or_else(PoisonError::into_inner);
            *self.changed.lock().unwrap_or_else(PoisonError::into_inner) = Some(HashSet::new());
        }
        let mut names: Vec<Name> = self.scan().into_iter().map(|(path, len, modified)| self.name(path, len, modified)).collect();
        #[cfg(test)]
        if let Some(run) = self.during_count.lock().unwrap_or_else(PoisonError::into_inner).take() {
            run();
        }
        let mut total = self.total.lock().unwrap_or_else(PoisonError::into_inner);
        let mut again = self.changed.lock().unwrap_or_else(PoisonError::into_inner).take().unwrap_or_default();
        // (a temporary file may have been renamed since it was listed)
        let temporary = |p: &Path| p.extension().is_some_and(|x| x.to_string_lossy().starts_with("tmp"));
        again.extend(names.iter().filter(|n| temporary(&n.path)).map(|n| n.path.clone()));
        names.retain(|n| !again.contains(&n.path));
        for path in again {
            if let Some(m) = std::fs::symlink_metadata(&path).ok().filter(std::fs::Metadata::is_file) {
                names.push(self.name(path, m.len(), m.modified().unwrap_or(SystemTime::UNIX_EPOCH)));
            }
        }
        let mut seen = HashSet::new();
        let sum = names.iter().filter(|n| n.file.is_none_or(|f| seen.insert(f))).map(|n| n.len).sum();
        *total = Some(sum);
        self.known.store(sum, Ordering::Relaxed);
        (names, sum)
    }

    /// Count the size on a thread of its own when it is not known yet: what saves a picture
    /// doesn't wait for a walk of the whole folder.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn count_in_background(self: &std::sync::Arc<Self>) {
        if self.known_size().is_some() || !self.claim_count() {
            return;
        }
        let me = self.clone();
        let spawned = std::thread::Builder::new().name("lc-preview-size".into()).spawn(move || {
            me.size();
            me.count_ended();
        });
        if spawned.is_err() {
            self.count_ended();
        }
    }
}
