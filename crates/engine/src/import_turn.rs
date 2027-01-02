//! One owner-thread turn of an import: a chunk of it is applied and saved with one checkpoint, so that it is wholly in the
//! library or not at all.
//!
//! The steps of a turn, in order, and what each does when it fails:
//!
//! 1. **Ready** ([`Session::chunk_turn`]). Wait (a typed [`Wait`], not a failure) while a backup, an interaction or a command
//!    other than the import's own runs. Then the sidecar writes are settled and the queued changes saved, and nothing may be
//!    queued (a queued op would be counted by the checkpoint and then replayed from the log) and the catalog must be whole. A
//!    failure here is [`Refusal::NotReady`] with the [`FailKind`] told by the error's kind: nothing of the chunk was done.
//! 2. **Bind**: the caller's closure makes the op from the live records. It cannot change them.
//! 3. **Apply** ([`Session::commit_unrecorded_chunk`]): everything `Session::commit` does around an op except what is said
//!    below, and the chunk is never queued for the log. An error before the turn notes the op as applied, with the catalog whole,
//!    is [`Refusal::Rejected`]: the records are as they were (the revision, the caches and the id counters may have moved on).
//! 4. **Checkpoint**: one synchronous, whole checkpoint of the catalog with the chunk counted as one unlogged change. The chunk is
//!    durable if and only if the journal's counters say so ([`Journal::seq`] one past where it was, nothing lost), never by
//!    the `Result`: a checkpoint can return an error after its store commit landed, and a store that has the chunk is the
//!    truth. A chunk applied and not durable is counted as a lost change ([`Journal::note_unsaved`]): the rescue snapshot that
//!    every save already makes after a lost change then writes the chunk and its journal rows together, and nothing else can
//!    write a part of it (an append is refused while a change is lost, so an edit made meanwhile waits for the same snapshot;
//!    a close and a backup write the whole catalog). [`TurnOutcome::NotDurable`].
//! 5. **Follow-ups** ([`Session::follow_ups_for_photos`]): the background analyses of the photos of the chunk's rows, after the
//!    checkpoint, so that what they queue is never in it. A crash loses them, and a later run starts them again
//!    ([`Session::follow_ups_for_import`]).
//!
//! **A panic anywhere in the turn ends in one of the outcomes**, by where it happened: the catalog is not whole ([`TurnOutcome::Torn`],
//! which hands over to the reopen of [`crate::torn`]); the chunk is applied and the counters do not say it is saved
//! ([`TurnOutcome::NotDurable`]); or nothing of the chunk was applied ([`Refusal::NotReady`]).
//!
//! **The ending of an import** (`Complete`, `Forgotten`, `ImportDrop`) is applied alone ([`Session::terminal_turn`]) and when it
//! is not durable **no status is written**: those ops have already dropped the before-images from memory, and a `Failed` saved
//! over them would leave an import that can no longer be taken back. The record stays as applied, the rescue snapshot saves it,
//! and only the outcome says it failed.
//!
//! **What `import_active` is.** [`Session::begin_import_run`] gives the one [`ImportRun`] that may be live. While it lives, a
//! restore, a library switch, a second import and every other command that replaces the library or its catalog are refused
//! ([`Refused`]); closing the library or quitting is not, and ends the run between two turns (the next turn is refused as
//! [`Refusal::NotRunning`]). It is held by a guard: it ends when the run is dropped, whichever way that happens, and when the
//! library is closed, another one is opened, or a torn one is let go, a reopen included.

use std::collections::BTreeSet;
use std::sync::{Arc, Weak};

use lcc_catalog::imports::{FailKind, ImportId, ImportStatus};
use lcc_catalog::{Catalog, CatalogError, Op, PhotoId};

use crate::torn::TornEnd;
use crate::{EngineError, Result, Session, guard};

/// What a turn waits for. Not a failure: the caller tries again at the next frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    /// A backup of the catalog is being made.
    Backup,
    /// An edit is in progress (a drag): the catalog holds an uncommitted preview value.
    Interaction,
    /// A command other than the import's own runs.
    OtherCommand,
}

/// Where a turn is called from, which says which commands are "the import's own".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnHost {
    /// The frame loop: no command runs.
    Frame,
    /// Inside the command that is the import (the command line and MCP, where the import is itself a command).
    OwnCommand,
    /// Inside the command that is the import, itself run by other commands (a played action): this many run in all.
    Nested(u32),
}

