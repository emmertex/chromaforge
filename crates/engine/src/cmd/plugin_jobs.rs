//! Plug-in jobs: a command declared `"job": true` runs on a worker of its own with a row in the
//! activity stack ("{command} ({plugin})"), so the window stays responsive. Its `job.*` host calls
//! move the row's bar, count and detail line; counting photos makes the row a batch, with the time
//! left and a summary at the end. The row's ✕ (or `activity.cancel`) stops the job between calls:
//! `job.cancelled` says so, every other host call fails with "cancelled", and a reply
//! `{continue: state}` is not called again.
//!
//! A job may read the catalog, never change it (`lcc_plugins` refuses the writes). Its reads are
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
//! of their own. Each reply `{continue: state}` ends a slice: the call goes back to the manager
//! before the next one begins, so a hook that arrives meanwhile ([`begin_hook`]) waits for the
//! slice to end and runs before the next, instead of failing because the plug-in is busy. Hooks
//! on the session's thread wait at most [`SESSION_HOOK_WAIT`] in all (over one import or
//! export), so a long slice can't hold the window: past it, the hook fails as busy.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use lcc_plugins::{HostApi, JobReporter, JobUnit, Manager, PendingCall, StartRequest};
use serde_json::{Value, json};

use super::plugin_programs::{answered, relay_sender};
use super::plugins::{RelayHost, Relayed, SessionHost, manager_for};
use crate::Session;
use crate::activity::{Activity, Cancel, TaskGuard, Unit};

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
    let id = row.guard.id();
    let item = Queued { label, plugin_name, request, row, activity: activity.clone(), host: JobHost(host) };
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
    let Queued { label, plugin_name, mut request, row, activity, mut host } = item;
    let r = loop {
        if row.cancelled() {
            break Err(lcc_plugins::Error::Cancelled);
        }
        let mut call = match begin_slice(library, id, &label, &request, &row) {
            Ok(c) => c,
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
    let mut ended = report(row.guard.id(), id, &plugin_name, "", &label, &r);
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
/// them (refused at once otherwise), the session's desktop to look programs up. Writes and starts
/// are refused (`lcc_plugins` refuses them first in a job).
struct JobHost(RelayHost);

impl JobHost {
    fn reachable(&self) -> Result<(), String> {
        if answered() { Ok(()) } else { Err("the catalog can't be reached from a job in this session; run the job with wait: true".into()) }
    }
}

const NO_WRITES: &str = "writes to the catalog aren't available in a job yet";

impl HostApi for JobHost {
    fn catalog(&mut self, method: &str, params: &Value) -> Result<Value, String> {
        self.reachable()?;
        self.0.ask_within(Relayed::Catalog(method.to_string()), params, ANSWER_WAIT)
    }
    fn set_metadata(&mut self, _: &Value) -> Result<Value, String> {
        Err(format!("metadata.setStandard: {NO_WRITES}"))
    }
    fn library_add(&mut self, _: &Value) -> Result<Value, String> {
        Err(format!("library.add: {NO_WRITES}"))
    }
    fn library_remove(&mut self, _: &Value) -> Result<Value, String> {
        Err(format!("library.remove: {NO_WRITES}"))
    }
    fn library_import(&mut self, _: &Value) -> Result<Value, String> {
        Err(format!("library.import: {NO_WRITES}"))
    }
    fn photo_pixels(&mut self, photo: &str, long_edge: u32) -> Result<Value, String> {
        self.reachable()?;
        self.0.pixels_within(photo, long_edge, Some(ANSWER_WAIT))
    }
    fn set_crop(&mut self, _: &str, _: [f64; 4], _: Option<f64>) -> Result<Value, String> {
        Err(format!("develop.setCrop: {NO_WRITES}"))
    }
    fn virtual_copy(&mut self, _: &str, _: Option<&str>) -> Result<Value, String> {
        Err(format!("photo.virtualCopy: {NO_WRITES}"))
    }
    fn find_program(&mut self, program: &lcc_plugins::ProgramDecl) -> Vec<lcc_plugins::Found> {
        self.0.find_program(program)
    }
    fn start_program(&mut self, _: StartRequest) -> Result<(), String> {
        Err("program.start is not available in a job".into())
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

/// How a job ended, for [`take_finished`] and `plugin.run {wait}`.
fn report(id: u64, plugin: &str, plugin_name: &str, command: &str, label: &str, r: &Result<Value, lcc_plugins::Error>) -> Value {
    let mut v = json!({"job": id, "plugin": plugin, "pluginName": plugin_name, "command": command, "label": label});
    match r {
        Ok(ok) => v["ok"] = ok.clone(),
        Err(lcc_plugins::Error::Cancelled) => v["cancelled"] = json!(true),
        Err(e) => v["error"] = json!(e.to_string()),
    }
    v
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
        let outcome = run_guarded(&mut call, &mut SessionHost(s), &row);
        let r = manager_for(&library).get_or_insert_with(Manager::in_memory).end(call, Some(outcome));
        row.end();
        super::plugins::sync_fields(s);
        return r;
    }
    let host = JobHost(RelayHost::new(relay_sender(), s));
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
        let r = manager_for(&library).get_or_insert_with(Manager::in_memory).end(call, Some(outcome));
        let (plugin, plugin_name, command, label) = &names;
        let ended = report(id, plugin, plugin_name, command, label, &r);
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

    /// A job `go` ("Go Far") of plug-in `id` that sends each of `requests`, then replies `reply`.
    fn job_module(id: &str, requests: &[&str], reply: &str) -> Vec<u8> {
        let manifest = format!(
            r#"{{"id":"{id}","name":"Job Test","version":"1.0.0","requires":["jobs"],"permissions":{{"catalog":true}},"commands":[{{"id":"go","label":"Go Far","job":true}}]}}"#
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
            assert!(log.as_array().unwrap().iter().any(|l| l.as_str().is_some_and(|l| l.contains("the disk is full"))), "{log}");
        }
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
            r#"{{"id":"{id}","name":"Spawn Test","version":"1.0.0","requires":["jobSpawn","afterImport"],"permissions":{{"catalog":true}},"commands":[{{"id":"go","label":"Go"}}],"hooks":{{"job":true,"afterImport":true}}}}"#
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
}
