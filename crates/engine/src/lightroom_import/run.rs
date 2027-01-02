//! The streamed import as a command: its questions, the read, the run and its result; and Start over and Forget.
//!
//! **Questions are asked here and nowhere else**, before anything of the library is changed, so no frontend can miss one:
//! [`ImportQuestion::ask`] is an error, and the same call with the answer goes on. In this order:
//!
//! 1. the library may be in use elsewhere (`notLive`): asked first, since it is about everything after it;
//! 2. another import is not finished (`unfinished`), unless the call says what to do and it can be done;
//! 3. an import is to be taken back (`discard`), with the counts, which only the unconfirmed call works out;
//! 4. the catalog has changed since the import that is continued began (`sourceChanged`);
//! 5. photos have colour labels by names that mean nothing here (`labels`), only if the call says `reviewLabels`;
//! 6. the import updates photos, or may not fit (`import`).
//!
//! The last two come after the catalog has been read, which says what its names are and how large it is. They are not asked for a
//! Continue: they were answered when the import began.
//!
//! **The catalog is read whole and checked before the import begins** ([`super::job::Preparation::run`]), so one that cannot be read, or
//! whose records contradict each other, is an ordinary error of the command: there is no import then, and with `startOver`
//! nothing has been taken back.
//!
//! **An import that began and did not come to its end is an error** ([`EngineError::ImportStopped`]), with the result as far as
//! it got: a script that looks at nothing but success must not take half an import for a whole one.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};

use lcc_catalog::imports::{ImportId, ImportKind, ImportStatus};
use serde::Serialize;
use serde_json::Value;

use super::job::{Asked, Discard, Job, JobStep, Order, take_back};
use super::report::{ForgetReport, Status};
use super::{FORGET, IMPORT, OnInterrupted, Request, START_OVER};
use crate::activity::{Cancel, TaskGuard};
use crate::cmd::bad;
use crate::import_question::{ImportQuestion, Space, UnfinishedImport, UnfinishedState};
use crate::import_run::{Blocking, Cannot, ContinueRefusal, ForgetOutcome, ForgetRefusal, ImportState, StartOverRefusal, ride_out};
use crate::import_turn::{Refused, Wait};
use crate::lightroom_catalog::key;
use crate::{EngineError, Result, Session};

/// The activity rows' kind (as every Lightroom catalog task) and names.
const KIND: &str = crate::lightroom_publish::KIND;
const IMPORTING: &str = lcc_brand::msgid("Importing Lightroom catalog");
const TAKING_BACK: &str = lcc_brand::msgid("Taking back a Lightroom import");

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