impl TurnHost {
    fn depth(self) -> u32 {
        match self {
            TurnHost::Frame => 0,
            TurnHost::OwnCommand => 1,
            TurnHost::Nested(depth) => depth,
        }
    }
}

/// Why nothing was applied (a), the records as they were.
#[derive(Debug, PartialEq)]
pub enum Refusal {
    /// The import is not running in this library any more: the library was closed, opened again or let go after a tear, or it
    /// is not kept in a folder, or the run ended.
    NotRunning,
    /// What comes before the chunk could not be done: the queued changes could not be saved, sidecar writes are stuck, or
    /// something else went wrong. Nothing was applied.
    NotReady(FailKind),
    /// The op handed to a terminal turn is not `ImportStatus(Complete | Forgotten)` or `ImportDrop`.
    NotAnEnding,
    /// The catalog refused the op (or the closure that made it did): the records are as they were.
    Rejected(CatalogError),
}

/// What a catalog left half changed hands over to ([`crate::torn`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Torn {
    /// The chunk (or ending) was durable before the catalog tore, in the follow-ups after it: the store has it.
    pub landed: bool,
    /// The library was opened again from what is on disk, now, and the import reads as interrupted. `None`: it is opened again
    /// when the command that runs ends, or at the next frame, or when the backup that runs ends.
    pub reopened: Option<TornEnd>,
}

/// How a turn ended. Every case must be handled: they say what is true of the library.
#[derive(Debug, PartialEq)]
#[must_use = "a turn that did not land leaves the library in a state the caller has to act on"]
pub enum TurnOutcome {
    /// The chunk is in the store, with its journal rows.
    Landed,
    /// A logged status was applied and queued for the log: the next save writes it.
    Queued,
    /// Nothing was done: try again at the next frame.
    Wait(Wait),
    /// (a) Nothing was applied.
    Refused(Refusal),
    /// (b) Applied, and the store may not have it: counted as a lost change, which the next save writes whole. The import ends
    /// `Failed(kind)`.
    NotDurable(FailKind),
    /// (c) The catalog is not whole.
    Torn(Torn),
}

/// What a command was refused for while an import runs ([`Session::refuse_while_importing`]); in the message only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    Restore,
    LibrarySwitch,
    SecondImport,
}

impl Refused {
    fn text(self) -> &'static str {
        match self {
            Refused::Restore => lcc_brand::msgid("a catalog can't be restored"),
            Refused::LibrarySwitch => lcc_brand::msgid("another catalog can't be opened"),
            Refused::SecondImport => lcc_brand::msgid("another import can't be started"),
        }
    }
}

/// What an [`ImportRun`] shares with the session: its identity. The session holds it weakly, so the run ends when it is dropped.
#[derive(Debug)]
pub struct RunToken;

/// The one import (or start over) that runs in this session. Held by whoever drives it; every turn takes it, so that a turn of
/// a run that has ended (the library was opened again under it) is refused. Dropping it ends the run.
#[derive(Debug)]
pub struct ImportRun {
    token: Arc<RunToken>,
}

impl ImportRun {
    /// Whether this run is still the session's: closing the library it began in, or opening one, ends it.
    pub fn is_current(&self, s: &Session) -> bool {
        Weak::ptr_eq(&s.import_run, &Arc::downgrade(&self.token))
    }
}

/// Where a turn stands, for the classification of a panic (read after the unwind).
#[derive(Default)]
struct Progress {
    /// The chunk or ending is in the catalog.
    applied: bool,
    /// `seq + lost` of the journal before the checkpoint, once it began.
    before: Option<u64>,
    /// Durable by the journal's counters.
    landed: bool,
}

/// Worked out from the error's kind, never from its text.
pub fn fail_kind_of(e: &EngineError) -> FailKind {
    match e {
        EngineError::Catalog(e) => fail_kind_of_catalog(e),
        EngineError::DiskFull(_) => FailKind::DiskFull,
        EngineError::NotSaved(_) => FailKind::LogWriteFailed,
        _ => FailKind::Internal,
    }
}

fn fail_kind_of_catalog(e: &CatalogError) -> FailKind {
    match e {
        CatalogError::StorageFull(_) => FailKind::DiskFull,
        CatalogError::Io(_) => FailKind::LogWriteFailed,
        _ => FailKind::Internal,
    }
}

