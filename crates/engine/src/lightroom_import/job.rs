//! A catalog import from the call to its result, in steps, for whoever runs it: a command loops over them, a window takes one a
//! frame. Both go through here, so an import does the same in either.
//!
//! 1. [`Order::of`]: the questions that need no catalog. The counts of a `discard` question are left to the caller
//!    ([`Discard::count`]): they take seconds in a very large library, and need only its catalog.
//! 2. [`Order::preparation`] and [`Preparation::run`]: the catalog is read and checked, on any thread.
//! 3. [`Order::check`]: the question that needs its size.
//! 4. [`Order::begin`]: from here on the library changes. [`Job::step`] until it is [`JobStep::Done`].
//!
//! [`take_back`] is the same for `library.startOverImport`, which reads nothing.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use lcc_catalog::Catalog;
use lcc_catalog::imports::{ImportId, ImportKind, SourceStamp};
use serde_json::Value;

use super::labels::{self, Library, Settled};
use super::report::{ImportReport, Source, StartOverReport, Status};
use super::run::{
    Plan, cancelled, cannot, continue_refused, damaged, labels_settled, may_begin, named, over, plan, result, start_over_refused, to_confirm,
    unfinished, unknown, update_existing_differs,
};
use super::{IMPORT, Request, START_OVER};
use crate::cmd::bad;
use crate::import_question::{ImportQuestion, Space};
use crate::import_run::{
    BeginRefusal, BeginSource, ContinueSource, CountsRefusal, OnRejected, OverStep, Run, RunOptions, SkipRecord, StartOverRun, Step,
    start_over_counts,
};
use crate::import_turn::{TurnHost, Wait};
use crate::lightroom_catalog;
use crate::lightroom_stream::{LightroomStream, Look};
use crate::{EngineError, Result, Session};

/// What a call may do now.
pub enum Asked<T> {
    Go(T),
    /// It takes an import back and that is not confirmed: the question needs its counts.
    Count(Discard),
}

/// A `discard` question without its counts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Discard {
    pub import: ImportId,
    pub source: String,
}

impl Discard {
    /// The question. `None`: `cancel` was set.
    pub fn count(&self, catalog: &Catalog, cancel: &AtomicBool) -> Result<Option<ImportQuestion>> {
        let Discard { import, source } = self.clone();
        match start_over_counts(catalog, import, cancel) {
            Ok(counts) => Ok(counts.map(|counts| ImportQuestion::Discard { import, source, counts })),
            Err(CountsRefusal::NoSuchImport) => Err(unknown(START_OVER, import)),
            Err(CountsRefusal::Ended(status)) => Err(over(START_OVER, import, status)),
            Err(CountsRefusal::Damaged) => Err(damaged(START_OVER, import)),
        }
    }
}

/// Everything a run needs that is worked out without the library: a detached step, which a window runs on another thread.
pub struct Preparation {
    path: PathBuf,
    index: Option<PathBuf>,
    look: Look,
    now: String,
}

/// The catalog, read and checked.
pub struct Prepared {
    pub(crate) stream: LightroomStream,
    pub(crate) stamp: SourceStamp,
    /// The originals that are not files here.
    pub(crate) missing: u64,
    pub(crate) started: String,
}

