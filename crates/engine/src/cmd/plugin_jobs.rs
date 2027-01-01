//! Plug-in jobs: a command declared `"job": true` runs on a worker of its own with a row in the
//! activity stack ("{command} ({plugin})"), so the window stays responsive. Its `job.*` host calls
//! move the row's bar, count and detail line; counting photos makes the row a batch, with the time
//! left and a summary at the end. The row's ✕ (or `activity.cancel`) stops the job between calls:
//! `job.cancelled` says so, every other host call fails with "cancelled", and a reply
//! `{continue: state}` is not called again. Quit Anyway stops it the same way, as a shutdown
//! (`job.stopReason`, "shutting down"), and Switch Anyway as a catalog switch (`"switch"`, "switching catalogs");
//! either gives it the plug-in window
//! ([`crate::activity::PLUGIN_QUIT_WINDOW`]) to reply; past it the app stops waiting, and what the
//! job held is dropped.
//!
//! A job may read the catalog; its `metadata.setStandard` and `library.add` are held and applied
//! when it ends, as one undo step ([`super::plugin_held`]). Its reads are
//! relayed to the session's thread like a `program.end` hook's
//! ([`super::plugin_programs::answer_requests`]); a session nobody answers for (headless MCP or
//! CLI) refuses them at once, so those run a job with `wait: true`, on the caller's thread.
//!
//! When a job ends, how it went waits in [`take_finished`] for the app to show it (the last
//! reply's `message`, or the error, which the plug-in's log has too).
//!
//! Work a plug-in queues with `job.spawn` ([`spawn`]) runs the same way, on its job handler
//! (`{"hook": "job", "label", "state"}`): each item gets its row when it is queued (✕ on a
//! waiting one drops it), and a plug-in's items run one after another on a `plugin-job` thread
//! of their own, holding their catalog writes like a job until the item ends. Each reply `{continue: state}` ends a slice: the call goes back to the manager
//! before the next one begins, so a hook that arrives meanwhile ([`begin_hook`]) waits for the
//! slice to end and runs before the next, instead of failing because the plug-in is busy. Hooks
//! on the session's thread wait at most [`SESSION_HOOK_WAIT`] in all (over one import or
//! export), so a long slice can't hold the window: past it, the hook fails as busy.
//!
//! Quit Anyway (and Switch Anyway) stops queued work like a job: the running item gets the shutdown (or switch) signal
//! and the plug-in window (past it the app stops waiting, drops what it held); still-queued items are dropped unrun; the
//! plug-in's log names each.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use lcc_plugins::{HostApi, JobReporter, JobUnit, Manager, PendingCall, StartRequest, refused_in_a_job};
use serde_json::{Value, json};

use super::plugin_held::{self, Held, Holding};
use super::plugin_programs::{answered, relay_sender};
use super::plugins::{RelayHost, Relayed, SessionHost, manager_for};
use crate::Session;
use crate::activity::{Activity, Cancel, StopReason, TaskGuard, Unit};

/// How long a relayed catalog read waits for the session's thread.
const ANSWER_WAIT: Duration = Duration::from_secs(60);
/// Ended jobs kept for the app to show ([`take_finished`]); a session that never asks keeps the newest.
const MAX_FINISHED: usize = 20;
/// The row's label: both names are the plug-in's, which no catalog translates.
const LABEL: &str = "{command} ({plugin})";

/// Jobs that ended since their session last looked, oldest first, with the activity registry of
/// the session that started each.
static FINISHED: Mutex<VecDeque<(Activity, Value)>> = Mutex::new(VecDeque::new());
/// Jobs running on a worker now.
static RUNNING: AtomicUsize = AtomicUsize::new(0);
/// How long a hook on a worker waits for a slice of its plug-in's queued work to end ([`begin_hook`]).
pub(super) const HOOK_WAIT: Duration = Duration::from_secs(600);
/// How long hooks on the session's thread wait in all, over one import or export: the window
/// doesn't redraw meanwhile.
pub(super) const SESSION_HOOK_WAIT: Duration = Duration::from_secs(15);
/// How often a waiting hook, or a queued slice waiting for its plug-in, looks again.
const WAIT_STEP: Duration = Duration::from_millis(10);
/// How long a slice's end waits for the hooks waiting for it to take the plug-in.
const GIVE_WAY: Duration = Duration::from_secs(5);

/// One item of work a plug-in queued with `job.spawn`.
struct Queued {
    label: String,
    plugin_name: String,
    /// The handler's request: `{"hook": "job", "label", "state"}`.
    request: Value,
    row: Row,
    /// The session's activity stack, for [`take_finished`].
    activity: Activity,
    host: JobHost,
    /// First slice has begun (row's lapse line says what became of it, [`TaskGuard::wind_down`]).
    started: Arc<AtomicBool>,
}

/// A plug-in's queued work, while a worker runs it: there is one while it has items.
struct Queue {
    library: String,
    plugin: String,
    items: VecDeque<Queued>,
    /// An item is running now (its slice, or between two).
    current: bool,
    /// A slice is running now (or about to begin): what a hook may wait for ([`begin_hook`]).
    slice: bool,
}

/// The plug-ins with queued work, each with its worker.
static QUEUES: Mutex<Vec<Queue>> = Mutex::new(Vec::new());
/// Hooks waiting for a plug-in that runs a slice of its queued work: `(library, plug-in)`, once
/// per waiting hook.
static WAITERS: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

fn queues() -> std::sync::MutexGuard<'static, Vec<Queue>> {
    QUEUES.lock().unwrap_or_else(PoisonError::into_inner)
}

fn waiters() -> std::sync::MutexGuard<'static, Vec<(String, String)>> {
    WAITERS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether plug-in `id` of `library` runs a slice of its queued work now.
fn slice_running(library: &str, id: &str) -> bool {
    queues().iter().any(|q| q.library == library && q.plugin == id && q.slice)
}

/// Marks whether plug-in `id` of `library` runs a slice now ([`Queue::slice`]).
fn set_slice(library: &str, id: &str, on: bool) {
    if let Some(q) = queues().iter_mut().find(|q| q.library == library && q.plugin == id) {
        q.slice = on;
    }
}

/// A hook in [`WAITERS`] while it lives.
struct Waiter(String, String);

impl Waiter {
    fn new(library: &str, id: &str) -> Waiter {
        waiters().push((library.to_string(), id.to_string()));
        Waiter(library.to_string(), id.to_string())
    }
}

impl Drop for Waiter {
    fn drop(&mut self) {
        let mut w = waiters();
        if let Some(i) = w.iter().position(|(l, p)| *l == self.0 && *p == self.1) {
            w.remove(i);
        }
    }
}

/// Begins a hook's call of plug-in `id` with `begin`. While the plug-in runs a slice of its
/// queued work, the hook waits for the slice to end (until `until`: [`HOOK_WAIT`] from now on a
/// worker, one [`SESSION_HOOK_WAIT`] deadline per import or export on the session's thread),
/// `host.waiting()` on each look (a host on the session's thread answers the slice's relayed
/// requests), and goes before the next slice. Busy otherwise (a command, another hook) or once
/// `until` has passed: the error, as before.
pub(super) fn begin_hook<T>(
    library: &str,
    id: &str,
    host: &mut dyn HostApi,
    until: Instant,
    mut begin: impl FnMut(&mut Manager) -> Result<T, lcc_plugins::Error>,
) -> Result<T, lcc_plugins::Error> {
    let mut waiting: Option<Waiter> = None;
    loop {
        let r = begin(manager_for(library).get_or_insert_with(Manager::in_memory));
        match r {
            Err(lcc_plugins::Error::Busy(..)) if Instant::now() < until && slice_running(library, id) => {
                if waiting.is_none() {
                    waiting = Some(Waiter::new(library, id));
                }
                host.waiting();
                std::thread::sleep(WAIT_STEP);
            }
            r => return r,
        }
    }
}

/// Queues `req` for its plug-in's job handler (see the module docs): `{job: its row's id, queued:
/// items ahead of it}`. `host` is what its calls get; `activity` the stack its row goes in.
/// The item's calls run with a [`JobHost`]: relayed requests are refused at once in a session
/// nobody answers for, and wait at most [`ANSWER_WAIT`] otherwise.
pub(super) fn spawn(library: &str, activity: &Activity, host: RelayHost, req: lcc_plugins::SpawnRequest) -> Result<Value, String> {
    let lcc_plugins::SpawnRequest { plugin, plugin_name, label, request } = req;
    let mut g = queues();
    let at = g.iter().position(|q| q.library == library && q.plugin == plugin);
    let ahead = at.and_then(|i| g.get(i)).map_or(0, |q| q.items.len() + usize::from(q.current));
    if ahead >= lcc_plugins::MAX_SPAWNED {
        return Err(format!("{ahead} items are queued already, the most a plug-in may have; queue more once some have run"));
    }
    let row = Row::on(activity, &label, &plugin_name);
    // quit prompt names a plug-in's queued work once, not per item
    row.guard.name("queued", &plugin_name);
    let started = Arc::new(AtomicBool::new(false));
    {
        let (library, plugin, label, started, window) =
            (library.to_string(), plugin.clone(), label.clone(), started.clone(), activity.plugin_window());
        row.guard.wind_down(move |why| {
            // a never-run item is counted when the worker drops it
            if !started.load(Ordering::Acquire) {
                return;
            }
            let left = queued_items(&library, &plugin);
            let rest = match left {
                0 => String::new(),
                1 => "; the 1 item still queued is dropped".to_string(),
                n => format!("; the {n} items still queued are dropped"),
            };
            let (what, told) = told(why);
            quit_log(
                &library,
                &plugin,
                format!("{what}: queued work \"{label}\" didn't reply within {window:?} of being told {told}; the app stopped waiting for it, and its held catalog writes are dropped{rest}"),
            );
        });
    }
    let id = row.guard.id();
    let item = Queued { label, plugin_name, request, row, activity: activity.clone(), host: JobHost(host), started };
    match at.and_then(|i| g.get_mut(i)) {
        Some(q) => q.items.push_back(item),
        None => {
            g.push(Queue { library: library.to_string(), plugin: plugin.clone(), items: VecDeque::from([item]), current: false, slice: false });
            // counted before the thread can end, so the count never goes below zero
            RUNNING.fetch_add(1, Ordering::Relaxed);
            let (lib, id) = (library.to_string(), plugin.clone());
            if let Err(e) = std::thread::Builder::new().name("plugin-job".into()).spawn(move || work_through(&lib, &id)) {
                RUNNING.fetch_sub(1, Ordering::Relaxed);
                g.retain(|q| !(q.library == library && q.plugin == plugin));
                return Err(format!("no thread to run the job on ({e})"));
            }
        }
    }
    Ok(json!({"job": id, "queued": ahead}))
}

/// Items of plug-in `id` in `library` queued and not started.
fn queued_items(library: &str, id: &str) -> usize {
    queues().iter().find(|q| q.library == library && q.plugin == id).map_or(0, |q| q.items.len())
}

/// The worker of plug-in `id`'s queued work: runs the items in turn, and ends (its queue gone)
/// once none is left.
fn work_through(library: &str, id: &str) {
    // uncounted however the thread ends, a panic included
    let _running = Running;
    // a panic here takes the queue with it: nothing would serve its items any more
    let _served = Served(library.to_string(), id.to_string());
    loop {
        let item = {
            let mut g = queues();
            let Some(i) = g.iter().position(|q| q.library == library && q.plugin == id) else { return };
            let next = g.get_mut(i).and_then(|q| {
                q.current = false;
                q.items.pop_front()
            });
            match next {
                Some(item) => {
                    if let Some(q) = g.get_mut(i) {
                        q.current = true;
                    }
                    item
                }
                None => {
                    g.remove(i);
                    return;
                }
            }
        };
        run_queued(library, id, item);
    }
}