/// A fault point of the turn, as an engine error of the kind its action says.
#[cfg(any(test, feature = "test-support"))]
fn fault_step(point: &'static str) -> Result<()> {
    lcc_catalog::fault::io(point)
        .map_err(|e| if lcc_catalog::is_drive_full(e.kind()) { EngineError::DiskFull(e.to_string()) } else { EngineError::NotSaved(e.to_string()) })
}

/// A fault point in a step that returns an engine error. Only with the `test-support` feature.
macro_rules! point {
    ($name:literal) => {
        #[cfg(any(test, feature = "test-support"))]
        fault_step($name)?;
    };
}

impl Session {
    /// The host for a run that the command that is running now drives.
    pub(crate) fn command_host(&self) -> TurnHost {
        if self.depth > 1 { TurnHost::Nested(self.depth) } else { TurnHost::OwnCommand }
    }

    /// Whether an import or a start over holds the library ([`ImportRun`]): in memory only.
    pub fn import_active(&self) -> bool {
        self.import_run.strong_count() > 0
    }

    /// Begin a run. Refused while another runs, and unless the library is kept in a folder (an in-memory or browser session
    /// saves the catalog as one file and cannot reopen).
    pub fn begin_import_run(&mut self) -> Result<ImportRun> {
        self.refuse_while_importing(Refused::SecondImport)?;
        if self.catalog_dir().is_none() {
            return Err(EngineError::Other("an import needs a catalog kept in a folder".into()));
        }
        let token = Arc::new(RunToken);
        self.import_run = Arc::downgrade(&token);
        Ok(ImportRun { token })
    }

    /// The run, if any, ends now (its guard may still be held: its next turn is refused).
    pub(crate) fn end_import_run(&mut self) {
        self.import_run = Weak::new();
    }

    /// `Err` while an import runs: the one check that every command that replaces the library or its catalog makes
    /// (`open_library`, `open_library_in`, and the restore in all its forms: `close_for_restore`, `claim_closed`,
    /// `catalog.restoreFinish` and `catalog.restoreRollback`) and that a second import makes (`begin_import_run`,
    /// `LightroomJob::new`, which the eager Lightroom import, the app's and Capture One's begin with, `commit_prepared`, and
    /// `catalog.import`). A window asks it before it closes anything: [`Session::library_change_refusal`].
    pub(crate) fn refuse_while_importing(&self, what: Refused) -> Result<()> {
        if self.import_active() {
            let what = crate::said::message(what.text(), &[]);
            return Err(EngineError::Other(crate::said::message(
                lcc_brand::msgid("an import is running, so {what}; wait for it to end or stop it"),
                &[("what", &what)],
            )));
        }
        Ok(())
    }

    // ---- step 1

    /// Whether a backup, an interaction or another command holds the library.
    pub(crate) fn turn_waits(&self, host: TurnHost) -> Option<Wait> {
        if self.backup_running() {
            Some(Wait::Backup)
        } else if self.interaction.is_some() {
            Some(Wait::Interaction)
        } else if self.depth > host.depth() {
            Some(Wait::OtherCommand)
        } else {
            None
        }
    }

    /// Step 1: wait, or make sure that everything before the chunk is saved and nothing is queued.
    fn turn_ready(&mut self, run: &ImportRun, host: TurnHost) -> std::result::Result<(), TurnOutcome> {
        if !run.is_current(self) || self.catalog_dir().is_none() {
            return Err(TurnOutcome::Refused(Refusal::NotRunning));
        }
        if self.catalog.is_suspect() {
            return Err(self.handed_to_reopen(false));
        }
        if let Some(w) = self.turn_waits(host) {
            return Err(TurnOutcome::Wait(w));
        }
        let ready = self.ready_to_apply();
        if let Err(e) = ready {
            if let EngineError::LibraryTorn { .. } = e {
                return Err(self.handed_to_reopen(false));
            }
            log::error!("import: the changes before the chunk could not be saved: {e}");
            return Err(TurnOutcome::Refused(Refusal::NotReady(fail_kind_of(&e))));
        }
        if self.catalog.is_suspect() {
            return Err(self.handed_to_reopen(false));
        }
        if !self.pending_log.is_empty() {
            // (a queued op would be counted by the checkpoint and replayed again from the log)
            log::error!("import: {} change(s) are still queued after a save", self.pending_log.len());
            return Err(TurnOutcome::Refused(Refusal::NotReady(FailKind::Internal)));
        }
        Ok(())
    }

