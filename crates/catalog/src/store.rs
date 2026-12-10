//! Byte storage for catalog files (`catalog.snap`, `catalog.log`).

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::safe_file::sync_file;

/// Flat namespace of named files for the catalog journal.
pub trait Store: Send {
    fn read(&mut self, name: &str) -> io::Result<Option<Vec<u8>>>;
    /// Atomic replace: write temp + fsync + rename + fsync dir.
    fn write_atomic(&mut self, name: &str, data: &[u8]) -> io::Result<()>;
    /// Exclusive create; `AlreadyExists` if present. Overrides must be atomic.
    fn write_new(&mut self, name: &str, data: &[u8]) -> io::Result<()> {
        if self.read(name)?.is_some() {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{name} already exists")));
        }
        self.write_atomic(name, data)
    }
    /// Streaming `write_atomic`; returns bytes written.
    fn write_atomic_with(&mut self, name: &str, fill: &mut dyn FnMut(&mut dyn io::Write) -> io::Result<()>) -> io::Result<u64> {
        let mut buf = Vec::new();
        fill(&mut buf)?;
        self.write_atomic(name, &buf)?;
        Ok(buf.len() as u64)
    }
    /// Append and fsync (or enqueue to log thread if `log_progress` is `Some`).
    fn append(&mut self, name: &str, data: &[u8]) -> io::Result<()>;
    /// Truncate to `len` bytes (drop torn tail); no-op if missing.
    fn truncate(&mut self, name: &str, len: u64) -> io::Result<()>;
    fn describe(&self) -> String;
    /// Separate handle for background snapshot compaction; `None` = synchronous.
    fn background_writer(&self) -> Option<Box<dyn Store>> {
        None
    }
    /// Durable byte offset and error status when async log thread is active.
    fn log_progress(&self, _name: &str) -> Option<LogProgress> {
        None
    }
    /// Wait until queued appends to `name` are durable.
    fn flush(&mut self, _name: &str) -> io::Result<()> {
        Ok(())
    }
    /// Backing directory if plain files (enables v4 `db` store); `None` = JSON snapshots.
    fn dir(&self) -> Option<&Path> {
        None
    }
    /// True if `name` is a directory (refuses unknown layouts, upstream #3962).
    fn has_folder(&mut self, name: &str) -> io::Result<bool> {
        let _ = name;
        Ok(false)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LogProgress {
    /// Bytes written whole and synced from start.
    pub durable_len: u64,
    /// Write/sync error; subsequent appends are dropped until truncated or replaced.
    pub failed: Option<String>,
}

pub struct FsStore {
    dir: PathBuf,
    /// Fallback append handle when log thread is absent (wasm or spawn failure).
    appender: Option<(String, std::fs::File)>,
    /// Async log writer thread (native; started on first append).
    #[cfg(not(target_arch = "wasm32"))]
    log: Option<crate::log_writer::LogWriter>,
    /// Force format 3 JSON snapshots instead of v4 store.
    json_only: bool,
}

impl FsStore {
    pub fn open(dir: impl AsRef<Path>) -> io::Result<FsStore> {
        std::fs::create_dir_all(dir.as_ref())?;
        Ok(FsStore {
            dir: dir.as_ref().to_path_buf(),
            appender: None,
            #[cfg(not(target_arch = "wasm32"))]
            log: None,
            json_only: false,
        })
    }
    /// Open with JSON snapshot storage (`dir()` returns `None`).
    pub fn open_json(dir: impl AsRef<Path>) -> io::Result<FsStore> {
        Ok(FsStore { json_only: true, ..FsStore::open(dir)? })
    }
    pub fn dir(&self) -> &Path {
        &self.dir
    }
    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn log_for(&self, name: &str) -> Option<&crate::log_writer::LogWriter> {
        self.log.as_ref().filter(|w| w.name == name)
    }
    fn stop_log(&mut self, name: &str) {
        #[cfg(not(target_arch = "wasm32"))]
        if self.log_for(name).is_some() {
            self.log = None;
        }
        let _ = name;
    }
    fn sync_dir(&self) {
        crate::safe_file::sync_dir(&self.dir);
    }
}

/// Remove any existing file/symlink at `tmp` and exclusively create a new regular file.
pub(crate) fn create_staging(tmp: &std::path::Path) -> io::Result<std::fs::File> {
    if std::fs::symlink_metadata(tmp).is_ok() {
        std::fs::remove_file(tmp)?;
    }
    std::fs::OpenOptions::new().write(true).create_new(true).open(tmp)
}

/// Max bytes read into memory for one catalog file.
const MAX_READ: u64 = 8 << 30;

impl Store for FsStore {
    /// Refuses symlinks, FIFOs, and devices (issue #2552).
    fn read(&mut self, name: &str) -> io::Result<Option<Vec<u8>>> {
        use std::io::Read;
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(w) = self.log_for(name) {
            w.flush()?;
        }
        let Some(mut f) = crate::safe_file::open_regular(&self.path(name), std::fs::OpenOptions::new().read(true))? else { return Ok(None) };
        let mut b = Vec::new();
        (&mut f).take(MAX_READ.saturating_add(1)).read_to_end(&mut b)?;
        if b.len() as u64 > MAX_READ {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("{name} is more than the {MAX_READ} bytes allowed")));
        }
        Ok(Some(b))
    }

