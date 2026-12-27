//! A catalog in memory that an internal error left half changed.
//!
//! An op applied to the catalog can fail half way (a batch whose rollback fails too) or panic. The records are then not
//! what any saved state, or any state the user made, would give: [`lcc_catalog::Catalog::is_suspect`]. Nothing of such a
//! catalog may reach the store, the log, the XMP sidecars next to the originals or the device-sync replica. What keeps it
//! from the store is in the catalog crate (the journal's four writers refuse it). What this module does is the rest:
//!
//! - the outermost command that finds the catalog suspect skips everything that writes (the automatic version, the
//!   sidecar auto-write, the save) and goes straight to the reopen ([`Session::run_command`]);
//! - a command that starts while it is suspect is refused, closing and opening another library apart;
//! - the library is opened again from what is on disk, once no command runs and no backup is being built, **not** through
//!   `close_library`, which would first write sidecars and the replica from memory;
//! - a second tear before the user has seen the first one leaves the library closed;
//! - the window is told through one value in the session ([`TornEnd`]), which it takes once a frame.

use serde_json::Value;

use crate::{EngineError, Result, Session};

/// How an error that came from a torn catalog stands, for code that decides on it (`errorData.state`). Part of the wire
/// contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TornState {
    /// The library was opened again from what is on disk. Recent changes may be lost, and Undo is cleared.
    Reopened,
    /// The catalog is not saved, and the library is opened again as soon as what is running (a command, a backup, a
    /// restore) has ended. No command runs until then.
    ReopenPending,
    /// The library is closed: a second tear came before the first was seen, or it could not be opened again.
    LeftClosed,
    /// The session holds no folder to open the library from again. The catalog is not saved, and no command runs.
    NotReopenable,
}

impl TornState {
    pub fn wire_name(self) -> &'static str {
        match self {
            Self::Reopened => "reopened",
            Self::ReopenPending => "reopenPending",
            Self::LeftClosed => "leftClosed",
            Self::NotReopenable => "notReopenable",
        }
    }
}

/// Why a library was left closed after a tear.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeftClosedWhy {
    /// The catalog tore again before the first reopen was seen (the dialog dismissed, or without a window the next command
    /// from outside): opening it a second time could repeat for ever.
    SecondTear,
    /// What is on disk could not be opened.
    ReopenFailed,
}

/// What an automatic reopen left, until the window has taken it ([`Session::take_torn_end`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TornEnd {
    /// The library is open again from what is on disk.
    Reopened,
    /// The library is closed.
    LeftClosed(LeftClosedWhy),
}

/// What the session keeps of tears.
#[derive(Debug, Default)]
pub(crate) struct Torn {
    /// What the last reopen left, for the window (taken once).
    end: Option<TornEnd>,
    /// The library was reopened and the user has not yet seen it: a tear now leaves it closed. Cleared by the dialog's
    /// dismissal, or, without a window, by the next command from outside; by opening any library.
    unseen: bool,
    /// A window will show the notice and say when it is dismissed ([`Session::set_torn_notice_by_window`]).
    window: bool,
    /// Why the library is closed, while it is closed because of a tear.
    closed: Option<LeftClosedWhy>,
}

impl Torn {
    /// A library was opened (any): what the last one's tears said no longer holds.
    pub(crate) fn library_opened(&mut self) {
        self.unseen = false;
        self.closed = None;
    }
}

/// The automatic sidecar writes not yet accounted for when a torn library is let go: they are owed to what was saved, and
/// are settled once that is open again ([`Session::settle_owed_sidecars`]).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub(crate) struct OwedSidecars {
    /// Photos whose sidecar is still to be written (queued, or waiting after a failed write), with the original each was
    /// for. No packet is kept: what was built from the torn catalog is never written.
    unwritten: Vec<(lcc_catalog::PhotoId, std::path::PathBuf)>,
    /// Writes that finished and were not yet taken in.
    finished: Vec<crate::sidecar_writer::Done>,
}

/// A background sidecar write that had not returned when its library was let go (a share that stopped answering). Its
/// writer is kept apart until the write ends. Until then no other write of that file's sidecar is made, since the older one
/// could land over a newer one; file operations and saves on request are refused, as while any write is stuck.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct StuckSidecar {
    writer: crate::sidecar_writer::Writer,
    /// The photo's file the write is for.
    original: std::path::PathBuf,
    /// The library's folder: what the write did is recorded in that library only.
    library: std::path::PathBuf,
}

/// The commands that run while the catalog is suspect: they change nothing of it.
const RUN_WHILE_TORN: &[&str] = &["catalog.info", "activity.cancel"];

