//! The streamed import as a command: its questions, the read, the run and its result; and Start over and Forget.
//!
//! **Questions are asked here and nowhere else**, before anything of the library is changed, so no frontend can miss one:
//! [`ImportQuestion::ask`] is an error, and the same call with the answer goes on. In this order:
//!
//! 1. the library may be in use elsewhere (`notLive`): asked first, since it is about everything after it;
//! 2. another import is not finished (`unfinished`), unless the call says what to do and it can be done;
//! 3. an import is to be taken back (`discard`), with the counts, which only the unconfirmed call works out;
//! 4. the catalog has changed since the import that is continued began (`sourceChanged`);
//! 5. the import updates photos, or may not fit (`import`): after the catalog has been read, which says how large it is. Not
//!    asked for a Continue, which was answered when the import began.
//!
//! **The catalog is read whole and checked before the import begins** ([`Preparation::run`]), so one that cannot be read, or
//! whose records contradict each other, is an ordinary error of the command: there is no import then, and with `startOver`
//! nothing has been taken back.
//!
//! **An import that began and did not come to its end is an error** ([`EngineError::ImportStopped`]), with the result as far as
//! it got: a script that looks at nothing but success must not take half an import for a whole one.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use lcc_catalog::imports::{ImportId, ImportKind, ImportStatus, SourceStamp};
use serde::Serialize;
use serde_json::Value;

use super::report::{ForgetReport, ImportReport, Source, StartOverReport, Status};
use super::{FORGET, IMPORT, OnInterrupted, Request, START_OVER};
use crate::activity::Cancel;
use crate::cmd::bad;
use crate::import_question::{ImportQuestion, Space, UnfinishedImport, UnfinishedState};
use crate::import_run::{
    BeginRefusal, BeginSource, Blocking, Cannot, ContinueRefusal, ContinueSource, CountsRefusal, ForgetOutcome, ForgetRefusal, ImportState,
    OnRejected, RunOptions, SkipRecord, StartOverRefusal, StartOverRun, start_over_counts,
};
use crate::import_turn::{Refused, Wait};
use crate::lightroom_catalog::{self, key};
use crate::lightroom_stream::{LightroomStream, Look};
use crate::{EngineError, Result, Session};

/// The activity rows' kind (as every Lightroom catalog task) and names.
const KIND: &str = crate::lightroom_publish::KIND;
const IMPORTING: &str = "Importing Lightroom catalog";
const TAKING_BACK: &str = "Taking back a Lightroom import";

fn other(msg: impl Into<String>) -> EngineError {
    EngineError::Other(msg.into())
}

// ---- what is not finished

impl From<&Blocking> for UnfinishedImport {
    fn from(b: &Blocking) -> UnfinishedImport {
        let (state, failure) = match b.state {
            ImportState::Interrupted => (UnfinishedState::Interrupted, None),
            ImportState::Cancelled => (UnfinishedState::Cancelled, None),
            ImportState::Failed(kind) => (UnfinishedState::Failed, Some(kind)),
            ImportState::Damaged => (UnfinishedState::Damaged, None),
        };
        UnfinishedImport { import: b.import, source: b.source.clone(), kind: b.kind, state, failure }
    }
}

fn unfinished(imports: &[Blocking], source: &Path) -> EngineError {
    ImportQuestion::Unfinished { source: source.to_string_lossy().into(), imports: imports.iter().map(UnfinishedImport::from).collect() }.ask()
}

/// `Err` (the question) while an import of this library is not finished: for the import in one step of `source`. The photos it
/// would change or match belong to the other one, which could then no longer be taken back as it was.
pub(crate) fn refuse_while_unfinished(s: &Session, source: &Path) -> Result<()> {
    let imports = s.unfinished_imports();
    if imports.is_empty() { Ok(()) } else { Err(unfinished(&imports, source)) }
}

