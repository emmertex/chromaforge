//! A set of installed filters, keyed by manifest id.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::{Error, Filter, Limits, Result};

/// Installed filters. Thread-safe; a poisoned lock is recovered (the map is never left half-updated).
#[derive(Debug, Default)]
pub struct Registry {
    limits: Limits,
    filters: Mutex<BTreeMap<String, Arc<Filter>>>,
    /// Bumped on every install and removal.
    generation: std::sync::atomic::AtomicU64,
}

/// What [`Registry::load_folder`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FolderReport {
    /// Ids of the filters installed.
    pub loaded: Vec<String>,
    /// `(file, error)` for each `.wasm` that failed to load.
    pub failed: Vec<(String, String)>,
}

impl Registry {
    /// An empty registry loading modules with `limits`.
    pub fn new(limits: Limits) -> Self {
        Self { limits, filters: Mutex::new(BTreeMap::new()), generation: std::sync::atomic::AtomicU64::new(0) }
    }

    /// Installs and removals so far: a cache built from [`Self::list`] can tell it is stale.
    pub fn generation(&self) -> u64 {
        self.generation.load(std::sync::atomic::Ordering::Acquire)
    }

    fn bump(&self) {
        self.generation.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }

    fn map(&self) -> MutexGuard<'_, BTreeMap<String, Arc<Filter>>> {
        self.filters.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Installs `filter`, replacing one with the same id.
    pub fn install(&self, filter: Filter) -> Arc<Filter> {
        let f = Arc::new(filter);
        self.map().insert(f.id().to_string(), f.clone());
        self.bump();
        f
    }

    /// Loads `bytes` with the registry's limits and installs the filter.
    pub fn install_bytes(&self, bytes: &[u8]) -> Result<Arc<Filter>> {
        Ok(self.install(Filter::load(bytes, self.limits.clone())?))
    }

    /// Reads a `.wasm` file (refusing non-regular files and the oversized), loads and installs it.
    pub fn install_path(&self, path: &std::path::Path) -> Result<Arc<Filter>> {
        Ok(self.install(load_file(path, &self.limits)?))
    }

    pub fn get(&self, id: &str) -> Option<Arc<Filter>> {
        self.map().get(id).cloned()
    }

    /// Installed filters, sorted by id.
    pub fn list(&self) -> Vec<Arc<Filter>> {
        self.map().values().cloned().collect()
    }

    /// Uninstalls `id`; false if it wasn't installed.
    pub fn remove(&self, id: &str) -> bool {
        let gone = self.map().remove(id).is_some();
        if gone {
            self.bump();
        }
        gone
    }

    /// Installs every `*.wasm` directly in `dir` (not recursive), in file-name order. A bad module
    /// is reported and skipped; the others still load.
    pub fn load_folder(&self, dir: &std::path::Path) -> Result<FolderReport> {
        let listing = lcc_readcap::list_dir_capped(dir, MAX_FOLDER_ENTRIES).map_err(|e| Error::Io(format!("{}: {e}", dir.display())))?;
        let mut report = FolderReport::default();
        if listing.truncated {
            report.failed.push((dir.display().to_string(), format!("more than {MAX_FOLDER_ENTRIES} entries: the rest were not looked at")));
        }
        let mut files: Vec<std::path::PathBuf> =
            listing.entries.iter().map(std::fs::DirEntry::path).filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("wasm"))).collect();
        files.sort();
        if files.len() > MAX_MODULES {
            report
                .failed
                .push((dir.display().to_string(), format!("{} modules: only the first {MAX_MODULES} by file name were loaded", files.len())));
            files.truncate(MAX_MODULES);
        }
        for f in files {
            match self.install_path(&f) {
                Ok(p) => report.loaded.push(p.id().to_string()),
                Err(e) => report.failed.push((f.display().to_string(), e.to_string())),
            }
        }
        Ok(report)
    }
}

/// Most entries of a modules folder that are looked at (the `.wasm` files among them are then limited to [`MAX_MODULES`]).
const MAX_FOLDER_ENTRIES: usize = 100_000;
/// Most modules loaded from a folder.
const MAX_MODULES: usize = 1000;

fn load_file(path: &std::path::Path, limits: &Limits) -> Result<Filter> {
    // (a FIFO or a device named `.wasm` is not opened, and a file that grew past the limit is refused, not cut)
    let bytes = lcc_readcap::read(path, limits.max_module_bytes as u64).map_err(|e| match e {
        lcc_readcap::ReadError::NotAFile => Error::Io(format!("{} is not a file", path.display())),
        lcc_readcap::ReadError::TooLarge(n) => Error::Module(format!("{} is {} bytes (limit {})", path.display(), n, limits.max_module_bytes)),
        lcc_readcap::ReadError::Io(e) => Error::Io(format!("{}: {e}", path.display())),
    })?;
    Ok(Filter::load(&bytes, limits.clone())?.with_source(path.display().to_string()))
}

#[cfg(test)]
mod tests_hostile_reads {
    use super::*;

    #[test]
    fn a_fifo_named_wasm_is_refused_without_being_opened_and_the_folder_still_loads() {
        let dir = lcc_testkit::TempDir::new("lc-filters-fifo");
        let fifo = dir.join("pipe.wasm");
        if !lcc_testkit::make_fifo(&fifo) {
            lcc_testkit::skip!(System, "mkfifo is not available");
            return;
        }
        let (d, f) = (dir.to_path_buf(), fifo.clone());
        let (one, report) =
            lcc_testkit::within(10, move || (load_file(&f, &Limits::default()).map(|_| ()), Registry::new(Limits::default()).load_folder(&d)))
                .expect("a FIFO must not be opened");
        assert!(matches!(one, Err(Error::Io(ref m)) if m.contains("not a file")), "{one:?}");
        let report = report.unwrap();
        assert!(report.loaded.is_empty() && report.failed.len() == 1 && report.failed[0].0.ends_with("pipe.wasm"), "{report:?}");
    }

    #[test]
    fn a_module_at_the_size_limit_is_read_and_one_byte_over_is_refused_by_size() {
        let dir = lcc_testkit::TempDir::new("lc-filters-size");
        let file = dir.join("big.wasm");
        let limits = Limits { max_module_bytes: 64, ..Limits::default() };
        std::fs::write(&file, vec![0u8; 64]).unwrap();
        // (read whole, then refused as no module: not for its size)
        assert!(matches!(load_file(&file, &limits), Err(e) if !e.to_string().contains("limit 64")));
        std::fs::write(&file, vec![0u8; 65]).unwrap();
        assert!(matches!(load_file(&file, &limits), Err(Error::Module(m)) if m.contains("limit 64")));
    }
}
