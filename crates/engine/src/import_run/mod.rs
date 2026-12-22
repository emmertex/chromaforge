//! The run of a streamed import: from units, through chunks, to its end.
//!
//! A [`Run`] is a state machine that a frame loop steps ([`Run::step`]): **one step lands at most one turn**
//! ([`crate::Session::chunk_turn`] or [`crate::Session::terminal_turn`]) and returns a typed [`Step`]: it waits (a backup, an
//! interaction, another command), asks for units, made progress, or ended with a typed [`End`]. Looped, the same machine
//! serves a caller inside a command ([`Run::drive`], with [`crate::import_turn::TurnHost::OwnCommand`]). The run holds the
//! [`ImportRun`] guard of [`crate::import_turn`], so nothing else replaces the library while it lives; dropping it ends the
//! run, and the import reads as interrupted at the next open.
//!
//! # For whoever makes the units (PR 2 is written against this)
//!
//! Implement [`UnitSource`]; the rest of the interface is in [`unit`]. In short:
//!
//! - The run asks ([`Ask`]) for units from a cursor of a phase (`Masters`, `Copies`, `Albums`, `Stacks`), and the maker answers
//!   ([`Supply`]) with a [`Planned`]: units in the order of the source, each with the cursor the source stands at after it,
//!   whether nothing of the phase is left, and whether the chunk is exempt from the 2,500 rows (the chunk that creates all
//!   the albums). The cursor a unit leaves is what a Continue after a crash starts from.
//! - A unit is one source record's [`Record`]: its ops, its row, its before-image's source (the live record it replaces, or the
//!   members it appends), what it was planned from (the live record, which bind revalidates with `Arc::ptr_eq`), its name
//!   (for a rejected record), and its exception lines and counts. The maker allocates ids through [`Planner`], on the owner
//!   thread.
//! - **Units are applied in the step that asked for them**, so nothing the user does comes between the two; the maker is not
//!   asked while a turn could not run. A maker that plans on another thread checks its plan against the live catalog when it
//!   is asked, and makes the units of records that changed again there and then.
//! - The maker is asked **again for the same cursor** when a unit is stale (a record it was planned from is not the live one) and
//!   when a record was refused and left out ([`Ask::skipped`]).
//! - **What depends on a skipped record is the maker's to see**: see [`UnitSource::units`].
//! - Source records that need no row cost no turn: leave them out and move the cursor. A phase that has nothing left says
//!   `done`; the run then makes the zero-row chunk that advances the phase, in a turn of its own.
//!
//! # What the run does
//!
//! - **Beginning** ([`Session::begin_import`]): a new import, whose first chunk carries `ImportBegin`. Refused with a typed
//!   [`BeginRefusal`] naming every other import that is not over (running, cancelled, failed or damaged).
//! - **Continue** ([`Session::continue_import`]): a logged `ImportStatus(Running)` and a checkpoint, the follow-ups of the
//!   whole import, then on from the stored cursor. Typed [`ContinueRefusal`]s.
//! - **Chunks.** A chunk is up to [`CHUNK_ROWS`] units of one phase, applied as one batch (`ImportChunk` and the units' ops) and
//!   saved with one checkpoint. It closes at the end of a phase, and just before a rejected record.
//! - **A rejected record** ([`search`]): the catalog refuses the batch; the search finds the unit. With `OnRejected::Stop` the
//!   units before it are committed as a shorter chunk and the import ends `Failed(RecordRejected)` naming the record; with
//!   `OnRejected::Skip`, or `skip_record` naming it, the unit is replaced by a `skipped` row (an add) or a bound row (an
//!   update) and a `skip.apply_rejected` line, and the chunk is made again and tried as a new attempt.
//! - **The end.** Cancel is between two turns. When the last phase is done the exceptions file is written
//!   ([`exceptions_file`]), then the terminal turn `Complete`. [`Session::write_import_exceptions`] is what Forget calls.
//!
//! # Every [`TurnOutcome`] is handled
//!
//! | outcome of a turn | what the run does |
//! |---|---|
//! | `Landed` | the chunk is in the store: the cursor moves on, `Progress::Chunk` |
//! | `Queued` | not a chunk's outcome: `Failed(Internal)` |
//! | `Wait(w)` | `Step::Waits(w)`; a chunk's units are not kept (they would be old by then) but asked for again |
//! | `Refused(NotRunning)` | the library was closed or opened again: `End::Interrupted`, nothing is written |
//! | `Refused(NotReady(kind))` | nothing was applied: `Failed(kind)` |
//! | `Refused(NotAnEnding)` | `Failed(Internal)` |
//! | `Refused(Rejected(_))` of a bind that was refused | stale: the units are asked for again (at most [`MAX_REPLANS`] times in a row, then `Failed(Internal)`); any other reason: `Failed(Internal)` |
//! | `Refused(Rejected(_))` of the catalog | the search for the record |
//! | `NotDurable(kind)` of a chunk | `Failed(kind)`, the status is written |
//! | `NotDurable(kind)` of a terminal turn | `Failed(kind)` and **no status**: the record stays as applied |
//! | `Torn(t)` | `End::Torn(t)`, **nothing is written**: the reopen has taken over, the import reads as interrupted |

