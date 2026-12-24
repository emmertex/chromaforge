//! The session's part of a restore in place: close the library and hand over its lock, and open it again with the lock in
//! hand. What happens between is the catalog crate's ([`lcc_catalog::restore`]); the two meet in the command, the
//! command-line subcommand and the problem window.
//!
//! The lock is handed over, not let go and taken again: the window in which another program could open the folder between
//! the plan and the moves stays closed through the reopen.

use lcc_catalog::FsStore;
use lcc_catalog::lock::LibraryLock;

use crate::library::LibraryStores;
use crate::{EngineError, Result, Session};

/// What a restore did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestoreDone {
    /// The restore's stamp: the name of its `before-restore <stamp>` folder.
    pub stamp: String,
    /// The paths of the library it changed.
    pub targets: usize,
    /// What became of each cache that was cut down or kept.
    pub caches: Vec<lcc_catalog::restore_caches::CacheChange>,
    /// How many photos will be searched for faces again (`None`: not known).
    pub rescan_photos: Option<u64>,
    /// The caches tied to photo ids were set aside whole rather than cut down: all of what they held is made again.
    pub caches_set_aside: bool,
    /// What of the backup's caches did not come back.
    pub caches_not_restored: lcc_catalog::restore::CachesNotRestored,
    /// What the plan could not do exactly, said plainly.
    pub notes: Vec<String>,
    /// The restore can be undone (not one of a backup that does not say where its catalog stood).
    pub undoable: bool,
}

/// Carry on a restore of the library in `dir` that stopped (its record is in the folder): the library must not be open.
pub fn finish_restore(dir: &std::path::Path) -> Result<lcc_catalog::restore_apply::Outcome> {
    let lock = LibraryLock::acquire(dir, &crate::library::program_name()).map_err(|e| EngineError::LibraryInUse(e.to_string()))?;
    let done = lcc_catalog::restore_apply::finish(dir, &lock).map_err(restore_error)?;
    // (not for one that was done already: photos may have been imported since, with values of their own; a restore that
    // stopped between its commit and this is caught up with as the library is next opened, see [`set_aside_left_behind`])
    if !done.already
        && let Some(note) = plugin_values_after_restore(dir, &done.stamp)
    {
        log::warn!("restore: {note}");
    }
    Ok(done)
}

/// [`set_aside_plugin_values`] for the library in `dir` as its restored files are now: run before it is opened, so that
/// a reopen that fails leaves no value of a discarded photo on a number that will be given out again. Nothing where the
/// folder doesn't say which catalog it holds or which numbers it has given out.
fn plugin_values_after_restore(dir: &std::path::Path, stamp: &str) -> Option<String> {
    let next = lcc_catalog::restore_apply::standing_of(dir).next_photo?;
    let library = lcc_catalog::library::CatalogSettings::load(dir).library_id?;
    set_aside_plugin_values(dir, stamp, &library, next)
}

/// The library in `dir` is what it was before the restore `stamp` again (undone, or rolled back): the plug-in values that
/// restore set aside, if it did, are the catalog's again. Nothing was set aside by a restore that was never committed.
fn plugin_values_after_undo(dir: &std::path::Path, stamp: &str) {
    if let Some(library) = lcc_catalog::library::CatalogSettings::load(dir).library_id {
        crate::cmd::plugins::bring_back_values(&library, stamp);
    }
}

/// As the library in `dir` is opened with `next` the first photo number it has not given out: a restore that was committed
/// and stopped before its plug-in values moved aside is caught up with. Only while no number has been given out since that
/// restore, so every value from `next` on belongs to no photo; moving them twice moves nothing.
pub(crate) fn set_aside_left_behind(dir: &std::path::Path, library: &str, next: u64) {
    use lcc_catalog::restore_journal::{Direction, JournalState};
    // (the state first: most libraries have no journal, and that is one look at the disk)
    if lcc_catalog::restore_journal::state(dir) != JournalState::Present(Direction::Committed) {
        return;
    }
    let journal = match lcc_catalog::restore_journal::read(dir) {
        Ok(Some(j)) => j,
        Ok(None) => return,
        Err(e) => {
            log::warn!("restore: the record of the last restore can't be read: {e}");
            return;
        }
    };
    if journal.restored.and_then(|r| r.next_photo).is_some_and(|restored| next <= restored)
        && let Some(note) = set_aside_plugin_values(dir, &journal.stamp, library, next)
    {
        log::warn!("restore: {note}");
    }
}

