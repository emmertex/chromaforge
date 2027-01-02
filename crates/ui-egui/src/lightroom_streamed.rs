//! The import of a Lightroom catalog into a library in a folder, and the taking back of one, as the window runs them: read on a
//! thread, then landed in parts from the frame loop, so that the app stays usable. The engine's
//! [`job`](lcc_engine::lightroom_import::job) does the work, the same for a command; here is when a step is taken, what the
//! activity row says, and where a question goes ([`crate::lightroom_ask`]).
//!
//! Nothing of it is a command that runs: a part lands between two frames, and waits (without failing) while an edit is in
//! progress or a backup is made.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use lcc_engine::EngineError;
use lcc_engine::import_question::{ImportQuestion, Question, StartOverCounts, StoppedHow};
use lcc_engine::import_turn::{TurnHost, Wait};
use lcc_engine::lightroom_import::job::{Asked, Discard, Job, JobPhase, JobStep, Order, Prepared, take_back};
use lcc_engine::lightroom_import::{FORGET, IMPORT, LabelReview, Request, START_OVER, StartOverRequest};
use lcc_engine::lightroom_job::LightroomProgress;
use serde_json::{Value, json};

use crate::i18n::tr;
use crate::lightroom_import::{Kind, LightroomTask, busy, say_where};
use crate::state::Dialog;
use crate::torn_notice::{StoppedTask, task_stopped};
use crate::{CommandError, LccApp};

/// How long the parts of one frame may take, the last one aside. (One part a frame in tests, to see what is between two.)
const FRAME: Duration = if cfg!(test) { Duration::ZERO } else { Duration::from_millis(8) };
/// How soon to look again at what it waits for.
const LOOK_AGAIN: Duration = Duration::from_millis(100);

#[cfg(test)]
thread_local! {
    /// Set by a test on the window's thread: the next reading or counting thread it starts panics.
    pub(crate) static PANIC_NEXT_WORKER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The streamed side of a [`LightroomTask`].
pub(crate) struct Streamed {
    work: Work,
    /// What the thread at work for it sends, once. Nothing sends when none is.
    rx: mpsc::Receiver<Found>,
    /// The command it was started with, and what it said: a question is answered by running it again.
    command: &'static str,
    params: Value,
    /// The library it is for.
    generation: u64,
    /// Started with `wait`: whoever waits gets the question as an error, and no dialog opens.
    waited: bool,
    /// Its question's dialog is up, or was: gone without an answer means no.
    shown: bool,
}

enum Found {
    Read(Box<lcc_engine::Result<Prepared>>),
    /// `None`: the counting was cancelled.
    Counted(Box<lcc_engine::Result<Option<ImportQuestion>>>),
    /// `None`: nothing to ask about the names.
    Names(Box<lcc_engine::Result<Option<ImportQuestion>>>),
}

enum Work {
    Reading(Box<Order>),
    Counting,
    /// The names of colour labels are read before the library that the catalog goes into is made.
    Names,
    /// Nothing of the library was changed, and nothing is until the answer.
    Asking {
        question: Box<ImportQuestion>,
        /// What was read, for an import that only waits for its yes.
        held: Option<Box<(Order, Prepared)>>,
    },
    Running(Box<Job>),
    /// The answer was yes, and the import could not begin.
    Refused(Box<EngineError>),
}

impl Streamed {
    fn new(app: &LccApp, work: Work, rx: mpsc::Receiver<Found>, command: &'static str, params: &Value, waited: bool) -> Box<Streamed> {
        Box::new(Streamed { work, rx, command, params: again(params), generation: app.session.library_generation(), waited, shown: false })
    }

    /// The question it waits for the answer to.
    pub(crate) fn question(&self) -> Option<&ImportQuestion> {
        match &self.work {
            Work::Asking { question, .. } => Some(question),
            _ => None,
        }
    }

    /// Whoever started it waits for it, and gets its question as an error: they run the command again with the answer.
    pub(crate) fn is_waited_for(&self) -> bool {
        self.waited
    }

    pub(crate) fn nobody_waits(&mut self) {
        self.waited = false;
    }

    fn phase(&self) -> &'static str {
        match &self.work {
            Work::Reading(_) | Work::Names => "reading",
            Work::Counting => "counting",
            Work::Asking { .. } => "asking",
            Work::Refused(_) => "importing",
            Work::Running(job) => match job.progress().0 {
                JobPhase::TakingBack => "takingBack",
                JobPhase::Importing => "importing",
            },
        }
    }

    /// Photos gone through and how many there are, or tables while the catalog is read (0 of 0: not known).
    fn progress(&self, read: &LightroomProgress) -> (u64, u64) {
        match &self.work {
            Work::Reading(_) => {
                let (_, done, total) = read.step();
                (done as u64, total as u64)
            }
            Work::Running(job) => {
                let (_, done, total) = job.progress();
                (done, total)
            }
            Work::Counting | Work::Names | Work::Asking { .. } | Work::Refused(_) => (0, 0),
        }
    }
}

