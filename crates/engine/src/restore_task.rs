//! A restore as a task beside the session: the library is closed on the session's thread, the backup is staged, its caches cut
//! down and the files moved on a thread of its own, and the library is opened again on the session's thread.
//!
//! The thread needs no session: it holds the library's lock (handed over at the close) and works on files. It can be stopped until
//! the first file moves; from there the restore must finish ([`RestoreStatus::can_cancel`]), and the activity row says so.
//! A session that is dropped meanwhile waits for it.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};

use lcc_catalog::lock::LibraryLock;
use lcc_catalog::restore::RestoreError;
use lcc_catalog::restore_caches::{CachePolicy, ReworkOptions};
use lcc_catalog::upgrade_backup::{CopyControl, CopyPhase};

use crate::activity::TaskGuard;
use crate::restore_session::RestoreDone;

/// What the restore is doing now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestorePhase {
    /// The backup's files copied and read back, its catalog checked.
    Staging,
    /// The library's caches cut down against the staged catalog.
    Reworking,
    /// The files moved: set aside, put in place. From here it can't be stopped.
    Moving,
}

/// How far a running restore is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RestoreStatus {
    pub phase: RestorePhase,
    pub done: u64,
    pub total: u64,
    /// A stop was asked for and the thread has not yet noticed.
    pub cancelling: bool,
    /// It can still be stopped (no file has moved).
    pub can_cancel: bool,
}

/// How a restore task ended ([`Session::poll_restore`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RestoreEvent {
    /// Restored, and the library is open again.
    Done(RestoreDone),
    /// Stopped by the user before anything moved: the library is open again as it was.
    Cancelled,
    /// Not restored, and nothing moved: why. The library is open again as it was.
    Failed(String),
    /// Files were moving when it stopped (or the restored library does not open): why. The library is closed, and its record in
    /// the folder says how to finish the restore or roll it back (or undo it).
    Stopped { dir: PathBuf, why: String },
}

#[derive(Default)]
struct Shared {
    phase: AtomicU8,
    done: AtomicU64,
    total: AtomicU64,
}

impl Shared {
    fn phase(&self) -> RestorePhase {
        match self.phase.load(Ordering::Relaxed) {
            0 => RestorePhase::Staging,
            1 => RestorePhase::Reworking,
            _ => RestorePhase::Moving,
        }
    }
}

/// What the thread hands back: the lock if it still has one, and how it went.
pub(crate) type Ended = (Option<LibraryLock>, Result<RestoreDone, RestoreError>);

pub(crate) struct RestoreTask {
    dir: PathBuf,
    cancel: Arc<AtomicBool>,
    shared: Arc<Shared>,
    thread: Option<std::thread::JoinHandle<Ended>>,
    guard: TaskGuard,
}

impl RestoreTask {
    pub(crate) fn start(
        dir: PathBuf,
        backup: PathBuf,
        lock: Option<LibraryLock>,
        policy: CachePolicy,
        guard: TaskGuard,
        cancel: Arc<AtomicBool>,
    ) -> std::result::Result<RestoreTask, Box<(Option<LibraryLock>, String)>> {
        guard.set_unit(crate::activity::Unit::Bytes);
        let shared = Arc::new(Shared::default());
        let (sh, c) = (Arc::clone(&shared), Arc::clone(&cancel));
        let folder = dir.clone();
        // (the lock travels in a slot, so that a thread that can't be started gives it back)
        let slot = Arc::new(std::sync::Mutex::new(lock));
        let thread_slot = Arc::clone(&slot);
        let spawned = std::thread::Builder::new().name("restore".into()).spawn(move || {
            let lock = thread_slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
            let held = Arc::new(std::sync::Mutex::new(None));
            let kept = Arc::clone(&held);
            let worked = crate::guard::catch("a restore", || {
                let (lock, result) = work(&dir, &backup, lock, policy, &sh, &c);
                *kept.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = lock;
                result
            });
            let lock = held.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
            (lock, worked.unwrap_or_else(|why| Err(after_a_panic(sh.phase(), &dir, why))))
        });
        match spawned {
            Ok(thread) => Ok(RestoreTask { dir: folder, cancel, shared, thread: Some(thread), guard }),
            Err(e) => {
                Err(Box::new((slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take(), format!("could not start the restore: {e}"))))
            }
        }
    }

    pub(crate) fn dir(&self) -> &std::path::Path {
        &self.dir
    }

    pub(crate) fn status(&self) -> RestoreStatus {
        let phase = self.shared.phase();
        RestoreStatus {
            phase,
            done: self.shared.done.load(Ordering::Relaxed),
            total: self.shared.total.load(Ordering::Relaxed),
            cancelling: self.cancel.load(Ordering::Relaxed),
            can_cancel: phase != RestorePhase::Moving,
        }
    }