pub(super) fn unfinished(imports: &[Blocking], source: &Path) -> EngineError {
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
pub(super) enum Plan {
    New,
    Continue(ImportId),
    /// Take this one back (`begun`: that was begun already), then a new one.
    Again {
        import: ImportId,
        begun: bool,
    },
}

/// What the call can do, or `Err`: the question that lists what stands in its way.
pub(super) fn plan(imports: &[Blocking], request: &Request) -> Result<Plan> {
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

pub(super) fn cannot(why: Cannot) -> EngineError {
    other(match why {
        Cannot::RunActive => "an import is running; wait for it to end or stop it",
        Cannot::NotOnDisk => "this needs a library kept in a folder",
        Cannot::NoId => "no id could be made for the import (the system gave no random numbers)",
    })
}

pub(super) fn unknown(cmd: &str, import: ImportId) -> EngineError {
    bad(cmd, format!("there is no import {import} in this library"))
}

pub(super) fn over(cmd: &str, import: ImportId, status: ImportStatus) -> EngineError {
    let how = if status == ImportStatus::Forgotten { "was forgotten" } else { "is complete" };
    bad(cmd, format!("import {import} {how}: it can't be continued, taken back or forgotten any more"))
}

pub(super) fn damaged(cmd: &str, import: ImportId) -> EngineError {
    bad(
        cmd,
        format!(
            "a part of the record of import {import} can't be read, so it can't be continued or taken back; library.forgetImport ends it and keeps the photos"
        ),
    )
}

pub(super) fn start_over_refused(import: ImportId, why: StartOverRefusal) -> EngineError {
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

pub(super) fn cancelled() -> EngineError {
    EngineError::Cancelled("the import was cancelled before it began; nothing was imported".into())
}

fn json(report: &impl Serialize) -> Result<Value> {
    serde_json::to_value(report).map_err(|e| other(format!("the result could not be written: {e}")))
}

/// The result of a command whose run ended with `status`: the report, or the error that carries it.
pub(super) fn result(status: Status, report: &impl Serialize, message: impl FnOnce() -> String) -> Result<Value> {
    let report = json(report)?;
    match status.stopped() {
        None => Ok(report),
        Some(how) => Err(EngineError::ImportStopped { how, report: Box::new(report), msg: message() }),
    }
}

// ---- before anything is changed

/// What every one of the three commands checks first.
pub(super) fn may_begin(s: &mut Session, confirmed_not_live: bool) -> Result<()> {
    s.refuse_while_importing(Refused::SecondImport)?;
    if s.library_lock_unsupported() && !confirmed_not_live {
        let library = s.catalog_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
        return Err(ImportQuestion::NotLive { library }.ask());
    }
    Ok(())
}

/// The `discard` question, counted on this thread.
fn discard(s: &Session, what: &Discard) -> EngineError {
    let cancel = Arc::new(AtomicBool::new(false));
    let _row = s.activity.start(KIND, TAKING_BACK, Cancel::Flag(cancel.clone()));
    match what.count(&s.catalog, &cancel) {
        Ok(Some(question)) => question.ask(),
        Ok(None) => EngineError::Cancelled("the counting was cancelled; nothing was taken back".into()),
        Err(e) => e,
    }
}

// ---- the import

/// Step `job` until it is done, inside the command that it is. A backup that runs is waited for; a wait that this thread
/// cannot end (another command) is an error.
fn drive(s: &mut Session, mut job: Job, row: &TaskGuard) -> Result<Value> {
    let host = s.command_host();
    loop {
        match job.step(s, host) {
            JobStep::Done(result) => return result,
            JobStep::Waits(why) => ride_out(s, why).map_err(waits)?,
            JobStep::Working => {
                let (_, done, total) = job.progress();
                row.progress(done, total);
            }
        }
    }
}

/// `library.importLightroom` of a Lightroom catalog into a library in a folder.
pub(super) fn import(s: &mut Session, request: Request) -> Result<Value> {
    let order = match Order::of(s, request)? {
        Asked::Go(order) => order,
        Asked::Count(what) => return Err(discard(s, &what)),
    };
    let cancel = Arc::new(AtomicBool::new(false));
    let row = s.activity.start(KIND, IMPORTING, Cancel::Flag(cancel.clone()));
    let prepared = order.preparation(s).run(&cancel, &AtomicUsize::new(0), &AtomicUsize::new(0))?;
    order.check(s, &prepared)?;
    // from here on the library changes
    changes_begin(s)?;
    let job = order.begin(s, prepared, cancel)?;
    drive(s, job, &row)
}

pub(super) fn update_existing_differs(import: ImportId, stored: bool, asked: bool) -> EngineError {
    bad(
        IMPORT,
        format!(
            "import {import} began with `updateExisting`: {stored} and goes on as it began, so {asked} can't be given. Leave it out to \
             continue, or use `onInterrupted`: \"startOver\" to begin again"
        ),
    )
}

pub(super) fn labels_settled(import: ImportId) -> EngineError {
    bad(
        IMPORT,
        format!(
            "what the names of color labels stand for was settled when import {import} began, and it goes on so. Leave {} out to continue, \
             or use `onInterrupted`: \"startOver\" to begin again",
            super::LABEL_ANSWERS.map(|key| format!("`{key}`")).join(", ")
        ),
    )
}

pub(super) fn continue_refused(import: ImportId, source: &str, why: ContinueRefusal) -> EngineError {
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
pub(super) fn to_confirm(updates: bool, space: &Space) -> bool {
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

/// `library.startOverImport`.
pub(super) fn start_over(s: &mut Session, import: ImportId, confirmed: bool, confirmed_not_live: bool) -> Result<Value> {
    let cancel = Arc::new(AtomicBool::new(false));
    let job = match take_back(s, import, confirmed, confirmed_not_live, cancel.clone())? {
        Asked::Go(job) => job,
        Asked::Count(what) => return Err(discard(s, &what)),
    };
    changes_begin(s)?;
    let row = s.activity.start(KIND, TAKING_BACK, Cancel::Flag(cancel));
    drive(s, job, &row)
}

/// The source and kind of the import a call names.
pub(super) fn named(s: &Session, cmd: &str, import: ImportId) -> Result<(String, ImportKind)> {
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
}
