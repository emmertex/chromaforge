//! Dedicated background writer thread for `FsStore` op-log (avoids blocking UI thread on `fsync`).
//! Batches pending appends per wakeup; publishes `durable_len` / `failed` via `LogProgress`.
//! On failure, subsequent appends are dropped until `truncate` or `replace` to prevent gaps.
//! `Drop` flushes and joins.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::safe_file::sync_file;
use crate::store::LogProgress as Progress;

const WAIT: Duration = Duration::from_secs(120);

enum Msg {
    Append(Vec<u8>),
    Truncate(u64, Sender<io::Result<()>>),
    Replace(Vec<u8>, Sender<io::Result<()>>),
    Flush(Sender<()>),
}

pub(crate) struct LogWriter {
    pub(crate) name: String,
    tx: Option<Sender<Msg>>,
    progress: Arc<Mutex<Progress>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

fn stopped() -> io::Error {
    io::Error::other("the catalog log writer stopped")
}

impl LogWriter {
    /// Returns `None` if thread spawn fails (caller falls back to synchronous writes).
    pub(crate) fn start(dir: &Path, name: &str, len: u64) -> Option<LogWriter> {
        let (tx, rx) = channel::<Msg>();
        let progress = Arc::new(Mutex::new(Progress { durable_len: len, failed: None }));
        let st = progress.clone();
        let path = dir.join(name);
        let tmp = dir.join(format!("{name}.tmp"));
        let dir = dir.to_path_buf();
        let thread = std::thread::Builder::new().name("catalog-log".into()).spawn(move || run(&rx, &st, Paths { dir, path, tmp }, len)).ok()?;
        Some(LogWriter { name: name.to_string(), tx: Some(tx), progress, thread: Some(thread) })
    }

    fn send(&self, m: Msg) -> io::Result<()> {
        self.tx.as_ref().ok_or_else(stopped)?.send(m).map_err(|_| stopped())
    }

    pub(crate) fn append(&self, data: &[u8]) -> io::Result<()> {
        self.send(Msg::Append(data.to_vec()))
    }

    pub(crate) fn truncate(&self, len: u64) -> io::Result<()> {
        let (tx, rx) = channel();
        self.send(Msg::Truncate(len, tx))?;
        rx.recv_timeout(WAIT).map_err(|_| stopped())?
    }

    pub(crate) fn replace(&self, data: &[u8]) -> io::Result<()> {
        let (tx, rx) = channel();
        self.send(Msg::Replace(data.to_vec(), tx))?;
        rx.recv_timeout(WAIT).map_err(|_| stopped())?
    }

    pub(crate) fn flush(&self) -> io::Result<()> {
        let (tx, rx) = channel();
        self.send(Msg::Flush(tx))?;
        rx.recv_timeout(WAIT).map_err(|_| stopped())
    }