/// `params` to run the command again with.
fn again(params: &Value) -> Value {
    let mut params = params.clone();
    if let Some(p) = params.as_object_mut() {
        p.remove("wait");
        p.remove("status");
    }
    params
}

/// The label set that `params` names was saved when the import began, so a run that goes on with it finds its own set there.
fn set_is_saved(params: &mut Value) {
    if let Some(p) = params.as_object_mut().filter(|p| p.contains_key("saveLabelSet")) {
        p.insert("replaceLabelSet".into(), json!(true));
    }
}

/// The reply to `status`.
pub(crate) fn status(task: &LightroomTask, streamed: &Streamed) -> Value {
    let (done, total) = streamed.progress(&task.progress);
    let mut status = json!({
        "running": true,
        "kind": task.kind.word(),
        "path": task.path,
        "phase": streamed.phase(),
        "done": done,
        "total": total,
        "fraction": if total == 0 { 0.0 } else { done.min(total) as f64 / total as f64 },
        "cancelled": task.is_cancelled(),
    });
    if let (Some(q), Some(o)) = (streamed.question(), status.as_object_mut()) {
        o.insert("question".into(), json!(q));
    }
    status
}

// ---- starting

/// A task that only waits for an answer gives way to a call: nothing of it has been done. Any other is in the way.
fn make_way(app: &mut LccApp) -> Result<(), CommandError> {
    stop_asking(app);
    Ok(busy(app)?)
}

/// The task only waits for an answer.
pub(crate) fn asks(app: &LccApp) -> bool {
    app.lightroom.as_ref().and_then(|t| t.streamed.as_ref()?.question()).is_some()
}

/// Drop the task if it only waits for an answer.
pub(crate) fn stop_asking(app: &mut LccApp) {
    if asks(app) {
        app.lightroom = None;
        crate::lightroom_ask::close(app);
    }
}

fn started(app: &mut LccApp, task: LightroomTask) -> Value {
    app.lightroom_last = None;
    app.lightroom_error = None;
    // (whoever imports into this library knows of its imports: it is not asked about again by itself)
    app.unfinished_offered = Some(app.session.library_generation());
    let reply = json!({"running": true, "kind": task.kind.word(), "path": task.path});
    app.lightroom = Some(task);
    reply
}

fn new_task(app: &LccApp, kind: Kind, source: &str, cancel: Arc<AtomicBool>, progress: LightroomProgress, streamed: Box<Streamed>) -> LightroomTask {
    let task = LightroomTask::streamed(&app.session, kind, source.into(), cancel, progress, streamed);
    show_progress(&task);
    task
}

/// `library.importLightroom` of a Lightroom catalog into a library in a folder: ask what can be asked before the catalog is
/// read, then read it.
pub(crate) fn start_import(app: &mut LccApp, request: Request, params: &Value, waited: bool, ctx: &egui::Context) -> Result<Value, CommandError> {
    if let Some(reply) = answered(app, &request, params, waited)? {
        return Ok(reply);
    }
    make_way(app)?;
    app.session.end_interaction()?;
    let source = request.path.to_string_lossy().into_owned();
    let order = match Order::of(&mut app.session, request)? {
        Asked::Go(order) => order,
        Asked::Count(what) => return start_counting(app, what, IMPORT, params, waited, ctx),
    };
    let preparation = order.preparation(&app.session);
    let (cancel, progress) = (Arc::new(AtomicBool::new(false)), LightroomProgress::default());
    let (tx, rx) = mpsc::channel();
    let (stop, seen, repaint) = (cancel.clone(), progress.clone(), ctx.clone());
    #[cfg(test)]
    let broken = PANIC_NEXT_WORKER.take();
    std::thread::Builder::new()
        .name("lc-lightroom-read".into())
        .spawn(move || {
            let read = lcc_engine::guard::catch("reading a Lightroom catalog", || {
                #[cfg(test)]
                assert!(!broken, "a test asked for a panic");
                preparation.run(&stop, &seen.catalog_total, &seen.catalog_done)
            });
            let _ = tx.send(Found::Read(Box::new(read.unwrap_or_else(|e| Err(EngineError::Other(e))))));
            repaint.request_repaint();
        })
        .map_err(|e| format!("could not start Lightroom import: {e}"))?;
    let streamed = Streamed::new(app, Work::Reading(Box::new(order)), rx, IMPORT, params, waited);
    let task = new_task(app, Kind::Import, &source, cancel, progress, streamed);
    Ok(started(app, task))
}