    pub(crate) fn ready_to_apply(&mut self) -> Result<()> {
        point!("turn.before-persist");
        // (an import writes no sidecar, so a write set aside at a tear doesn't keep the import from going on)
        self.settle_queued_sidecar_writes()?;
        self.persist()?;
        point!("turn.persisted");
        Ok(())
    }

    // ---- step 3

    /// Apply the chunk's op (step 3): what [`Session::commit`] and `apply_through` do around an op, **except**
    ///
    /// - queueing it in `pending_log`: its own checkpoint saves it, and a log record of it would be replayed a second time;
    /// - the undo step: an import is not undone, and a chunk's inverse (`Catalog::apply` returns one) is dropped;
    /// - the follow-ups at the end of `commit` ([`Session::follow_ups_of`]): they queue ops, which the
    ///   checkpoint would include and the log replay again. They are step 5 ([`Session::follow_ups_for_photos`]).
    /// - `commits`, which counts undo steps (a chunk is none), `trim_undo` (nothing is pushed) and the end of a run's hold on
    ///   the history (the chunk is not an edit made between a run's steps; when it touches records that were there the history
    ///   is cleared, which ends any folding).
    ///
    /// and with this added: `applied` is set the moment the catalog has taken the op, before any cache is
    /// refreshed, so that whatever fails after that is told from a refusal; and undo is cleared when the op touches photos,
    /// albums, stacks or folder labels that were there (an older undo step would put back a state without what the chunk did to them: undoing
    /// an older `SetAlbumPhotos` would drop the members the import appended), or an undo step is at odds with what it adds
    /// ([`at_odds`]); redo is drained, as `commit` does.
    pub(crate) fn commit_unrecorded_chunk(&mut self, op: Op, applied: &mut bool) -> Result<()> {
        // (`Catalog::apply` refuses an op that ends an import inside a batch: the chunk's batch cannot carry one)
        let mut op = self.with_vignetting_maps(op);
        self.mark_batch(&mut op);
        let clears_undo = touches_existing(&op, &mut BTreeSet::new(), &mut BTreeSet::new(), 0) || self.undo.iter().any(|step| at_odds(&step.op, &op));
        // (a chunk that updates or takes back records waits for the queued writes, as any file change does, but not for
        // one set aside at a tear: an import writes no sidecar, and that write's photo gets its sidecar written again
        // from the library when it ends)
        if crate::op_moves_files(&op) {
            self.settle_queued_sidecar_writes()?;
        }
        let seen = self.before_apply(&op, false)?;
        point!("turn.before-apply");
        // (a new edit: one that would make a smart album include itself is refused, as for any other)
        let _inverse = self.catalog.apply_new(op)?;
        *applied = true;
        // (at once: whatever fails from here on, the chunk is in the catalog and will be saved, and a step from before it
        // must not outlive it)
        if clears_undo {
            self.clear_undo_for_import();
        }
        for mut dropped in self.redo.drain(..) {
            self.pending_sidecar_repairs.append(&mut dropped.retry_sidecars);
        }
        point!("turn.applied");
        self.after_apply(seen);
        point!("turn.caches");
        // (what the view shows follows the catalog's changes by itself; a photo the chunk removed leaves the selection)
        self.drop_gone_from_selection();
        self.reconcile_view();
        Ok(())
    }

    /// Forget the undo history, as opening a library does: the sidecar repairs it owed stay owed.
    fn clear_undo_for_import(&mut self) {
        let undone = std::mem::take(&mut self.undo);
        for mut e in undone {
            self.undo_dropped = self.undo_dropped.wrapping_add(1);
            self.pending_sidecar_repairs.append(&mut e.retry_sidecars);
        }
    }

    // ---- the turns