pub mod exceptions_file;
pub mod search;
pub mod unit;

#[cfg(test)]
pub(crate) mod testkit;

mod begin;
mod bind;

use std::collections::HashSet;

use lcc_catalog::imports::{
    BeforeChunk, ChunkRows, Cursor, ExceptionChunk, ExceptionKind, ExceptionLine, FailKind, ImportBegin, ImportChunk, ImportId, ImportKind,
    ImportStatus, Phase,
};
use lcc_catalog::{CatalogError, Op, PhotoId};

pub use begin::{BeginRefusal, BeginSource, Blocking, Cannot, ContinueRefusal, ContinueSource, ImportState, SourceChanged};
pub use exceptions_file::{FileError, Written, exceptions_path};
pub use unit::{Ask, Count, Planned, Planner, Record, SkippedRecord, Supply, Unit, UnitSource};

use crate::Session;
use crate::before_group::PackLimits;
use crate::import_turn::{ImportRun, Refusal, Torn, TurnHost, TurnOutcome, Wait};
use bind::{PackFault, Prepacked, Unfit};
use search::{Searched, TryHook};

/// How many units a chunk takes at most (the chunk that creates all the albums is exempt).
pub const CHUNK_ROWS: usize = 2_500;

/// How many times in a row the units are asked for again because they were stale, before the import ends `Failed(Internal)`:
/// units are made in the step that applies them, so it is the maker that hands over old records, and it must not loop for ever.
pub const MAX_REPLANS: u32 = 5;

/// What to do with a record that nobody foresaw and the catalog refuses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OnRejected {
    /// Commit what comes before it and end `Failed(RecordRejected)`, naming the record.
    #[default]
    Stop,
    /// Leave it out (a `skipped` row) and go on, whatever the cause.
    Skip,
}

/// A record the user chose to skip: it is tried again, and skipped only if it is refused again and is this one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SkipRecord {
    pub phase: Phase,
    pub source_id: i64,
}

/// What a run is told at its start and does not store: after a restart a plain Continue stops at the same record.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RunOptions {
    pub on_rejected: OnRejected,
    pub skip_record: Option<SkipRecord>,
}

/// What the run counts, in memory: what was left out or dropped on the way and is not in a stored exception.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Chunks that landed (a phase advance is one).
    pub chunks: u64,
    /// Units in them.
    pub units: u64,
    /// Records left out because the catalog refused them and the user chose to skip.
    pub skipped: u64,
    /// Updates left out because the photo's record is too large to keep a before-image of.
    pub too_large: u64,
    /// Tries of the searches for a rejected record.
    pub tries: u64,
    /// Times the units were asked for again because a record changed.
    pub replans: u64,
    /// Members left out of an album because the photo is no longer in the library.
    pub members_gone: u64,
    /// Albums that were gone when their members were to be appended.
    pub albums_gone: u64,
}

/// A record the import stopped at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rejected {
    pub phase: Phase,
    pub source_id: i64,
    /// The file or the collection.
    pub name: String,
    /// The catalog's own words: for the reader, never branched on.
    pub reason: String,
}

/// How a run ended.
#[derive(Clone, Debug, PartialEq)]
pub enum End {
    Complete,
    /// Cancelled between two turns; what landed stays.
    Cancelled,
    Failed(FailKind),
    /// The catalog tore: nothing was written, the reopen has taken over ([`Torn`]).
    Torn(Torn),
    /// The library was closed or opened again under the run: nothing was written, the import reads as interrupted.
    Interrupted,
}

/// Whether the import's status says how it ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusWritten {
    /// `Cancelled` or `Failed` was applied (and queued for the log), or `Complete` landed.
    Written,
    /// A terminal turn that was not durable, a tear or a closed library: no status was written, on purpose.
    NotWritten,
    /// The import has no record yet (it ended before its first chunk).
    NoRecord,
}

/// What became of the exceptions file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileOutcome {
    Written(Written),
    /// It could not be written (kind: [`FailKind::DiskFull`] or [`FailKind::Internal`]).
    Failed(FailKind),
    NotAttempted,
}

/// The result of a run.
#[derive(Clone, Debug, PartialEq)]
pub struct Ended {
    pub import: ImportId,
    pub end: End,
    pub status: StatusWritten,
    pub file: FileOutcome,
    /// For `Failed(RecordRejected)`: the record.
    pub rejected: Option<Rejected>,
    pub counts: Counts,
}