/// The answer to the import that waits for it: go on with what was read, to its next question if it has one. `None`: this call
/// is not that. `Err`: the answer can't be taken, and the import waits for another.
fn answered(app: &mut LccApp, request: &Request, params: &Value, waited: bool) -> Result<Option<Value>, CommandError> {
    let Some(task) = app.lightroom.as_mut() else { return Ok(None) };
    let Some(streamed) = task.streamed.as_mut() else { return Ok(None) };
    let Work::Asking { held: Some(held), .. } = &mut streamed.work else { return Ok(None) };
    let Some(order) = held.0.answered(request).filter(|_| streamed.generation == app.session.library_generation()) else { return Ok(None) };
    let next = match order.check(&app.session, &held.1) {
        Err(EngineError::NeedsConfirmation { question: Question::Import(question), .. }) => Some(question),
        checked => {
            checked?;
            None
        }
    };
    held.0 = order;
    streamed.params = again(params);
    // (counting stands in for the moment between two states: the next line replaces it)
    if let Work::Asking { held: Some(held), .. } = std::mem::replace(&mut streamed.work, Work::Counting) {
        if let Some(question) = next {
            (streamed.work, streamed.shown) = (Work::Asking { question, held: Some(held) }, false);
        } else {
            let (order, prepared) = *held;
            match order.begin(&mut app.session, prepared, task.cancel.clone()) {
                Ok(job) => {
                    streamed.work = Work::Running(Box::new(job));
                    set_is_saved(&mut streamed.params);
                }
                Err(e) => streamed.work = Work::Refused(Box::new(e)),
            }
        }
    }
    streamed.waited = waited;
    let reply = json!({"running": true, "kind": task.kind.word(), "path": task.path});
    crate::lightroom_ask::close(app);
    Ok(Some(reply))
}

/// Read the names of colour labels in a catalog that goes into a library still to be made, and ask about those that mean
/// nothing. `command`, with `params`, makes the library and imports: with the answers, or, when there is nothing to ask,
/// at once.
pub(crate) fn start_label_review(
    app: &mut LccApp,
    review: LabelReview,
    command: &'static str,
    params: &Value,
    ctx: &egui::Context,
) -> Result<Value, CommandError> {
    make_way(app)?;
    let (cancel, progress) = (Arc::new(AtomicBool::new(false)), LightroomProgress::default());
    let (tx, rx) = mpsc::channel();
    let (stop, repaint, source) = (cancel.clone(), ctx.clone(), review.path().to_string_lossy().into_owned());
    #[cfg(test)]
    let broken = PANIC_NEXT_WORKER.take();
    std::thread::Builder::new()
        .name("lc-lightroom-labels".into())
        .spawn(move || {
            let found = lcc_engine::guard::catch("reading the labels of a Lightroom catalog", || {
                #[cfg(test)]
                assert!(!broken, "a test asked for a panic");
                review.run(&stop)
            });
            let _ = tx.send(Found::Names(Box::new(found.unwrap_or_else(|e| Err(EngineError::Other(e))))));
            repaint.request_repaint();
        })
        .map_err(|e| format!("could not start Lightroom import: {e}"))?;
    let streamed = Streamed::new(app, Work::Names, rx, command, params, false);
    let task = new_task(app, Kind::Import, &source, cancel, progress, streamed);
    Ok(started(app, task))
}