impl Session {
    /// Whether the catalog in memory may be half changed ([`lcc_catalog::Catalog::is_suspect`]): until the library has been
    /// opened again, no command runs.
    pub fn is_torn(&self) -> bool {
        self.catalog.is_suspect()
    }

    /// A tear the window has not been told of yet: the catalog in memory is half changed, or what the reopen left was not taken.
    pub fn tear_waits(&self) -> bool {
        self.is_torn() || self.torn.end.is_some()
    }

    /// What the last reopen after a tear left, once: the window calls it each frame, tells the interface that the library
    /// under it was replaced (the pictures of records that are gone), and shows the dialog, or for a closed library the
    /// problem window.
    pub fn take_torn_end(&mut self) -> Option<TornEnd> {
        self.torn.end.take()
    }

    /// Why the library is closed, while it is closed because of a tear.
    pub fn torn_closed(&self) -> Option<LeftClosedWhy> {
        self.torn.closed
    }

    /// A window shows the notice of a reopen and calls [`Session::dismiss_torn_notice`] when it is dismissed. Without one
    /// (the command line, MCP, a headless host) the next command from outside counts as the user having seen it:
    /// commands cannot be told apart otherwise, since the app runs some by itself on timers through the same entry point.
    pub fn set_torn_notice_by_window(&mut self, on: bool) {
        self.torn.window = on;
    }

    /// The user dismissed the notice of a reopen: a tear from now on reopens the library again.
    pub fn dismiss_torn_notice(&mut self) {
        self.torn.unseen = false;
    }

    /// The notice of a reopen has not been dismissed.
    pub fn torn_notice_unseen(&self) -> bool {
        self.torn.unseen
    }

    /// A command from outside begins: without a window it is the user's next action.
    pub(crate) fn command_from_outside(&mut self) {
        if self.depth == 0 && !self.torn.window {
            self.torn.unseen = false;
        }
    }

    /// The refusal of a command that starts while the catalog is suspect (the reopen is waiting for a backup, or the
    /// session has no folder to open the library from again). Closing, quitting and opening another library are not
    /// commands of the engine: they go through [`Session::close_library`] and [`Session::open_library`].
    pub(crate) fn refuse_while_torn(&self, id: &str) -> Result<()> {
        if !self.catalog.is_suspect() || RUN_WHILE_TORN.contains(&id) {
            return Ok(());
        }
        Err(self.torn_error(self.pending_state(), &format!("`{id}` was not run")))
    }

    pub(crate) fn pending_state(&self) -> TornState {
        if self.reopenable() { TornState::ReopenPending } else { TornState::NotReopenable }
    }

    /// There is a folder to open the library from again.
    fn reopenable(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        return self.library.as_ref().is_some_and(|l| l.on_disk);
        #[cfg(target_arch = "wasm32")]
        false
    }

    /// The error of a command that met a torn catalog, saying `state` and, in words, what became of `what`.
    pub(crate) fn torn_error(&self, state: TornState, what: &str) -> EngineError {
        let said = match state {
            TornState::Reopened => {
                "the catalog in memory was left half changed by an internal error, so it was not saved. The library was opened again from what is on disk: recent changes may be lost, and Undo was cleared"
            }
            TornState::ReopenPending => {
                "the catalog in memory was left half changed by an internal error, so it is not saved. The library is opened again from what is on disk as soon as what is running has ended; no command runs until then"
            }
            TornState::LeftClosed => {
                "the catalog in memory was left half changed by an internal error, so it was not saved, and the library was closed. Open it again to go on"
            }
            TornState::NotReopenable => {
                "the catalog in memory was left half changed by an internal error, so it is not saved, and this catalog is not kept in a folder, so it can't be opened again. Nothing more can be saved: close it and open the library again"
            }
        };
        EngineError::LibraryTorn { state, msg: format!("{said} ({what})") }
    }

    /// The outermost command `id` ended and left the catalog suspect: nothing it did is saved, written beside the originals
    /// or sent to a device, and the library is opened again if it can be now. `result` is how the command itself ended; it
    /// is not returned, since a command whose records were then dropped did not succeed, but it is said.
    pub(crate) fn command_tore_the_catalog(&mut self, id: &str, result: &Result<Value>) -> EngineError {
        let how = match result {
            Ok(_) => "it reported success".to_string(),
            Err(e) => e.to_string(),
        };
        log::error!("library: command `{id}` left the catalog half changed ({how}); it is not saved");
        let state = self.reopen_torn_library().map_or_else(|| self.pending_state(), Self::state_of);
        self.torn_error(state, &format!("`{id}`: {how}"))
    }

    fn state_of(end: TornEnd) -> TornState {
        match end {
            TornEnd::Reopened => TornState::Reopened,
            TornEnd::LeftClosed(_) => TornState::LeftClosed,
        }
    }