/// What a step did, when it did something.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Progress {
    /// Continue's status and checkpoint landed, and the follow-ups of the whole import were started.
    Resumed,
    /// The source was read and no turn is needed (a stretch of source records that need no row).
    Read,
    /// A chunk landed.
    Chunk { phase: Phase, units: usize },
    /// A phase advanced (a zero-row chunk).
    Advanced { to: Phase },
    /// The units went stale and are asked for again.
    Replanned,
    /// The catalog refused a chunk, the search found the record, and it is left out: the units are asked for again.
    Searched { tries: u32 },
}

/// What one step of a run returns.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// Nothing was done: step again at the next frame.
    Waits(Wait),
    /// The unit maker said not yet: step again at the next frame.
    NeedsUnits,
    Progress(Progress),
    Ended(Ended),
}

enum State {
    /// Continue: the status and the first checkpoint.
    Resume,
    /// Ask the source for units, and apply them.
    Plan,
    /// The phase is over: the zero-row chunk that advances to this one.
    Advance(Phase),
    /// All phases are done: the exceptions file, then `Complete`.
    File,
    Terminal,
    Over,
}

/// A chunk's worth of units, and where it stands.
struct Work {
    phase: Phase,
    units: Vec<Unit>,
    /// The cursor after all the units.
    cursor: Cursor,
    /// The cursor the chunk was asked for at (what it stands at when it has no unit).
    start: Cursor,
    /// Nothing of the phase is left after the units.
    done: bool,
    prepacked: Prepacked,
    /// The record the chunk stops at: once it has landed the import ends `Failed(RecordRejected)`.
    stop: Option<Rejected>,
    /// Updates left out because their before-image is too large.
    too_large: u64,
}

impl Work {
    /// The cursor after the first `n` units.
    fn cursor_after(&self, n: usize) -> Cursor {
        if n >= self.units.len() { self.cursor } else { n.checked_sub(1).and_then(|i| self.units.get(i)).map_or(self.start, |u| u.after) }
    }
}

/// A record that the catalog refused, left out: with the unit it was, to be replaced.
struct Skip {
    record: SkippedRecord,
    unit: Unit,
}

/// One run of an import.
pub struct Run {
    guard: ImportRun,
    id: ImportId,
    /// `Some` until the first chunk lands: that chunk creates the record.
    begin: Option<ImportBegin>,
    options: RunOptions,
    update_existing: bool,
    /// Where the source stands (in memory; the stored cursor is the one of the last chunk).
    cursor: Cursor,
    state: State,
    /// The photos that have a before-image from an earlier chunk: a photo gets one the first time only.
    has_before: HashSet<PhotoId>,
    skips: Vec<Skip>,
    skipped: Vec<SkippedRecord>,
    counts: Counts,
    cancel: bool,
    replans: u32,
    end: Option<Ended>,
    /// What became of the exceptions file, for the result.
    file: FileOutcome,
    chunk_rows: usize,
    pack: PackLimits,
    hook: Option<TryHook>,
}

fn first_cursor(phase: Phase) -> Cursor {
    match phase {
        Phase::Masters => Cursor::Masters { after: None },
        Phase::Copies => Cursor::Copies { after: None },
        Phase::Albums => Cursor::Albums { after: None },
        _ => Cursor::Stacks { after: None },
    }
}

/// Where in its phase a cursor of an import stands (`None`: at the start).
fn position(cursor: Cursor) -> Option<i64> {
    match cursor {
        Cursor::Masters { after } | Cursor::Copies { after } | Cursor::Albums { after } | Cursor::Stacks { after } => after,
        _ => None,
    }
}

/// The phase after `phase` in an import, if there is one.
fn next_phase(phase: Phase) -> Option<Phase> {
    match phase {
        Phase::Masters => Some(Phase::Copies),
        Phase::Copies => Some(Phase::Albums),
        Phase::Albums => Some(Phase::Stacks),
        _ => None,
    }
}

impl Run {
    pub fn import(&self) -> ImportId {
        self.id
    }

    pub fn counts(&self) -> &Counts {
        &self.counts
    }

    /// Cancel at the next step (between two turns): the import ends `Cancelled`, and what landed stays.
    pub fn cancel(&mut self) {
        self.cancel = true;
    }

    /// Whether the run is over.
    pub fn is_over(&self) -> bool {
        self.end.is_some()
    }