    pub(crate) fn progress(&self) -> Progress {
        self.progress.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl Drop for LogWriter {
    fn drop(&mut self) {
        drop(self.tx.take());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
pub(crate) static FAIL_WRITES: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

#[cfg(test)]
fn write_fails(path: &Path) -> bool {
    FAIL_WRITES.lock().unwrap_or_else(PoisonError::into_inner).iter().any(|p| p == path) || failing_under(path)
}
#[cfg(not(test))]
fn write_fails(path: &Path) -> bool {
    failing_under(path)
}

/// Folders under which log writes fail ([`fail_log_writes_under`]); the count spares the lock when there are none.
static FAIL_UNDER: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
static FAIL_UNDER_COUNT: AtomicUsize = AtomicUsize::new(0);

fn failing_under(path: &Path) -> bool {
    FAIL_UNDER_COUNT.load(Ordering::Relaxed) > 0 && FAIL_UNDER.lock().unwrap_or_else(PoisonError::into_inner).iter().any(|d| path.starts_with(d))
}

/// Test fault injection (any crate): while the guard lives, the catalog log writer's appends to a log under `dir`
/// fail (half the bytes reach the file, as when a disk fills up mid-write), on whatever thread writes them.
#[doc(hidden)]
pub fn fail_log_writes_under(dir: &Path) -> LogWriteFault {
    FAIL_UNDER.lock().unwrap_or_else(PoisonError::into_inner).push(dir.to_path_buf());
    FAIL_UNDER_COUNT.fetch_add(1, Ordering::Relaxed);
    LogWriteFault(dir.to_path_buf())
}

/// Folders under which log writes wait ([`hold_log_writes_under`]).
static HOLD_UNDER: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
static HOLD_UNDER_COUNT: AtomicUsize = AtomicUsize::new(0);

fn held(path: &Path) -> bool {
    HOLD_UNDER_COUNT.load(Ordering::Relaxed) > 0 && HOLD_UNDER.lock().unwrap_or_else(PoisonError::into_inner).iter().any(|d| path.starts_with(d))
}

/// Test fault injection (any crate): while the guard lives, the catalog log writer's appends to a log under `dir`
/// wait (as on a slow or stalled share), on whatever thread writes them; they go on once it is dropped.
#[doc(hidden)]
pub fn hold_log_writes_under(dir: &Path) -> LogWriteHold {
    HOLD_UNDER.lock().unwrap_or_else(PoisonError::into_inner).push(dir.to_path_buf());
    HOLD_UNDER_COUNT.fetch_add(1, Ordering::Relaxed);
    LogWriteHold(dir.to_path_buf())
}

/// Ends a [`hold_log_writes_under`] when dropped.
#[doc(hidden)]
pub struct LogWriteHold(PathBuf);

impl Drop for LogWriteHold {
    fn drop(&mut self) {
        let mut v = HOLD_UNDER.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(i) = v.iter().position(|d| *d == self.0) {
            v.remove(i);
            HOLD_UNDER_COUNT.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

/// Ends a [`fail_log_writes_under`] when dropped.
#[doc(hidden)]
pub struct LogWriteFault(PathBuf);

impl Drop for LogWriteFault {
    fn drop(&mut self) {
        let mut v = FAIL_UNDER.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(i) = v.iter().position(|d| *d == self.0) {
            v.remove(i);
            FAIL_UNDER_COUNT.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
pub(crate) static FAIL_REPLACES: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

#[cfg(test)]
fn replace_fails(path: &Path) -> bool {
    FAIL_REPLACES.lock().unwrap_or_else(PoisonError::into_inner).iter().any(|p| p == path)
}
#[cfg(not(test))]
fn replace_fails(_: &Path) -> bool {
    false
}

struct Paths {
    dir: PathBuf,
    path: PathBuf,
    tmp: PathBuf,
}

struct Log {
    file: Option<std::fs::File>,
    written: u64,
    synced: u64,
    failed: Option<String>,
}

impl Log {
    fn fail(&mut self, p: &Paths, why: String) {
        log::error!("catalog: {}: {why}", p.path.display());
        self.file = None;
        self.failed.get_or_insert(why);
    }

    fn append(&mut self, p: &Paths, data: &[u8]) {
        if self.failed.is_some() {
            return; // never a gap: left out until the log is cut back or replaced
        }
        if self.file.is_none() {
            match crate::safe_file::open_or_create_regular(&p.path, std::fs::OpenOptions::new().append(true)) {
                Ok((f, created)) => {
                    if created {
                        sync_dir(&p.dir);
                    }
                    self.file = Some(f);
                }
                Err(e) => return self.fail(p, e.to_string()),
            }
        }
        let Some(f) = self.file.as_mut() else { return };
        while held(&p.path) {
            std::thread::sleep(Duration::from_millis(5));
        }
        if write_fails(&p.path) {
            // (tests) half of it reaches the file, like a disk that filled up mid-write
            let _ = f.write_all(data.get(..data.len() / 2).unwrap_or_default());
            return self.fail(p, "no space left on the device (test)".into());
        }
        match f.write_all(data) {
            Ok(()) => self.written = self.written.saturating_add(data.len() as u64),
            Err(e) => self.fail(p, e.to_string()),
        }
    }

    fn sync(&mut self, p: &Paths) {
        if self.failed.is_some() || self.synced == self.written {
            return;
        }
        let Some(f) = self.file.as_ref() else { return };
        match sync_file(f, true) {
            Ok(()) => self.synced = self.written,
            Err(e) => self.fail(p, e.to_string()),
        }
    }

    fn truncate(&mut self, p: &Paths, len: u64) -> io::Result<()> {
        self.file = None;
        let cut = (|| {
            let Some(f) = crate::safe_file::open_regular(&p.path, std::fs::OpenOptions::new().write(true))? else { return Ok(0) };
            let now = f.metadata()?.len();
            let keep = len.min(now);
            f.set_len(keep)?;
            sync_file(&f, false)?;
            Ok(keep)
        })();
        cut.map(|keep| {
            self.written = keep;
            self.synced = keep;
            self.failed = None;
        })
    }

    fn replace(&mut self, p: &Paths, data: &[u8]) -> io::Result<()> {
        self.file = None;
        let written = (|| {
            if replace_fails(&p.path) {
                return Err(io::Error::other("the share stopped answering (test)"));
            }
            let mut f = crate::store::create_staging(&p.tmp)?;
            f.write_all(data)?;
            sync_file(&f, false)?;
            drop(f);
            std::fs::rename(&p.tmp, &p.path)?;
            sync_dir(&p.dir);
            Ok(())
        })();
        match &written {
            Ok(()) => {
                self.written = data.len() as u64;
                self.synced = self.written;
                self.failed = None;
            }
            Err(_) => {
                let _ = std::fs::remove_file(&p.tmp);
            }
        }
        written
    }
}

fn sync_dir(dir: &Path) {
    crate::safe_file::sync_dir(dir);
}

fn run(rx: &Receiver<Msg>, progress: &Mutex<Progress>, p: Paths, len: u64) {
    let mut log = Log { file: None, written: len, synced: len, failed: None };
    let publish = |log: &Log| {
        *progress.lock().unwrap_or_else(PoisonError::into_inner) = Progress { durable_len: log.synced, failed: log.failed.clone() };
    };
    while let Ok(first) = rx.recv() {
        let mut batch = vec![first];
        while let Ok(m) = rx.try_recv() {
            batch.push(m);
        }
        for m in batch {
            match m {
                Msg::Append(data) => log.append(&p, &data),
                Msg::Truncate(len, reply) => {
                    log.sync(&p);
                    let r = log.truncate(&p, len);
                    publish(&log);
                    let _ = reply.send(r);
                }
                Msg::Replace(data, reply) => {
                    let r = log.replace(&p, &data);
                    publish(&log);
                    let _ = reply.send(r);
                }
                Msg::Flush(reply) => {
                    log.sync(&p);
                    publish(&log);
                    let _ = reply.send(());
                }
            }
        }
        log.sync(&p);
        publish(&log);
    }
}