    /// Open the library again from what is on disk if the catalog is suspect and that can be done now: no command is
    /// running, no backup is being built (it reads the store, which is sound; the reopen waits for it and no change can be
    /// saved meanwhile) and the library is in a folder. `None`: nothing was done.
    ///
    /// Built from the restore's parts (the stores forget what they hold, the lock is handed over, the library opens as it is
    /// in its folder), and not from `close_library`: that writes the queued sidecars and the device-sync replica from
    /// memory, and a checkpoint of the records. Queued sidecar writes are dropped and made again from the library as
    /// opened; the replica in memory is dropped (the one on disk is read again). (The ML store is still saved: it comes
    /// from pixels, keyed by photo id, and is harmless.)
    ///
    /// The window learns of it through [`Session::take_torn_end`]. A second tear before the first has been seen leaves
    /// the library closed instead.
    pub fn reopen_torn_library(&mut self) -> Option<TornEnd> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if !self.catalog.is_suspect() || self.depth != 0 || self.backup.is_some() || self.restore.is_some() {
                return None;
            }
            let dir = self.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.clone())?;
            let second = self.torn.unseen;
            let (lock, owed) = self.let_the_library_go(dir);
            let end = if second {
                // (the lock is let go with the library)
                drop(lock);
                self.leave_library_closed();
                TornEnd::LeftClosed(LeftClosedWhy::SecondTear)
            } else {
                match self.reopen_after_restore(lock) {
                    Ok(_) => TornEnd::Reopened,
                    Err(e) => {
                        log::error!("library: it could not be opened again after an internal error: {e}");
                        TornEnd::LeftClosed(LeftClosedWhy::ReopenFailed)
                    }
                }
            };
            match end {
                TornEnd::Reopened => {
                    self.torn.library_opened();
                    self.torn.unseen = true;
                    self.settle_owed_sidecars(owed);
                }
                TornEnd::LeftClosed(why) => {
                    // (the session is closed for this folder, as after a restore that did not leave it open)
                    self.restore_left_closed = true;
                    self.torn.closed = Some(why);
                }
            }
            self.torn.end = Some(end);
            Some(end)
        }
        #[cfg(target_arch = "wasm32")]
        None
    }

    /// Everything of the suspect catalog that must not be written is let go: queued sidecar writes, the queued log ops,
    /// the interaction, and the library's journal and stores. The library's lock is handed back for the reopen, with the
    /// sidecar writes it still owes.
    #[cfg(not(target_arch = "wasm32"))]
    fn let_the_library_go(&mut self, dir: std::path::PathBuf) -> (Option<lcc_catalog::lock::LibraryLock>, OwedSidecars) {
        let owed = self.drop_sidecar_writes();
        crate::device_sync::drop_replica(self);
        // (the presets are not the catalog's and are sound: a save on its way lands before the file is read again)
        let _ = self.flush_presets();
        self.pending_log.clear();
        self.interaction = None;
        // (an import that ran in it reads as interrupted at the next open: its run ends here, whether the reopen works or not)
        self.end_import_run();
        self.forget_library_files();
        let lock = self.take_library_lock();
        // (the journal's drop waits for a snapshot in flight, which holds a whole earlier state)
        self.library = None;
        self.restoring = Some(dir);
        self.restore_left_closed = false;
        self.restore_of_closed = false;
        (lock, owed)
    }

    /// The sidecar writes the library that was let go still owed, settled against the one just opened: a write that
    /// finished is recorded, so its file is not taken for another app's, and one not made is made again from the record
    /// as saved. A photo the saved library does not have at that path is left out.
    #[cfg(not(target_arch = "wasm32"))]
    fn settle_owed_sidecars(&mut self, owed: OwedSidecars) {
        let is_same = |s: &Session, id: lcc_catalog::PhotoId, original: &std::path::Path| {
            s.catalog
                .photo(id)
                .filter(|p| p.copy_of.is_none())
                .and_then(|p| crate::sidecar::file_path(p))
                .is_some_and(|f| std::path::Path::new(f) == original)
        };
        let finished: Vec<_> = owed.finished.into_iter().filter(|(id, original, _)| is_same(self, *id, original)).collect();
        self.take_in_sidecar_results(finished);
        if !self.xmp.auto_write {
            return;
        }
        let ids: std::collections::BTreeSet<_> =
            owed.unwritten.into_iter().filter(|(id, original)| is_same(self, *id, original)).map(|(id, _)| id).collect();
        self.auto_write_sidecars_of(ids.into_iter().collect());
    }

    /// Take in the stuck writes that have ended since: what each did is recorded, if the library it was made for is open,
    /// and the photo's sidecar is then written as that library has it now, over what the late write left.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn release_stuck_sidecars(&mut self) {
        if self.stuck_sidecars.is_empty() || self.catalog.is_suspect() {
            return;
        }
        let (ended, stuck): (Vec<_>, Vec<_>) = std::mem::take(&mut self.stuck_sidecars).into_iter().partition(|s| s.writer.pending() == 0);
        self.stuck_sidecars = stuck;
        for s in ended {
            if self.library.as_ref().is_none_or(|l| l.dir != s.library) {
                continue;
            }
            let finished = s.writer.take_done();
            let ids = finished.iter().map(|d| d.0).chain(self.unsaved_sidecars.iter().copied());
            let unwritten = ids.map(|id| (id, s.original.clone())).collect();
            self.settle_owed_sidecars(OwedSidecars { unwritten, finished });
        }
    }

    /// Whether a stuck write of the sidecar of the file at `original` is still to be taken in.
    #[cfg(not(target_arch = "wasm32"))]
    fn sidecar_is_stuck(&self, original: &str) -> bool {
        self.stuck_sidecars.iter().any(|s| s.original == std::path::Path::new(original))
    }

    /// The photos of `ids` whose sidecar may be written now. One with a stuck write of its file joins the writes waiting
    /// for a retry.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn hold_back_stuck_sidecars(&mut self, mut ids: Vec<lcc_catalog::PhotoId>) -> Vec<lcc_catalog::PhotoId> {
        if self.stuck_sidecars.is_empty() {
            return ids;
        }
        ids.retain(|&id| {
            let original = self.catalog.photo(id).filter(|p| p.copy_of.is_none()).and_then(|p| crate::sidecar::file_path(p));
            let held = original.is_some_and(|f| self.sidecar_is_stuck(f));
            if held {
                self.unsaved_sidecars.insert(id);
            }
            !held
        });
        ids
    }

    /// The folder of a stuck write, for the message that refuses what it would race.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn stuck_sidecar_folder(&self) -> Option<std::path::PathBuf> {
        self.stuck_sidecars.first().and_then(|s| s.original.parent()).map(std::path::Path::to_path_buf)
    }

    /// Stop the automatic sidecar writes of a library being let go: those that have not started are dropped, the one
    /// being made is waited for (briefly), and nothing is recorded in the catalog. Returns what is still owed, which a
    /// reopen settles and a close does not use.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn drop_sidecar_writes(&mut self) -> OwedSidecars {
        let mut owed = OwedSidecars::default();
        if let Some(w) = &self.sidecar_writer {
            owed.unwritten = w.take_queued();
            let stuck = if w.wait_idle(self.sidecar_flush_limit) { None } else { w.writing() };
            owed.finished = w.take_done();
            if let (Some(original), Some(library)) = (stuck, self.library.as_ref().map(|l| l.dir.clone())) {
                log::warn!("a sidecar write was still running when the library was let go; it finishes in the background");
                // (on a writer of its own, so that the writes of other files go out meanwhile)
                if let Some(writer) = self.sidecar_writer.take() {
                    self.stuck_sidecars.push(StuckSidecar { writer, original, library });
                    self.sidecar_writer = crate::sidecar_writer::Writer::start(self.activity.clone());
                }
            }
        }
        // (only the path is read of the suspect catalog, to know the photo again in the one opened next)
        for id in std::mem::take(&mut self.unsaved_sidecars) {
            if let Some(path) = self.catalog.photo(id).and_then(|p| crate::sidecar::file_path(p)) {
                owed.unwritten.push((id, std::path::PathBuf::from(path)));
            }
        }
        owed
    }

    /// `close_library` of a suspect catalog: it writes nothing of the catalog (no sidecars, no replica, no checkpoint) and
    /// lets the library go. What was appended to the log before the tear is whole and is made durable. What is not the
    /// catalog's (presets, the machine-learning store, the record of skipped photos) is saved as ever.
    pub(crate) fn close_torn_library(&mut self) -> Result<()> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.drop_sidecar_writes();
            crate::device_sync::drop_replica(self);
            self.ml.save_store_now();
            self.skips.save();
        }
        // the presets are not the catalog's and are sound: a save on its way lands, and the saver, which outlives this
        // library, must not trust in the next one what it knew of this one's file
        let _ = self.flush_presets();
        if let Some(saver) = self.presets_saver.as_ref() {
            saver.forget_hashes();
        }
        self.pending_log.clear();
        self.interaction = None;
        if let Some(lib) = self.library.as_mut()
            && let Err(e) = lib.flush_log()
        {
            log::error!("library: closing: the catalog log could not be flushed: {e}");
        }
        self.renew_library_identity();
        log::warn!("library: closed without saving: the catalog in memory was left half changed by an internal error");
        Ok(())
    }
}