    /// One turn for a chunk: ready, bind, apply, checkpoint, follow-ups. `bind` makes the op from the live records (the
    /// `Op::Batch [ImportChunk, ..rows' ops]`; it may refuse). Call it again at the next frame after [`TurnOutcome::Wait`].
    pub fn chunk_turn(
        &mut self,
        run: &ImportRun,
        host: TurnHost,
        bind: impl FnOnce(&Catalog) -> std::result::Result<Op, CatalogError>,
    ) -> TurnOutcome {
        let mut progress = Progress::default();
        let outcome = guard::catch("import turn", || self.chunk_turn_inner(run, host, bind, &mut progress));
        match outcome {
            Ok(o) => o,
            Err(_panic) => self.after_panic(&progress),
        }
    }

    fn chunk_turn_inner(
        &mut self,
        run: &ImportRun,
        host: TurnHost,
        bind: impl FnOnce(&Catalog) -> std::result::Result<Op, CatalogError>,
        progress: &mut Progress,
    ) -> TurnOutcome {
        if let Err(o) = self.turn_ready(run, host) {
            return o;
        }
        let op = match bind(&self.catalog) {
            Ok(op) => op,
            Err(e) => return TurnOutcome::Refused(Refusal::Rejected(e)),
        };
        let photos = chunk_photos(&op);
        // diagnostics: a turn that did something (one that waits comes back every frame)
        let step = [("photos", lcc_diag::Val::U64(photos.len() as u64))];
        let span = lcc_diag::span(lcc_diag::Subsystem::Commit, "import_turn", lcc_diag::Class::Top, &step);
        let outcome = self.land_chunk(op, &photos, progress);
        span.finish(if outcome == TurnOutcome::Landed { lcc_diag::Outcome::Ok } else { lcc_diag::Outcome::Failed });
        outcome
    }

    fn land_chunk(&mut self, op: Op, photos: &[PhotoId], progress: &mut Progress) -> TurnOutcome {
        if let Err(e) = self.commit_unrecorded_chunk(op, &mut progress.applied) {
            if self.catalog.is_suspect() {
                return self.handed_to_reopen(false);
            }
            if progress.applied {
                return self.not_durable(fail_kind_of(&e), &e.to_string());
            }
            return TurnOutcome::Refused(match e {
                EngineError::Catalog(e) => Refusal::Rejected(e),
                e => {
                    log::error!("import: {e}");
                    Refusal::NotReady(fail_kind_of(&e))
                }
            });
        }
        if let Some(o) = self.checkpoint_chunk(progress) {
            return o;
        }
        self.run_follow_ups(photos, progress)
    }

    /// One turn for the ending of an import: `ImportStatus(Complete | Forgotten)` or `ImportDrop`, applied alone and
    /// checkpointed. When it is not durable no status is written (see the module's account of an ending).
    pub fn terminal_turn(&mut self, run: &ImportRun, host: TurnHost, op: Op) -> TurnOutcome {
        let ending = match &op {
            Op::ImportDrop { .. } => true,
            Op::ImportStatus { status, .. } => status.is_terminal(),
            _ => false,
        };
        if !ending {
            return TurnOutcome::Refused(Refusal::NotAnEnding);
        }
        let mut progress = Progress::default();
        let outcome = guard::catch("import ending", || self.terminal_turn_inner(run, host, op, &mut progress));
        match outcome {
            Ok(o) => o,
            Err(_panic) => self.after_panic(&progress),
        }
    }

    fn terminal_turn_inner(&mut self, run: &ImportRun, host: TurnHost, op: Op, progress: &mut Progress) -> TurnOutcome {
        if let Err(o) = self.turn_ready(run, host) {
            return o;
        }
        // (applied alone: no caches to refresh, no undo to clear, and no inverse, which would have to carry what it drops)
        if let Err(e) = self.apply_ending(op, &mut progress.applied) {
            if self.catalog.is_suspect() {
                return self.handed_to_reopen(false);
            }
            if progress.applied {
                return self.not_durable(fail_kind_of(&e), &e.to_string());
            }
            return TurnOutcome::Refused(match e {
                EngineError::Catalog(e) => Refusal::Rejected(e),
                e => Refusal::NotReady(fail_kind_of(&e)),
            });
        }
        self.checkpoint_chunk(progress).unwrap_or(TurnOutcome::Landed)
    }

    fn apply_ending(&mut self, op: Op, applied: &mut bool) -> Result<()> {
        point!("turn.before-apply");
        self.catalog.apply(op)?;
        *applied = true;
        point!("turn.applied");
        Ok(())
    }