/// What a call of the import does with the imports that are not finished.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Plan {
    New,
    Continue(ImportId),
    /// Take this one back (`begun`: that was begun already), then a new one.
    Again {
        import: ImportId,
        begun: bool,
    },
}

/// What the call can do, or `Err`: the question that lists what stands in its way.
fn plan(imports: &[Blocking], request: &Request) -> Result<Plan> {
    if imports.is_empty() {
        return Ok(Plan::New);
    }
    let path = key(&request.path.to_string_lossy());
    // (the newest, if there should be two)
    let same = imports.iter().rev().find(|b| key(&b.source) == path && b.state != ImportState::Damaged);
    match (request.on_interrupted, same) {
        (OnInterrupted::Continue, Some(b)) if b.kind == ImportKind::Import => Ok(Plan::Continue(b.import)),
        // (another one would refuse the new import once this one had been taken back)
        (OnInterrupted::StartOver, Some(b)) if imports.len() == 1 => Ok(Plan::Again { import: b.import, begun: b.kind == ImportKind::StartOver }),
        _ => Err(unfinished(imports, &request.path)),
    }
}

// ---- refusals, in words

fn cannot(why: Cannot) -> EngineError {
    other(match why {
        Cannot::RunActive => "an import is running; wait for it to end or stop it",
        Cannot::NotOnDisk => "this needs a library kept in a folder",
        Cannot::NoId => "no id could be made for the import (the system gave no random numbers)",
    })
}

fn unknown(cmd: &str, import: ImportId) -> EngineError {
    bad(cmd, format!("there is no import {import} in this library"))
}

fn over(cmd: &str, import: ImportId, status: ImportStatus) -> EngineError {
    let how = if status == ImportStatus::Forgotten { "was forgotten" } else { "is complete" };
    bad(cmd, format!("import {import} {how}: it can't be continued, taken back or forgotten any more"))
}

fn damaged(cmd: &str, import: ImportId) -> EngineError {
    bad(
        cmd,
        format!(
            "a part of the record of import {import} can't be read, so it can't be continued or taken back; library.forgetImport ends it and keeps the photos"
        ),
    )
}

fn start_over_refused(import: ImportId, why: StartOverRefusal) -> EngineError {
    match why {
        StartOverRefusal::Cannot(why) => cannot(why),
        StartOverRefusal::Unknown => unknown(START_OVER, import),
        StartOverRefusal::Ended(status) => over(START_OVER, import, status),
        StartOverRefusal::Damaged => damaged(START_OVER, import),
        // (what is asked for is worked out from the record a moment before, and confirmed there)
        StartOverRefusal::AlreadyStartOver | StartOverRefusal::NotStartOver | StartOverRefusal::NeedsConfirmation => {
            other(format!("import {import} could not be taken back: {why:?}"))
        }
    }
}

fn waits(why: Wait) -> EngineError {
    other(match why {
        Wait::Backup => "a backup of the catalog is being made; try again when it is finished",
        Wait::Interaction => "an edit is in progress; try again when it has ended",
        Wait::OtherCommand => "another command is running; try again when it has ended",
    })
}

fn cancelled() -> EngineError {
    EngineError::Cancelled("the import was cancelled before it began; nothing was imported".into())
}

fn json(report: &impl Serialize) -> Result<Value> {
    serde_json::to_value(report).map_err(|e| other(format!("the result could not be written: {e}")))
}

/// The result of a command whose run ended with `status`: the report, or the error that carries it.
fn result(status: Status, report: &impl Serialize, message: impl FnOnce() -> String) -> Result<Value> {
    let report = json(report)?;
    match status.stopped() {
        None => Ok(report),
        Some(how) => Err(EngineError::ImportStopped { how, report: Box::new(report), msg: message() }),
    }
}

// ---- before anything is changed

