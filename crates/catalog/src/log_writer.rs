//! Dedicated background writer thread for `FsStore` op-log (avoids blocking UI thread on `fsync`).
//! Batches pending appends per wakeup; publishes `durable_len` / `failed` via `LogProgress`.
//! On failure, subsequent appends are dropped until `truncate` or `replace` to prevent gaps.
//! `Drop` flushes and joins.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::safe_file::sync_file;
use crate::store::{LogFailure, LogProgress as Progress};

const WAIT: Duration = Duration::from_secs(120);

enum Msg {
    Append(Vec<u8>),
    Truncate(u64, Claim, Sender<io::Result<()>>),
    Replace(Vec<u8>, Claim, Sender<io::Result<()>>),
    Flush(Sender<()>),
}

/// Who a cut or a rewrite belongs to once its caller stopped waiting (issue #1638 entry 4a): the thread claims it
/// before it starts, and a caller whose wait ran out abandons it if the thread hasn't. An abandoned one never runs (the
/// journal kept its own count of the log, which a late cut would contradict); one already running is waited for.
#[derive(Clone, Default)]
struct Claim(Arc<AtomicU8>);

const WAITING: u8 = 0;
const RUNNING: u8 = 1;
const ABANDONED: u8 = 2;

impl Claim {
    fn start(&self) -> bool {
        self.0.compare_exchange(WAITING, RUNNING, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }
    fn abandon(&self) -> bool {
        self.0.compare_exchange(WAITING, ABANDONED, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }
}

/// Wait for the reply to a cut or rewrite: up to [`WAIT`], then abandoned if the thread hasn't started it, else waited
/// for to the end (it is writing: what it does must be known).
fn await_reply(rx: &Receiver<io::Result<()>>, claim: &Claim, wait: Duration) -> io::Result<()> {
    match rx.recv_timeout(wait) {
        Ok(r) => r,
        Err(_) if claim.abandon() => {
            Err(io::Error::new(io::ErrorKind::TimedOut, "the catalog log writer did not get to it in time; nothing was changed"))
        }
        Err(_) => rx.recv().map_err(|_| stopped())?,
    }
}

pub(crate) struct LogWriter {
    pub(crate) name: String,
    tx: Option<Sender<Msg>>,
    progress: Arc<Mutex<Progress>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// [`WAIT`], shortened by a test ([`WAIT_FOR_TEST`]).
fn wait() -> Duration {
    #[cfg(test)]
    if let Some(ms) = WAIT_FOR_TEST.with(std::cell::Cell::get) {
        return Duration::from_millis(ms);
    }
    WAIT
}

#[cfg(test)]
thread_local! {
    pub(crate) static WAIT_FOR_TEST: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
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
        let claim = Claim::default();
        self.send(Msg::Truncate(len, claim.clone(), tx))?;
        await_reply(&rx, &claim, wait())
    }

    pub(crate) fn replace(&self, data: &[u8]) -> io::Result<()> {
        let (tx, rx) = channel();
        let claim = Claim::default();
        self.send(Msg::Replace(data.to_vec(), claim.clone(), tx))?;
        await_reply(&rx, &claim, wait())
    }

    /// Wait until what was handed over is on disk. A thread that is alive but slow (a stalled share) is a timeout, said
    /// as one; only a thread that is gone is "stopped". (A flush only syncs: a late reply goes to a dropped sender, so
    /// unlike a cut or a rewrite it needs no claim.)
    pub(crate) fn flush(&self) -> io::Result<()> {
        let (tx, rx) = channel();
        self.send(Msg::Flush(tx))?;
        match rx.recv_timeout(wait()) {
            Ok(()) => Ok(()),
            Err(RecvTimeoutError::Timeout) => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the catalog log writer did not finish writing in time (a stalled drive or network share?); it is still working on it",
            )),
            Err(RecvTimeoutError::Disconnected) => Err(stopped()),
        }
    }