    /// For tests: take chunks of at most `rows` units.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_chunk_rows(&mut self, rows: usize) {
        self.chunk_rows = rows.max(1);
    }

    /// For tests: pack before-images under other limits (a record that is too large without building one of 256 MB).
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_pack_limits(&mut self, pack: PackLimits) {
        self.pack = pack;
    }

    /// For tests: called after each try of a search for a rejected record, its inverse applied.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_try_hook(&mut self, hook: TryHook) {
        self.hook = Some(hook);
    }

    // ---- the end

    fn ended(&mut self, end: End, status: StatusWritten, file: FileOutcome, rejected: Option<Rejected>) -> Step {
        let e = Ended { import: self.id, end, status, file, rejected, counts: self.counts.clone() };
        self.state = State::Over;
        self.end = Some(e.clone());
        Step::Ended(e)
    }

    fn interrupted(&mut self) -> Step {
        self.ended(End::Interrupted, StatusWritten::NotWritten, FileOutcome::NotAttempted, None)
    }

    fn torn(&mut self, t: Torn) -> Step {
        self.ended(End::Torn(t), StatusWritten::NotWritten, FileOutcome::NotAttempted, None)
    }

    /// The exceptions file from the stored rows of the import.
    fn write_file(&self, s: &Session) -> FileOutcome {
        s.write_import_exceptions(self.id)
    }

    /// Apply a logged status, with no checkpoint (the next save writes it).
    fn queue_status(&mut self, s: &mut Session, host: TurnHost, status: ImportStatus) -> Result<StatusWritten, Torn> {
        if s.catalog.import(self.id).is_none() {
            return Ok(StatusWritten::NoRecord);
        }
        match s.set_import_status(&self.guard, host, self.id, status, false) {
            TurnOutcome::Queued | TurnOutcome::Landed => {
                if let Err(e) = s.persist() {
                    log::warn!("import: the status could not be saved yet: {e}");
                }
                Ok(StatusWritten::Written)
            }
            TurnOutcome::Torn(t) => Err(t),
            other => {
                log::error!("import: the status {status:?} was not applied: {other:?}");
                Ok(StatusWritten::NotWritten)
            }
        }
    }

    /// End `Failed(kind)`: the status is written (not after a terminal turn that was not durable), then the exceptions file,
    /// whose failure does not change the end.
    fn fail(&mut self, s: &mut Session, host: TurnHost, kind: FailKind, rejected: Option<Rejected>) -> Step {
        let status = match self.queue_status(s, host, ImportStatus::Failed(kind)) {
            Ok(w) => w,
            Err(t) => return self.torn(t),
        };
        let file = if status == StatusWritten::NoRecord { FileOutcome::NotAttempted } else { self.write_file(s) };
        self.ended(End::Failed(kind), status, file, rejected)
    }

    /// End `Failed(kind)` after a terminal turn that was not durable: no status.
    fn fail_without_status(&mut self, kind: FailKind) -> Step {
        self.ended(End::Failed(kind), StatusWritten::NotWritten, FileOutcome::NotAttempted, None)
    }

    fn cancelled(&mut self, s: &mut Session, host: TurnHost) -> Step {
        let status = match self.queue_status(s, host, ImportStatus::Cancelled) {
            Ok(w) => w,
            Err(t) => return self.torn(t),
        };
        let file = if status == StatusWritten::NoRecord { FileOutcome::NotAttempted } else { self.write_file(s) };
        self.ended(End::Cancelled, status, file, None)
    }

    // ---- the step

    /// Do the next thing: at most one turn lands. `source` makes the units. When the run ends it lets go of the library at once:
    /// another import may begin while this value is still held.
    pub fn step(&mut self, s: &mut Session, host: TurnHost, source: &mut dyn UnitSource) -> Step {
        let was_over = self.end.is_some();
        let step = self.step_inner(s, host, source);
        if !was_over && matches!(step, Step::Ended(_)) && self.guard.is_current(s) {
            s.end_import_run();
        }
        step
    }

    /// [`Run::step_logic`], and a panic in it (the maker's, or the run's own) is caught: the catalog is torn and the reopen has
    /// taken over, or the import ends `Failed(Internal)` with no status written (it reads as interrupted at the next open).
    fn step_inner(&mut self, s: &mut Session, host: TurnHost, source: &mut dyn UnitSource) -> Step {
        match crate::guard::catch("an import step", || self.step_logic(s, host, source)) {
            Ok(step) => step,
            Err(_panic) => {
                if s.catalog.is_suspect() {
                    match s.handed_to_reopen(false) {
                        TurnOutcome::Torn(t) => return self.torn(t),
                        _ => return self.ended(End::Failed(FailKind::Internal), StatusWritten::NotWritten, FileOutcome::NotAttempted, None),
                    }
                }
                self.ended(End::Failed(FailKind::Internal), StatusWritten::NotWritten, FileOutcome::NotAttempted, None)
            }
        }
    }

    fn step_logic(&mut self, s: &mut Session, host: TurnHost, source: &mut dyn UnitSource) -> Step {
        if let Some(e) = &self.end {
            return Step::Ended(e.clone());
        }
        if !self.guard.is_current(s) {
            return self.interrupted();
        }
        if self.cancel {
            return self.cancelled(s, host);
        }
        match std::mem::replace(&mut self.state, State::Over) {
            State::Resume => self.step_resume(s, host),
            State::Plan => self.step_plan(s, host, source),
            State::Advance(to) => self.step_advance(s, host, to),
            State::File => self.step_file(s, host),
            State::Terminal => self.step_terminal(s, host),
            State::Over => self.fail(s, host, FailKind::Internal, None),
        }
    }

    /// Step until the run is over (for a caller inside a command): a backup that runs is waited for, a source that is not
    /// ready is waited for; a wait that this thread cannot end (an interaction, another command) is returned.
    pub fn drive(&mut self, s: &mut Session, host: TurnHost, source: &mut dyn UnitSource) -> Result<Ended, Wait> {
        loop {
            match self.step(s, host, source) {
                Step::Ended(e) => return Ok(e),
                Step::Waits(Wait::Backup) => {
                    let _ = s.poll_backup();
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                Step::Waits(w) => return Err(w),
                Step::NeedsUnits => std::thread::sleep(std::time::Duration::from_millis(1)),
                Step::Progress(_) => {}
            }
        }
    }

    fn step_resume(&mut self, s: &mut Session, host: TurnHost) -> Step {
        match s.set_import_status(&self.guard, host, self.id, ImportStatus::Running, true) {
            TurnOutcome::Landed | TurnOutcome::Queued => {
                // (what the follow-ups of any chunk had not finished: for every photo the import touched, not only the last chunk's)
                s.follow_ups_for_import(self.id);
                self.state = State::Plan;
                Step::Progress(Progress::Resumed)
            }
            TurnOutcome::Wait(w) => {
                self.state = State::Resume;
                Step::Waits(w)
            }
            other => self.after_other(s, host, other),
        }
    }

    /// The outcomes that every turn ends the same way for.
    fn after_other(&mut self, s: &mut Session, host: TurnHost, outcome: TurnOutcome) -> Step {
        match outcome {
            TurnOutcome::Torn(t) => self.torn(t),
            TurnOutcome::Refused(Refusal::NotRunning) => self.interrupted(),
            TurnOutcome::Refused(Refusal::NotReady(kind)) | TurnOutcome::NotDurable(kind) => self.fail(s, host, kind, None),
            TurnOutcome::Refused(Refusal::NotAnEnding) | TurnOutcome::Refused(Refusal::Rejected(_)) => {
                log::error!("import: a turn was refused: {outcome:?}");
                self.fail(s, host, FailKind::Internal, None)
            }
            // (neither is what a chunk, a status with a checkpoint or an ending ends with)
            TurnOutcome::Landed | TurnOutcome::Queued | TurnOutcome::Wait(_) => self.fail(s, host, FailKind::Internal, None),
        }
    }

    /// Ask for units and apply them, in one step: a plan is never kept while the user can change what it was made from (a
    /// photo of a stack that is deleted would read as a record the catalog refuses).
    fn step_plan(&mut self, s: &mut Session, host: TurnHost, source: &mut dyn UnitSource) -> Step {
        if let Some(w) = s.turn_waits(host) {
            self.state = State::Plan;
            return Step::Waits(w);
        }
        let ask = Ask { import: self.id, cursor: self.cursor, limit: self.chunk_rows, update_existing: self.update_existing, skipped: &self.skipped };
        let supply = source.units(&ask, &mut Planner { catalog: &mut s.catalog });
        match supply {
            Supply::NotYet => {
                self.state = State::Plan;
                Step::NeedsUnits
            }
            Supply::Failed(kind) => self.fail(s, host, kind, None),
            Supply::Ready(planned) => match self.install(planned) {
                Ok(Some(work)) => self.step_chunk(s, host, work),
                Ok(None) => Step::Progress(Progress::Read),
                Err(kind) => self.fail(s, host, kind, None),
            },
        }
    }

    /// Take what the maker handed over: cut at the limit, replace the units of skipped records, pack the before-images.
    /// `None`: no row, so no turn; the state says what is next. `Err`: the kind of failure.
    fn install(&mut self, planned: Planned) -> Result<Option<Work>, FailKind> {
        let phase = self.cursor.phase();
        let Planned { mut units, cursor, done, exempt } = planned;
        let truncated = !exempt && units.len() > self.chunk_rows;
        if truncated {
            units.truncate(self.chunk_rows);
        }
        // the units of the records that were left out (their own, whatever the maker made of them)
        for skip in &self.skips {
            if skip.record.phase != phase {
                continue;
            }
            match units.iter_mut().find(|u| u.source_id == skip.record.source_id) {
                Some(u) => *u = skip_unit(&skip.unit, &skip.record.reason),
                // (in its place: a chunk that is cut later must not leave the cursor before a record it has a row for)
                None => {
                    let at = units.iter().position(|u| position(u.after) > position(skip.unit.after)).unwrap_or(units.len());
                    units.insert(at, skip_unit(&skip.unit, &skip.record.reason));
                }
            }
        }
        let after_all = if truncated { units.last().map_or(cursor, |u| u.after) } else { cursor };
        let done = done && !truncated;
        if units.is_empty() && !done && after_all == self.cursor && self.begin.is_none() {
            // (a source that made no unit, went nowhere and is not done: nothing can ever change)
            log::error!("import: the source made no progress at {:?}", self.cursor);
            return Err(FailKind::Internal);
        }
        let mut work =
            Work { phase, units, cursor: after_all, start: self.cursor, done, prepacked: Prepacked { groups: Vec::new() }, stop: None, too_large: 0 };
        self.prepare(&mut work)?;
        if work.units.is_empty() && self.begin.is_none() {
            // (no row, no turn: the cursor moves in memory, and a crash reads the stretch again. At the end of a phase the
            // advance, which is a turn of its own, moves the stored cursor.)
            self.cursor = work.cursor;
            self.state = match (work.done, next_phase(phase)) {
                (true, Some(next)) => State::Advance(next),
                (true, None) => State::File,
                (false, _) => State::Plan,
            };
            return Ok(None);
        }
        Ok(Some(work))
    }

    /// Pack the chunk's before-images. A photo whose record is too large for a group is left out, as a rejected update is
    /// (a bound row and an exceptions line): a start over could not put it back.
    fn prepare(&mut self, work: &mut Work) -> Result<(), FailKind> {
        for attempt in 0..2 {
            let wanted = bind::wanted(&work.units, &self.has_before);
            match bind::prepack(&wanted, self.pack) {
                Ok(p) => {
                    work.prepacked = p;
                    return Ok(());
                }
                Err(PackFault::TooLarge(ids)) if attempt == 0 => {
                    let reason = "the photo's record is too large to keep a copy of for Start over";
                    for u in &mut work.units {
                        if matches!(&u.record, Record::ReplacePhoto { live, .. } if ids.contains(&live.id)) {
                            *u = skip_unit(u, reason);
                            work.too_large = work.too_large.saturating_add(1);
                        }
                    }
                }
                Err(e) => {
                    log::error!("import: the before-images could not be packed: {e:?}");
                    return Err(FailKind::Internal);
                }
            }
        }
        Err(FailKind::Internal)
    }

    fn step_advance(&mut self, s: &mut Session, host: TurnHost, to: Phase) -> Step {
        let next = first_cursor(to);
        let outcome = self.turn(s, host, &[], next, &Prepacked { groups: Vec::new() }, &mut Bound::default());
        match outcome {
            TurnOutcome::Landed => {
                self.cursor = next;
                self.begin = None;
                self.counts.chunks = self.counts.chunks.saturating_add(1);
                self.state = State::Plan;
                Step::Progress(Progress::Advanced { to })
            }
            TurnOutcome::Wait(w) => {
                self.state = State::Advance(to);
                Step::Waits(w)
            }
            other => self.after_other(s, host, other),
        }
    }

    fn step_file(&mut self, s: &mut Session, host: TurnHost) -> Step {
        match self.write_file(s) {
            file @ (FileOutcome::Written(_) | FileOutcome::NotAttempted) => {
                self.file = file;
                self.state = State::Terminal;
                self.step_terminal(s, host)
            }
            FileOutcome::Failed(kind) => {
                // (the lines must not be dropped unwritten: the import is not completed, and Continue tries again)
                let status = match self.queue_status(s, host, ImportStatus::Failed(kind)) {
                    Ok(w) => w,
                    Err(t) => return self.torn(t),
                };
                self.ended(End::Failed(kind), status, FileOutcome::Failed(kind), None)
            }
        }
    }

    fn step_terminal(&mut self, s: &mut Session, host: TurnHost) -> Step {
        let outcome = s.terminal_turn(&self.guard, host, Op::ImportStatus { import: self.id, status: ImportStatus::Complete });
        match outcome {
            TurnOutcome::Landed => {
                let file = std::mem::replace(&mut self.file, FileOutcome::NotAttempted);
                self.ended(End::Complete, StatusWritten::Written, file, None)
            }
            TurnOutcome::Wait(w) => {
                self.state = State::Terminal;
                Step::Waits(w)
            }
            // (no status: the before-images are already dropped in memory, and a `Failed` saved over them would leave an import
            // that a start over can no longer take back)
            TurnOutcome::NotDurable(kind) => self.fail_without_status(kind),
            other => self.after_other(s, host, other),
        }
    }
}