/// The plug-in values of the photo numbers from `next` on, which the restored catalog will give out again, move aside.
/// Not when the restore changed which catalog this is (another catalog's backup): its values are kept under its own id.
fn set_aside_plugin_values(dir: &std::path::Path, stamp: &str, library: &str, next: u64) -> Option<String> {
    let before = lcc_catalog::library::CatalogSettings::load(&lcc_catalog::restore_journal::aside_dir(dir, stamp)).library_id;
    if before.is_some_and(|id| id != library) {
        return None;
    }
    crate::cmd::plugins::set_aside_values(library, next, stamp)
}

/// Put back the library in `dir` the way it was before a restore that stopped: the library must not be open.
pub fn roll_back_restore(dir: &std::path::Path) -> Result<lcc_catalog::restore_apply::Outcome> {
    let lock = LibraryLock::acquire(dir, &crate::library::program_name()).map_err(|e| EngineError::LibraryInUse(e.to_string()))?;
    let done = lcc_catalog::restore_apply::roll_back(dir, &lock).map_err(restore_error)?;
    // (an undo that stopped and is finished this way has values to bring back; a restore that never committed has none)
    plugin_values_after_undo(dir, &done.stamp);
    Ok(done)
}

/// The restore an undo is of: the one named, else the newest of the folder.
fn undo_stamp(dir: &std::path::Path, stamp: Option<&str>) -> Result<String> {
    match stamp {
        Some(s) => Ok(s.to_string()),
        None => lcc_catalog::restore_apply::latest_restore(dir)
            .map_err(|e| EngineError::Other(format!("the library's folder can't be read: {e}")))?
            .ok_or_else(|| EngineError::Other("there is no restore of this library to undo".into())),
    }
}

fn restore_error(e: lcc_catalog::restore::RestoreError) -> EngineError {
    match e {
        lcc_catalog::restore::RestoreError::Cancelled => EngineError::Cancelled(e.to_string()),
        e => EngineError::Other(e.to_string()),
    }
}

impl Session {
    /// The folder of the library this session closed for a restore and has not reopened: while it is `Some`, no library is
    /// open and no command but the restore's own runs.
    pub fn restoring(&self) -> Option<&std::path::Path> {
        self.restoring.as_deref()
    }

    /// [`Session::restoring`] where nothing is restoring any more: the restore (or an undo) left the library half moved or
    /// unable to open. The interface offers what can be done about that folder; opening a library ends it.
    pub fn restore_stopped(&self) -> Option<&std::path::Path> {
        self.restoring.as_deref().filter(|_| self.restore_left_closed)
    }

    /// The user goes on without the library a restore left closed: the session is one with no library again.
    pub fn abandon_stopped_restore(&mut self) {
        if self.restore_stopped().is_some() {
            self.restoring = None;
            self.restore_left_closed = false;
            self.restore_of_closed = false;
        }
    }