    /// A logged status (`Running`, `Cancelled`, `Failed`): applied without an undo step and queued for the log. With
    /// `checkpoint`, as Continue and Start over begin ([`ImportStatus::Running`], then a checkpoint): the queued changes are
    /// saved first, then the catalog is checkpointed, so that what follows starts from a store that holds the status.
    /// `Complete` and `Forgotten` are not logged: [`Session::terminal_turn`].
    pub fn set_import_status(&mut self, run: &ImportRun, host: TurnHost, import: ImportId, status: ImportStatus, checkpoint: bool) -> TurnOutcome {
        if status.is_terminal() {
            return TurnOutcome::Refused(Refusal::Rejected(lcc_catalog::imports::ImportRefusal::EndNotRecordable.into()));
        }
        if !run.is_current(self) || self.catalog_dir().is_none() {
            return TurnOutcome::Refused(Refusal::NotRunning);
        }
        if checkpoint {
            if let Err(o) = self.turn_ready(run, host) {
                return o;
            }
        } else if self.catalog.is_suspect() {
            return self.handed_to_reopen(false);
        }
        let applied = guard::catch("import status", || self.apply_unrecorded(Op::ImportStatus { import, status }));
        match applied {
            Err(_panic) => {
                if self.catalog.is_suspect() {
                    return self.handed_to_reopen(false);
                }
                // (not in the apply, which would have left the catalog suspect)
                return TurnOutcome::Refused(Refusal::NotReady(FailKind::Internal));
            }
            Ok(Err(e)) => {
                if self.catalog.is_suspect() {
                    return self.handed_to_reopen(false);
                }
                return TurnOutcome::Refused(match e {
                    EngineError::Catalog(e) => Refusal::Rejected(e),
                    e => Refusal::NotReady(fail_kind_of(&e)),
                });
            }
            Ok(Ok(())) => {}
        }
        if !checkpoint {
            return TurnOutcome::Queued;
        }
        // (the status is queued: the save appends it, then the checkpoint makes the store hold it)
        let saved = guard::catch("import status checkpoint", || -> std::result::Result<(), FailKind> {
            self.persist().map_err(|e| fail_kind_of(&e))?;
            let Some(lib) = self.library.as_mut() else { return Err(FailKind::Internal) };
            lib.journal.snapshot_with_unlogged(&self.catalog, 0).map_err(|e| fail_kind_of_catalog(&e))?;
            if lib.journal.lost() > 0 { Err(FailKind::LogWriteFailed) } else { Ok(()) }
        });
        match saved {
            Ok(Ok(())) => TurnOutcome::Landed,
            Ok(Err(kind)) => {
                if self.catalog.is_suspect() {
                    return self.handed_to_reopen(false);
                }
                TurnOutcome::NotDurable(kind)
            }
            Err(_panic) => {
                if self.catalog.is_suspect() {
                    return self.handed_to_reopen(false);
                }
                TurnOutcome::NotDurable(FailKind::Internal)
            }
        }
    }

    // ---- step 4

    /// The checkpoint and its verdict. `None`: durable, the turn goes on. `Some`: how it ended.
    fn checkpoint_chunk(&mut self, progress: &mut Progress) -> Option<TurnOutcome> {
        if self.catalog.is_suspect() {
            return Some(self.handed_to_reopen(false));
        }
        let before = match self.library.as_ref() {
            Some(lib) => lib.journal.seq().saturating_add(lib.journal.lost()),
            None => return Some(self.not_durable(FailKind::Internal, "the library is gone")),
        };
        progress.before = Some(before);
        #[cfg(any(test, feature = "test-support"))]
        if let Err(e) = fault_step("turn.before-checkpoint") {
            return Some(self.not_durable(fail_kind_of(&e), &e.to_string()));
        }
        let (snapshot, durable) = {
            let catalog = &self.catalog;
            let Some(lib) = self.library.as_mut() else { return Some(TurnOutcome::Refused(Refusal::NotRunning)) };
            let snapshot = lib.journal.snapshot_with_unlogged(catalog, 1);
            // the counters say whether the store has it; the result can be an error after that (the log's reset)
            let durable = counters_say_saved(&lib.journal, before);
            (snapshot, durable)
        };
        #[cfg(any(test, feature = "test-support"))]
        let _ = lcc_catalog::fault::hit("turn.after-checkpoint");
        if self.catalog.is_suspect() {
            return Some(self.handed_to_reopen(durable));
        }
        if durable {
            progress.landed = true;
            if let Err(e) = &snapshot {
                log::warn!("import: the chunk is saved, but: {e}");
            }
            if let Some(lib) = self.library.as_mut() {
                lib.note_chunk_saved();
            }
            self.logged_ops = self.logged_ops.wrapping_add(1);
            return None;
        }
        let (kind, why) = match snapshot {
            Err(e) => (fail_kind_of_catalog(&e), e.to_string()),
            Ok(()) => (FailKind::Internal, "the checkpoint did not count the chunk".to_string()),
        };
        Some(self.not_durable(kind, &why))
    }