// ---- a chunk

/// What bind left behind in a turn that did not land.
#[derive(Default)]
struct Bound {
    unfit: Option<Unfit>,
    notes: bind::Notes,
}

/// The unit that stands in for `u` once the catalog refused it (or its before-image could not be kept) and the user's choice
/// is to leave it out: an add is a `skipped` row, an update a bound row, and an album or a stack a skipped row if it had a
/// row. Its own lines and counts are dropped, and the one line says why.
fn skip_unit(u: &Unit, reason: &str) -> Unit {
    let record = match &u.record {
        Record::AddPhoto { identity, .. } => Record::SkippedPhoto { identity: identity.clone() },
        Record::ReplacePhoto { identity, live, .. } => Record::BoundPhoto { identity: identity.clone(), photo: live.id },
        Record::BoundPhoto { .. } | Record::SkippedPhoto { .. } => u.record.clone(),
        Record::Album { row, .. } => Record::Album {
            row: row.as_ref().map(|r| lcc_catalog::imports::AlbumRow { source_id: r.source_id, album: None, added: false, skipped: true }),
            ops: Vec::new(),
        },
        Record::Stack { row, .. } => Record::Stack {
            row: row.as_ref().map(|r| lcc_catalog::imports::StackRow { source_id: r.source_id, stack: None, added: false, skipped: true }),
            ops: Vec::new(),
        },
        Record::Append { .. } => Record::Album { row: None, ops: Vec::new() },
    };
    Unit {
        source_id: u.source_id,
        name: u.name.clone(),
        record,
        lines: vec![ExceptionLine { kind: ExceptionKind::ApplyRejected, source_id: u.source_id, name: u.name.clone(), reason: reason.to_string() }],
        counts: Vec::new(),
        after: u.after,
    }
}