    /// Empty the session of a library that was closed for a restore and did not open again. What was in memory would look
    /// editable, and nothing would save an edit of it.
    fn leave_library_closed(&mut self) {
        self.restore_left_closed = true;
        self.catalog = lcc_catalog::Catalog::new();
        self.catalog.revision = crate::library::next_load_revision();
        self.selection = Default::default();
        self.undo.clear();
        self.redo.clear();
        self.interaction = None;
        self.active_mask = None;
        self.active_spot = None;
        self.unsaved_sidecars.clear();
        self.refresh_view();
        self.library_generation = crate::LIBRARY_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// Step 4 of a restore: the library is saved and closed, the stores that hold what they learned about it forget it, and
    /// the lock is handed out (`None` where the library had none), for the plan to hold while its files are moved. The
    /// library's files are then closed to this process, so a rename of one works where a file cannot be renamed while
    /// something holds it open; the session holds no library until [`Session::reopen_after_restore`].
    ///
    /// Nothing is closed if the library cannot be saved (the error is [`EngineError::NotSaved`]) or a backup of it is being
    /// made. Everything the app keeps in memory about the library's files is flushed first (the close does it: sidecar
    /// writes, the embeddings, the skip record, the device-sync replica, the catalog and its presets), so that a roll back or a
    /// cancel loses no pending scan result; what a restore replaces is then set aside whole, and nothing flushed here lands
    /// in the restored files, because the stores that keep a file of their own forget it now ([`Session::forget_library_files`]).
    pub fn close_for_restore(&mut self) -> Result<Option<LibraryLock>> {
        self.close_for_restore_at().map(|(lock, _)| lock)
    }

    /// [`Session::close_for_restore`], and where the library stood once it was closed (its catalog's `seq` and the id counter, exactly):
    /// what an undo checks the library against.
    fn close_for_restore_at(&mut self) -> Result<(Option<LibraryLock>, lcc_catalog::restore_journal::Restored)> {
        let Some(lib) = self.library.as_ref() else { return Err(EngineError::Other("no library is open".into())) };
        if !lib.on_disk {
            return Err(EngineError::Other("the library is not kept in a folder, so it can't be restored in place".into()));
        }
        if self.backup_running() {
            return Err(EngineError::Other("a backup of the catalog is being made; the library can be restored when it is finished".into()));
        }
        let dir = lib.dir.clone();
        // (both counters are the live library's: the store's head record lags the log after a short session, so a rating or a
        // photo added since would not show in it)
        let _ = self.end_interaction();
        let live_next = self.catalog.next_photo_id();
        let live_seq = self.live_seq();
        self.close_library()?;
        let mut point = lcc_catalog::restore_apply::standing_of(&dir);
        point.seq = point.seq.max(live_seq);
        point.next_photo = Some(live_next);
        point.next_photo_exact = true;
        self.forget_library_files();
        let lock = self.take_library_lock();
        // (the journal, the files and the stores of the library are let go: its files are not open in this process)
        self.library = None;
        self.restoring = Some(dir);
        self.restore_left_closed = false;
        self.restore_of_closed = false;
        Ok((lock, point))
    }

    /// Undo the newest restore of the open library (or `stamp`'s): the library is closed, the restore's files are put back and the
    /// restored ones taken out of the way, and the library opens again. Refused, with the library open again as it was, when it
    /// has moved past the restore ([`lcc_catalog::restore_apply::undo_refusal`]) or a later restore was made.
    pub fn undo_restore(&mut self, stamp: Option<&str>) -> Result<lcc_catalog::restore_apply::Outcome> {
        let Some(dir) = self.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.clone()) else {
            return Err(EngineError::Other("no library is open in a folder".into()));
        };
        let stamp = undo_stamp(&dir, stamp)?;
        let (lock, point) = self.close_for_restore_at()?;
        let lock = match lock {
            Some(l) => l,
            None => LibraryLock::acquire(&dir, &crate::library::program_name()).map_err(|e| EngineError::LibraryInUse(e.to_string()))?,
        };
        match lcc_catalog::restore_apply::undo(&dir, &lock, &stamp, &point) {
            Ok(done) => {
                // (before the reopen, which may fail: the files are the old ones already)
                plugin_values_after_undo(&dir, &stamp);
                self.reopen_after_restore(Some(lock))
                    .map_err(|e| EngineError::Other(format!("The restore was undone, but the library can't be opened: {e}")))?;
                Ok(done)
            }
            Err(e @ lcc_catalog::restore::RestoreError::Incomplete { .. }) => {
                self.leave_library_closed();
                Err(restore_error(e))
            }
            Err(e) => {
                self.reopen_after_failed_restore(Some(lock));
                Err(restore_error(e))
            }
        }
    }