    /// (b): applied, and the store may not have it.
    fn not_durable(&mut self, kind: FailKind, why: &str) -> TurnOutcome {
        log::error!("import: a chunk was applied but is not saved yet: {why}");
        if let Some(lib) = self.library.as_mut() {
            lib.note_unsaved_chunk(why);
        }
        TurnOutcome::NotDurable(kind)
    }

    /// (c): the catalog is not whole. The reopen of [`crate::torn`] takes over; the import reads as interrupted.
    pub(crate) fn handed_to_reopen(&mut self, landed: bool) -> TurnOutcome {
        let reopened = self.reopen_torn_library();
        TurnOutcome::Torn(Torn { landed, reopened })
    }

    /// A panic anywhere in a turn, told by where it was.
    fn after_panic(&mut self, progress: &Progress) -> TurnOutcome {
        if self.catalog.is_suspect() {
            return self.handed_to_reopen(progress.landed);
        }
        if progress.landed {
            // (after the checkpoint: the store has it)
            return TurnOutcome::Landed;
        }
        if progress.applied {
            let saved = match (progress.before, self.library.as_ref()) {
                (Some(before), Some(lib)) => counters_say_saved(&lib.journal, before),
                _ => false,
            };
            if saved {
                return TurnOutcome::Landed;
            }
            return self.not_durable(FailKind::Internal, "a panic after the chunk was applied");
        }
        TurnOutcome::Refused(Refusal::NotReady(FailKind::Internal))
    }

    // ---- step 5

    /// The follow-ups of a turn, after the checkpoint. A panic in them is caught: the chunk is saved either way.
    fn run_follow_ups(&mut self, photos: &[PhotoId], progress: &mut Progress) -> TurnOutcome {
        // (nothing here can fail the chunk: it is saved)
        #[cfg(any(test, feature = "test-support"))]
        let _ = lcc_catalog::fault::hit("turn.durable");
        let _ = guard::catch("import follow-ups", || self.follow_ups_for_photos(photos));
        if self.catalog.is_suspect() {
            return self.handed_to_reopen(progress.landed);
        }
        TurnOutcome::Landed
    }

    /// What `Session::commit` starts at its end for an edit of develop settings: the background Upright analysis, Smooth
    /// Skin's search and the retouch parts. A chunk holds no `SetDevelop`, which is what they look at, so they are asked from the
    /// photos' own settings. Idempotent: a photo that has its analysis is passed over. What they queue is saved by the next
    /// turn's save; a crash loses it and a later run asks again.
    ///
    pub fn follow_ups_for_photos(&mut self, photos: &[PhotoId]) {
        let ops: Vec<Op> = photos
            .iter()
            .filter_map(|id| self.catalog.photo(*id))
            .map(|p| Op::SetDevelop { id: p.id, settings: p.develop.clone(), label: String::new(), edited: p.edited.clone() })
            .collect();
        if ops.is_empty() {
            return;
        }
        self.follow_ups_of(&Op::Batch { ops });
    }

    /// [`Session::follow_ups_for_photos`] for every photo that an import added or updated, over all its chunks (the analyses run in
    /// the background and can be several chunks behind when the app stops). A photo a row names as skipped or as bound
    /// (not added, not updated: no `fp`) is left to whoever imported it.
    pub fn follow_ups_for_import(&mut self, import: ImportId) {
        let photos: BTreeSet<PhotoId> = self
            .catalog
            .import(import)
            .map(|rec| rec.chunks.values().flat_map(|c| c.photos.iter()).filter(|r| !r.skipped && r.fp.is_some()).filter_map(|r| r.photo).collect())
            .unwrap_or_default();
        let photos: Vec<PhotoId> = photos.into_iter().collect();
        self.follow_ups_for_photos(&photos);
    }
}