    fn write_atomic(&mut self, name: &str, data: &[u8]) -> io::Result<()> {
        use std::io::Write;
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(w) = self.log_for(name) {
            return w.replace(data);
        }
        if self.appender.as_ref().is_some_and(|(n, _)| n == name) {
            self.appender = None;
        }
        let tmp = self.path(&format!("{name}.tmp"));
        let mut f = create_staging(&tmp)?;
        let written = (|| {
            f.write_all(data)?;
            sync_file(&f, false)
        })();
        // Close before rename (Windows).
        drop(f);
        if let Err(e) = written {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        std::fs::rename(&tmp, self.path(name))?;
        self.sync_dir();
        Ok(())
    }

    fn write_new(&mut self, name: &str, data: &[u8]) -> io::Result<()> {
        crate::safe_file::write_new(&self.path(name), data)
    }

    fn write_atomic_with(&mut self, name: &str, fill: &mut dyn FnMut(&mut dyn io::Write) -> io::Result<()>) -> io::Result<u64> {
        use std::io::Write;
        self.stop_log(name);
        if self.appender.as_ref().is_some_and(|(n, _)| n == name) {
            self.appender = None;
        }
        let tmp = self.path(&format!("{name}.tmp"));
        let written = (|| {
            let mut w = Counter { inner: io::BufWriter::with_capacity(1 << 20, create_staging(&tmp)?), n: 0 };
            fill(&mut w)?;
            w.flush()?;
            let f = w.inner.into_inner().map_err(|e| e.into_error())?;
            sync_file(&f, false)?;
            Ok(w.n)
        })();
        let n = match written {
            Ok(n) => n,
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(e);
            }
        };
        std::fs::rename(&tmp, self.path(name))?;
        self.sync_dir();
        Ok(n)
    }