    pub(crate) fn cancel(&self) {
        if self.shared.phase() != RestorePhase::Moving {
            self.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Say how far it is in the activity stack (cheap: called every frame).
    pub(crate) fn report(&self) {
        let s = self.status();
        self.guard.progress(s.done, s.total);
        self.guard.set_cancellable(s.can_cancel);
        self.guard.detail(match s.phase {
            RestorePhase::Staging => "Copying the backup",
            RestorePhase::Reworking => "Checking what the library keeps",
            RestorePhase::Moving => "Moving the files into place",
        });
    }

    pub(crate) fn finished(&self) -> bool {
        self.thread.as_ref().is_none_or(|t| t.is_finished())
    }

    /// Wait for the thread and take what it hands back.
    pub(crate) fn end(mut self) -> Ended {
        match self.thread.take().map(std::thread::JoinHandle::join) {
            Some(Ok(ended)) => ended,
            _ => (None, Err(RestoreError::Refused("the restore stopped unexpectedly".into()))),
        }
    }
}

impl Drop for RestoreTask {
    /// A task let go of (the session is dropped) is stopped if it still can be, and waited for: files in the middle of a move
    /// are finished, not left.
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take() {
            if self.shared.phase() != RestorePhase::Moving {
                self.cancel.store(true, Ordering::Relaxed);
            }
            let _ = thread.join();
        }
    }
}

/// What a restore that panicked left: before the first file moves the library is as it was (and opens again); from there it
/// may be half moved, and the record in its folder says how to finish it or roll it back.
fn after_a_panic(phase: RestorePhase, dir: &std::path::Path, why: String) -> RestoreError {
    if phase == RestorePhase::Moving {
        RestoreError::Incomplete { journal: dir.join(lcc_catalog::restore_journal::JOURNAL_FILE), why }
    } else {
        RestoreError::Refused(format!("{why}. No file of the catalog was moved."))
    }
}

/// The restore, on its thread: stage, rework the caches, move. The lock goes in and, unless the restore stopped half way, comes back.
fn work(
    dir: &std::path::Path,
    backup: &std::path::Path,
    mut lock: Option<LibraryLock>,
    policy: CachePolicy,
    shared: &Shared,
    cancel: &AtomicBool,
) -> Ended {
    let report = |phase: CopyPhase, done: u64, total: u64| {
        // (the check of the copy is the end of staging: the bar stays full)
        let _ = phase;
        shared.done.store(done, Ordering::Relaxed);
        shared.total.store(total, Ordering::Relaxed);
    };
    let ctl = CopyControl { cancel: Some(cancel), progress: Some(&report) };
    let mut plan = match lcc_catalog::restore::plan_and_stage_lent(dir, backup, &mut lock, &ctl) {
        Ok(plan) => plan,
        Err(e) => return (lock, Err(e)),
    };
    shared.phase.store(1, Ordering::Relaxed);
    // (a drive that can't be locked opens the library unlocked, and restores it so: the plan shown says it)
    if plan.lock_unsupported() {
        plan.allow_unlocked();
    }
    if let Err(e) = plan.rework_caches(&crate::restore_caches::EngineCaches, &ReworkOptions { policy, library_next: None }) {
        return (plan.take_lock(), Err(e));
    }
    if cancel.load(Ordering::Relaxed) {
        return (plan.take_lock(), Err(RestoreError::Cancelled));
    }
    // from here the restore must finish
    shared.phase.store(2, Ordering::Relaxed);
    match lcc_catalog::restore_apply::apply_keeping_lock(&mut plan) {
        Ok(applied) => {
            let done = RestoreDone {
                caches_set_aside: plan.report().caches_set_aside,
                caches_not_restored: plan.report().caches_not_restored,
                notes: plan.report().notes.clone(),
                undoable: plan.restored().seq.is_some(),
                stamp: applied.stamp,
                targets: applied.targets,
                caches: plan.report().caches.clone(),
                rescan_photos: plan.report().rescan_photos,
            };
            (plan.take_lock(), Ok(done))
        }
        Err(e @ RestoreError::Incomplete { .. }) => (None, Err(e)),
        Err(e) => (plan.take_lock(), Err(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only a restore that was moving files can have left the library half restored.
    #[test]
    fn a_panic_before_the_moves_leaves_the_library_to_be_opened_again() {
        let dir = std::path::Path::new("/lib");
        for phase in [RestorePhase::Staging, RestorePhase::Reworking] {
            assert!(matches!(after_a_panic(phase, dir, "boom".into()), RestoreError::Refused(why) if why.contains("boom")), "{phase:?}");
        }
        assert!(matches!(after_a_panic(RestorePhase::Moving, dir, "boom".into()), RestoreError::Incomplete { .. }));
    }
}