impl Preparation {
    /// What is needed of the session, as it is now.
    pub(crate) fn of(s: &Session, path: &Path) -> Preparation {
        let index = s.catalog_dir().map(|d| d.join(lcc_catalog::library_files::LIGHTROOM_INDEX));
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

/// An import whose first questions are answered.
#[derive(Debug)]
pub struct Order {
    request: Request,
    plan: Plan,
    source: String,
}

impl Order {
    /// The questions that come before the read, in the order of [`super::run`]. Nothing is changed.
    pub fn of(s: &mut Session, request: Request) -> Result<Asked<Order>> {
        may_begin(s, request.confirm_not_live)?;
        labels::check_set(s, &request.labels)?;
        let plan = plan(&s.unfinished_imports(), &request)?;
        let source = request.path.to_string_lossy().into_owned();
        match plan {
            Plan::New => {}
            Plan::Again { import, begun } => {
                if !begun && !request.confirm_discard {
                    return Ok(Asked::Count(Discard { import, source }));
                }
            }
            Plan::Continue(import) => {
                let header = s.catalog.import(import).map(|rec| rec.header.clone()).ok_or_else(|| unknown(IMPORT, import))?;
                if let Some(asked) = request.update_existing.filter(|asked| *asked != header.update_existing) {
                    return Err(update_existing_differs(import, header.update_existing, asked));
                }
                if request.labels.any() {
                    return Err(labels_settled(import));
                }
                // (looked at now, before the long read; the run compares what was read once more)
                let now = lightroom_catalog::source_stamp(&request.path).map_err(|e| bad(IMPORT, e))?;
                if now != header.source_stamp && !request.confirm_source_changed {
                    return Err(ImportQuestion::SourceChanged { import, source }.ask());
                }
            }
        }
        Ok(Asked::Go(Order { request, plan, source }))
    }

    pub fn preparation(&self, s: &Session) -> Preparation {
        Preparation::of(s, &self.request.path)
    }

    fn update_new(&self) -> bool {
        self.request.update_existing.unwrap_or(false)
    }

    /// The library's label names when the import begins: after another one is taken back, if that is to be.
    fn library(&self, s: &Session) -> Library {
        let back = match self.plan {
            Plan::Again { import, .. } => Some(import),
            Plan::New | Plan::Continue(_) => None,
        };
        Library::of(&s.catalog, back)
    }

    /// The same order with the answers of `request`: what was read for it is still good when the two differ in nothing else.
    /// `None`: they do, or nothing is answered.
    pub fn answered(&self, request: &Request) -> Option<Order> {
        let same = Request { confirm_import: request.confirm_import, labels: request.labels.clone(), ..self.request.clone() };
        (same == *request && *request != self.request).then(|| Order { request: same, plan: self.plan, source: self.source.clone() })
    }

    /// The questions that need what was read: the names of colour labels (`labels`), then the catalog's size (`import`). Not
    /// asked for one that is continued.
    pub fn check(&self, s: &Session, prepared: &Prepared) -> Result<()> {
        if matches!(self.plan, Plan::Continue(_)) {
            return Ok(());
        }
        // (the set could have been made since)
        labels::check_set(s, &self.request.labels)?;
        if self.request.labels.review
            && self.request.labels.colors.is_none()
            && let Some(question) = labels::question(&self.source, prepared.stream.found_labels(), &self.library(s))
        {
            return Err(question.ask());
        }
        if self.request.confirm_import {
            return Ok(());
        }
        let (source_photos, library_photos) = (prepared.stream.images() as u64, s.catalog.photos().count() as u64);
        let free = s.catalog_dir().and_then(lcc_sysmem::free_disk_space);
        let space = Space::of(source_photos, library_photos, free);
        if to_confirm(self.update_new(), &space) {
            let (source, update_existing) = (self.source.clone(), self.update_new());
            return Err(ImportQuestion::Import { source, update_existing, source_photos, library_photos, space }.ask());
        }
        Ok(())
    }

    /// Begin. The library is changed by the steps of the job, not here. `cancel`: set, the job ends between two turns.
    pub fn begin(self, s: &mut Session, prepared: Prepared, cancel: Arc<AtomicBool>) -> Result<Job> {
        let settled = match self.plan {
            Plan::Continue(_) => None,
            Plan::New | Plan::Again { .. } => labels::settle(&self.request.labels, prepared.stream.found_labels(), &self.library(s)),
        };
        // (before anything else, so that an import whose set can't be saved does not begin)
        if let Some(set) = settled.as_ref().and_then(|l| l.set.clone()) {
            labels::save_set(s, set)?;
        }
        let photos = [("photos", lcc_diag::Val::U64(prepared.stream.images() as u64))];
        let span = lcc_diag::span_at(lcc_diag::Level::Critical, lcc_diag::Subsystem::Commit, "lightroom_commit", lcc_diag::Class::Top, &photos);
        let source = self.source.clone();
        let stage = match self.plan {
            Plan::Again { import, begun } => {
                let (run, total) = begin_taking_back(s, import, begun)?;
                Stage::TakingBack { run, total, then: Some(Box::new((self, prepared, settled))) }
            }
            Plan::New | Plan::Continue(_) => self.importing(s, prepared, settled)?,
        };
        Ok(Job { stage, source, cancel, span: Some(span) })
    }

    fn importing(self, s: &mut Session, prepared: Prepared, settled: Option<Settled>) -> Result<Stage> {
        let Prepared { mut stream, stamp, missing, started } = prepared;
        let (mut told, mut label_set) = (Vec::new(), None);
        let request = &self.request;
        let options = RunOptions {
            on_rejected: if request.skip_rejected { OnRejected::Skip } else { OnRejected::Stop },
            skip_record: request.skip_record.map(|(phase, source_id)| SkipRecord { phase, source_id }),
        };
        let mut run = match self.plan {
            Plan::New | Plan::Again { .. } => {
                let (mut labels, mut label_names) = (None, None);
                if let Some(Settled { colors, names, set, warnings }) = settled {
                    stream.settle_labels(colors.clone());
                    (labels, label_names, told, label_set) = (Some(colors), names, warnings, set.map(|s| s.name));
                }
                let begin = BeginSource { source: stream.source().into(), stamp, update_existing: self.update_new(), started, labels, label_names };
                s.begin_import(begin, options).map_err(|why| match why {
                    BeginRefusal::Cannot(why) => cannot(why),
                    BeginRefusal::Unfinished(imports) => unfinished(&imports, &request.path),
                })?
            }
            Plan::Continue(import) => {
                let header = s.catalog.import(import).map(|rec| rec.header.clone()).ok_or_else(|| unknown(IMPORT, import))?;
                if let Some(colors) = &header.labels {
                    stream.settle_labels(colors.clone());
                }
                let again =
                    ContinueSource { stamp, update_existing: header.update_existing, confirmed_source_changed: request.confirm_source_changed };
                s.continue_import(import, again, options).map_err(|why| continue_refused(import, &self.source, why))?
            }
        };
        stream.add_warnings(told);
        run.set_warnings(stream.warnings());
        Ok(Stage::Importing { run: Box::new(run), stream: Box::new(stream), missing, label_set })
    }
}

/// Begin to take an import back, or go on with that → the run, and how many photos it goes through (0: not known, since what
/// an earlier run did is not counted).
fn begin_taking_back(s: &mut Session, import: ImportId, begun: bool) -> Result<(Box<StartOverRun>, u64)> {
    let rows = s.catalog.import(import).map_or(0, |rec| {
        rec.chunks.values().flat_map(|rows| &rows.photos).filter(|row| !row.skipped && (row.added || row.fp.is_some())).count() as u64
    });
    let run = if begun { s.continue_start_over(import) } else { s.begin_start_over(import, true) };
    Ok((Box::new(run.map_err(|why| start_over_refused(import, why))?), if begun { 0 } else { rows }))
}

/// `library.startOverImport`: its questions, then the job that takes the import back.
pub fn take_back(s: &mut Session, import: ImportId, confirmed: bool, confirmed_not_live: bool, cancel: Arc<AtomicBool>) -> Result<Asked<Job>> {
    may_begin(s, confirmed_not_live)?;
    let (source, kind) = named(s, START_OVER, import)?;
    let begun = kind == ImportKind::StartOver;
    if !begun && !confirmed {
        return Ok(Asked::Count(Discard { import, source }));
    }
    let (run, total) = begin_taking_back(s, import, begun)?;
    let photos = [("photos", lcc_diag::Val::U64(total))];
    let span = lcc_diag::span_at(lcc_diag::Level::Critical, lcc_diag::Subsystem::Commit, "lightroom_take_back", lcc_diag::Class::Top, &photos);
    Ok(Asked::Go(Job { stage: Stage::TakingBack { run, total, then: None }, source, cancel, span: Some(span) }))
}

enum Stage {
    TakingBack {
        run: Box<StartOverRun>,
        total: u64,
        /// The import that begins once the other one is taken back.
        then: Option<Box<(Order, Prepared, Option<Settled>)>>,
    },
    Importing {
        run: Box<Run>,
        stream: Box<LightroomStream>,
        missing: u64,
        /// The label set that was saved for it.
        label_set: Option<String>,
    },
    Over,
}

/// What a job is at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobPhase {
    TakingBack,
    Importing,
}

pub enum JobStep {
    /// Nothing was done: step again when what it waits for has ended.
    Waits(Wait),
    Working,
    /// The result of the command.
    Done(Result<Value>),
}

/// An import, or the taking back of one, that has begun. Dropped before it is done, it is left interrupted.
pub struct Job {
    stage: Stage,
    source: String,
    cancel: Arc<AtomicBool>,
    /// Diagnostics: the whole of it, on disk before it starts, with its real outcome.
    span: Option<lcc_diag::Span<'static>>,
}

impl Job {
    /// Do the next thing: at most one turn lands (a chunk of the import is applied and saved).
    pub fn step(&mut self, s: &mut Session, host: TurnHost) -> JobStep {
        let step = match crate::guard::catch("a catalog import", || self.step_logic(s, host)) {
            Ok(step) => step,
            Err(e) => JobStep::Done(Err(EngineError::Other(e))),
        };
        if let JobStep::Done(result) = &step {
            self.stage = Stage::Over;
            if let Some(span) = self.span.take() {
                span.finish(result.as_ref().map_or_else(crate::diag_outcome, |_| lcc_diag::Outcome::Ok));
            }
        }
        step
    }

