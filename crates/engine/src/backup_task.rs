//! The library's backup as a task that runs beside the session: prepared on the session's thread, built on a thread of its
//! own, finished on the session's thread.
//!
//! A backup is checked by reading each copied file back against its source, so the library must not change while it is
//! built. The session therefore holds still for as long as the task runs ([`Session::backup_running`]): a command that
//! changes the library is refused, and the desktop app pauses the background work that would commit results. The task is
//! a row in the activity stack with the bytes copied so far and a way to stop it, which leaves nothing behind.
//!
//! CLI and MCP keep [`Session::backup_catalog`], which builds the same backup on the calling thread and returns when it is
//! made: there is no one there to watch it or to stop it.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};

use lcc_catalog::library::{BackupJob, BackupStop};
use lcc_catalog::upgrade_backup::{CopyControl, CopyPhase};

use crate::activity::TaskGuard;

pub use lcc_catalog::manifest::Reason;

/// What the backup is doing now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Each file read, written, synced and read back.
    Copying,
    /// The copy read once more to checksum it, then renamed into place.
    Checking,
}

impl From<CopyPhase> for Phase {
    fn from(p: CopyPhase) -> Phase {
        match p {
            CopyPhase::Copying => Phase::Copying,
            CopyPhase::Checking => Phase::Checking,
        }
    }
}

/// How far a running backup is: what the progress window shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackupStatus {
    pub phase: Phase,
    pub done: u64,
    pub total: u64,
    /// The stop was asked for and the thread has not yet noticed (it is at most a chunk away).
    pub cancelling: bool,
    pub reason: Reason,
}

/// How a backup task ended ([`Session::poll_backup`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackupEvent {
    /// Made, and named as the library's latest backup: the folder, and what it left out of the caches.
    Done(PathBuf, Option<lcc_catalog::manifest::CachesLeftOut>),
    /// Stopped by the user: nothing was published and nothing is left hidden.
    Cancelled,
    /// Not made; why, for the user (the hidden folder is removed).
    Failed(String),
}

/// What the thread tells the session: updated at every chunk it copies.
#[derive(Default)]
struct Shared {
    phase: AtomicU8,
    done: AtomicU64,
    total: AtomicU64,
}

impl Shared {
    fn set(&self, phase: CopyPhase, done: u64, total: u64) {
        self.phase.store(phase as u8, Ordering::Relaxed);
        self.done.store(done, Ordering::Relaxed);
        self.total.store(total, Ordering::Relaxed);
    }

    fn get(&self) -> (Phase, u64, u64) {
        let phase = if self.phase.load(Ordering::Relaxed) == CopyPhase::Checking as u8 { Phase::Checking } else { Phase::Copying };
        (phase, self.done.load(Ordering::Relaxed), self.total.load(Ordering::Relaxed))
    }
}

pub(crate) struct BackupTask {
    job: Arc<BackupJob>,
    cancel: Arc<AtomicBool>,
    shared: Arc<Shared>,
    thread: Option<std::thread::JoinHandle<std::result::Result<(), BackupStop>>>,
    guard: TaskGuard,
    reason: Reason,
}

impl BackupTask {
    /// Build `job` on a thread of its own. The job's folder is removed again if the thread cannot be started.
    pub(crate) fn start(
        job: BackupJob,
        reason: Reason,
        guard: TaskGuard,
        cancel: Arc<AtomicBool>,
        held: Arc<AtomicBool>,
    ) -> std::result::Result<BackupTask, String> {
        guard.set_unit(crate::activity::Unit::Bytes);
        let job = Arc::new(job);
        let shared = Arc::new(Shared::default());
        let (j, c, sh) = (Arc::clone(&job), Arc::clone(&cancel), Arc::clone(&shared));
        let spawned = std::thread::Builder::new().name("backup".into()).spawn(move || {
            // (a test holds the start so that it can act while the backup has not begun: never set otherwise)
            while held.load(Ordering::Relaxed) && !c.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            let report = |phase: CopyPhase, done: u64, total: u64| sh.set(phase, done, total);
            crate::guard::catch("a backup", || j.run(&CopyControl { cancel: Some(&c), progress: Some(&report) }))
                .unwrap_or_else(|why| Err(BackupStop::Failed(lcc_catalog::CatalogError::Io(why))))
        });
        match spawned {
            Ok(thread) => Ok(BackupTask { job, cancel, shared, thread: Some(thread), guard, reason }),
            Err(e) => {
                job.discard();
                Err(format!("could not start the backup: {e}"))
            }
        }
    }

    pub(crate) fn status(&self) -> BackupStatus {
        let (phase, done, total) = self.shared.get();
        BackupStatus { phase, done, total, cancelling: self.cancel.load(Ordering::Relaxed), reason: self.reason }
    }

    pub(crate) fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// Say how far it is in the activity stack (cheap: called every frame).
    pub(crate) fn report(&self) {
        let s = self.status();
        self.guard.progress(s.done, s.total);
        self.guard.detail(match s.phase {
            Phase::Copying => "Copying",
            Phase::Checking => "Checking the copy",
        });
    }

    pub(crate) fn finished(&self) -> bool {
        self.thread.as_ref().is_none_or(|t| t.is_finished())
    }

    /// Wait for the thread (it stops within a chunk of its flag being set) and say how it ended. A backup that was built
    /// is finished: older ones pruned and the library told when it was made.
    pub(crate) fn end(mut self) -> BackupEvent {
        let built = match self.thread.take().map(std::thread::JoinHandle::join) {
            Some(Ok(r)) => r,
            _ => Err(BackupStop::Failed(lcc_catalog::CatalogError::Io("the backup stopped unexpectedly".into()))),
        };
        match built {
            Ok(()) => match self.job.finish() {
                Ok(folder) => BackupEvent::Done(folder, self.job.caches_left_out()),
                Err(e) => BackupEvent::Failed(e.to_string()),
            },
            Err(BackupStop::Cancelled) => BackupEvent::Cancelled,
            Err(BackupStop::Failed(e)) => {
                self.job.discard();
                BackupEvent::Failed(e.to_string())
            }
        }
    }
}

impl Drop for BackupTask {
    /// A task let go of (the session is dropped) stops its thread and leaves nothing hidden.
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take() {
            self.cancel.store(true, Ordering::Relaxed);
            let _ = thread.join();
            self.job.discard();
        }
    }
}