    /// Start restoring the open library from `backup` on a thread of its own: the library is closed here (saved, its stores let go
    /// of what they hold, its lock handed to the task) and opened again by [`Session::poll_restore`] once the task ends. Until
    /// then the session holds no library ([`Session::restoring`]) and refuses every command but the restore's own.
    pub fn start_restore(&mut self, backup: &std::path::Path, policy: lcc_catalog::restore_caches::CachePolicy) -> Result<()> {
        if self.restore.is_some() {
            return Err(EngineError::Other("a restore of the catalog is already being made".into()));
        }
        let Some(dir) = self.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.clone()) else {
            return Err(EngineError::Other("no library is open in a folder".into()));
        };
        let lock = self.close_for_restore()?;
        self.start_restore_task(dir, lock, backup, policy)
    }

    fn start_restore_task(
        &mut self,
        dir: std::path::PathBuf,
        lock: Option<LibraryLock>,
        backup: &std::path::Path,
        policy: lcc_catalog::restore_caches::CachePolicy,
    ) -> Result<()> {
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let guard = self.activity.start("restore", "Restoring the catalog", crate::activity::Cancel::Flag(cancel.clone()));
        match crate::restore_task::RestoreTask::start(dir, backup.to_path_buf(), lock, policy, guard, cancel) {
            Ok(task) => {
                self.restore = Some(task);
                Ok(())
            }
            Err(failed) => {
                let (lock, why) = *failed;
                self.reopen_after_failed_restore(lock);
                Err(EngineError::Other(why))
            }
        }
    }

    /// A restore is being made on its thread: the session holds no library.
    pub fn restore_running(&self) -> bool {
        self.restore.is_some()
    }

    /// How far the running restore is, if one is.
    pub fn restore_status(&self) -> Option<crate::restore_task::RestoreStatus> {
        self.restore.as_ref().map(crate::restore_task::RestoreTask::status)
    }

    /// Stop the running restore, if no file has moved yet (it can't be stopped after).
    pub fn cancel_restore(&self) {
        if let Some(t) = &self.restore {
            t.cancel();
        }
    }

    /// Once a frame: how the restore ended, if it has, with the library opened again where it can be.
    pub fn poll_restore(&mut self) -> Option<crate::restore_task::RestoreEvent> {
        use crate::restore_task::RestoreEvent;
        let task = self.restore.as_ref()?;
        task.report();
        if !task.finished() {
            return None;
        }
        let dir = task.dir().to_path_buf();
        let (lock, result) = self.restore.take()?.end();
        Some(match result {
            Ok(mut done) => {
                let values = plugin_values_after_restore(&dir, &done.stamp);
                match self.reopen_after_restore(lock) {
                    Ok(_) => {
                        self.record_restored(&dir, &done.stamp);
                        // (a catalog with no store yet says which numbers it has given out only once it is open)
                        done.notes.extend(
                            values.or_else(|| set_aside_plugin_values(&dir, &done.stamp, &self.plugin_library, self.catalog.next_photo_id())),
                        );
                        RestoreEvent::Done(done)
                    }
                    Err(e) => RestoreEvent::Stopped {
                        dir,
                        why: format!("The catalog was restored, but it can't be opened: {e}. The restore can be undone from the catalog's folder."),
                    },
                }
            }
            Err(e @ lcc_catalog::restore::RestoreError::Cancelled) => match self.reopen_after_failed_restore(lock) {
                true => RestoreEvent::Cancelled,
                false => RestoreEvent::Stopped { dir, why: format!("{e}, but the catalog can't be opened again.") },
            },
            Err(e @ lcc_catalog::restore::RestoreError::Incomplete { .. }) => {
                self.leave_library_closed();
                RestoreEvent::Stopped { dir, why: e.to_string() }
            }
            Err(e) => match self.reopen_after_failed_restore(lock) {
                true => RestoreEvent::Failed(e.to_string()),
                false => RestoreEvent::Stopped { dir, why: format!("{e} The catalog can't be opened again either.") },
            },
        })
    }

    /// The stores that keep a file of their own in the library's folder let go of what they hold. They were saved by the close
    /// just before, and a save after this is a no-op (a store with no path writes nowhere); a later `library_changed` of
    /// theirs, at the reopen, finds nothing to write, where without this it would write the old library's state over the
    /// restored files (`Scanned::reset` skips a reload on an unchanged path, and `Prototypes::save` deletes its file when
    /// its set is empty).
    fn forget_library_files(&mut self) {
        self.faces.library_changed();
        self.ml.library_changed();
        self.skips.library_changed();
        // (the Immich sync's bases are cached under the file's path, which a restore leaves the same)
        self.remote.sync.clear();
        // (so are these, under the folder's path: kept, the next change would write the old ones over the restored files, and
        // the next device sync would compare the restored catalog with the replica of the one replaced and send the
        // differences to other devices as new edits. The close saved them.)
        crate::focus_scan::let_go(self);
        self.people = Default::default();
        self.concepts = Default::default();
        self.device_sync.lib = None;
    }

    /// Restore the open library in place from `backup`, the whole of it: close (step 4), plan and stage, apply, open again with
    /// the lock in hand. Nothing is asked: the caller has shown the user what a restore does and has their word (the command's
    /// `confirm`). A plan that is refused or cancelled opens the library again as it was, with its lock; a restore that stopped
    /// half way leaves the library closed and its record in the folder (`restore.journal`), to be finished or rolled back.
    /// `ctl` stops the staging, and says how far it has got.
    pub fn restore_library(&mut self, backup: &std::path::Path, ctl: &lcc_catalog::upgrade_backup::CopyControl) -> Result<RestoreDone> {
        self.restore_library_with(backup, ctl, lcc_catalog::restore_caches::CachePolicy::Auto)
    }

    /// [`Session::restore_library`] with the user's choice about the library's caches: cut down to what the restored catalog backs
    /// (the default; not for another library's backup), or all set aside.
    pub fn restore_library_with(
        &mut self,
        backup: &std::path::Path,
        ctl: &lcc_catalog::upgrade_backup::CopyControl,
        policy: lcc_catalog::restore_caches::CachePolicy,
    ) -> Result<RestoreDone> {
        let Some(dir) = self.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.clone()) else {
            return Err(EngineError::Other("no library is open in a folder".into()));
        };
        let lock = self.close_for_restore()?;
        self.restore_closed_folder(dir, lock, backup, ctl, policy)
    }

    /// Restore a library that is not open in this session, one that will not open among them, and open it. No library may
    /// be open: the caller has shown the plan and has the user's word.
    pub fn restore_closed(
        &mut self,
        dir: &std::path::Path,
        backup: &std::path::Path,
        ctl: &lcc_catalog::upgrade_backup::CopyControl,
        policy: lcc_catalog::restore_caches::CachePolicy,
    ) -> Result<RestoreDone> {
        let lock = self.claim_closed(dir)?;
        self.restore_closed_folder(dir.to_path_buf(), lock, backup, ctl, policy)
    }

    /// [`Session::restore_closed`] on a thread of its own, as [`Session::start_restore`].
    pub fn start_restore_closed(
        &mut self,
        dir: &std::path::Path,
        backup: &std::path::Path,
        policy: lcc_catalog::restore_caches::CachePolicy,
    ) -> Result<()> {
        let lock = self.claim_closed(dir)?;
        self.start_restore_task(dir.to_path_buf(), lock, backup, policy)
    }

    /// Take a library that is not open in this session for a restore or an undo: its lock, with the session saying it is
    /// closed for that folder.
    fn claim_closed(&mut self, dir: &std::path::Path) -> Result<Option<LibraryLock>> {
        if self.library.is_some() || self.restore.is_some() {
            return Err(EngineError::Other("close the open catalog first: a restore of another one can't be made beside it".into()));
        }
        let holds = |name: &str| dir.join(name).is_file();
        if !(holds(lcc_catalog::library_files::DB_FILE) || crate::library::is_library(dir)) {
            return Err(EngineError::Other(format!("{} is not a catalog's folder", dir.display())));
        }
        lcc_catalog::restore_apply::guard(dir)?;
        let lock = LibraryLock::acquire(dir, &crate::library::program_name()).map_err(|e| EngineError::LibraryInUse(e.to_string()))?;
        self.forget_library_files();
        self.restoring = Some(dir.to_path_buf());
        self.restore_left_closed = false;
        self.restore_of_closed = true;
        Ok(Some(lock))
    }

    /// Let go of a library claimed by [`Session::claim_closed`] that nothing was done to: the session holds none, as before.
    fn release_claim(&mut self) {
        self.restoring = None;
        self.restore_of_closed = false;
    }

    /// Undo the newest restore (or `stamp`'s) of a library that is not open, and open it. Refused, with nothing moved, when
    /// the library has moved past the restore or where it stands can't be read.
    pub fn undo_closed(&mut self, dir: &std::path::Path, stamp: Option<&str>) -> Result<lcc_catalog::restore_apply::Outcome> {
        let stamp = undo_stamp(dir, stamp)?;
        let Some(lock) = self.claim_closed(dir)? else { return Err(EngineError::Other("the library's lock was not taken".into())) };
        let point = lcc_catalog::restore_apply::standing_of(dir);
        match lcc_catalog::restore_apply::undo(dir, &lock, &stamp, &point) {
            Ok(done) => {
                // (before the reopen, which may fail: the files are the old ones already)
                plugin_values_after_undo(dir, &stamp);
                self.reopen_after_restore(Some(lock))
                    .map_err(|e| EngineError::Other(format!("The restore was undone, but the library can't be opened: {e}")))?;
                Ok(done)
            }
            Err(e @ lcc_catalog::restore::RestoreError::Incomplete { .. }) => {
                self.leave_library_closed();
                Err(restore_error(e))
            }
            Err(e) => {
                self.release_claim();
                Err(restore_error(e))
            }
        }
    }

    fn restore_closed_folder(
        &mut self,
        dir: std::path::PathBuf,
        mut lock: Option<LibraryLock>,
        backup: &std::path::Path,
        ctl: &lcc_catalog::upgrade_backup::CopyControl,
        policy: lcc_catalog::restore_caches::CachePolicy,
    ) -> Result<RestoreDone> {
        use lcc_catalog::restore::{RestoreError, plan_and_stage_lent};
        let mut plan = match plan_and_stage_lent(&dir, backup, &mut lock, ctl) {
            Ok(plan) => plan,
            Err(e) => {
                self.reopen_after_failed_restore(lock);
                return Err(restore_error(e));
            }
        };
        // (a drive that can't be locked opens the library unlocked, and restores it so: the plan shown says it)
        if plan.lock_unsupported() {
            plan.allow_unlocked();
        }
        // (the library is closed and flushed: its caches are what they will be)
        if let Err(e) =
            plan.rework_caches(&crate::restore_caches::EngineCaches, &lcc_catalog::restore_caches::ReworkOptions { policy, library_next: None })
        {
            let lock = plan.take_lock();
            drop(plan);
            self.reopen_after_failed_restore(lock);
            return Err(restore_error(e));
        }
        let applied = match lcc_catalog::restore_apply::apply_keeping_lock(&mut plan) {
            Ok(applied) => applied,
            Err(e @ RestoreError::Incomplete { .. }) => {
                // the library is half moved: it stays closed, and the record in its folder says how to finish or roll back
                drop(plan);
                self.leave_library_closed();
                return Err(restore_error(e));
            }
            Err(e) => {
                let lock = plan.take_lock();
                drop(plan);
                self.reopen_after_failed_restore(lock);
                return Err(restore_error(e));
            }
        };
        let lock = plan.take_lock();
        let (caches, rescan_photos) = (plan.report().caches.clone(), plan.report().rescan_photos);
        let (caches_set_aside, undoable) = (plan.report().caches_set_aside, plan.restored().seq.is_some());
        let (caches_not_restored, mut notes) = (plan.report().caches_not_restored, plan.report().notes.clone());
        drop(plan);
        let values = plugin_values_after_restore(&dir, &applied.stamp);
        self.reopen_after_restore(lock).map_err(|e| {
            EngineError::Other(format!("The library was restored, but it can't be opened: {e}. The restore can be undone from the folder's record."))
        })?;
        self.record_restored(&dir, &applied.stamp);
        // (a catalog with no store yet says which numbers it has given out only once it is open)
        notes.extend(values.or_else(|| set_aside_plugin_values(&dir, &applied.stamp, &self.plugin_library, self.catalog.next_photo_id())));
        Ok(RestoreDone {
            stamp: applied.stamp,
            targets: applied.targets,
            caches,
            rescan_photos,
            caches_set_aside,
            caches_not_restored,
            notes,
            undoable,
        })
    }

    /// Say in the restore's record where the library stands now that it has been opened.
    fn record_restored(&self, dir: &std::path::Path, stamp: &str) {
        let Some(seq) = self.live_seq() else { return };
        if let Err(e) = lcc_catalog::restore_apply::record_standing(dir, stamp, seq, self.catalog.next_photo_id()) {
            // (an undo is then checked against where the backup stood, which refuses more, never less)
            log::warn!("restore: {e}");
        }
    }

    /// The library opens again as it was after a restore that did not happen; `false` if it can't, and it stays closed
    /// ([`Session::restore_stopped`]).
    fn reopen_after_failed_restore(&mut self, lock: Option<LibraryLock>) -> bool {
        // (a library that was not open is left as it was: opening it now could make or upgrade a catalog)
        if self.restore_of_closed {
            drop(lock);
            self.release_claim();
            return true;
        }
        match self.reopen_after_restore(lock) {
            Ok(_) => true,
            Err(e) => {
                log::error!("restore: the library could not be opened again after a restore that did not happen: {e}");
                false
            }
        }
    }

    /// Open the library again after [`Session::close_for_restore`] with the lock the restore handed back (the restore was
    /// applied, cancelled, or finished by hand): the library opens as it is in its folder now, a plain open that finds
    /// the restored files. An unfinished restore is refused, whatever the lock. If it fails the library stays closed (and
    /// the lock is let go with it); the restored files are where the restore left them, and the problem window offers
    /// Undo.
    pub fn reopen_after_restore(&mut self, lock: Option<LibraryLock>) -> Result<&lcc_catalog::LoadReport> {
        let Some(dir) = self.restoring.clone() else {
            return Err(EngineError::Other("the library was not closed for a restore".into()));
        };
        if let Err(e) = self.open_restored(dir, lock) {
            // (the session still says it is closed for this folder: opening a library ends that)
            self.leave_library_closed();
            return Err(e);
        }
        self.loaded_report()
    }

    fn open_restored(&mut self, dir: std::path::PathBuf, mut lock: Option<LibraryLock>) -> Result<()> {
        lcc_catalog::restore_apply::guard(&dir)?;
        // (a folder that is gone, a drive taken out: opening would make an empty catalog in its place)
        if !dir.is_dir() {
            return Err(EngineError::Other(format!("can't open catalog {}: the folder is not there", dir.display())));
        }
        let open = || FsStore::open(&dir).map_err(|e| EngineError::Other(format!("can't open catalog {}: {e}", dir.display())));
        let stores = LibraryStores { catalog: Box::new(open()?), files: Box::new(open()?), on_disk: true, dir: dir.clone() };
        self.open_stores(stores, false, &mut lock, None)
    }
}