    pub(crate) fn progress(&self) -> Progress {
        self.progress.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// (tests) The thread goes away, as when it panicked: it finishes what it was handed and ends.
    #[cfg(test)]
    pub(crate) fn close_for_test(&mut self) {
        drop(self.tx.take());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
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

/// (tests) Logs whose fsync fails (a drive that took the bytes into its cache and then errored).
#[cfg(test)]
pub(crate) static FAIL_SYNCS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

#[cfg(test)]
fn sync_fails(path: &Path) -> bool {
    FAIL_SYNCS.lock().unwrap_or_else(PoisonError::into_inner).iter().any(|p| p == path)
}
#[cfg(not(test))]
fn sync_fails(_: &Path) -> bool {
    false
}

#[cfg(test)]
pub(crate) static FAIL_REPLACES: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Logs whose folder won't flush after a rewrite, on the writer's thread.
#[cfg(test)]
pub(crate) static FAIL_DIR_SYNCS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

#[cfg(test)]
fn dir_sync_fails(path: &Path) -> bool {
    FAIL_DIR_SYNCS.lock().unwrap_or_else(PoisonError::into_inner).iter().any(|p| p == path)
}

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
    failed: Option<LogFailure>,
}

impl Log {
    fn fail(&mut self, p: &Paths, e: &io::Error) {
        self.fail_as(p, e.kind(), e.to_string());
    }

    fn fail_as(&mut self, p: &Paths, kind: io::ErrorKind, why: String) {
        log::error!("catalog: {}: {why}", p.path.display());
        self.file = None;
        self.failed.get_or_insert(LogFailure::new(kind, why));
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
                Err(e) => return self.fail(p, &e),
            }
        }
        let Some(f) = self.file.as_mut() else { return };
        while held(&p.path) {
            std::thread::sleep(Duration::from_millis(5));
        }
        if write_fails(&p.path) {
            // (tests) half of it reaches the file, like a disk that filled up mid-write
            let _ = f.write_all(data.get(..data.len() / 2).unwrap_or_default());
            return self.fail_as(p, io::ErrorKind::StorageFull, "no space left on the device (test)".into());
        }
        match f.write_all(data) {
            Ok(()) => self.written = self.written.saturating_add(data.len() as u64),
            Err(e) => self.fail(p, &e),
        }
    }

    fn sync(&mut self, p: &Paths) {
        if self.failed.is_some() || self.synced == self.written {
            return;
        }
        let Some(f) = self.file.as_ref() else { return };
        let flushed = if sync_fails(&p.path) { Err(io::Error::other("the drive could not flush (test)")) } else { sync_file(f, true) };
        match flushed {
            Ok(()) => self.synced = self.written,
            Err(e) => self.fail(p, &e),
        }
    }

    fn truncate(&mut self, p: &Paths, len: u64) -> io::Result<()> {
        self.file = None;
        let cut = (|| {
            let Some(f) = crate::safe_file::open_regular(&p.path, std::fs::OpenOptions::new().write(true))? else { return Ok((0, 0)) };
            let now = f.metadata()?.len();
            let keep = len.min(now);
            f.set_len(keep)?;
            sync_file(&f, false)?;
            Ok((keep, now))
        })();
        cut.map(|(keep, now)| {
            self.written = keep;
            self.synced = keep;
            self.failed = None;
            // never padded, and never quietly short (issue #1638 entry 4c)
            if len > now {
                let name = p.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                log::warn!("catalog: {}", crate::store::short_log(&name, len, now));
            }
        })
    }