/// `seq` passes the changes that were lost only when a snapshot that holds them is durable, which is also what forgets them.
fn counters_say_saved(journal: &lcc_catalog::Journal, before: u64) -> bool {
    journal.seq() == before.saturating_add(1)
}

/// The photos of a chunk's rows that are in the library: the ones a follow-up may be wanted for. Looks into batches (nested at
/// most 16 deep).
fn chunk_photos(op: &Op) -> Vec<PhotoId> {
    fn walk(op: &Op, out: &mut Vec<PhotoId>, depth: usize) {
        match op {
            Op::ImportChunk { chunk } => out.extend(chunk.rows.photos.iter().filter(|r| !r.skipped && r.fp.is_some()).filter_map(|r| r.photo)),
            Op::Batch { ops } if depth < 16 => ops.iter().for_each(|o| walk(o, out, depth + 1)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(op, &mut out, 0);
    out
}

/// Whether `op` changes photos, albums or stacks that were there, as opposed to adding new ones: an older undo step would then
/// put back a state without what the chunk did to them. Only the ops that make a record are known not to; any other op counts
/// (the safe direction: undo is cleared more often, never less). The albums and stacks an earlier op of the same batch made
/// are not "there".
fn touches_existing(
    op: &Op,
    made_albums: &mut BTreeSet<lcc_catalog::AlbumId>,
    made_stacks: &mut BTreeSet<lcc_catalog::StackId>,
    depth: usize,
) -> bool {
    match op {
        Op::AddPhoto { .. }
        | Op::AddVignettingMap { .. }
        | Op::ImportChunk { .. }
        | Op::ImportUnchunk { .. }
        | Op::ImportStatus { .. }
        | Op::ImportDrop { .. } => false,
        Op::AddAlbum { album } => {
            made_albums.insert(album.id);
            false
        }
        Op::AddStack { stack } => {
            made_stacks.insert(stack.id);
            false
        }
        Op::SetAlbumPhotos { id, .. } => !made_albums.contains(id),
        Op::SetStack { id, .. } => !made_stacks.contains(id),
        Op::Batch { ops } => depth >= 16 || ops.iter().any(|o| touches_existing(o, made_albums, made_stacks, depth + 1)),
        _ => true,
    }
}

/// Whether undoing `step` is at odds with what `chunk` adds:
///
/// - a photo that was deleted for good comes back, and the import has added its file again: two records of one file;
/// - a photo that was added goes, and the import has put photos into an album or a stack, or has made a copy of one;
/// - a stack comes back or changes, and the import has stacked photos.
///
/// Told by the kind of the ops, not photo by photo: undo is cleared more often than it must be, never less.
fn at_odds(step: &Op, chunk: &Op) -> bool {
    let adds_photo = |o: &Op| matches!(o, Op::AddPhoto { .. });
    let adds_stack = |o: &Op| matches!(o, Op::AddStack { .. });
    let gathers = |o: &Op| match o {
        Op::AddPhoto { photo } => photo.copy_of.is_some(),
        Op::AddAlbum { album } => !album.photos.is_empty(),
        Op::SetAlbumPhotos { .. } | Op::AddStack { .. } | Op::SetStack { .. } => true,
        _ => false,
    };
    let of_a_stack = |o: &Op| matches!(o, Op::AddStack { .. } | Op::SetStack { .. } | Op::RemoveStack { .. });
    let removes_photo = |o: &Op| matches!(o, Op::RemovePhoto { .. });
    (holds(chunk, &adds_photo, 0) && holds(step, &adds_photo, 0))
        || (holds(chunk, &gathers, 0) && holds(step, &removes_photo, 0))
        || (holds(chunk, &adds_stack, 0) && holds(step, &of_a_stack, 0))
}

/// Whether `op` is, or holds, one that `is` (nested deeper than 16: taken to be one).
fn holds(op: &Op, is: &impl Fn(&Op) -> bool, depth: usize) -> bool {
    match op {
        Op::Batch { ops } => depth >= 16 || ops.iter().any(|o| holds(o, is, depth + 1)),
        op => is(op),
    }
}

#[cfg(test)]
mod tests;