/// What every one of the three commands checks first.
fn may_begin(s: &mut Session, confirmed_not_live: bool) -> Result<()> {
    s.refuse_while_importing(Refused::SecondImport)?;
    if s.library_lock_unsupported() && !confirmed_not_live {
        let library = s.catalog_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
        return Err(ImportQuestion::NotLive { library }.ask());
    }
    Ok(())
}

/// Everything a run needs that is worked out without the library: a detached step, which a window runs on another thread.
pub(crate) struct Preparation {
    path: PathBuf,
    index: Option<PathBuf>,
    look: Look,
    now: String,
}

/// The catalog, read and checked.
pub(crate) struct Prepared {
    pub stream: LightroomStream,
    pub stamp: SourceStamp,
    /// The originals that are not files here.
    pub missing: u64,
    pub started: String,
}

impl Preparation {
    /// What is needed of the session, as it is now.
    pub fn of(s: &Session, path: &Path) -> Preparation {
        let index = s.catalog_dir().map(|d| d.join(lcc_catalog::library_files::INTEROP_DIR).join("lightroom-index.json"));
        Preparation { path: path.to_path_buf(), index, look: Look::of(s), now: (s.clock)() }
    }

    /// Read the catalog and check it. `total` and `done` count the tables. Nothing of the library is touched.
    pub fn run(self, cancel: &AtomicBool, total: &AtomicUsize, done: &AtomicUsize) -> Result<Prepared> {
        let failed = |e: String| if cancel.load(Ordering::Relaxed) { cancelled() } else { bad(IMPORT, e) };
        let (data, stamp) = lightroom_catalog::read_stamped(&self.path, cancel, total, done).map_err(failed)?;
        let index = lightroom_catalog::load_index(self.index.as_deref())?;
        let stream = LightroomStream::with(self.look, self.now.clone(), data, index).map_err(failed)?;
        let missing = stream.missing(cancel).ok_or_else(cancelled)?;
        Ok(Prepared { stream, stamp, missing, started: self.now })
    }
}

/// [`Preparation::run`] on this thread.
fn prepare(s: &Session, path: &Path, cancel: &AtomicBool) -> Result<Prepared> {
    let (total, done) = (AtomicUsize::new(0), AtomicUsize::new(0));
    Preparation::of(s, path).run(cancel, &total, &done)
}

fn discard(s: &Session, import: ImportId, source: &str) -> Result<EngineError> {
    let cancel = Arc::new(AtomicBool::new(false));
    let _row = s.activity.start(KIND, TAKING_BACK, Cancel::Flag(cancel.clone()));
    match start_over_counts(&s.catalog, import, &cancel) {
        Ok(Some(counts)) => Ok(ImportQuestion::Discard { import, source: source.into(), counts }.ask()),
        Ok(None) => Ok(EngineError::Cancelled("the counting was cancelled; nothing was taken back".into())),
        Err(CountsRefusal::NoSuchImport) => Err(unknown(START_OVER, import)),
        Err(CountsRefusal::Ended(status)) => Err(over(START_OVER, import, status)),
        Err(CountsRefusal::Damaged) => Err(damaged(START_OVER, import)),
    }
}

// ---- the import