impl Run {
    /// One turn: `units` as a chunk that leaves the import at `cursor` (no unit: a phase advance, or the first chunk of an import).
    fn turn(&self, s: &mut Session, host: TurnHost, units: &[Unit], cursor: Cursor, prepacked: &Prepacked, bound: &mut Bound) -> TurnOutcome {
        let (id, begin, has_before, pack) = (self.id, self.begin.clone(), &self.has_before, self.pack);
        s.chunk_turn(&self.guard, host, |cat| {
            let unfit = |bound: &mut Bound, e: Unfit| {
                bound.unfit = Some(e);
                CatalogError::Invalid("the import's units could not be bound to the library as it is".into())
            };
            let ops = bind::unit_ops(cat, units).map_err(|e| unfit(bound, e))?;
            let rows: ChunkRows = bind::rows_of(units).map_err(|e| unfit(bound, e))?;
            let wanted = bind::wanted(units, has_before);
            let groups = bind::groups_now(prepacked, &wanted, pack).map_err(|e| unfit(bound, e))?;
            let before: BeforeChunk = bind::before_of(groups, &ops);
            let exceptions: ExceptionChunk = bind::exceptions_of(units);
            let bind::Ops { per_unit, notes, .. } = ops;
            bound.notes = notes;
            let chunk = ImportChunk { import: id, begin, kind: ImportKind::Import, cursor, rows, before, exceptions };
            let mut all = Vec::with_capacity(per_unit.iter().map(Vec::len).sum::<usize>().saturating_add(1));
            all.push(Op::ImportChunk { chunk: Box::new(chunk) });
            all.extend(per_unit.into_iter().flatten());
            Ok(Op::Batch { ops: all })
        })
    }