    fn replace(&mut self, p: &Paths, data: &[u8]) -> io::Result<()> {
        self.file = None;
        let written = (|| {
            if replace_fails(&p.path) {
                return Err(io::Error::other("the share stopped answering (test)"));
            }
            // the store's own sequence (temp synced, renamed; a temp left by a failure removed there)
            crate::store::stage_and_publish(&p.tmp, &p.path, &mut |w| w.write_all(data))?;
            Ok(())
        })();
        if written.is_ok() {
            self.written = data.len() as u64;
            self.synced = self.written;
            self.failed = None;
        }
        written?;
        // (published: the log is the new one whatever the folder says, and a folder that won't flush is reported)
        #[cfg(test)]
        let _fault = dir_sync_fails(&p.path).then(crate::safe_file::fail_dir_syncs);
        crate::safe_file::try_sync_dir(&p.dir).map_err(crate::store::not_durable)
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
                Msg::Truncate(len, claim, reply) => {
                    log.sync(&p);
                    if !claim.start() {
                        let _ = reply.send(Err(stopped()));
                        continue;
                    }
                    let r = log.truncate(&p, len);
                    publish(&log);
                    let _ = reply.send(r);
                }
                Msg::Replace(data, claim, reply) => {
                    if !claim.start() {
                        let _ = reply.send(Err(stopped()));
                        continue;
                    }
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Issue #1638 entry 4a: a cut its caller stopped waiting for, before the thread got to it, never runs: the
    /// journal kept its own count of the log, which a late cut would contradict.
    #[test]
    fn a_cut_abandoned_after_the_wait_never_runs() {
        let dir = std::env::temp_dir().join(format!("lcc-log-abandon-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let w = LogWriter::start(&dir, "a.log", 0).unwrap();
        w.append(b"one\n").unwrap();
        w.flush().unwrap();
        let hold = hold_log_writes_under(&dir);
        w.append(b"two\n").unwrap(); // the thread waits on this one
        WAIT_FOR_TEST.with(|c| c.set(Some(50)));
        let e = w.truncate(0).unwrap_err();
        WAIT_FOR_TEST.with(|c| c.set(None));
        assert_eq!(e.kind(), io::ErrorKind::TimedOut, "{e}");
        drop(hold);
        w.flush().unwrap();
        assert_eq!(std::fs::read(dir.join("a.log")).unwrap(), b"one\ntwo\n", "the abandoned cut did not run");
        // one the thread gets to in time runs as before
        w.truncate(4).unwrap();
        assert_eq!(std::fs::read(dir.join("a.log")).unwrap(), b"one\n");
        drop(w);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A flush that waited too long for a thread that is alive but slow (a stalled share) says it timed out; only a
    /// thread that is gone is "stopped". Fails (after the full [`WAIT`], and as "stopped") when the wait is not the
    /// test-shortened one or the timeout is reported as a stop.
    #[test]
    fn a_flush_that_times_out_is_a_timeout_not_a_stopped_writer() {
        let dir = std::env::temp_dir().join(format!("lcc-log-flush-timeout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut w = LogWriter::start(&dir, "a.log", 0).unwrap();
        w.append(b"one\n").unwrap();
        w.flush().unwrap();
        let hold = hold_log_writes_under(&dir);
        w.append(b"two\n").unwrap(); // the thread waits on this one
        WAIT_FOR_TEST.with(|c| c.set(Some(50)));
        let e = w.flush().unwrap_err();
        WAIT_FOR_TEST.with(|c| c.set(None));
        assert_eq!(e.kind(), io::ErrorKind::TimedOut, "{e}");
        assert!(!e.to_string().contains("stopped"), "{e}");
        drop(hold);
        w.flush().unwrap();
        assert_eq!(w.progress().durable_len, 8, "the slow thread went on and got everything down");
        // a thread that is gone is the other answer
        w.close_for_test();
        let e = w.flush().unwrap_err();
        assert!(e.to_string().contains("stopped"), "{e}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A claim is taken once: by the thread starting it, or by the caller abandoning it, never both.
    #[test]
    fn a_claim_is_started_or_abandoned_never_both() {
        let c = Claim::default();
        assert!(c.start());
        assert!(!c.abandon(), "running: waited for, not abandoned");
        let c = Claim::default();
        assert!(c.abandon());
        assert!(!c.start(), "abandoned: never run");
    }
}