/// `library.importLightroom` of a Lightroom catalog into a library in a folder.
pub(super) fn import(s: &mut Session, request: &Request) -> Result<Value> {
    may_begin(s, request.confirm_not_live)?;
    let plan = plan(&s.unfinished_imports(), request)?;
    let source = request.path.to_string_lossy().into_owned();
    match plan {
        Plan::New => {}
        Plan::Again { import, begun } => {
            if !begun && !request.confirm_discard {
                return Err(discard(s, import, &source)?);
            }
        }
        Plan::Continue(import) => {
            let header = s.catalog.import(import).map(|rec| rec.header.clone()).ok_or_else(|| unknown(IMPORT, import))?;
            if let Some(asked) = request.update_existing.filter(|asked| *asked != header.update_existing) {
                return Err(update_existing_differs(import, header.update_existing, asked));
            }
            // (looked at now, before the long read; the run compares what was read once more)
            let now = lightroom_catalog::source_stamp(&request.path).map_err(|e| bad(IMPORT, e))?;
            if now != header.source_stamp && !request.confirm_source_changed {
                return Err(ImportQuestion::SourceChanged { import, source }.ask());
            }
        }
    }

    let cancel = Arc::new(AtomicBool::new(false));
    let row = s.activity.start(KIND, IMPORTING, Cancel::Flag(cancel.clone()));
    let Prepared { mut stream, stamp, missing, started } = prepare(s, &request.path, &cancel)?;
    let update_new = request.update_existing.unwrap_or(false);
    if !matches!(plan, Plan::Continue(_)) && !request.confirm_import {
        let (source_photos, library_photos) = (stream.images() as u64, s.catalog.photos().count() as u64);
        let free = s.catalog_dir().and_then(lcc_sysmem::free_disk_space);
        let space = Space::of(source_photos, library_photos, free);
        if to_confirm(update_new, &space) {
            return Err(ImportQuestion::Import { source, update_existing: update_new, source_photos, library_photos, space }.ask());
        }
    }

    // from here on the library changes
    traced("lightroom_commit", stream.images(), || {
        let host = s.command_host();
        changes_begin(s)?;
        if let Plan::Again { import, begun } = plan {
            let run = if begun { s.continue_start_over(import) } else { s.begin_start_over(import, true) };
            let report = take_back(s, run.map_err(|why| start_over_refused(import, why))?, source.clone(), &cancel)?;
            if report.status != Status::Complete {
                let message = || format!("{}. The new import did not begin", report.stopped_message());
                return result(report.status, &report, message);
            }
        }
        let options = RunOptions {
            on_rejected: if request.skip_rejected { OnRejected::Skip } else { OnRejected::Stop },
            skip_record: request.skip_record.map(|(phase, source_id)| SkipRecord { phase, source_id }),
        };
        let mut run = match plan {
            Plan::New | Plan::Again { .. } => {
                let begin = BeginSource { source: stream.source().into(), stamp, update_existing: update_new, started };
                s.begin_import(begin, options).map_err(|why| match why {
                    BeginRefusal::Cannot(why) => cannot(why),
                    BeginRefusal::Unfinished(imports) => unfinished(&imports, &request.path),
                })?
            }
            Plan::Continue(import) => {
                let stored = s.catalog.import(import).map(|rec| rec.header.update_existing).ok_or_else(|| unknown(IMPORT, import))?;
                let again = ContinueSource { stamp, update_existing: stored, confirmed_source_changed: request.confirm_source_changed };
                s.continue_import(import, again, options).map_err(|why| continue_refused(import, &source, why))?
            }
        };
        run.set_warnings(stream.warnings());
        let (passed, images) = (stream.passed(), stream.images() as u64);
        let ended =
            run.drive_until(s, host, &mut stream, &cancel, &mut |_| row.progress(passed.load(Ordering::Relaxed) as u64, images)).map_err(waits)?;
        drop(run);
        let told =
            Source { path: stream.source().into(), images, missing, warnings: stream.warnings(), settings_warnings: stream.settings_warnings() };
        let report = ImportReport::of(s, ended, told);
        result(report.status, &report, || report.stopped_message())
    })
}

/// Diagnostics: `f` as a step that is on disk before it starts, and ends with its real outcome.
fn traced(op: &'static str, photos: usize, f: impl FnOnce() -> Result<Value>) -> Result<Value> {
    let photos = [("photos", lcc_diag::Val::U64(photos as u64))];
    lcc_diag::traced(lcc_diag::Level::Critical, lcc_diag::Subsystem::Commit, op, &photos, crate::diag_outcome, |_| f())
}

fn update_existing_differs(import: ImportId, stored: bool, asked: bool) -> EngineError {
    bad(
        IMPORT,
        format!(
            "import {import} began with `updateExisting`: {stored} and goes on as it began, so {asked} can't be given. Leave it out to \
             continue, or use `onInterrupted`: \"startOver\" to begin again"
        ),
    )
}