    fn step_chunk(&mut self, s: &mut Session, host: TurnHost, work: Work) -> Step {
        let mut bound = Bound::default();
        let outcome = self.turn(s, host, &work.units, work.cursor_after(work.units.len()), &work.prepacked, &mut bound);
        match outcome {
            TurnOutcome::Landed => self.landed(s, host, work, bound),
            TurnOutcome::Wait(w) => {
                self.state = State::Plan;
                Step::Waits(w)
            }
            TurnOutcome::Refused(Refusal::Rejected(e)) => match bound.unfit {
                Some(Unfit::Stale) => self.replan(s, host),
                Some(Unfit::Internal(why)) => {
                    log::error!("import: a chunk could not be bound: {why}");
                    self.fail(s, host, FailKind::Internal, None)
                }
                None if work.stop.is_some() => {
                    // (the search has just applied exactly these units)
                    log::error!("import: the catalog refused a chunk that it took a moment before: {e}");
                    self.fail(s, host, FailKind::Internal, None)
                }
                None => self.rejected(s, host, work, e),
            },
            other => self.after_other(s, host, other),
        }
    }

    /// A record the plan was made from changed: ask for the units again.
    fn replan(&mut self, s: &mut Session, host: TurnHost) -> Step {
        self.counts.replans = self.counts.replans.saturating_add(1);
        self.replans = self.replans.saturating_add(1);
        if self.replans > MAX_REPLANS {
            log::error!("import: the units went stale {} times in a row", self.replans);
            return self.fail(s, host, FailKind::Internal, None);
        }
        self.state = State::Plan;
        Step::Progress(Progress::Replanned)
    }