/// The worker of a plug-in's queue ([`work_through`]): when it unwinds, the queue goes (its
/// waiting items' rows with it), so later work starts a worker of its own and no hook waits for
/// a slice that never ends.
struct Served(String, String);

impl Drop for Served {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            return;
        }
        // (taken out under the lock, dropped after it: their rows end on the activity stack)
        let gone: Vec<Queue> = {
            let mut g = queues();
            let (gone, kept) = std::mem::take(&mut *g).into_iter().partition(|q| q.library == self.0 && q.plugin == self.1);
            *g = kept;
            gone
        };
        drop(gone);
    }
}

/// Runs one queued item to its end, slice by slice (see the module docs), and reports how it went
/// for [`take_finished`].
fn run_queued(library: &str, id: &str, item: Queued) {
    let Queued { label, plugin_name, mut request, row, activity, host, started } = item;
    // its catalog writes are held across its slices and applied when the item ends, as a job's are
    let mut host = Holding::new(host);
    let r = loop {
        if row.cancelled() {
            break Err(lcc_plugins::Error::Cancelled);
        }
        let mut call = match begin_slice(library, id, &label, &request, &row) {
            Ok(c) => {
                started.store(true, Ordering::Release);
                c
            }
            Err(e) => {
                if !matches!(e, lcc_plugins::Error::Cancelled) {
                    manager_for(library).get_or_insert_with(Manager::in_memory).log_line(id, format!("job \"{label}\" could not run: {e}"));
                }
                break Err(e);
            }
        };
        let outcome = run_guarded(&mut call, &mut host, &row);
        let r = manager_for(library).get_or_insert_with(Manager::in_memory).end(call, Some(outcome));
        set_slice(library, id, false);
        match r {
            Ok(v) => match v.get("continue") {
                None => break Ok(v),
                Some(_) if row.cancelled() => break Err(lcc_plugins::Error::Cancelled),
                Some(state) => {
                    request["state"] = state.clone();
                    give_way(library, id);
                }
            },
            Err(e) => break Err(e),
        }
    };
    // past its Quit Anyway window the app gives up on it: what it held is dropped
    let in_time = row.guard.finish_in_time();
    let ran = started.load(Ordering::Acquire);
    let by_app = row.guard.stop_reason().filter(|w| w.by_app());
    if let Some(why) = by_app
        && ran
    {
        let how = match (&r, in_time) {
            (_, false) => "ended after its window; its held catalog writes are dropped",
            (Ok(_), true) => "replied within its window",
            (Err(_), true) => "stopped within its window",
        };
        quit_log(library, id, format!("{}: queued work \"{label}\" {how}", told(why).0));
    } else if let Some(why) = by_app {
        // logged before its row goes, so it lands before the wait ends
        quit_log(library, id, format!("{}: queued work \"{label}\" was dropped without running", told(why).0));
    }
    let Holding { inner: job, held } = host;
    let settled = settle(held, r.is_ok() && in_time, &format!("{label} ({plugin_name})"), |h, l| {
        job.reachable()?;
        job.0.ask_within(Relayed::ApplyHeld(plugin_held::handoff(h, l.to_string())), &Value::Null, ANSWER_WAIT)
    });
    let mut ended = report(row.guard.id(), id, &plugin_name, "", &label, &r, settled);
    ended["command"] = Value::Null;
    ended["spawned"] = json!(true);
    // the row goes before the report, so whoever reads the report sees the row gone
    row.end();
    let mut f = FINISHED.lock().unwrap_or_else(PoisonError::into_inner);
    if f.len() >= MAX_FINISHED {
        f.pop_front();
    }
    f.push_back((activity, ended));
}

/// Begins the next slice, waiting while the plug-in is busy (a hook, a command) for as long as
/// the item isn't cancelled. Marked as a slice ([`Queue::slice`]) from just before it begins,
/// so a hook that finds the plug-in busy with it waits.
fn begin_slice(library: &str, id: &str, label: &str, request: &Value, row: &Row) -> Result<PendingCall, lcc_plugins::Error> {
    loop {
        set_slice(library, id, true);
        let r = manager_for(library).get_or_insert_with(Manager::in_memory).begin_spawned(id, label, request.clone());
        if r.is_err() {
            set_slice(library, id, false);
        }
        match r {
            Err(lcc_plugins::Error::Busy(..)) if !row.cancelled() => std::thread::sleep(WAIT_STEP),
            Err(lcc_plugins::Error::Busy(..)) => return Err(lcc_plugins::Error::Cancelled),
            r => return r,
        }
    }
}