    /// What it is at, and how many photos of how many it has gone through (0 of 0: not known).
    pub fn progress(&self) -> (JobPhase, u64, u64) {
        match &self.stage {
            Stage::TakingBack { run, total, .. } => {
                let c = run.counts();
                let done = [c.photos_removed, c.photos_already_gone, c.photos_restored, c.photos_kept_changed_since, c.photos_restore_gone];
                (JobPhase::TakingBack, done.into_iter().fold(0, u64::saturating_add), *total)
            }
            Stage::Importing { stream, .. } => (JobPhase::Importing, stream.passed().load(Ordering::Relaxed) as u64, stream.images() as u64),
            Stage::Over => (JobPhase::Importing, 0, 0),
        }
    }

    fn step_logic(&mut self, s: &mut Session, host: TurnHost) -> JobStep {
        let stop = self.cancel.load(Ordering::Relaxed);
        match &mut self.stage {
            Stage::TakingBack { run, then, .. } => {
                if stop {
                    run.cancel();
                }
                match run.step(s, host) {
                    OverStep::Waits(w) => JobStep::Waits(w),
                    OverStep::Progress(_) => JobStep::Working,
                    OverStep::Ended(ended) => {
                        let report = StartOverReport::of(s, ended, self.source.clone());
                        match then.take() {
                            None => JobStep::Done(result(report.status, &report, || report.stopped_message())),
                            Some(next) if report.status == Status::Complete => {
                                let (order, prepared, settled) = *next;
                                match order.importing(s, prepared, settled) {
                                    Ok(stage) => {
                                        self.stage = stage;
                                        JobStep::Working
                                    }
                                    Err(e) => JobStep::Done(Err(e)),
                                }
                            }
                            Some(_) => JobStep::Done(result(report.status, &report, || {
                                format!("{}. The new import did not begin", report.stopped_message())
                            })),
                        }
                    }
                }
            }
            Stage::Importing { run, stream, missing, label_set } => {
                if stop {
                    run.cancel();
                }
                match run.step(s, host, stream.as_mut()) {
                    Step::Waits(w) => JobStep::Waits(w),
                    Step::NeedsUnits | Step::Progress(_) => JobStep::Working,
                    Step::Ended(ended) => {
                        let told = Source {
                            path: stream.source().into(),
                            images: stream.images() as u64,
                            missing: *missing,
                            warnings: stream.warnings(),
                            settings_warnings: stream.settings_warnings(),
                            label_names: run.label_names().to_vec(),
                            label_set: label_set.take(),
                        };
                        let report = ImportReport::of(s, ended, told);
                        JobStep::Done(result(report.status, &report, || report.stopped_message()))
                    }
                }
            }
            Stage::Over => JobStep::Done(Err(EngineError::Other("the import is over".into()))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A window prepares on another thread, and counts there.
    #[test]
    fn what_is_worked_out_without_the_library_can_go_to_another_thread() {
        fn sent<T: Send>() {}
        sent::<Preparation>();
        sent::<Prepared>();
        sent::<Discard>();
        sent::<Catalog>();
    }
}