    fn landed(&mut self, s: &mut Session, host: TurnHost, work: Work, bound: Bound) -> Step {
        let n = work.units.len();
        self.counts.chunks = self.counts.chunks.saturating_add(1);
        self.counts.units = self.counts.units.saturating_add(n as u64);
        self.counts.skipped = self.counts.skipped.saturating_add(self.skips.len() as u64);
        self.counts.too_large = self.counts.too_large.saturating_add(work.too_large);
        self.counts.members_gone = self.counts.members_gone.saturating_add(bound.notes.members_gone);
        self.counts.albums_gone = self.counts.albums_gone.saturating_add(bound.notes.albums_gone);
        let newly: Vec<PhotoId> = bind::wanted(&work.units, &self.has_before).iter().map(|p| p.id).collect();
        self.has_before.extend(newly);
        self.cursor = work.cursor_after(n);
        self.begin = None;
        self.skips.clear();
        self.skipped.clear();
        self.replans = 0;
        let phase = work.phase;
        if let Some(rejected) = work.stop {
            return self.fail(s, host, FailKind::RecordRejected, Some(rejected));
        }
        self.state = match (work.done, next_phase(phase)) {
            (true, Some(next)) => State::Advance(next),
            (true, None) => State::File,
            (false, _) => State::Plan,
        };
        Step::Progress(Progress::Chunk { phase, units: n })
    }

    /// The catalog refused the chunk: find the record, and stop at it or leave it out.
    fn rejected(&mut self, s: &mut Session, host: TurnHost, mut work: Work, refused: CatalogError) -> Step {
        // (the refused batch was taken back: the records are as they were, but the photos it replaced are new `Arc`s)
        if !bind::repin(&mut work.units, &s.catalog) {
            return self.replan(s, host);
        }
        let found = s.search_rejected(&work.units, &mut self.hook);
        if !bind::repin(&mut work.units, &s.catalog) {
            return self.replan(s, host);
        }
        let (index, reason, tries) = match found {
            Searched::Torn(t) => return self.torn(t),
            Searched::Unfit(Unfit::Stale) => return self.replan(s, host),
            Searched::Unfit(Unfit::Internal(why)) => {
                log::error!("import: a chunk could not be bound: {why}");
                return self.fail(s, host, FailKind::Internal, None);
            }
            Searched::ChunkItself { tries } => {
                self.counts.tries = self.counts.tries.saturating_add(u64::from(tries));
                // (every prefix of the units is accepted: it is the chunk's own `ImportChunk` that the catalog refuses)
                log::error!("import: the catalog refused the chunk's own record: {refused}");
                return self.fail(s, host, FailKind::Internal, None);
            }
            Searched::Found { index, reason, tries } => (index, reason, tries),
        };
        self.counts.tries = self.counts.tries.saturating_add(u64::from(tries));
        let Some(unit) = work.units.get(index) else { return self.fail(s, host, FailKind::Internal, None) };
        let phase = work.phase;
        let rejected = Rejected { phase, source_id: unit.source_id, name: unit.name.clone(), reason: reason.clone() };
        let named = self.options.skip_record == Some(SkipRecord { phase, source_id: unit.source_id });
        if self.options.on_rejected == OnRejected::Skip || named {
            if self.skipped.iter().any(|k| (k.phase, k.source_id) == (phase, unit.source_id)) {
                // (its unit was replaced and one of the same id is refused again: the maker hands it over twice)
                log::error!("import: the source hands over record {} of {phase:?} more than once", unit.source_id);
                return self.fail(s, host, FailKind::Internal, None);
            }
            let record = SkippedRecord { phase, source_id: unit.source_id, reason };
            self.skips.push(Skip { record: record.clone(), unit: unit.clone() });
            self.skipped.push(record);
            // (the chunk is made again from the source, which sees what depends on the record, and tried as a new attempt)
            self.state = State::Plan;
            return Step::Progress(Progress::Searched { tries });
        }
        // stop: what comes before the record is a chunk of its own, then the import ends
        let cursor = work.cursor_after(index);
        work.units.truncate(index);
        work.cursor = cursor;
        work.done = false;
        if work.units.is_empty() && self.begin.is_none() {
            // (nothing to commit)
            return self.fail(s, host, FailKind::RecordRejected, Some(rejected));
        }
        work.stop = Some(rejected);
        self.step_chunk(s, host, work)
    }
}

#[cfg(test)]
mod tests;