/// Between two slices: lets the hooks waiting for plug-in `id` take it first (each looks every
/// [`WAIT_STEP`]), for up to [`GIVE_WAY`].
fn give_way(library: &str, id: &str) {
    let started = Instant::now();
    while started.elapsed() < GIVE_WAY && waiters().iter().any(|(l, p)| l == library && p == id) {
        let taken = manager_for(library).as_ref().is_some_and(|m| m.is_busy(id));
        if taken {
            // a hook has it: the next slice waits for it in `begin_slice`
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Whether a job runs on a worker (the app then answers its requests often).
pub fn running() -> bool {
    RUNNING.load(Ordering::Relaxed) > 0
}

/// The jobs session `s` started that ended since the last call, oldest first: `{job, plugin, pluginName, command,
/// label, ok: the last reply | error | cancelled: true}`. Their plug-ins' own fields are synced
/// into `s`'s catalog first (a job may have set them).
pub fn take_finished(s: &mut Session) -> Vec<Value> {
    let ended: Vec<Value> = {
        let mut f = FINISHED.lock().unwrap_or_else(PoisonError::into_inner);
        let (mine, others): (VecDeque<_>, VecDeque<_>) = f.drain(..).partition(|(a, _)| a.is(&s.activity));
        *f = others;
        mine.into_iter().map(|(_, v)| v).collect()
    };
    if !ended.is_empty() {
        super::plugins::sync_fields(s);
    }
    ended
}

/// The job's row, as its `job.*` calls see it.
struct Row {
    guard: TaskGuard,
    /// The job counted items: its row is a batch, with a summary at the end.
    counted: AtomicBool,
}

impl JobReporter for Row {
    fn progress(&self, done: u64, total: u64, unit: JobUnit) {
        self.guard.set_unit(match unit {
            JobUnit::Count => Unit::Count,
            JobUnit::Bytes => Unit::Bytes,
            JobUnit::Percent => Unit::Percent,
        });
        self.guard.progress(done, total);
    }
    fn detail(&self, text: &str) {
        self.guard.detail(text);
    }
    fn item_done(&self) {
        self.counted.store(true, Ordering::Relaxed);
        self.guard.item_done();
    }
    fn item_failed(&self, why: &str) {
        self.counted.store(true, Ordering::Relaxed);
        self.guard.item_failed(why);
    }
    fn cancelled(&self) -> bool {
        self.guard.is_cancelled()
    }
    fn shutting_down(&self) -> bool {
        self.guard.stop_reason() == Some(StopReason::Shutdown)
    }
    fn switching_catalogs(&self) -> bool {
        self.guard.stop_reason() == Some(StopReason::Switch)
    }
}

impl Row {
    /// [`JobReporter::cancelled`].
    fn cancelled(&self) -> bool {
        self.guard.is_cancelled()
    }
}

impl Row {
    fn new(s: &Session, call: &PendingCall) -> Row {
        Row::on(&s.activity, call.job_label().unwrap_or_default(), call.plugin_name())
    }

    /// A row in `activity` for job `label` of plug-in `plugin_name`.
    fn on(activity: &Activity, label: &str, plugin_name: &str) -> Row {
        let guard = activity.start_batch("pluginJob", LABEL, Cancel::Yes);
        guard.name("command", label);
        guard.name("plugin", plugin_name);
        Row { guard, counted: AtomicBool::new(false) }
    }

    /// The job ended: a batch summary only when it counted items (its message says the rest).
    fn end(self) {
        if !self.counted.load(Ordering::Relaxed) {
            self.guard.reports_itself();
        }
    }
}

/// What a job on a worker sees: catalog reads relayed to the session's thread when the app answers
/// them (refused at once otherwise), the session's desktop to look programs up. Its writes are
/// held by a [`Holding`] around it; the other writes and starts are refused (`lcc_plugins` refuses
/// them first in a job).
struct JobHost(RelayHost);

impl JobHost {
    fn reachable(&self) -> Result<(), String> {
        if answered() { Ok(()) } else { Err("the catalog can't be reached from a job in this session; run the job with wait: true".into()) }
    }
}

#[deny(clippy::missing_trait_methods)]
impl HostApi for JobHost {
    fn catalog(&mut self, method: &str, params: &Value) -> Result<Value, String> {
        self.reachable()?;
        self.0.ask_within(Relayed::Catalog(method.to_string()), params, ANSWER_WAIT)
    }
    // (the two held writes: a `Holding` around this host takes them before they get here)
    fn set_metadata(&mut self, _: &Value) -> Result<Value, String> {
        Err(refused_in_a_job("metadata.setStandard"))
    }
    fn library_add(&mut self, _: &Value) -> Result<Value, String> {
        Err(refused_in_a_job("library.add"))
    }
    fn library_remove(&mut self, _: &Value) -> Result<Value, String> {
        Err(refused_in_a_job("library.remove"))
    }
    fn library_import(&mut self, _: &Value) -> Result<Value, String> {
        Err(refused_in_a_job("library.import"))
    }
    fn photo_pixels(&mut self, photo: &str, long_edge: u32) -> Result<Value, String> {
        self.reachable()?;
        self.0.pixels_within(photo, long_edge, Some(ANSWER_WAIT))
    }
    fn set_crop(&mut self, _: &str, _: [f64; 4], _: Option<f64>) -> Result<Value, String> {
        Err(refused_in_a_job("develop.setCrop"))
    }
    fn virtual_copy(&mut self, _: &str, _: Option<&str>) -> Result<Value, String> {
        Err(refused_in_a_job("photo.virtualCopy"))
    }
    fn find_program(&mut self, program: &lcc_plugins::ProgramDecl) -> Vec<lcc_plugins::Found> {
        self.0.find_program(program)
    }
    fn start_program(&mut self, _: StartRequest) -> Result<(), String> {
        Err(refused_in_a_job("program.start"))
    }
    fn copy_file(&mut self, req: &lcc_plugins::CopyRequest, tick: &mut dyn FnMut(u64) -> bool) -> Result<u64, String> {
        self.0.copy_file(req, tick)
    }
    fn secret(&mut self, req: &lcc_plugins::SecretRequest) -> Result<Value, String> {
        self.reachable()?;
        self.0.ask_within(Relayed::Secret(req.clone()), &Value::Null, ANSWER_WAIT)
    }
    fn spawn_job(&mut self, req: lcc_plugins::SpawnRequest) -> Result<Value, String> {
        self.0.spawn_job(req)
    }
    fn run_program(&mut self, run: StartRequest, stop: &mut dyn FnMut() -> bool) -> Result<lcc_plugins::Ran, String> {
        // (`lcc_plugins` refuses a program without `hooks: true` in a job first)
        if !run.program.hooks {
            return Err(super::plugins::HOOK_NO_RUN.into());
        }
        self.0.run_program(run, stop)
    }
    fn write_dng(&mut self, req: &lcc_plugins::DngRequest) -> Result<u64, String> {
        self.0.write_dng(req)
    }
    fn waiting(&mut self) {
        self.0.waiting();
    }
    fn sftp_host_key(&mut self, host: &str, port: u16) -> Result<String, String> {
        self.0.sftp_host_key(host, port)
    }
    fn sftp_open(
        &mut self,
        target: &lcc_plugins::sftp::SftpTarget,
    ) -> Result<Box<dyn lcc_plugins::sftp::SftpConn>, lcc_plugins::sftp::SftpOpenError> {
        self.0.sftp_open(target)
    }
    fn sftp_server(&mut self, name: &str, login: bool) -> Result<lcc_plugins::sftp::SavedServer, String> {
        self.reachable()?;
        super::plugins::sftp_server_via(name, login, |m, p| self.0.ask_within(m, p, ANSWER_WAIT))
    }

    fn print_printers(&mut self, server: &str) -> Result<Value, String> {
        self.0.print_printers(server)
    }
    fn print_info(&mut self, printer: &lcc_plugins::print::PrintTarget) -> Result<Value, lcc_plugins::print::PrintFailure> {
        self.0.print_info(printer)
    }
    fn print_send(
        &mut self,
        printer: &lcc_plugins::print::PrintTarget,
        job: &lcc_plugins::print::PrintJob,
    ) -> Result<Value, lcc_plugins::print::PrintFailure> {
        self.0.print_send(printer, job)
    }
    fn print_status(&mut self, printer: &lcc_plugins::print::PrintTarget, job: i32) -> Result<Value, lcc_plugins::print::PrintFailure> {
        self.0.print_status(printer, job)
    }
}

/// The result of a job run with `wait`, with what became of its held writes (`held`, if it held
/// any): in the last reply of a job that succeeded, in the error of one that didn't.
fn with_held(r: Result<Value, lcc_plugins::Error>, held: Option<&Value>) -> Result<Value, lcc_plugins::Error> {
    let Some(held) = held else { return r };
    match r {
        Ok(Value::Null) => Ok(json!({"held": held})),
        Ok(mut v) => {
            if let Some(o) = v.as_object_mut() {
                o.insert("held".into(), held.clone());
            }
            Ok(v)
        }
        Err(e) => {
            let why = match e {
                lcc_plugins::Error::Cancelled => "cancelled".to_string(),
                lcc_plugins::Error::Failed(m) => m,
                e => e.to_string(),
            };
            Err(lcc_plugins::Error::Failed(format!("{why} ({})", held["note"].as_str().unwrap_or("held catalog writes not applied"))))
        }
    }
}

/// How a job ended, for [`take_finished`] and `plugin.run {wait}`; `held`: what became of its held writes.
fn report(id: u64, plugin: &str, plugin_name: &str, command: &str, label: &str, r: &Result<Value, lcc_plugins::Error>, held: Option<Value>) -> Value {
    let mut v = json!({"job": id, "plugin": plugin, "pluginName": plugin_name, "command": command, "label": label});
    if let Some(h) = held {
        v["held"] = h;
    }
    match r {
        Ok(ok) => v["ok"] = ok.clone(),
        Err(lcc_plugins::Error::Cancelled) => v["cancelled"] = json!(true),
        Err(e) => v["error"] = json!(e.to_string()),
    }
    v
}

/// How a stop by the app is put in a plug-in's log: the line's prefix, and what the plug-in was told.
pub(super) fn told(why: StopReason) -> (&'static str, &'static str) {
    match why {
        StopReason::Switch => ("switch", "its catalog is closing"),
        StopReason::Shutdown | StopReason::User => ("quit", "the app is shutting down"),
    }
}

/// A line about quitting (or a catalog switch) in plug-in `plugin`'s log (in memory) and in the app's (the desktop app keeps its own
/// crates' `info` lines in its log file, which outlives the process).
pub(super) fn quit_log(library: &str, plugin: &str, line: String) {
    log::info!("plug-in {plugin}: {line}");
    manager_for(library).get_or_insert_with(Manager::in_memory).log_line(plugin, line);
}

/// Takes a running job off [`RUNNING`] when dropped.
struct Running;

impl Drop for Running {
    fn drop(&mut self) {
        RUNNING.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Runs `call` to its end; a panic in the host ends it as a failure, so the call is still ended
/// (the plug-in is not left busy) and its row goes.
fn run_guarded(call: &mut PendingCall, host: &mut dyn HostApi, row: &Row) -> lcc_plugins::Outcome {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| call.run_with(host, row))).unwrap_or_else(|_| lcc_plugins::Outcome {
        value: Err(lcc_plugins::Error::Failed("the job stopped on an internal error".into())),
        // the log lines of its earlier calls unwound with `run_with`
        logs: Vec::new(),
    })
}

/// What became of the writes a job held when it ended: applied as one undo step by `apply` when
/// it succeeded, dropped when it didn't. `None` when it held none.
fn settle(held: Held, ok: bool, label: &str, apply: impl FnOnce(Held, &str) -> Result<Value, String>) -> Option<Value> {
    let n = held.len();
    if n == 0 {
        return None;
    }
    if !ok {
        return Some(plugin_held::discarded(n));
    }
    Some(
        apply(held, label)
            .unwrap_or_else(|e| json!({"applied": 0, "failed": [e.clone()], "note": format!("{n} held catalog writes were not applied: {e}")})),
    )
}

/// The undo step's name: the command and the plug-in, as the job's row is named.
fn step_label(call: &PendingCall) -> String {
    format!("{} ({})", call.job_label().unwrap_or_default(), call.plugin_name())
}

/// Runs job `call` of session `s`, begun with [`Manager::begin_command`]. On a worker by default:
/// returns `{job: its activity id, running: true, plugin, command}` at once. With `wait`, here, to the end: its
/// last reply, or its error.
pub(super) fn run(s: &mut Session, mut call: PendingCall, wait: bool) -> Result<Value, lcc_plugins::Error> {
    let row = Row::new(s, &call);
    let id = row.guard.id();
    let library = s.plugin_library.clone();
    let activity = s.activity.clone();
    let names = (
        call.id().to_string(),
        call.plugin_name().to_string(),
        call.command().unwrap_or_default().to_string(),
        call.job_label().unwrap_or_default().to_string(),
    );
    if wait {
        let label = step_label(&call);
        let mut host = Holding::new(SessionHost(s));
        let outcome = run_guarded(&mut call, &mut host, &row);
        let held = host.held;
        let ok = outcome.value.is_ok();
        let settled = settle(held, ok, &label, |h, l| Ok(plugin_held::apply(s, h, l)));
        let r = manager_for(&library).get_or_insert_with(Manager::in_memory).end(call, Some(outcome));
        row.end();
        super::plugins::sync_fields(s);
        return with_held(r, settled.as_ref());
    }
    let host = Holding::new(JobHost(RelayHost::new(relay_sender(), s)));
    // Quit Anyway (or Switch Anyway) gives the job a short window to reply; past it the app stops waiting
    let window = s.activity.plugin_window();
    {
        let (library, plugin, label) = (library.clone(), names.0.clone(), names.3.clone());
        row.guard.wind_down(move |why| {
            let (what, told) = told(why);
            quit_log(
                &library,
                &plugin,
                format!("{what}: job \"{label}\" didn't reply within {window:?} of being told {told}; the app stopped waiting for it, and its held catalog writes are dropped"),
            );
        });
    }
    let started = json!({"job": id, "running": true, "plugin": names.0, "command": names.2});
    // the call and its row are moved in; a thread that can't start hands them back
    let (tx, rx) = std::sync::mpsc::channel::<(PendingCall, Row)>();
    // counted before the thread can end, so the count never goes below zero
    RUNNING.fetch_add(1, Ordering::Relaxed);
    let spawned = std::thread::Builder::new().name("plugin-job".into()).spawn(move || {
        // uncounted however the thread ends, a panic included
        let _running = Running;
        let Ok((mut call, row)) = rx.recv() else { return };
        let mut host = host;
        let outcome = run_guarded(&mut call, &mut host, &row);
        // past its window after Quit Anyway the app has given up on it: what it held is dropped
        let in_time = row.guard.finish_in_time();
        if let Some(why) = row.guard.stop_reason().filter(|w| w.by_app()) {
            let label = &names.3;
            let how = match (&outcome.value, in_time) {
                (_, false) => "ended after its window; its held catalog writes are dropped",
                (Ok(_), true) => "replied within its window",
                (Err(_), true) => "stopped within its window",
            };
            quit_log(&library, &names.0, format!("{}: job \"{label}\" {how}", told(why).0));
        }
        let ok = outcome.value.is_ok() && in_time;
        let Holding { inner: job, held } = host;
        // the session's thread applies what the job held, as one undo step
        let settled = settle(held, ok, &step_label(&call), |h, l| {
            job.reachable()?;
            job.0.ask_within(Relayed::ApplyHeld(plugin_held::handoff(h, l.to_string())), &Value::Null, ANSWER_WAIT)
        });
        let r = manager_for(&library).get_or_insert_with(Manager::in_memory).end(call, Some(outcome));
        let (plugin, plugin_name, command, label) = &names;
        let ended = report(id, plugin, plugin_name, command, label, &r, settled);
        // the row goes before the report, so whoever reads the report sees the row gone
        row.end();
        {
            let mut f = FINISHED.lock().unwrap_or_else(PoisonError::into_inner);
            if f.len() >= MAX_FINISHED {
                f.pop_front();
            }
            f.push_back((activity, ended));
        }
    });
    match spawned {
        Ok(_) => {
            if let Err(back) = tx.send((call, row)) {
                // the thread is gone before it took the job (its `Running` has uncounted it): it never ran
                let (call, _row) = back.0;
                let _ = manager_for(&s.plugin_library).get_or_insert_with(Manager::in_memory).end(call, None);
                return Err(lcc_plugins::Error::Failed("the job's worker stopped before it started".into()));
            }
            Ok(started)
        }
        Err(e) => {
            RUNNING.fetch_sub(1, Ordering::Relaxed);
            let _ = manager_for(&s.plugin_library).get_or_insert_with(Manager::in_memory).end(call, None);
            Err(lcc_plugins::Error::Failed(format!("no thread to run the job on ({e})")))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::cmd::plugins::manager;
    use crate::cmd::plugins::tests::turn;

    /// The queued-work host refuses every catalog write and program start the held host over the session refuses
    /// (`lcc_plugins::REFUSED_IN_A_JOB`), with the same words: one list, one text, a test over both hosts.
    #[test]
    fn the_job_host_refuses_what_the_held_host_refuses() {
        let mut s = Session::with_demo();
        let root = lcc_testkit::TempDir::new("lcc-engine-job-host-refuse");
        let start = crate::cmd::plugin_held::start_request(&mut s, &root, "test.job.probe");
        let mut host = JobHost(RelayHost::new(relay_sender(), &s));
        let answers = crate::cmd::plugin_held::refused_calls(&mut host, start);
        assert_eq!(answers.iter().map(|(m, _)| *m).collect::<Vec<_>>(), lcc_plugins::REFUSED_IN_A_JOB);
        for (m, r) in &answers {
            assert_eq!(r.as_ref().err(), Some(&refused_in_a_job(m)), "{m}: the same words as the plug-in's own call gets");
        }
    }

    /// A job `go` ("Go Far") of plug-in `id` that sends each of `requests`, then replies `reply`.
    fn job_module(id: &str, requests: &[&str], reply: &str) -> Vec<u8> {
        let manifest = format!(
            r#"{{"id":"{id}","name":"Job Test","version":"1.0.0","requires":["jobs"],"permissions":{{"catalog":true,"metadataWrite":true,"libraryAdd":true}},"commands":[{{"id":"go","label":"Go Far","job":true}}]}}"#
        );
        let esc = |s: &str| s.replace('"', "\\\"");
        let data: String = requests.iter().enumerate().map(|(k, r)| format!("(data (i32.const {}) \"{}\")", 8192 + 1024 * k, esc(r))).collect();
        let calls: String = requests
            .iter()
            .enumerate()
            .map(|(k, r)| format!("(drop (call $call (i32.const {}) (i32.const {})))", 8192 + 1024 * k, r.len()))
            .collect();
        let src = format!(
            r#"(module (import "host" "call" (func $call (param i32 i32) (result i32))) (memory (export "memory") 2)
  (data (i32.const 16) "{m}") (data (i32.const 4096) "{r}") {data}
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64) (i64.or (i64.shl (i64.const {ml}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param i32) (result i32) (i32.const 65536))
  (func (export "lcc_handle") (param i32 i32) (result i64) {calls} (i64.or (i64.shl (i64.const {rl}) (i64.const 32)) (i64.const 4096))))"#,
            m = esc(&manifest),
            r = esc(reply),
            ml = manifest.len(),
            rl = reply.len()
        );
        wat::parse_str(&src).unwrap()
    }

    fn install(bytes: &[u8]) {
        manager().get_or_insert_with(Manager::in_memory).install_bytes(bytes, None, false).unwrap();
    }

    /// Waits up to 10 s for `f` to give something.
    fn within<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
        let t = Instant::now();
        loop {
            if let Some(v) = f() {
                return v;
            }
            assert!(t.elapsed() < Duration::from_secs(10), "{what}: not within 10 s");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_job_runs_on_a_worker_with_a_row_that_stops_it() {
        let _test_plugins = crate::cmd::plugins::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _turn = turn();
        // reports progress, then asks to go on: it runs until it is stopped
        install(&job_module(
            "test.spin",
            &[r#"{"method":"job.progress","params":{"done":1,"total":3}}"#, r#"{"method":"job.detail","params":{"text":"a.jpg"}}"#],
            r#"{"ok":{"continue":1}}"#,
        ));
        let mut s = Session::with_demo();
        let started = s.execute("plugin.run", &json!({"plugin": "test.spin", "command": "go"})).unwrap();
        let id = started["job"].as_u64().expect("plugin.run of a job returns its activity id at once");
        assert_eq!((started["plugin"].as_str(), started["command"].as_str()), (Some("test.spin"), Some("go")));
        let row = within("the job's row with its progress", || {
            let list = s.execute("activity.list", &json!({})).unwrap();
            list["tasks"].as_array()?.iter().find(|t| t["id"] == id && t["detail"] == "a.jpg").cloned()
        });
        assert_eq!(row["label"], "Go Far (Job Test)", "named after the command and the plug-in: {row}");
        assert_eq!((row["done"].as_u64(), row["total"].as_u64()), (Some(1), Some(3)), "{row}");
        assert_eq!(row["cancellable"], true, "{row}");
        // the plug-in is busy with it: another call names the job
        let e = s.execute("plugin.run", &json!({"plugin": "test.spin", "command": "go"})).unwrap_err().to_string();
        assert!(e.contains("Go Far"), "{e}");
        s.execute("activity.cancel", &json!({"id": id})).unwrap();
        let ended = within("the stopped job", || take_finished(&mut s).into_iter().find(|v| v["job"] == id));
        assert_eq!(ended["cancelled"], true, "{ended}");
        assert!(!s.activity.list().iter().any(|t| t.id == id), "its row goes");
        // and the plug-in takes calls again
        let again = s.execute("plugin.run", &json!({"plugin": "test.spin", "command": "go"})).unwrap();
        s.execute("activity.cancel", &json!({"id": again["job"]})).unwrap();
        within("the second job", || take_finished(&mut s).into_iter().find(|v| v["job"] == again["job"]));
    }

    #[test]
    fn a_job_that_counts_photos_is_a_batch_wait_returns_its_result_and_a_failed_job_says_why() {
        // a job that counts photos is a batch and wait returns its result
        {
            let _turn = turn();
            install(&job_module(
                "test.count",
                &[r#"{"method":"job.itemDone","params":{}}"#, r#"{"method":"job.itemFailed","params":{"why":"b.jpg: broken"}}"#],
                r#"{"ok":{"message":"Counted"}}"#,
            ));
            let mut s = Session::with_demo();
            let r = s.execute("plugin.run", &json!({"plugin": "test.count", "command": "go", "wait": true})).unwrap();
            assert_eq!(r, json!({"message": "Counted"}), "wait: the job's own result");
            let summary = s.activity.finished().into_iter().find(|b| b.kind == "pluginJob").expect("a batch summary");
            assert_eq!((summary.done, summary.failed, summary.reported), (2, 1, false), "{summary:?}");
            assert!(summary.reasons.iter().any(|r| r.contains("b.jpg")), "{summary:?}");
            // in the background, how it ended waits for the app
            let started = s.execute("plugin.run", &json!({"plugin": "test.count", "command": "go"})).unwrap();
            let ended = within("the job's end", || take_finished(&mut s).into_iter().find(|v| v["job"] == started["job"]));
            assert_eq!(ended["ok"]["message"], "Counted", "{ended}");
            assert_eq!(ended["label"], "Go Far", "{ended}");
        }
        // a failed job says why and logs it
        {
            let _turn = turn();
            install(&job_module("test.fail", &[], r#"{"error":"the disk is full"}"#));
            let mut s = Session::with_demo();
            let e = s.execute("plugin.run", &json!({"plugin": "test.fail", "command": "go", "wait": true})).unwrap_err().to_string();
            assert!(e.contains("the disk is full"), "{e}");
            let started = s.execute("plugin.run", &json!({"plugin": "test.fail", "command": "go"})).unwrap();
            let ended = within("the job's end", || take_finished(&mut s).into_iter().find(|v| v["job"] == started["job"]));
            assert!(ended["error"].as_str().is_some_and(|e| e.contains("the disk is full")), "{ended}");
            let log = s.execute("plugin.log", &json!({"id": "test.fail"})).unwrap();
            assert!(log.as_array().unwrap().iter().any(|l| l["text"].as_str().is_some_and(|l| l.contains("the disk is full"))), "{log}");
        }
    }

    /// Installs the job module `bytes` with the catalog and metadata writes granted.
    fn install_writing(bytes: &[u8]) {
        let grant = lcc_plugins::Permissions { catalog: true, metadata_write: true, library_add: true, ..Default::default() };
        manager().get_or_insert_with(Manager::in_memory).install_bytes_by_user(bytes, Some(grant), false).unwrap();
    }

    /// A `metadata.setStandard` request setting `title` on photo `id`.
    fn set_title(id: u64, title: &str) -> String {
        format!(r#"{{"method":"metadata.setStandard","params":{{"ids":["{id}"],"title":"{title}"}}}}"#)
    }

    fn title_of(s: &mut Session, id: u64) -> String {
        s.execute("photo.inspect", &json!({"id": id})).unwrap()["meta"]["title"].as_str().unwrap_or_default().to_string()
    }

    /// Runs the session's side of a background job until its report is in.
    fn finish(s: &mut Session, job: &Value) -> Value {
        within("the job's end", || {
            super::super::plugin_programs::answer_requests(s);
            take_finished(s).into_iter().find(|v| v["job"] == *job)
        })
    }

    #[test]
    fn a_jobs_metadata_writes_are_applied_when_it_ends_as_one_undo_step_named_after_the_plugin() {
        let _test_plugins = crate::cmd::plugins::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _turn = turn();
        let mut s = Session::with_demo();
        let ids: Vec<u64> = s.visible_cloned().iter().take(3).map(|p| p.0).collect();
        let before: Vec<String> = ids.iter().map(|id| title_of(&mut s, *id)).collect();
        let requests: Vec<String> = ids.iter().map(|id| set_title(*id, &format!("Held {id}"))).collect();
        let requests: Vec<&str> = requests.iter().map(String::as_str).collect();
        install_writing(&job_module("test.hold", &requests, r#"{"ok":{"message":"Done"}}"#));
        // in the background: the session answers, and the job's report says what was applied
        let started = s.execute("plugin.run", &json!({"plugin": "test.hold", "command": "go"})).unwrap();
        let mark = s.undo_mark();
        let ended = finish(&mut s, &started["job"]);
        assert_eq!(ended["ok"]["message"], "Done", "{ended}");
        assert_eq!(ended["held"]["applied"], 3, "{ended}");
        for id in &ids {
            assert_eq!(title_of(&mut s, *id), format!("Held {id}"), "the held writes were applied at the end");
        }
        assert_eq!(s.undo_mark() - mark, 1, "three writes, one undo step");
        assert_eq!(s.undo.last().map(|u| u.label.as_str()), Some("Go Far (Job Test)"), "named after the command and the plug-in");
        s.execute("edit.undo", &json!({})).unwrap();
        for (id, old) in ids.iter().zip(&before) {
            assert_eq!(&title_of(&mut s, *id), old, "one Undo takes all three back");
        }
        // with wait: the same, on the caller's thread, and the reply says what was applied
        let r = s.execute("plugin.run", &json!({"plugin": "test.hold", "command": "go", "wait": true})).unwrap();
        assert_eq!(r["held"]["applied"], 3, "{r}");
        assert_eq!(s.undo.last().map(|u| u.label.as_str()), Some("Go Far (Job Test)"));
    }

    #[test]
    fn a_job_that_fails_or_is_stopped_applies_none_of_its_held_writes_and_says_so() {
        let _test_plugins = crate::cmd::plugins::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _turn = turn();
        let mut s = Session::with_demo();
        let id = s.visible_cloned().first().map(|p| p.0).unwrap();
        let old = title_of(&mut s, id);
        // fails after writing
        install_writing(&job_module("test.holdfail", &[&set_title(id, "Never")], r#"{"error":"the disk is full"}"#));
        let started = s.execute("plugin.run", &json!({"plugin": "test.holdfail", "command": "go"})).unwrap();
        let ended = finish(&mut s, &started["job"]);
        assert!(ended["error"].as_str().is_some_and(|e| e.contains("the disk is full")), "{ended}");
        assert_eq!(ended["held"]["discarded"], 1, "{ended}");
        assert!(ended["held"]["note"].as_str().is_some_and(|n| n.contains("not applied")), "{ended}");
        assert_eq!(title_of(&mut s, id), old, "a failed job changes nothing");
        let e = s.execute("plugin.run", &json!({"plugin": "test.holdfail", "command": "go", "wait": true})).unwrap_err().to_string();
        assert!(e.contains("the disk is full") && e.contains("not applied"), "wait: the error says so too: {e}");
        // stopped while it goes on
        // the progress report after the write tells the test the write was made
        install_writing(&job_module(
            "test.holdstop",
            &[&set_title(id, "Never"), r#"{"method":"job.progress","params":{"done":1,"total":3}}"#],
            r#"{"ok":{"continue":1}}"#,
        ));
        let started = s.execute("plugin.run", &json!({"plugin": "test.holdstop", "command": "go"})).unwrap();
        within("the job's write", || {
            super::super::plugin_programs::answer_requests(&mut s);
            s.activity.list().iter().find(|t| t.id == started["job"] && t.done == 1).map(|_| ())
        });
        s.execute("activity.cancel", &json!({"id": started["job"]})).unwrap();
        let ended = finish(&mut s, &started["job"]);
        assert_eq!(ended["cancelled"], true, "{ended}");
        assert!(ended["held"]["discarded"].as_u64().is_some_and(|n| n >= 1), "{ended}");
        assert_eq!(title_of(&mut s, id), old, "a stopped job changes nothing");
    }

    /// A host over `s` that holds, as a job's does.
    fn holding(s: &mut Session) -> Holding<SessionHost<'_>> {
        Holding::new(SessionHost(s))
    }

    #[test]
    fn held_writes_stay_out_of_the_catalog_but_the_jobs_later_reads_see_them() {
        let mut s = Session::with_demo();
        let ids: Vec<u64> = s.visible_cloned().iter().take(2).map(|p| p.0).collect();
        let old = title_of(&mut s, ids[0]);
        let mut h = holding(&mut s);
        h.set_metadata(&json!({"ids": [ids[0].to_string()], "title": "Held title", "addKeywords": ["held-one"]})).unwrap();
        // what the job reads shows the write
        let seen = h.catalog("photo.inspect", &json!({"id": ids[0].to_string()})).unwrap();
        assert_eq!(seen["meta"]["title"], "Held title", "{seen}");
        assert!(seen["meta"]["keywords"].as_array().unwrap().iter().any(|k| k == "held-one"), "{seen}");
        let rows = h.catalog("catalog.query", &json!({"limit": 5})).unwrap();
        let row = rows["photos"].as_array().unwrap().iter().find(|r| r["id"] == ids[0]).expect("the photo's row");
        assert_eq!(row["title"], "Held title", "{row}");
        let other = rows["photos"].as_array().unwrap().iter().find(|r| r["id"] == ids[1]).expect("another row");
        assert_ne!(other["title"], "Held title", "a photo the job didn't write shows as it is");
        // a second write builds on the first
        h.set_metadata(&json!({"ids": [ids[0].to_string()], "removeKeywords": ["held-one"]})).unwrap();
        let seen = h.catalog("photo.inspect", &json!({"id": ids[0]})).unwrap();
        assert!(!seen["meta"]["keywords"].as_array().unwrap().iter().any(|k| k == "held-one"), "{seen}");
        assert_eq!(seen["meta"]["title"], "Held title");
        assert_eq!(h.held.len(), 2);
        drop(h);
        // nothing reached the catalog
        assert_eq!(title_of(&mut s, ids[0]), old, "nothing is written until the job ends");
    }

    #[test]
    fn a_photo_the_user_changed_after_the_job_first_wrote_it_is_skipped_and_named() {
        let mut s = Session::with_demo();
        let ids: Vec<u64> = s.visible_cloned().iter().take(2).map(|p| p.0).collect();
        let mut h = holding(&mut s);
        h.set_metadata(&json!({"ids": [ids[0].to_string(), ids[1].to_string()], "title": "From the job"})).unwrap();
        let held = h.held;
        // the user edits the first photo meanwhile
        s.execute("photo.setMeta", &json!({"ids": [ids[0]], "caption": "The user's own"})).unwrap();
        let r = plugin_held::apply(&mut s, held, "Go Far (Job Test)");
        assert_eq!(r["applied"], 1, "{r}");
        assert_eq!(r["skipped"][0]["photo"], ids[0].to_string(), "{r}");
        assert!(r["note"].as_str().is_some_and(|n| n.contains(&ids[0].to_string())), "the summary names it: {r}");
        assert_ne!(title_of(&mut s, ids[0]), "From the job", "the user's photo is left alone");
        assert_eq!(title_of(&mut s, ids[1]), "From the job", "the others are applied");
    }

    #[test]
    fn held_writes_have_a_cap_and_a_call_that_passes_it_fails_with_nothing_held() {
        let mut s = Session::with_demo();
        let id = s.visible_cloned().first().map(|p| p.0).unwrap();
        let mut h = holding(&mut s);
        // too many photos in one call
        let many: Vec<String> = (0..=plugin_held::MAX_HELD_WRITES as u64).map(|n| n.to_string()).collect();
        let e = h.set_metadata(&json!({"ids": many, "title": "x"})).unwrap_err();
        assert!(e.contains("at most") && e.contains("nothing was applied"), "{e}");
        // too much text
        let big = "x".repeat(plugin_held::MAX_HELD_BYTES + 1);
        let e = h.set_metadata(&json!({"ids": [id.to_string()], "caption": big})).unwrap_err();
        assert!(e.contains("at most") && e.contains("MB"), "{e}");
        assert_eq!(h.held.len(), 0, "a refused call holds nothing");
        // the count is of writes, across calls
        h.set_metadata(&json!({"ids": [id.to_string()], "title": "one"})).unwrap();
        let rest: Vec<String> = (0..plugin_held::MAX_HELD_WRITES as u64).map(|_| id.to_string()).collect();
        assert!(h.set_metadata(&json!({"ids": rest, "title": "two"})).is_err());
        assert_eq!(h.held.len(), 1);
    }

    #[test]
    fn hostile_held_write_params_are_errors_not_panics() {
        let mut s = Session::with_demo();
        let mut h = holding(&mut s);
        for p in [
            json!({}),
            json!({"ids": []}),
            json!({"ids": "7", "title": "x"}),
            json!({"ids": ["x"], "title": "x"}),
            json!({"ids": [u64::MAX.to_string()], "title": "x"}),
            json!({"ids": [-1], "title": "x"}),
            json!({"ids": ["1"], "notAField": "x"}),
            json!({"ids": ["1"], "gps": "nowhere"}),
            Value::Null,
            json!([1, 2]),
        ] {
            assert!(h.set_metadata(&p).is_err(), "{p}");
        }
        for p in [json!({}), json!({"path": "", "from": "1"}), json!({"path": "/a", "from": "x"}), json!({"path": 5, "from": "1"}), Value::Null] {
            assert!(h.library_add(&p).is_err(), "{p}");
        }
        assert_eq!(h.held.len(), 0);
    }

    #[test]
    fn a_held_library_add_adds_its_file_at_the_end_in_one_undo_step_with_the_metadata_writes() {
        let dir = std::env::temp_dir().join(format!("held-add-ok-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let png = |name: &str, seed: u8| {
            let data: Vec<[u8; 4]> = (0..32 * 20).map(|i| [(i % 32 * 6) as u8, (i / 32 * 9) as u8, seed, 255]).collect();
            let img = lcc_raster::Rgba8 { width: 32, height: 20, data };
            let bytes = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap();
            std::fs::write(dir.join(name), bytes).unwrap();
            dir.join(name)
        };
        let beach = png("beach.png", 9);
        let made = png("beach-edit.png", 40);
        let mut s = Session::new().with_fs();
        let r = s.execute("library.import", &json!({"paths": [beach.to_string_lossy()]})).unwrap();
        let id = r["imported"][0].as_u64().unwrap();
        let before = s.catalog.photos().count();
        let mut h = holding(&mut s);
        let r = h.library_add(&json!({"path": made.to_string_lossy(), "from": id.to_string()})).unwrap();
        assert_eq!(r["held"], true, "{r}");
        h.set_metadata(&json!({"ids": [id.to_string()], "title": "Edited beach"})).unwrap();
        let held = h.held;
        assert_eq!(s.catalog.photos().count(), before, "held: the file isn't in the catalog yet");
        let mark = s.undo_mark();
        let r = plugin_held::apply(&mut s, held, "Go Far (Job Test)");
        assert_eq!(r["applied"], 2, "the add and the title: {r}");
        assert_eq!(r["failed"].as_array().map(Vec::len), Some(0), "{r}");
        assert_eq!(s.catalog.photos().count(), before + 1, "the file was added");
        assert_eq!(title_of(&mut s, id), "Edited beach");
        assert_eq!(s.undo_mark() - mark, 1, "one undo step for both");
        assert_eq!(s.undo.last().map(|u| u.label.as_str()), Some("Go Far (Job Test)"));
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(s.catalog.photos().filter(|p| p.in_library()).count(), before, "one Undo takes the add back");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_held_library_add_that_fails_at_the_end_is_named_and_the_other_writes_still_apply() {
        let dir = std::env::temp_dir().join(format!("held-add-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let mut s = Session::with_demo();
        let made = dir.join("a-edit.jpg");
        std::fs::write(&made, b"not an image").unwrap();
        let id = s.visible_cloned().first().map(|p| p.0).unwrap();
        let mut h = holding(&mut s);
        // held with only its shape checked; a demo photo has no file, so the add fails at the end and says so
        h.library_add(&json!({"path": made.to_string_lossy(), "from": id.to_string()})).unwrap();
        h.set_metadata(&json!({"ids": [id.to_string()], "title": "With an add"})).unwrap();
        let held = h.held;
        let before = s.catalog.photos().count();
        let mark = s.undo_mark();
        let r = plugin_held::apply(&mut s, held, "Go Far (Job Test)");
        assert_eq!(r["applied"], 1, "the title: {r}");
        assert_eq!(r["failed"].as_array().map(Vec::len), Some(1), "the add fails and is named: {r}");
        assert_eq!(s.catalog.photos().count(), before);
        assert_eq!(s.undo_mark() - mark, 1, "{r}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Plug-in `id` whose command `go` queues `spawns` items of work (`job.spawn {label: "Spin"}`)
    /// and whose job handler answers `job_reply` to each slice; its `afterImport` hook answers
    /// `{seen: true}`. Which request it got is read from the hook name's first letter.
    fn spawner_module(id: &str, spawns: usize, job_reply: &str) -> Vec<u8> {
        spawner_module_with(id, spawns, None, job_reply)
    }

    /// [`spawner_module`] whose job handler first sends `job_call` (it may read the catalog).
    fn spawner_module_with(id: &str, spawns: usize, job_call: Option<&str>, job_reply: &str) -> Vec<u8> {
        let manifest = format!(
            r#"{{"id":"{id}","name":"Spawn Test","version":"1.0.0","requires":["jobSpawn","afterImport"],"permissions":{{"catalog":true,"metadataWrite":true}},"commands":[{{"id":"go","label":"Go"}}],"hooks":{{"job":true,"afterImport":true}}}}"#
        );
        let job_call = job_call.unwrap_or("");
        let in_job =
            if job_call.is_empty() { String::new() } else { format!("(drop (call $call (i32.const 12288) (i32.const {})))", job_call.len()) };
        let spawn = r#"{"method":"job.spawn","params":{"label":"Spin","state":{"n":1}}}"#;
        let (seen, ok) = (r#"{"ok":{"seen":true}}"#, r#"{"ok":{"message":"queued"}}"#);
        let esc = |s: &str| s.replace('"', "\\\"");
        let reply = |at: usize, r: &str| format!("(i64.or (i64.shl (i64.const {}) (i64.const 32)) (i64.const {at}))", r.len());
        let calls = format!("(drop (call $call (i32.const 8192) (i32.const {})))", spawn.len()).repeat(spawns);
        let src = format!(
            r#"(module (import "host" "call" (func $call (param i32 i32) (result i32))) (memory (export "memory") 2)
  (data (i32.const 16) "{m}") (data (i32.const 4096) "{j}") (data (i32.const 5120) "{seen}") (data (i32.const 6144) "{ok}") (data (i32.const 8192) "{spawn}") (data (i32.const 12288) "{jc}")
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64) (i64.or (i64.shl (i64.const {ml}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param i32) (result i32) (i32.const 65536))
  (func (export "lcc_handle") (param $ptr i32) (param $len i32) (result i64)
    (if (i32.eq (i32.load8_u (i32.add (local.get $ptr) (i32.const 9))) (i32.const 106)) (then {in_job} (return {rj})))
    (if (i32.eq (i32.load8_u (i32.add (local.get $ptr) (i32.const 9))) (i32.const 97)) (then (return {rs})))
    {calls} {ro}))"#,
            m = esc(&manifest),
            j = esc(job_reply),
            seen = esc(seen),
            ok = esc(ok),
            spawn = esc(spawn),
            jc = esc(job_call),
            ml = manifest.len(),
            rj = reply(4096, job_reply),
            rs = reply(5120, seen),
            ro = reply(6144, ok),
        );
        wat::parse_str(&src).unwrap()
    }

    /// Work queued with `job.spawn` runs on a worker with a row of its own, slice after slice, and
    /// an `afterImport` hook arriving meanwhile waits for the slice to end and runs, instead of
    /// failing because the plug-in is busy; ✕ stops it.
    #[test]
    fn queued_work_runs_in_slices_and_hooks_get_in_between() {
        let _test_plugins = crate::cmd::plugins::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _turn = turn();
        install(&spawner_module("test.spawnspin", 1, r#"{"ok":{"continue":1}}"#));
        let mut s = Session::with_demo();
        let r = s.execute("plugin.run", &json!({"plugin": "test.spawnspin", "command": "go"})).unwrap();
        assert_eq!(r["message"], "queued", "{r}");
        let row = within("the queued work's row", || {
            let list = s.execute("activity.list", &json!({})).unwrap();
            list["tasks"].as_array()?.iter().find(|t| t["label"] == "Spin (Spawn Test)").cloned()
        });
        assert_eq!(row["cancellable"], true, "{row}");
        let photo = s.catalog.photos().next().map(|p| p.id.0).unwrap();
        crate::cmd::plugins::TEST_IMPORT_HOOKS.with(|h| h.set(true));
        for _ in 0..20 {
            let told = crate::cmd::plugins::after_import(&mut s, &[photo], &[]);
            let mine = told.iter().find(|v| v["plugin"] == "test.spawnspin");
            assert_eq!(mine.map(|v| &v["ok"]["seen"]), Some(&json!(true)), "the hook waited for the slice and ran: {told:?}");
        }
        crate::cmd::plugins::TEST_IMPORT_HOOKS.with(|h| h.set(false));
        assert!(s.activity.list().iter().any(|t| t.id == row["id"]), "the work goes on");
        s.execute("activity.cancel", &json!({"id": row["id"]})).unwrap();
        let ended = within("the stopped work", || take_finished(&mut s).into_iter().find(|v| v["job"] == row["id"]));
        assert_eq!((ended["cancelled"].as_bool(), ended["spawned"].as_bool()), (Some(true), Some(true)), "{ended}");
        assert_eq!(ended["label"], "Spin", "{ended}");
        within("its worker gone", || (!running()).then_some(()));
    }

    /// A plug-in's queued items run one after another, each reporting how it ended.
    #[test]
    fn queued_items_run_in_turn() {
        let _turn = turn();
        install(&spawner_module("test.spawnturn", 3, r#"{"ok":{"message":"Spun"}}"#));
        let mut s = Session::with_demo();
        s.execute("plugin.run", &json!({"plugin": "test.spawnturn", "command": "go"})).unwrap();
        let mut ended = Vec::new();
        within("three items", || {
            ended.extend(take_finished(&mut s).into_iter().filter(|v| v["plugin"] == "test.spawnturn"));
            (ended.len() == 3).then_some(())
        });
        assert!(ended.iter().all(|v| v["ok"]["message"] == "Spun" && v["spawned"] == true), "{ended:?}");
        let ids: Vec<u64> = ended.iter().filter_map(|v| v["job"].as_u64()).collect();
        assert!(ids.windows(2).all(|w| w[0] < w[1]), "in the order they were queued: {ids:?}");
        // the plug-in takes calls again
        let r = s.execute("plugin.run", &json!({"plugin": "test.spawnturn", "command": "go"})).unwrap();
        assert_eq!(r["message"], "queued");
        within("the next three", || {
            ended.extend(take_finished(&mut s).into_iter().filter(|v| v["plugin"] == "test.spawnturn"));
            (ended.len() == 6).then_some(())
        });
    }

    /// Queued work whose slice reads the catalog in a session nobody answers for (headless): the
    /// read fails at once instead of waiting for an answer that never comes, the item ends, and
    /// the plug-in takes calls again.
    #[test]
    fn queued_work_reading_the_catalog_unanswered_fails_at_once_and_frees_its_plugin() {
        let _turn = turn();
        // (a test before this one may have answered: this process answers nobody now)
        super::super::plugin_programs::forget_answered();
        let bytes = spawner_module_with("test.spawnread", 1, Some(r#"{"method":"catalog.query","params":{}}"#), r#"{"ok":{"message":"Read"}}"#);
        let read = lcc_plugins::Permissions { catalog: true, ..Default::default() };
        manager().get_or_insert_with(Manager::in_memory).install_bytes_by_user(&bytes, Some(read), false).unwrap();
        let mut s = Session::with_demo();
        for round in 0..2 {
            let r = s.execute("plugin.run", &json!({"plugin": "test.spawnread", "command": "go"})).unwrap();
            assert_eq!(r["message"], "queued", "round {round}: the plug-in takes calls: {r}");
            let ended = within("the item's end", || take_finished(&mut s).into_iter().find(|v| v["plugin"] == "test.spawnread"));
            assert_eq!(ended["ok"]["message"], "Read", "{ended}");
        }
        within("its worker gone", || (!running()).then_some(()));
    }

    /// Queued work holds its catalog writes like a job, and they are applied when the item ends.
    #[test]
    fn queued_work_holds_its_writes_until_the_item_ends() {
        let _test_plugins = crate::cmd::plugins::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _turn = turn();
        let mut s = Session::with_demo();
        let id = s.visible_cloned().first().map(|p| p.0).unwrap();
        install_writing(&spawner_module_with("test.spawnhold", 1, Some(&set_title(id, "Queued")), r#"{"ok":{"message":"Held"}}"#));
        // the session answers the item's reads (its held write reads the photo first)
        super::super::plugin_programs::answer_requests(&mut s);
        s.execute("plugin.run", &json!({"plugin": "test.spawnhold", "command": "go"})).unwrap();
        let ended = within("the item's end", || {
            super::super::plugin_programs::answer_requests(&mut s);
            take_finished(&mut s).into_iter().find(|v| v["plugin"] == "test.spawnhold")
        });
        assert_eq!(ended["ok"]["message"], "Held", "{ended}");
        assert_eq!(ended["held"]["applied"], 1, "{ended}");
        assert_eq!(title_of(&mut s, id), "Queued", "applied when the item ended");
        assert_eq!(s.undo.last().map(|u| u.label.as_str()), Some("Spin (Spawn Test)"));
        within("its worker gone", || (!running()).then_some(()));
        super::super::plugin_programs::forget_answered();
    }

    /// A host that breaks on a catalog read.
    struct Boom;

    impl HostApi for Boom {
        fn catalog(&mut self, _: &str, _: &Value) -> Result<Value, String> {
            panic!("simulated host panic")
        }
    }

    #[test]
    fn a_job_whose_host_panics_fails_and_frees_its_plugin() {
        let _turn = turn();
        let bytes = job_module("test.boom", &[r#"{"method":"catalog.query","params":{}}"#], r#"{"ok":{"message":"never"}}"#);
        let read = lcc_plugins::Permissions { catalog: true, ..Default::default() };
        manager().get_or_insert_with(Manager::in_memory).install_bytes_by_user(&bytes, Some(read), false).unwrap();
        let mut s = Session::with_demo();
        let begin =
            |s: &mut Session| manager().as_mut().unwrap().begin_command("test.boom", "go", &json!({}), &[], &Value::Null, &mut SessionHost(s));
        let Ok(lcc_plugins::Begun::Call(mut call)) = begin(&mut s) else { panic!("the job begins") };
        let row = Row::new(&s, &call);
        let outcome = run_guarded(&mut call, &mut Boom, &row);
        let e = manager().as_mut().unwrap().end(*call, Some(outcome)).unwrap_err().to_string();
        row.end();
        assert!(e.contains("internal error"), "a panic ends the job as a failure: {e}");
        assert!(matches!(begin(&mut s), Ok(lcc_plugins::Begun::Call(_))), "and the plug-in isn't left busy");
    }

    /// A job `go` ("Go Far") of plug-in `id`: sends each of `requests` (at most 4), runs `spin` turns of an empty loop,
    /// then sends `ask`, if any, and replies the first of `replies` whose needle is in the host's answer to it (an
    /// empty needle always matches; the last one should have it).
    fn scripted_job(id: &str, requests: &[&str], spin: u32, ask: Option<&str>, replies: &[(&str, &str)]) -> Vec<u8> {
        let manifest = format!(
            r#"{{"id":"{id}","name":"Job Test","version":"1.0.0","requires":["jobs"],"permissions":{{"catalog":true,"metadataWrite":true,"libraryAdd":true}},"commands":[{{"id":"go","label":"Go Far","job":true}}]}}"#
        );
        let esc = |s: &str| s.replace('"', "\\\"");
        let ret = |at: usize, len: usize| format!("(i64.or (i64.shl (i64.const {len}) (i64.const 32)) (i64.const {at}))");
        let mut data = String::new();
        let mut body = String::new();
        for (k, r) in requests.iter().enumerate() {
            data.push_str(&format!("(data (i32.const {}) \"{}\")", 8192 + 1024 * k, esc(r)));
            body.push_str(&format!("(drop (call $call (i32.const {}) (i32.const {})))", 8192 + 1024 * k, r.len()));
        }
        body.push_str(&format!(
            "(block $done (loop $spin (br_if $done (i32.ge_u (local.get $i) (i32.const {spin}))) (local.set $i (i32.add (local.get $i) (i32.const 1))) (br $spin)))"
        ));
        if let Some(ask) = ask {
            data.push_str(&format!("(data (i32.const 12288) \"{}\")", esc(ask)));
            body.push_str(&format!("(local.set $n (call $call (i32.const 12288) (i32.const {}))) (call $response (i32.const 32768))", ask.len()));
        }
        for (j, (needle, reply)) in replies.iter().enumerate() {
            let (at, needle_at) = (20480 + 1024 * j, 14336 + 256 * j);
            data.push_str(&format!("(data (i32.const {at}) \"{}\")", esc(reply)));
            if needle.is_empty() {
                body.push_str(&format!("(return {})", ret(at, reply.len())));
            } else {
                data.push_str(&format!("(data (i32.const {needle_at}) \"{}\")", esc(needle)));
                body.push_str(&format!(
                    "(if (call $has (i32.const 32768) (local.get $n) (i32.const {needle_at}) (i32.const {})) (then (return {})))",
                    needle.len(),
                    ret(at, reply.len())
                ));
            }
        }
        body.push_str("(i64.const 0)");
        let src = format!(
            r#"(module (import "host" "call" (func $call (param i32 i32) (result i32))) (import "host" "response" (func $response (param i32)))
  (memory (export "memory") 2)
  (data (i32.const 16) "{m}") {data}
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64) (i64.or (i64.shl (i64.const {ml}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param i32) (result i32) (i32.const 65536))
  (func $has (param $p i32) (param $n i32) (param $q i32) (param $m i32) (result i32) (local $i i32) (local $j i32)
    (block $no (loop $outer
      (br_if $no (i32.gt_s (i32.add (local.get $i) (local.get $m)) (local.get $n)))
      (local.set $j (i32.const 0))
      (block $miss (loop $inner
        (if (i32.eq (local.get $j) (local.get $m)) (then (return (i32.const 1))))
        (br_if $miss (i32.ne (i32.load8_u (i32.add (local.get $p) (i32.add (local.get $i) (local.get $j)))) (i32.load8_u (i32.add (local.get $q) (local.get $j)))))
        (local.set $j (i32.add (local.get $j) (i32.const 1)))
        (br $inner)))
      (local.set $i (i32.add (local.get $i) (i32.const 1)))
      (br $outer)))
    (i32.const 0))
  (func (export "lcc_handle") (param i32 i32) (result i64) (local $n i32) (local $i i32) {body}))"#,
            m = esc(&manifest),
            ml = manifest.len(),
        );
        wat::parse_str(&src).unwrap()
    }

    /// Turns of [`scripted_job`]'s empty loop that take a good second (well past a test's short window, well inside
    /// a call's budget).
    const SLOW: u32 = 150_000_000;

    /// The plug-in's log lines that start with `quit:`.
    fn quit_lines(id: &str) -> Vec<String> {
        let g = manager();
        let lines = g.as_ref().and_then(|m| m.get(id)).map(|p| p.log.iter().map(|l| l.text.clone()).collect::<Vec<_>>()).unwrap_or_default();
        lines.into_iter().filter(|l| l.starts_with("quit:")).collect()
    }

    /// Installs job `go` of plug-in `id`, which asks why it was stopped and replies what it was told. One call of it
    /// reports progress (the test's cue), reads the catalog, then asks `job.stopReason`. The read waits for the
    /// session's thread, so a test that stops the job before answering it ([`finish`]) stops it before it asks. A
    /// stop after the ask ends the job as cancelled, and it is never told why.
    fn install_why(id: &str) {
        install_writing(&scripted_job(
            id,
            &[r#"{"method":"job.progress","params":{"done":1,"total":3}}"#, r#"{"method":"catalog.query","params":{}}"#],
            0,
            Some(r#"{"method":"job.stopReason","params":{}}"#),
            &[
                ("switch", r#"{"ok":{"message":"told of the switch"}}"#),
                ("shutdown", r#"{"ok":{"message":"told of the quit"}}"#),
                ("user", r#"{"ok":{"message":"stopped by the user"}}"#),
                ("", r#"{"ok":{"message":"asked before the stop"}}"#),
            ],
        ));
    }

    /// Starts [`install_why`]'s job in the background and waits for its call to be under way: its row's id.
    fn start_why(s: &mut Session, id: &str) -> Value {
        // a job's read is refused at once, not held, until the session has answered requests
        super::super::plugin_programs::answer_requests(s);
        let job = s.execute("plugin.run", &json!({"plugin": id, "command": "go"})).unwrap()["job"].clone();
        within("the job's call", || s.activity.list().iter().find(|t| t.id == job && t.done == 1).map(|_| ()));
        job
    }

    #[test]
    fn a_job_tells_a_quit_from_the_users_stop() {
        let _test_plugins = crate::cmd::plugins::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _turn = turn();
        install_why("test.why");
        let mut s = Session::with_demo();
        // a window a slow machine can't outlast
        s.activity.set_plugin_window(Duration::from_secs(60));
        let job = start_why(&mut s, "test.why");
        s.execute("activity.cancel", &json!({"id": job})).unwrap();
        let ended = finish(&mut s, &job);
        assert_eq!(ended["ok"]["message"], "stopped by the user", "✕ is the user's stop: {ended}");
        assert!(quit_lines("test.why").is_empty(), "nothing about quitting in its log: {:?}", quit_lines("test.why"));

        let job = start_why(&mut s, "test.why");
        assert_eq!(s.activity.cancel_all_for(StopReason::Shutdown), 1, "Quit Anyway asks the job to stop");
        let ended = finish(&mut s, &job);
        assert_eq!(ended["ok"]["message"], "told of the quit", "Quit Anyway is a shutdown: {ended}");
        let lines = quit_lines("test.why");
        assert!(lines.iter().any(|l| l.contains("replied within its window")), "its log says how it ended: {lines:?}");
        manager().get_or_insert_with(Manager::in_memory).uninstall("test.why").unwrap();
        super::super::plugin_programs::forget_answered();
    }

    /// Switch Anyway (another catalog opening) is neither the user's stop nor a quit: the job reads `"switch"`, and its
    /// log says how it ended under a `switch:` line.
    #[test]
    fn a_job_tells_a_catalog_switch_from_a_quit() {
        let _test_plugins = crate::cmd::plugins::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _turn = turn();
        install_why("test.whyswitch");
        let mut s = Session::with_demo();
        s.activity.set_plugin_window(Duration::from_secs(60));
        let job = start_why(&mut s, "test.whyswitch");
        assert_eq!(s.activity.cancel_all_for(StopReason::Switch), 1, "Switch Anyway asks the job to stop");
        let ended = finish(&mut s, &job);
        assert_eq!(ended["ok"]["message"], "told of the switch", "Switch Anyway is a switch: {ended}");
        let g = manager();
        let lines: Vec<String> =
            g.as_ref().and_then(|m| m.get("test.whyswitch")).map(|p| p.log.iter().map(|l| l.text.clone()).collect()).unwrap_or_default();
        drop(g);
        assert!(lines.iter().any(|l| l.starts_with("switch: job") && l.contains("replied within its window")), "{lines:?}");
        assert!(!lines.iter().any(|l| l.starts_with("quit:")), "nothing about quitting: {lines:?}");
        s.activity.switch_over();
        manager().get_or_insert_with(Manager::in_memory).uninstall("test.whyswitch").unwrap();
        super::super::plugin_programs::forget_answered();
    }

    #[test]
    fn a_job_that_replies_within_its_window_after_quit_anyway_keeps_its_held_writes() {
        let _test_plugins = crate::cmd::plugins::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _turn = turn();
        let mut s = Session::with_demo();
        // a window the job's second can't outlast on a slow machine
        s.activity.set_plugin_window(Duration::from_secs(60));
        let id = s.visible_cloned().first().map(|p| p.0).unwrap();
        // writes, reports (the test's cue), works a while without looking, then ends as it would have anyway
        install_writing(&scripted_job(
            "test.intime",
            &[&set_title(id, "Kept at quit"), r#"{"method":"job.progress","params":{"done":1,"total":3}}"#],
            SLOW,
            None,
            &[("", r#"{"ok":{"message":"Done"}}"#)],
        ));
        let started = s.execute("plugin.run", &json!({"plugin": "test.intime", "command": "go"})).unwrap();
        within("the job's write", || {
            super::super::plugin_programs::answer_requests(&mut s);
            s.activity.list().iter().find(|t| t.id == started["job"] && t.done == 1).map(|_| ())
        });
        assert_eq!(s.activity.cancel_all_for(StopReason::Shutdown), 1, "Quit Anyway reaches the job while it works");
        assert!(s.activity.abandon_lapsed().is_empty(), "within its window nothing is given up on");
        let ended = finish(&mut s, &started["job"]);
        assert_eq!(ended["ok"]["message"], "Done", "its normal last reply, not a shutdown or a time-out: {ended}");
        assert_eq!(ended["held"]["applied"], 1, "{ended}");
        assert_eq!(title_of(&mut s, id), "Kept at quit", "what it held is saved before the app goes");
        let lines = quit_lines("test.intime");
        assert!(lines.iter().any(|l| l.contains("replied within its window")), "{lines:?}");
        assert!(!lines.iter().any(|l| l.contains("didn't reply")), "not reported as timed out: {lines:?}");
        super::super::plugin_programs::forget_answered();
        manager().get_or_insert_with(Manager::in_memory).uninstall("test.intime").unwrap();
    }

    #[test]
    fn a_job_past_its_window_after_quit_anyway_is_given_up_on_and_its_held_writes_are_dropped() {
        let _test_plugins = crate::cmd::plugins::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _turn = turn();
        let mut s = Session::with_demo();
        s.activity.set_plugin_window(Duration::from_millis(50));
        let id = s.visible_cloned().first().map(|p| p.0).unwrap();
        let old = title_of(&mut s, id);
        install_writing(&scripted_job(
            "test.late",
            &[&set_title(id, "Never"), r#"{"method":"job.progress","params":{"done":1,"total":3}}"#],
            SLOW,
            None,
            &[("", r#"{"ok":{"message":"Done"}}"#)],
        ));
        let started = s.execute("plugin.run", &json!({"plugin": "test.late", "command": "go"})).unwrap();
        within("the job's write", || {
            super::super::plugin_programs::answer_requests(&mut s);
            s.activity.list().iter().find(|t| t.id == started["job"] && t.done == 1).map(|_| ())
        });
        assert_eq!(s.activity.cancel_all_for(StopReason::Shutdown), 1);
        assert!(s.activity.quit_waits_for().iter().any(|t| t.id == started["job"]), "Quit Anyway waits for it within its window");
        let given_up = within("the window to lapse", || Some(s.activity.abandon_lapsed()).filter(|v| !v.is_empty()));
        assert!(given_up.iter().any(|t| t.id == started["job"]), "{given_up:?}");
        assert!(s.activity.list().iter().any(|t| t.id == started["job"]), "its thread still runs (the app ends it by exiting)");
        assert!(!s.activity.quit_waits_for().iter().any(|t| t.id == started["job"]), "and Quit Anyway no longer waits for it");
        let lines = quit_lines("test.late");
        assert!(lines.iter().any(|l| l.contains("didn't reply within") && l.contains("dropped")), "its log says so at once: {lines:?}");
        // reply after the window: held writes dropped
        let ended = finish(&mut s, &started["job"]);
        assert_eq!(ended["held"]["discarded"], 1, "{ended}");
        assert_eq!(title_of(&mut s, id), old, "a job given up on writes nothing");
        assert!(quit_lines("test.late").iter().any(|l| l.contains("ended after its window")), "{:?}", quit_lines("test.late"));
        super::super::plugin_programs::forget_answered();
        manager().get_or_insert_with(Manager::in_memory).uninstall("test.late").unwrap();
    }

    /// Program `bg` (`hooks: true`, so a job may run it) declared by [`slow_spawner`]'s plug-ins.
    const BG: &str = r#"{"id":"bg","name":"Background","macBundleIds":["org.example.bg"],"windowsExe":"bg.exe","linuxExe":"bg","hooks":true}"#;

    /// Plug-in `id` whose command `go` queues `spawns` items (`job.spawn {label: "Spin"}`) and whose job handler sends
    /// each of `calls`, runs `spin` turns of an empty loop, then replies `reply`. It declares program [`BG`].
    fn slow_spawner(id: &str, spawns: usize, calls: &[&str], spin: u32, reply: &str) -> Vec<u8> {
        let manifest = format!(
            r#"{{"id":"{id}","name":"Spawn Test","version":"1.0.0","requires":["jobSpawn","programs","programRun"],"permissions":{{"catalog":true,"metadataWrite":true,"programs":[{BG}]}},"commands":[{{"id":"go","label":"Go"}}],"hooks":{{"job":true}}}}"#
        );
        let spawn = r#"{"method":"job.spawn","params":{"label":"Spin","state":{"n":1}}}"#;
        let ok = r#"{"ok":{"message":"queued"}}"#;
        let esc = |s: &str| s.replace('"', "\\\"");
        let ret = |at: usize, r: &str| format!("(i64.or (i64.shl (i64.const {}) (i64.const 32)) (i64.const {at}))", r.len());
        let mut data = String::new();
        let mut in_job = String::new();
        for (k, c) in calls.iter().enumerate() {
            data.push_str(&format!("(data (i32.const {}) \"{}\")", 12288 + 1024 * k, esc(c)));
            in_job.push_str(&format!("(drop (call $call (i32.const {}) (i32.const {})))", 12288 + 1024 * k, c.len()));
        }
        in_job.push_str(&format!(
            "(block $done (loop $spin (br_if $done (i32.ge_u (local.get $i) (i32.const {spin}))) (local.set $i (i32.add (local.get $i) (i32.const 1))) (br $spin)))"
        ));
        let spawns = format!("(drop (call $call (i32.const 8192) (i32.const {})))", spawn.len()).repeat(spawns);
        let src = format!(
            r#"(module (import "host" "call" (func $call (param i32 i32) (result i32))) (memory (export "memory") 2)
  (data (i32.const 16) "{m}") (data (i32.const 4096) "{j}") (data (i32.const 6144) "{ok}") (data (i32.const 8192) "{spawn}") {data}
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64) (i64.or (i64.shl (i64.const {ml}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param i32) (result i32) (i32.const 65536))
  (func (export "lcc_handle") (param $ptr i32) (param $len i32) (result i64) (local $i i32)
    (if (i32.eq (i32.load8_u (i32.add (local.get $ptr) (i32.const 9))) (i32.const 106)) (then {in_job} (return {rj})))
    {spawns} {ro}))"#,
            m = esc(&manifest),
            j = esc(reply),
            ok = esc(ok),
            spawn = esc(spawn),
            ml = manifest.len(),
            rj = ret(4096, reply),
            ro = ret(6144, ok),
        );
        wat::parse_str(&src).unwrap()
    }

    /// Queues two items of plug-in `id` ([`slow_spawner`]: held title write on `photo`, then a progress report as
    /// cue); waits for the first's write: `(first row, second row)`.
    fn two_queued_writing(s: &mut Session, id: &str, photo: u64, title: &str) -> (u64, u64) {
        install_writing(&slow_spawner(
            id,
            2,
            &[&set_title(photo, title), r#"{"method":"job.progress","params":{"done":1,"total":3}}"#],
            SLOW,
            r#"{"ok":{"message":"Done"}}"#,
        ));
        super::super::plugin_programs::answer_requests(s);
        s.execute("plugin.run", &json!({"plugin": id, "command": "go"})).unwrap();
        let rows: Vec<u64> = within("both items' rows", || {
            let rows: Vec<u64> = s.activity.list().iter().filter(|t| t.kind == "pluginJob" && t.label == "Spin (Spawn Test)").map(|t| t.id).collect();
            (rows.len() == 2).then_some(rows)
        });
        within("the first item's write", || {
            super::super::plugin_programs::answer_requests(s);
            s.activity.list().iter().find(|t| t.id == rows[0] && t.done == 1).map(|_| ())
        });
        (rows[0], rows[1])
    }

    /// Quit Anyway: the running item is told and replies within its window (held writes kept); the queued item is
    /// dropped unrun; the log says both.
    #[test]
    fn quit_anyway_lets_the_running_queued_item_finish_in_its_window_and_drops_the_rest() {
        let _test_plugins = crate::cmd::plugins::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _turn = turn();
        let mut s = Session::with_demo();
        s.activity.set_plugin_window(Duration::from_secs(60));
        let photo = s.visible_cloned().first().map(|p| p.0).unwrap();
        let (first, second) = two_queued_writing(&mut s, "test.qintime", photo, "Kept at quit");
        let queued = |row: u64| {
            s.activity
                .list()
                .into_iter()
                .find(|t| t.id == row)
                .and_then(|t| t.templates)
                .is_some_and(|t| t.names.iter().any(|(k, v)| *k == "queued" && v == "Spawn Test"))
        };
        assert!(queued(first) && queued(second), "each row says whose queue it is in, so the quit prompt names the queue once");
        assert_eq!(s.activity.cancel_all_for(StopReason::Shutdown), 2, "Quit Anyway reaches both items");
        assert!(s.activity.abandon_lapsed().is_empty(), "within its window nothing is given up on");
        let mut ended = Vec::new();
        within("both items' ends", || {
            super::super::plugin_programs::answer_requests(&mut s);
            ended.extend(take_finished(&mut s).into_iter().filter(|v| v["plugin"] == "test.qintime"));
            (ended.len() == 2).then_some(())
        });
        let of = |row: u64| ended.iter().find(|v| v["job"] == row).cloned().unwrap();
        assert_eq!(of(first)["ok"]["message"], "Done", "the running item's own reply: {ended:?}");
        assert_eq!(of(first)["held"]["applied"], 1, "{ended:?}");
        assert_eq!(title_of(&mut s, photo), "Kept at quit", "what it held is saved before the app goes");
        assert_eq!(of(second)["cancelled"], true, "the item still queued is dropped: {ended:?}");
        let lines = quit_lines("test.qintime");
        assert!(lines.iter().any(|l| l.contains("queued work \"Spin\" replied within its window")), "{lines:?}");
        assert!(lines.iter().any(|l| l.contains("queued work \"Spin\" was dropped without running")), "{lines:?}");
        assert!(!lines.iter().any(|l| l.contains("didn't reply")), "not reported as timed out: {lines:?}");
        within("its worker gone", || (!running()).then_some(()));
        super::super::plugin_programs::forget_answered();
        manager().get_or_insert_with(Manager::in_memory).uninstall("test.qintime").unwrap();
    }

    /// A queued item outlasting its Quit Anyway window is given up on with the rest of its queue: held writes
    /// dropped; the log says so at once.
    #[test]
    fn a_queued_item_past_its_window_after_quit_anyway_is_given_up_on_with_the_rest_of_its_queue() {
        let _test_plugins = crate::cmd::plugins::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _turn = turn();
        let mut s = Session::with_demo();
        s.activity.set_plugin_window(Duration::from_millis(50));
        let photo = s.visible_cloned().first().map(|p| p.0).unwrap();
        let old = title_of(&mut s, photo);
        let (first, second) = two_queued_writing(&mut s, "test.qlate", photo, "Never");
        assert_eq!(s.activity.cancel_all_for(StopReason::Shutdown), 2);
        let waits: Vec<u64> = s.activity.quit_waits_for().iter().map(|t| t.id).collect();
        assert!(waits.contains(&first) && waits.contains(&second), "Quit Anyway waits for both within the window: {waits:?}");
        let mut given_up = Vec::new();
        within("the window to lapse", || {
            given_up.extend(s.activity.abandon_lapsed().into_iter().map(|t| t.id));
            (given_up.contains(&first) && given_up.contains(&second)).then_some(())
        });
        assert!(s.activity.quit_waits_for().iter().all(|t| t.id != first && t.id != second), "and no longer waits for either");
        let lines = quit_lines("test.qlate");
        assert!(
            lines.iter().any(|l| l.contains("queued work \"Spin\" didn't reply within") && l.contains("the 1 item still queued is dropped")),
            "its log says so at once: {lines:?}"
        );
        // its reply comes after the window: what it held is dropped
        let mut ended = Vec::new();
        within("both items' ends", || {
            super::super::plugin_programs::answer_requests(&mut s);
            ended.extend(take_finished(&mut s).into_iter().filter(|v| v["plugin"] == "test.qlate"));
            (ended.len() == 2).then_some(())
        });
        let held = ended.iter().find(|v| v["job"] == first).map(|v| v["held"].clone()).unwrap_or_default();
        assert_eq!(held["discarded"], 1, "{ended:?}");
        assert_eq!(title_of(&mut s, photo), old, "an item given up on writes nothing");
        assert!(quit_lines("test.qlate").iter().any(|l| l.contains("ended after its window")), "{:?}", quit_lines("test.qlate"));
        within("its worker gone", || (!running()).then_some(()));
        super::super::plugin_programs::forget_answered();
        manager().get_or_insert_with(Manager::in_memory).uninstall("test.qlate").unwrap();
    }

    /// A `program.end` hook waiting on a queued slice stops once the app gives up on it after Quit Anyway (not after
    /// [`HOOK_WAIT`]); it never runs.
    #[test]
    fn a_program_end_hook_waiting_for_a_slice_stops_once_the_app_gives_up_on_it() {
        let _test_plugins = crate::cmd::plugins::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _turn = turn();
        install(&slow_spawner("test.endwait", 0, &[], 0, r#"{"ok":{"message":"Done"}}"#));
        let s = Session::with_demo();
        s.activity.set_plugin_window(Duration::from_millis(300));
        // a slice runs: the plug-in is busy, so a hook waits
        let slice = manager()
            .get_or_insert_with(Manager::in_memory)
            .begin_spawned("test.endwait", "Spin", json!({"hook": "job", "label": "Spin", "state": 1}))
            .unwrap();
        queues().push(Queue { library: s.plugin_library.clone(), plugin: "test.endwait".into(), items: VecDeque::new(), current: true, slice: true });
        // the run's row, told of the quit
        let row = s.activity.start("pluginProgram", "Waiting", Cancel::Yes);
        row.wind_down(|_| {});
        s.activity.cancel_all_for(StopReason::Shutdown);
        let (library, relay, task) = (s.plugin_library.clone(), RelayHost::new(relay_sender(), &s), row.handle());
        let hook = std::thread::spawn(move || {
            super::super::plugin_programs::end_hook(&library, relay, "test.endwait", &std::env::temp_dir(), &task);
        });
        std::thread::sleep(Duration::from_millis(100));
        assert!(!hook.is_finished(), "within the window it waits for the slice");
        within("the window to lapse", || Some(s.activity.abandon_lapsed()).filter(|v| !v.is_empty()));
        // (plug-in stays busy with the slice: the hook can't have run)
        within("the hook to stop waiting, long before HOOK_WAIT", || hook.is_finished().then_some(()));
        hook.join().unwrap();
        queues().retain(|q| q.plugin != "test.endwait");
        let _ = manager().get_or_insert_with(Manager::in_memory).end(slice, None);
        drop(row);
        manager().get_or_insert_with(Manager::in_memory).uninstall("test.endwait").unwrap();
    }

    /// A `program.run` wait in a queued item ends via Quit Anyway's stop: item replies within its window; the run
    /// folder stays with the program until it exits.
    #[test]
    fn quit_anyway_ends_a_program_run_wait_in_a_queued_item_and_leaves_the_folder_to_the_program() {
        let _test_plugins = crate::cmd::plugins::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _turn = turn();
        let root = std::env::temp_dir().join(format!("lcc-queued-run-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        manager().get_or_insert_with(Manager::in_memory).set_runs_root(Some(root.clone()));
        let desktop = std::sync::Arc::new(crate::desktop::Recorder::default());
        let mut s = Session::with_demo();
        s.desktop = desktop.clone();
        s.activity.set_plugin_window(Duration::from_secs(60));
        let bytes = slow_spawner("test.qrun", 1, &[r#"{"method":"program.run","params":{"program":"bg"}}"#], 0, r#"{"ok":{"message":"Done"}}"#);
        let grant = lcc_plugins::Permissions { programs: vec![serde_json::from_str(BG).unwrap()], ..Default::default() };
        manager().get_or_insert_with(Manager::in_memory).install_bytes_by_user(&bytes, Some(grant), false).unwrap();
        super::super::plugin_programs::answer_requests(&mut s);
        s.execute("plugin.run", &json!({"plugin": "test.qrun", "command": "go"})).unwrap();
        let tmp = within("the item starts the program", || {
            desktop.requests().into_iter().find_map(|r| match r {
                crate::desktop::Request::StartProgram { tmp, .. } => Some(tmp),
                _ => None,
            })
        });
        assert_eq!(s.activity.cancel_all_for(StopReason::Shutdown), 1);
        let ended = within("the item's end", || {
            super::super::plugin_programs::answer_requests(&mut s);
            take_finished(&mut s).into_iter().find(|v| v["plugin"] == "test.qrun")
        });
        assert_eq!(ended["ok"]["message"], "Done", "its wait ended and it replied: {ended}");
        assert!(quit_lines("test.qrun").iter().any(|l| l.contains("replied within its window")), "{:?}", quit_lines("test.qrun"));
        assert!(tmp.exists(), "the run folder stays while the program runs");
        desktop.finish_programs();
        within("the folder gone once the program exits", || (!tmp.exists()).then_some(()));
        within("its worker gone", || (!running()).then_some(()));
        super::super::plugin_programs::forget_answered();
        manager().get_or_insert_with(Manager::in_memory).set_runs_root(None);
        manager().get_or_insert_with(Manager::in_memory).uninstall("test.qrun").unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }
}