fn continue_refused(import: ImportId, source: &str, why: ContinueRefusal) -> EngineError {
    match why {
        ContinueRefusal::Cannot(why) => cannot(why),
        ContinueRefusal::Unknown => unknown(IMPORT, import),
        ContinueRefusal::Ended(status) => over(IMPORT, import, status),
        ContinueRefusal::Damaged => damaged(IMPORT, import),
        ContinueRefusal::NeedsConfirmation(_) => ImportQuestion::SourceChanged { import, source: source.into() }.ask(),
        ContinueRefusal::StartOver | ContinueRefusal::UpdateExistingDiffers { .. } => {
            other(format!("import {import} could not be continued: {why:?}"))
        }
    }
}

/// Whether a new import asks for its yes: it changes photos that are there, or may not fit.
fn to_confirm(updates: bool, space: &Space) -> bool {
    updates || space.short
}

/// An edit in progress is finished first (a turn waits for its end, which would not come while this command runs), and nothing
/// of what follows is written into sidecars: they lie beside the originals, where Lightroom reads them.
fn changes_begin(s: &mut Session) -> Result<()> {
    s.end_interaction()?;
    s.skip_auto_write = true;
    Ok(())
}

// ---- taking back, and forgetting

fn take_back(s: &mut Session, mut run: StartOverRun, source: String, cancel: &AtomicBool) -> Result<StartOverReport> {
    let host = s.command_host();
    let ended = run.drive_until(s, host, cancel, &mut |_| {}).map_err(waits)?;
    Ok(StartOverReport::of(ended, source))
}

/// `library.startOverImport`.
pub(super) fn start_over(s: &mut Session, import: ImportId, confirmed: bool, confirmed_not_live: bool) -> Result<Value> {
    may_begin(s, confirmed_not_live)?;
    let (source, kind) = named(s, START_OVER, import)?;
    let begun = kind == ImportKind::StartOver;
    if !begun && !confirmed {
        return Err(discard(s, import, &source)?);
    }
    changes_begin(s)?;
    let cancel = Arc::new(AtomicBool::new(false));
    let _row = s.activity.start(KIND, TAKING_BACK, Cancel::Flag(cancel.clone()));
    let rows = s.catalog.import(import).map_or(0, |rec| rec.chunks.values().map(|rows| rows.photos.len()).sum());
    traced("lightroom_take_back", rows, || {
        let run = if begun { s.continue_start_over(import) } else { s.begin_start_over(import, true) };
        let report = take_back(s, run.map_err(|why| start_over_refused(import, why))?, source, &cancel)?;
        result(report.status, &report, || report.stopped_message())
    })
}

/// The source and kind of the import a call names.
fn named(s: &Session, cmd: &str, import: ImportId) -> Result<(String, ImportKind)> {
    s.catalog.import(import).map(|rec| (rec.header.source.clone(), rec.header.kind)).ok_or_else(|| unknown(cmd, import))
}