    fn append(&mut self, name: &str, data: &[u8]) -> io::Result<()> {
        use std::io::Write;
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.log.as_ref().is_some_and(|w| w.name != name) {
                self.log = None;
            }
            if self.log.is_none() {
                // Open here so symlinks/open errors surface on this append.
                let (f, created) = crate::safe_file::open_or_create_regular(&self.path(name), std::fs::OpenOptions::new().append(true))?;
                if created {
                    self.sync_dir();
                }
                let len = f.metadata()?.len();
                drop(f);
                self.appender = None;
                self.log = crate::log_writer::LogWriter::start(&self.dir, name, len);
            }
            if let Some(w) = self.log.as_ref() {
                if w.append(data).is_ok() {
                    return Ok(());
                }
                // Log thread died; fall back to direct writes.
                self.log = None;
                return Err(io::Error::other("the catalog log writer stopped"));
            }
        }
        if self.appender.as_ref().is_none_or(|(n, _)| n != name) {
            // Refuse symlinks (issue #2552).
            let (f, created) = crate::safe_file::open_or_create_regular(&self.path(name), std::fs::OpenOptions::new().append(true))?;
            if created {
                self.sync_dir();
            }
            self.appender = Some((name.to_string(), f));
        }
        let Some((_, f)) = self.appender.as_mut() else { return Err(io::Error::other("appender not open")) };
        let written = f.write_all(data).and_then(|()| sync_file(f, true));
        if written.is_err() {
            // Drop handle on error so next attempt reopens; caller must truncate torn tail.
            self.appender = None;
        }
        written
    }

    fn truncate(&mut self, name: &str, len: u64) -> io::Result<()> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(w) = self.log_for(name) {
            return w.truncate(len);
        }
        if self.appender.as_ref().is_some_and(|(n, _)| n == name) {
            self.appender = None;
        }
        // Refuse symlinks (issue #2552).
        let Some(f) = crate::safe_file::open_regular(&self.path(name), std::fs::OpenOptions::new().write(true))? else {
            return Ok(());
        };
        f.set_len(len)?;
        sync_file(&f, false)
    }

    fn describe(&self) -> String {
        self.dir.display().to_string()
    }

    fn has_folder(&mut self, name: &str) -> io::Result<bool> {
        match std::fs::metadata(self.path(name)) {
            Ok(md) => Ok(md.is_dir()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn background_writer(&self) -> Option<Box<dyn Store>> {
        Some(Box::new(FsStore { dir: self.dir.clone(), appender: None, log: None, json_only: self.json_only }))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn log_progress(&self, name: &str) -> Option<LogProgress> {
        self.log_for(name).map(crate::log_writer::LogWriter::progress)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn flush(&mut self, name: &str) -> io::Result<()> {
        match self.log_for(name) {
            Some(w) => w.flush(),
            None => Ok(()),
        }
    }

    fn dir(&self) -> Option<&Path> {
        (!self.json_only).then_some(self.dir.as_path())
    }
}

struct Counter<W> {
    inner: W,
    n: u64,
}

impl<W: io::Write> io::Write for Counter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let k = self.inner.write(buf)?;
        self.n += k as u64;
        Ok(k)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// In-memory store; clones share underlying files.
#[derive(Clone, Default)]
pub struct MemStore {
    pub files: Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
    /// Expose `background_writer()` (default false).
    pub background: bool,
}

impl MemStore {
    pub fn new() -> MemStore {
        MemStore::default()
    }
    pub fn get(&self, name: &str) -> Option<Vec<u8>> {
        self.files.lock().unwrap_or_else(|e| e.into_inner()).get(name).cloned()
    }
    pub fn set(&self, name: &str, data: Vec<u8>) {
        self.files.lock().unwrap_or_else(|e| e.into_inner()).insert(name.to_string(), data);
    }
}

impl Store for MemStore {
    fn read(&mut self, name: &str) -> io::Result<Option<Vec<u8>>> {
        Ok(self.get(name))
    }
    fn write_atomic(&mut self, name: &str, data: &[u8]) -> io::Result<()> {
        self.set(name, data.to_vec());
        Ok(())
    }
    fn write_new(&mut self, name: &str, data: &[u8]) -> io::Result<()> {
        use std::collections::btree_map::Entry;
        match self.files.lock().unwrap_or_else(|e| e.into_inner()).entry(name.to_string()) {
            Entry::Occupied(_) => Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{name} already exists"))),
            Entry::Vacant(v) => {
                v.insert(data.to_vec());
                Ok(())
            }
        }
    }
    fn append(&mut self, name: &str, data: &[u8]) -> io::Result<()> {
        self.files.lock().unwrap_or_else(|e| e.into_inner()).entry(name.to_string()).or_default().extend_from_slice(data);
        Ok(())
    }
    fn truncate(&mut self, name: &str, len: u64) -> io::Result<()> {
        if let Some(f) = self.files.lock().unwrap_or_else(|e| e.into_inner()).get_mut(name) {
            f.truncate(len as usize);
        }
        Ok(())
    }
    fn describe(&self) -> String {
        "memory".into()
    }
    fn has_folder(&mut self, name: &str) -> io::Result<bool> {
        let prefix = format!("{name}/");
        Ok(self.files.lock().unwrap_or_else(|e| e.into_inner()).keys().any(|k| k.starts_with(&prefix)))
    }
    fn background_writer(&self) -> Option<Box<dyn Store>> {
        self.background.then(|| Box::new(self.clone()) as Box<dyn Store>)
    }
}

#[cfg(all(test, unix))]
mod tests_staging {
    #[cfg(unix)]
    use super::*;

    #[test]
    fn a_link_at_the_staging_name_is_never_written_through() {
        let dir = std::env::temp_dir().join(format!("lcc-staging-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut store = FsStore::open(&dir).unwrap();
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, b"keep").unwrap();
        std::os::unix::fs::symlink(&victim, dir.join("catalog.snap.tmp")).unwrap();
        store.write_atomic("catalog.snap", b"{}").unwrap();
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
        assert_eq!(std::fs::read(dir.join("catalog.snap")).unwrap(), b"{}");
        std::os::unix::fs::symlink(&victim, dir.join("catalog.log.tmp")).unwrap();
        store.write_atomic_with("catalog.log", &mut |w| w.write_all(b"[1]")).unwrap();
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
        assert_eq!(std::fs::read(dir.join("catalog.log")).unwrap(), b"[1]");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn links_at_catalog_names_are_never_read_cut_or_appended_through() {
        use crate::journal::{Journal, LOG};
        use std::os::unix::fs::symlink;
        let dir = std::env::temp_dir().join(format!("lc-store-links-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut store = FsStore::open(&dir).unwrap();
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, b"keep").unwrap();
        // not a record: the journal would cut the log back to its last good record, here 0 bytes
        symlink(&victim, dir.join(LOG)).unwrap();
        let opened = Journal::open(Box::new(FsStore::open(&dir).unwrap()));
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep", "the log's target was cut back");
        let Err(e) = opened else { panic!("a library with a linked {LOG} was opened") };
        assert!(e.to_string().contains("is a link or not a regular file"), "{e}");

        symlink(&victim, dir.join("x.log")).unwrap();
        assert!(store.read("x.log").is_err());
        assert!(store.append("x.log", b"z").is_err());
        assert!(store.truncate("x.log", 0).is_err());
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
        let target = dir.join("made-through-link");
        symlink(&target, dir.join("y.log")).unwrap();
        assert!(store.append("y.log", b"z").is_err());
        assert!(!target.exists(), "a dangling link's target was created");
        // real files as before (the append handle kept between appends included)
        store.append("z.log", b"ab").unwrap();
        store.append("z.log", b"cd").unwrap();
        store.truncate("z.log", 2).unwrap();
        assert_eq!(store.read("z.log").unwrap().unwrap(), b"ab");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(unix)]
    fn append_and_truncate_refuse_a_link_at_the_name() {
        let dir = std::env::temp_dir().join(format!("lc-log-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let victim = dir.join("victim.txt");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&victim, b"keep").unwrap();
        std::os::unix::fs::symlink(&victim, dir.join("catalog.log")).unwrap();
        let mut store = FsStore::open(&dir).unwrap();
        assert!(store.append("catalog.log", b"appended").is_err());
        assert!(store.truncate("catalog.log", 0).is_err());
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
        assert!(std::fs::symlink_metadata(dir.join("catalog.log")).unwrap().file_type().is_symlink());
        // A regular file keeps working.
        std::fs::remove_file(dir.join("catalog.log")).unwrap();
        std::fs::write(dir.join("catalog.log"), b"abc").unwrap();
        store.truncate("catalog.log", 1).unwrap();
        assert_eq!(std::fs::read(dir.join("catalog.log")).unwrap(), b"a");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