/// `library.startOverImport`.
pub(crate) fn start_taking_back(app: &mut LccApp, params: &Value, waited: bool, ctx: &egui::Context) -> Result<Value, CommandError> {
    let StartOverRequest { import, confirm_discard, confirm_not_live } = StartOverRequest::parse(params)?;
    make_way(app)?;
    app.session.end_interaction()?;
    let source = app.session.catalog.import(import).map(|rec| rec.header.source.clone()).unwrap_or_default();
    let cancel = Arc::new(AtomicBool::new(false));
    match take_back(&mut app.session, import, confirm_discard, confirm_not_live, cancel.clone())? {
        Asked::Count(what) => start_counting(app, what, START_OVER, params, waited, ctx),
        Asked::Go(job) => {
            let streamed = Streamed::new(app, Work::Running(Box::new(job)), mpsc::channel().1, START_OVER, params, waited);
            let task = new_task(app, Kind::TakeBack, &source, cancel, LightroomProgress::default(), streamed);
            Ok(started(app, task))
        }
    }
}

/// Count what taking an import back would do, on a copy of the catalog, with its question up meanwhile.
fn start_counting(
    app: &mut LccApp,
    what: Discard,
    command: &'static str,
    params: &Value,
    waited: bool,
    ctx: &egui::Context,
) -> Result<Value, CommandError> {
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel();
    let (catalog, stop, repaint, of) = (app.session.catalog.clone(), cancel.clone(), ctx.clone(), what.clone());
    #[cfg(test)]
    let broken = PANIC_NEXT_WORKER.take();
    std::thread::Builder::new()
        .name("lc-lightroom-count".into())
        .spawn(move || {
            let counted = lcc_engine::guard::catch("counting what an import did", || {
                #[cfg(test)]
                assert!(!broken, "a test asked for a panic");
                of.count(&catalog, &stop)
            });
            let _ = tx.send(Found::Counted(Box::new(counted.unwrap_or_else(|e| Err(EngineError::Other(e))))));
            repaint.request_repaint();
        })
        .map_err(|e| format!("could not count what the import did: {e}"))?;
    let streamed = Streamed::new(app, Work::Counting, rx, command, params, waited);
    let source = what.source.clone();
    let task = new_task(app, Kind::TakeBack, &source, cancel, LightroomProgress::default(), streamed);
    let reply = started(app, task);
    let empty = ImportQuestion::Discard { import: what.import, source, counts: StartOverCounts::default() };
    show_question(app, &empty, true);
    Ok(reply)
}

/// `library.forgetImport`: one short turn, made at once.
pub(crate) fn forget(app: &mut LccApp, params: &Value) -> Result<Value, CommandError> {
    make_way(app)?;
    let reply = app.session.execute(FORGET, params)?;
    crate::read_originals::wake(app);
    Ok(reply)
}

// ---- the frame

/// Open the question's dialog once nothing else is up, or put the counts into the one that is.
fn show_question(app: &mut LccApp, question: &ImportQuestion, counting: bool) {
    let Some(streamed) = app.lightroom.as_mut().and_then(|t| t.streamed.as_mut()) else { return };
    let up = crate::lightroom_ask::is_up(app.ui.dialog.as_ref());
    // (the one that is up already holds what has been chosen in it)
    let same = |d: &Dialog| matches!(d, Dialog::LightroomQuestion { question: of, counting: was, .. } if **of == *question && *was == counting);
    if streamed.waited || (app.ui.dialog.is_some() && !up) || (streamed.shown && app.ui.dialog.as_ref().is_some_and(same)) {
        return;
    }
    streamed.shown = true;
    let (command, params) = (streamed.command, streamed.params.clone());
    app.ui.dialog = Some(crate::lightroom_ask::dialog(app, question.clone(), counting, command, params));
}

/// What the activity row says.
fn show_progress(task: &LightroomTask) {
    let Some(streamed) = &task.streamed else { return };
    let (done, total) = streamed.progress(&task.progress);
    task.guard.progress(done, total);
    task.guard.detail(match &streamed.work {
        Work::Reading(_) | Work::Names => tr("Reading Lightroom catalog…"),
        Work::Counting => tr("Counting what would be taken back…"),
        Work::Asking { .. } => tr("Waiting for your answer"),
        Work::Refused(_) => "",
        Work::Running(job) => match job.progress().0 {
            JobPhase::TakingBack => tr("Taking back what was imported…"),
            JobPhase::Importing => tr("Adding Lightroom photos…"),
        },
    });
}

/// What a frame did with the task.
enum Now {
    /// Another frame goes on at once.
    GoesOn,
    /// Nothing to do before something else has happened.
    Waits,
    /// Its question was closed without an answer, which means no.
    Dismissed,
    /// There is nothing to ask before the library is made: on to the command.
    Asked,
    Ended(lcc_engine::Result<Value>, Option<JobPhase>),
}