/// `library.forgetImport`.
pub(super) fn forget(s: &mut Session, import: ImportId, confirmed_not_live: bool) -> Result<Value> {
    may_begin(s, confirmed_not_live)?;
    let (source, _) = named(s, FORGET, import)?;
    changes_begin(s)?;
    let host = s.command_host();
    match s.forget_import(import, host) {
        ForgetOutcome::Forgotten(done) => json(&ForgetReport::of(s, import, source, done)),
        ForgetOutcome::Refused(ForgetRefusal::Cannot(why)) => Err(cannot(why)),
        ForgetOutcome::Refused(ForgetRefusal::Unknown) => Err(unknown(FORGET, import)),
        ForgetOutcome::Refused(ForgetRefusal::Ended(status)) => Err(over(FORGET, import, status)),
        ForgetOutcome::Refused(ForgetRefusal::UnfinishedStartOver) => {
            Err(bad(FORGET, format!("import {import} is being taken back: finish that with library.startOverImport {{\"import\": \"{import}\"}}")))
        }
        ForgetOutcome::Waits(why) => Err(waits(why)),
        ForgetOutcome::ExceptionsFailed(kind) => {
            Err(other(format!("import {import} was not forgotten: its list of exceptions could not be written ({kind:?})")))
        }
        ForgetOutcome::NotDone(kind) => Err(other(format!("import {import} was not forgotten ({kind:?}); nothing was changed"))),
        ForgetOutcome::NotDurable(_) => Err(EngineError::NotSaved(format!("import {import} is forgotten"))),
        // (`run_command` says what became of a library that was let go)
        ForgetOutcome::Torn(_) | ForgetOutcome::Interrupted => Err(other(format!("import {import} was not forgotten: the library was opened again"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_import_that_updates_or_may_not_fit_is_confirmed() {
        let space = |free| Space::of(100, 0, Some(free));
        let (tight, roomy) = (space(1), space(u64::MAX));
        assert!(tight.short && !roomy.short);
        for (updates, space, asks) in [(false, &roomy, false), (true, &roomy, true), (false, &tight, true), (true, &tight, true)] {
            assert_eq!(to_confirm(updates, space), asks, "{updates} {space:?}");
        }
    }

    /// What a library normally has at most one of, with what the call says: which one it means, or the question.
    #[test]
    fn what_a_call_does_with_what_is_not_finished() {
        let id = |n: u128| ImportId::from_hex(&format!("{n:032x}")).unwrap();
        let of = |n: u128, source: &str, kind, state| Blocking { import: id(n), source: source.into(), kind, state, ordinal: n as u64 };
        let import = |n, source, state| of(n, source, ImportKind::Import, state);
        use ImportState::{Cancelled, Damaged, Interrupted};
        let half_back = || of(1, "/a.lrcat", ImportKind::StartOver, Interrupted);
        let table = [
            (vec![], [Some(Plan::New); 3]),
            (vec![import(1, "/a.lrcat", Cancelled)], [None, Some(Plan::Continue(id(1))), Some(Plan::Again { import: id(1), begun: false })]),
            (vec![half_back()], [None, None, Some(Plan::Again { import: id(1), begun: true })]),
            (vec![import(1, "/b.lrcat", Interrupted)], [None; 3]),
            (vec![import(1, "/a.lrcat", Damaged)], [None; 3]),
            // (another one would refuse the new import once this one had been taken back; going on with the newest needs no such thing)
            (vec![import(1, "/a.lrcat", Interrupted), import(2, "/b.lrcat", Interrupted)], [None, Some(Plan::Continue(id(1))), None]),
            (vec![import(1, "/a.lrcat", Interrupted), import(2, "/a.lrcat", Cancelled)], [None, Some(Plan::Continue(id(2))), None]),
            (vec![import(1, "/a.lrcat", Interrupted), import(2, "/a.lrcat", Damaged)], [None, Some(Plan::Continue(id(1))), None]),
        ];
        for (imports, want) in table {
            for (says, want) in ["ask", "continue", "startOver"].into_iter().zip(want) {
                let request = Request::parse(&serde_json::json!({"path": "/a.lrcat", "onInterrupted": says})).unwrap();
                match (plan(&imports, &request), want) {
                    (Ok(got), Some(want)) => assert_eq!(got, want, "{says}: {imports:?}"),
                    (Err(EngineError::NeedsConfirmation { .. }), None) => {}
                    (got, _) => panic!("{says}: {imports:?}: {got:?}"),
                }
            }
        }
    }

    /// A window prepares on another thread.
    #[test]
    fn a_preparation_can_go_to_another_thread() {
        fn sent<T: Send>() {}
        sent::<Preparation>();
        sent::<Prepared>();
    }
}