/// One frame of the task. It is put back unless it has ended.
pub(crate) fn tick(app: &mut LccApp, ctx: &egui::Context, mut task: LightroomTask, mut streamed: Box<Streamed>) {
    let now = advance(app, &task, &mut streamed);
    let asks = streamed.question().cloned();
    task.streamed = Some(streamed);
    show_progress(&task);
    match now {
        Now::Ended(result, phase) => return ended(app, ctx, task, result, phase),
        Now::Dismissed => {
            let mut value = json!({"cancelled": true});
            say_where(app, &task, &mut value);
            app.lightroom_last = Some(value);
            return;
        }
        Now::Asked => {
            let Some((command, mut params)) = task.streamed.as_ref().map(|s| (s.command, s.params.clone())) else { return };
            if let Some(p) = params.as_object_mut() {
                p.remove("reviewLabels");
            }
            // (it is over: the library can be made)
            drop(task);
            if app.run_reported(ctx, command, params).is_none() && app.lightroom.is_none() && app.lightroom_last.is_none() {
                let why = app.failed_command.as_ref().filter(|(id, _)| id == command).map(|(_, why)| why.clone());
                // (a caller that waits gets the failure as one)
                app.lightroom_error = why.clone().map(CommandError::from);
                app.lightroom_last = Some(json!({"error": why}));
            }
            return;
        }
        Now::GoesOn => ctx.request_repaint(),
        Now::Waits => ctx.request_repaint_after(LOOK_AGAIN),
    }
    app.lightroom = Some(task);
    if let Some(question) = asks {
        show_question(app, &question, false);
    }
}

fn stopped() -> EngineError {
    EngineError::Cancelled("cancelled".into())
}

fn advance(app: &mut LccApp, task: &LightroomTask, streamed: &mut Streamed) -> Now {
    let ends = |e| Now::Ended(Err(e), None);
    if !matches!(streamed.work, Work::Running(_)) {
        if task.is_cancelled() {
            return ends(stopped());
        }
        // (the library was opened again after an internal error and the window has not taken that yet: it ends this task
        // and its notice says so, which "a different catalog" here would leave out of it)
        if app.session.tear_waits() {
            return Now::Waits;
        }
        if streamed.generation != app.session.library_generation() {
            return ends(EngineError::Other(tr("Lightroom import belongs to a different open catalog").into()));
        }
    }
    // (also while it counts, and before the counts would open it again)
    if matches!(streamed.work, Work::Counting | Work::Asking { .. }) && streamed.shown && !crate::lightroom_ask::is_up(app.ui.dialog.as_ref()) {
        return Now::Dismissed;
    }
    match std::mem::replace(&mut streamed.work, Work::Counting) {
        Work::Refused(e) => ends(*e),
        asking @ Work::Asking { .. } => {
            streamed.work = asking;
            Now::Waits
        }
        waiting @ (Work::Reading(_) | Work::Counting | Work::Names) => match (streamed.rx.try_recv(), waiting) {
            (Err(mpsc::TryRecvError::Empty), waiting) => {
                streamed.work = waiting;
                Now::Waits
            }
            (Ok(Found::Read(read)), Work::Reading(order)) => {
                let begun = (*read).and_then(|prepared| {
                    Ok(match order.check(&app.session, &prepared) {
                        Err(EngineError::NeedsConfirmation { question: Question::Import(question), .. }) => {
                            Work::Asking { question, held: Some(Box::new((*order, prepared))) }
                        }
                        asked => {
                            asked?;
                            let job = order.begin(&mut app.session, prepared, task.cancel.clone())?;
                            set_is_saved(&mut streamed.params);
                            Work::Running(Box::new(job))
                        }
                    })
                });
                match begun {
                    Ok(work) => {
                        streamed.work = work;
                        Now::GoesOn
                    }
                    Err(e) => ends(e),
                }
            }
            (Ok(Found::Names(found)), _) => match *found {
                Ok(Some(question)) => {
                    streamed.work = Work::Asking { question: Box::new(question), held: None };
                    Now::GoesOn
                }
                Ok(None) => Now::Asked,
                Err(e) => ends(e),
            },
            (Ok(Found::Counted(counted)), _) => match *counted {
                Ok(Some(question)) => {
                    streamed.work = Work::Asking { question: Box::new(question), held: None };
                    Now::GoesOn
                }
                Ok(None) => ends(stopped()),
                Err(e) => ends(e),
            },
            _ => ends(EngineError::Other(tr("Lightroom worker stopped unexpectedly").into())),
        },
        Work::Running(mut job) => {
            let began = Instant::now();
            let now = loop {
                // (once it is over it no longer knows what it was at)
                let (phase, ..) = job.progress();
                match job.step(&mut app.session, TurnHost::Frame) {
                    JobStep::Done(result) => break Now::Ended(result, Some(phase)),
                    JobStep::Waits(Wait::Backup | Wait::Interaction | Wait::OtherCommand) => break Now::Waits,
                    JobStep::Working if began.elapsed() >= FRAME => break Now::GoesOn,
                    JobStep::Working => {}
                }
            };
            streamed.work = Work::Running(job);
            now
        }
    }
}

// ---- the end

fn ended(app: &mut LccApp, ctx: &egui::Context, mut task: LightroomTask, result: lcc_engine::Result<Value>, phase: Option<JobPhase>) {
    let Some(streamed) = task.streamed.take() else { return };
    if crate::lightroom_ask::is_up(app.ui.dialog.as_ref()) && streamed.shown {
        crate::lightroom_ask::close(app);
    }
    // (they waited for the end of it: whether they still do is looked at when they begin)
    if phase.is_some() {
        crate::read_originals::wake(app);
    }
    let e = match result {
        Ok(mut value) => {
            say_where(app, &task, &mut value);
            app.lightroom_last = Some(value.clone());
            match task.kind {
                Kind::TakeBack => app.toast(ctx, crate::lightroom_ask::taken_back_message(&value)),
                _ => {
                    let message = crate::lightroom_ask::complete_message(&value);
                    app.lightroom_result = Some(crate::lightroom_ask::result_dialog(&value, &message));
                    crate::lightroom_import::show_result(app);
                    app.toast(ctx, message);
                }
            }
            return;
        }
        Err(e) => e,
    };
    let cancelled = matches!(&e, EngineError::Cancelled(_) | EngineError::ImportStopped { how: StoppedHow::Cancelled, .. });
    let error = CommandError { message: e.to_string(), kind: e.kind(), data: e.wire_data() };
    // (as the reply to a command that waited says it)
    let mut value = error.reply();
    if let Some(o) = value.as_object_mut() {
        o.remove("ok");
        if cancelled {
            o.insert("cancelled".into(), json!(true));
        }
    }
    say_where(app, &task, &mut value);
    app.lightroom_last = Some(value);
    app.lightroom_error = Some(error);
    let taking_back = phase == Some(JobPhase::TakingBack);
    match e {
        EngineError::Cancelled(_) => app.toast(ctx, tr("Lightroom import cancelled")),
        EngineError::ImportStopped { how: StoppedHow::Cancelled, report, .. } => {
            // (cancelled before the first part was recorded: nothing came in, and there is nothing to continue)
            let nothing_in = !taking_back && !crate::lightroom_ask::has_record(&report);
            let message = if nothing_in { tr("Lightroom import cancelled") } else { crate::lightroom_ask::cancelled_message(taking_back) };
            app.toast(ctx, message);
        }
        // (the notice of the reopen says that it was stopped, and the unfinished import is asked about after that)
        EngineError::ImportStopped { how: StoppedHow::Interrupted, .. } if app.session.tear_waits() => {
            task_stopped(app, StoppedTask::LightroomImport)
        }
        // (the library was closed or opened again without one)
        EngineError::ImportStopped { how: StoppedHow::Interrupted, msg, .. } => app.toast_error(ctx, msg),
        // (whoever waits for it has the error, and goes on by a call: no dialog waits for them)
        EngineError::ImportStopped { .. } if streamed.waited => {}
        EngineError::ImportStopped { report, .. } => {
            app.lightroom_result = Some(crate::lightroom_ask::stopped_dialog(&report, taking_back, streamed.command, streamed.params));
            crate::lightroom_import::show_result(app);
        }
        // (something else began in the meantime: asked as at the start)
        EngineError::NeedsConfirmation { question: Question::Import(question), .. } if !streamed.waited => {
            app.lightroom_result = Some(crate::lightroom_ask::dialog(app, *question, false, streamed.command, streamed.params));
            crate::lightroom_import::show_result(app);
        }
        e if task.kind == Kind::TakeBack => app.toast_error(ctx, e.to_string()),
        e => crate::lightroom_import::terminal(app, ctx, &task, json!({"error": e.to_string()})),
    }
}
