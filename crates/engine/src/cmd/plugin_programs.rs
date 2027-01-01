//! Programs plug-ins start (`program.start`, see `lcc_plugins::programs`): each run is watched on
//! a thread of its own with a row in the activity stack, and its plug-in's `program.end` hook is
//! called there when the program exits or the user stops waiting (✕).
//!
//! The hook runs off the session's thread, so its catalog requests are relayed to that thread
//! ([`answer_requests`], called by the app every frame). A session nobody answers for (headless
//! MCP or CLI) refuses them at once instead of hanging the hook.
//!
//! The run's folder is lent to the hook for reading and deleted once the hook has returned and
//! the program has exited: after ✕ the thread keeps waiting for the program, which may still use
//! the folder. If the app quits first, the folder stays and a later start sweeps it
//! (`lcc_plugins::programs::sweep_old_runs`).
//!
//! Quit Anyway stops the wait with status `quit`, Switch Anyway (another catalog opening) with `switch` (✕ gives
//! `cancelled`): the hook gets the app's
//! plug-in window ([`crate::activity::PLUGIN_QUIT_WINDOW`]) to reply, its relayed requests are
//! refused once the window has lapsed, and the program is left running; the plug-in's log and the
//! app's say which.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use lcc_plugins::programs::{EndStatus, check_quick_failure, wait_for_end, wait_for_exit};
use lcc_plugins::{HostApi, Manager, StartRequest};
use serde_json::Value;

use super::plugins::{HostRequest, RelayHost, Relayed, manager_for};
use crate::Session;
use crate::activity::{Cancel, StopReason, TaskHandle};

/// How long a start is watched for a program that fails at once (it can't be started).
const QUICK_FAILURE: Duration = Duration::from_millis(300);
/// How long a hook waits for a plug-in that is busy (an export still running its hooks).
const BUSY_WAIT: Duration = Duration::from_secs(600);

/// Why a background hook didn't run: it was stopped (its row's ✕, Quit) while it waited for the plug-in.
pub(crate) const HOOK_STOPPED: &str = "stopped before the plug-in was free to run it";
/// Why a background hook didn't start: the app is quitting.
pub(crate) const HOOK_QUITTING: &str = "not started: the app is quitting";
/// A background hook's error when Switch Anyway began closing its catalog before it could start.
pub(crate) const HOOK_SWITCHING: &str = "not started: its catalog is closing";

/// How long a relayed catalog request waits for the session's thread.
const ANSWER_WAIT: Duration = Duration::from_secs(60);

/// The catalog requests of running `program.end` hooks, for the session's thread.
#[allow(clippy::type_complexity)]
static RELAY: Mutex<Option<(Sender<HostRequest>, Receiver<HostRequest>)>> = Mutex::new(None);
/// Set once something answers relayed requests ([`answer_requests`]).
static ANSWERED: AtomicBool = AtomicBool::new(false);
/// `program.end` hooks running now.
static HOOKS: AtomicUsize = AtomicUsize::new(0);

/// Where plug-in calls on a worker send their catalog requests for [`answer_requests`]
/// (`program.end` hooks, jobs).
pub(super) fn relay_sender() -> Sender<HostRequest> {
    let mut g = RELAY.lock().unwrap_or_else(PoisonError::into_inner);
    g.get_or_insert_with(channel).0.clone()
}

/// Answers the catalog requests of `program.end` hooks and plug-in jobs from `s` (the app, once per frame).
pub fn answer_requests(s: &mut Session) {
    ANSWERED.store(true, Ordering::Relaxed);
    // plug-ins' background hooks reach this session (its library, its activity stack)
    crate::plugin_background::attach(s);
    answer_pending(s);
}

/// Tests: back to a process nobody answers for, as before the first [`answer_requests`].
#[cfg(test)]
pub(crate) fn forget_answered() {
    ANSWERED.store(false, Ordering::Relaxed);
}

/// Answers the requests waiting now from `s`, without telling calls that the session answers
/// them from now on (a hook on the session's thread waiting for its plug-in: see
/// [`lcc_plugins::HostApi::waiting`]).
pub(super) fn answer_pending(s: &mut Session) {
    loop {
        let req = {
            let g = RELAY.lock().unwrap_or_else(PoisonError::into_inner);
            match g.as_ref() {
                Some((_, rx)) => rx.try_recv().ok(),
                None => None,
            }
        };
        match req {
            Some(r) => r.answer(s),
            None => break,
        }
    }
}

/// Wakes whatever answers relayed requests ([`set_waker`]).
static WAKER: Mutex<Option<crate::availability::Waker>> = Mutex::new(None);

/// What to call when a plug-in call on a worker relays a request, or a background hook starts:
/// the app asks for a frame, so [`answer_requests`] runs even while its window is idle (a
/// background hook fires with nobody at the window). Set once; later calls replace it.
pub fn set_waker(wake: crate::availability::Waker) {
    *WAKER.lock().unwrap_or_else(PoisonError::into_inner) = Some(wake);
}

/// Whether [`set_waker`] has been called.
pub fn has_waker() -> bool {
    WAKER.lock().unwrap_or_else(PoisonError::into_inner).is_some()
}

/// Calls the waker ([`set_waker`]), if any.
pub(super) fn wake() {
    let w = WAKER.lock().unwrap_or_else(PoisonError::into_inner).clone();
    if let Some(w) = w {
        w();
    }
}

/// Whether something answers relayed requests in this process ([`answer_requests`] has run).
pub(super) fn answered() -> bool {
    ANSWERED.load(Ordering::Relaxed)
}

/// Whether a `program.end` hook is running (the app then looks for its requests often).
pub fn hooks_running() -> bool {
    HOOKS.load(Ordering::Relaxed) > 0
}

/// What a `program.end` hook sees: catalog requests relayed to the session's thread when the app
/// answers them (refused at once otherwise), and the session's desktop to look programs up.
/// Starting a program from there is refused: a run starts from a command, whose user is there
/// (unless the program's entry says `hooks: true`, a standing grant). Every catalog write a hook's
/// plug-in may ask for is relayed (only prepare steps and jobs refuse `library.remove`, in `lcc_plugins`).
/// `.1`: the run's row, once the app has given up on it after Quit Anyway its requests are refused.
struct HookHost(RelayHost, Option<TaskHandle>);

impl HookHost {
    fn reachable(&self) -> Result<(), String> {
        if let Some(task) = self.1.as_ref().filter(|t| t.is_abandoned()) {
            let why = if task.stop_reason() == Some(StopReason::Switch) { "switching catalogs" } else { "shutting down" };
            return Err(format!("{why}: the app stopped waiting for this call"));
        }
        if ANSWERED.load(Ordering::Relaxed) { Ok(()) } else { Err("the catalog can't be reached from a program's end in this session".into()) }
    }
}

// (each method written out: one added to the trait must be forwarded or refused here, not fall to
// its refusing default in `program.end`, watch and timer hooks)
#[deny(clippy::missing_trait_methods)]
impl HostApi for HookHost {
    fn catalog(&mut self, method: &str, params: &Value) -> Result<Value, String> {
        self.reachable()?;
        self.0.ask_within(Relayed::Catalog(method.to_string()), params, ANSWER_WAIT)
    }

    fn set_metadata(&mut self, params: &Value) -> Result<Value, String> {
        self.reachable()?;
        self.0.ask_within(Relayed::SetMetadata, params, ANSWER_WAIT)
    }

    fn library_add(&mut self, params: &Value) -> Result<Value, String> {
        self.reachable()?;
        self.0.ask_within(Relayed::LibraryAdd, params, ANSWER_WAIT)
    }

    fn library_remove(&mut self, params: &Value) -> Result<Value, String> {
        self.reachable()?;
        self.0.ask_within(Relayed::LibraryRemove, params, ANSWER_WAIT)
    }

    fn library_import(&mut self, params: &Value) -> Result<Value, String> {
        self.reachable()?;
        self.0.ask_within(Relayed::LibraryImport, params, ANSWER_WAIT)
    }

    fn photo_pixels(&mut self, photo: &str, long_edge: u32) -> Result<Value, String> {
        self.reachable()?;
        self.0.pixels_within(photo, long_edge, Some(ANSWER_WAIT))
    }

    fn set_crop(&mut self, photo: &str, rect: [f64; 4], angle: Option<f64>) -> Result<Value, String> {
        self.reachable()?;
        self.0.ask_within(Relayed::SetCrop, &super::plugins::crop_params(photo, rect, angle), ANSWER_WAIT)
    }

    fn virtual_copy(&mut self, photo: &str, name: Option<&str>) -> Result<Value, String> {
        self.reachable()?;
        self.0.ask_within(Relayed::VirtualCopy, &super::plugins::copy_params(photo, name), ANSWER_WAIT)
    }

    fn find_program(&mut self, program: &lcc_plugins::ProgramDecl) -> Vec<lcc_plugins::Found> {
        self.0.find_program(program)
    }

    fn start_program(&mut self, run: StartRequest) -> Result<(), String> {
        if !run.program.hooks {
            return Err("program.start is not available in program.end; start the program from a command".into());
        }
        self.reachable()?;
        self.0.start_program(run)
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

/// Runs `run` to its end on this thread for `program.run` ([`HostApi::run_program`]): started
/// through `desktop`, looked at every [`lcc_plugins::RUN_TICK`]. When it exits, its folder comes
/// back with its exit code and the program may run again. When `stop()` says so first, the wait
/// ends with an error and a thread of its own waits for the program: its folder (and its claim on
/// the program) stay until it exits.
pub(super) fn run_now(desktop: &dyn crate::desktop::Desktop, run: StartRequest, stop: &mut dyn FnMut() -> bool) -> Result<lcc_plugins::Ran, String> {
    let StartRequest { program, found, args, dir, reservation, .. } = run;
    let mut child = desktop.start_program(&found, &args, dir.path()).map_err(|e| format!("{} could not be started: {e}", program.name))?;
    loop {
        match child.try_wait() {
            Ok(Some(exit)) => {
                drop(reservation);
                return Ok(lcc_plugins::Ran { code: exit.code, dir });
            }
            Ok(None) => {}
            Err(e) => {
                // nothing can tell when it ends: its folder goes with the call's error
                log::warn!("lost track of a plug-in's program {}: {e}", program.name);
                return Err(format!("lost track of {} ({e})", program.name));
            }
        }
        if stop() {
            let watch = move || {
                wait_for_exit(child.as_mut());
                drop(dir);
                drop(reservation);
            };
            if let Err(e) = std::thread::Builder::new().name("plugin-program".into()).spawn(watch) {
                log::warn!("no thread to wait for {}; its run folder goes now ({e})", program.name);
            }
            return Err(format!("stopped waiting for {}; it goes on, and what it makes won't come back to this call", program.name));
        }
        std::thread::sleep(lcc_plugins::RUN_TICK);
    }
}

/// The host a `program.end` hook gets (tests).
#[cfg(test)]
pub(super) fn hook_host(relay: RelayHost) -> impl HostApi {
    HookHost(relay, None)
}

/// Calls plug-in `plugin`'s `program.end` (status `quit`) for a run in `dir`, with `task` as its row and `relay` as its
/// host, as a run's watcher does (tests).
#[cfg(test)]
pub(super) fn end_hook(library: &str, relay: RelayHost, plugin: &str, dir: &std::path::Path, task: &TaskHandle) {
    call_end(library, plugin, "run-1", "bg", (EndStatus::Quit, None), dir, HookHost(relay, Some(task.clone())), task);
}

/// Starts and watches a run for the session `s` (see the module docs). An error means nothing is
/// running, and dropping `run` has deleted its folder.
pub(super) fn start(s: &mut Session, run: StartRequest) -> Result<(), String> {
    // the watcher thread first: once the program runs, something must own the run
    let (hand_over, watch) = channel::<Box<dyn FnOnce() + Send>>();
    std::thread::Builder::new()
        .name("plugin-program".into())
        .spawn(move || {
            if let Ok(work) = watch.recv() {
                work();
            }
        })
        .map_err(|e| format!("{} was not started: no thread to watch it ({e})", run.program.name))?;
    let not_started = |e: String| format!("{} could not be started: {e}", run.program.name);
    let mut child = s.desktop.start_program(&run.found, &run.args, run.dir.path()).map_err(not_started)?;
    check_quick_failure(child.as_mut(), QUICK_FAILURE).map_err(not_started)?;
    let cancel = Arc::new(AtomicBool::new(false));
    // the names aren't translated, the text around them is; ✕ would throw the run's results away, so the row
    // carries a warning and frontends ask first
    let guard = s.activity.start("pluginProgram", "Waiting for {program} to finish ({plugin})", Cancel::Flag(cancel.clone()));
    guard.name("program", &run.program.name);
    guard.name("plugin", &run.plugin_name);
    guard.detail("The results come back when {program} closes");
    guard.warn_on_stop("What {program} makes from now on won't come back to the catalog, and {program} keeps running.");
    let library = s.plugin_library.clone();
    // false once the program has exited on its own (the lapse line then doesn't say it was left running)
    let runs_on = Arc::new(AtomicBool::new(true));
    {
        let (library, plugin, name, window) = (library.clone(), run.plugin.clone(), run.program.name.clone(), s.activity.plugin_window());
        let runs_on = runs_on.clone();
        guard.wind_down(move |why| {
            let left = if runs_on.load(Ordering::Acquire) { format!(", and {name} was left running") } else { String::new() };
            let (what, told) = super::plugin_jobs::told(why);
            super::plugin_jobs::quit_log(
                &library,
                &plugin,
                format!("{what}: program.end for {name} didn't reply within {window:?} of being told {told}; the app stopped waiting for it{left}"),
            );
        });
    }
    let host = HookHost(RelayHost::new(relay_sender(), s), Some(guard.handle()));
    let work = move || {
        let StartRequest { plugin, program, dir, reservation, .. } = run;
        let (status, code) = wait_for_end(child.as_mut(), &cancel);
        // Quit Anyway or Switch Anyway, not the user's ✕ (a program that exited first still reports `exited`)
        let by_app = guard.stop_reason().filter(|w| w.by_app());
        let status = match (status, by_app) {
            (EndStatus::Cancelled, Some(StopReason::Switch)) => EndStatus::Switch,
            (EndStatus::Cancelled, Some(_)) => EndStatus::Quit,
            (status, _) => status,
        };
        let left_running = matches!(status, EndStatus::Cancelled | EndStatus::Quit | EndStatus::Switch);
        runs_on.store(left_running, Ordering::Release);
        HOOKS.fetch_add(1, Ordering::Relaxed);
        call_end(&library, &plugin, reservation.run(), &program.id, (status, code), dir.path(), host, &guard.handle());
        HOOKS.fetch_sub(1, Ordering::Relaxed);
        let in_time = guard.finish_in_time();
        if let Some(why) = by_app {
            let how = if in_time { "ended within its window" } else { "ended after its window" };
            let left =
                if matches!(status, EndStatus::Quit | EndStatus::Switch) { format!("; {} was left running", program.name) } else { String::new() };
            let what = super::plugin_jobs::told(why).0;
            super::plugin_jobs::quit_log(&library, &plugin, format!("{what}: program.end ({}) for {} {how}{left}", status.as_str(), program.name));
        }
        // the run is over: its row goes, and the plug-in may start the program again
        drop(guard);
        drop(reservation);
        if left_running {
            wait_for_exit(child.as_mut());
        }
        dir.remove();
    };
    // the thread waits for the run and stops only after taking it, so this can't fail; if it
    // did, the run would end here unwatched (never on this thread: it would hold the UI)
    if hand_over.send(Box::new(work)).is_err() {
        log::warn!("the watcher of a plug-in's program is gone; the run ends unwatched");
    }
    Ok(())
}

/// Calls plug-in `plugin`'s `program.end`, waiting while the plug-in is busy (not once the app gave up on `task` after
/// Quit Anyway). Failures go to its log.
#[allow(clippy::too_many_arguments)]
fn call_end(
    library: &str,
    plugin: &str,
    run: &str,
    program: &str,
    (status, code): (EndStatus, Option<i32>),
    dir: &std::path::Path,
    mut host: HookHost,
    task: &TaskHandle,
) {
    let started = std::time::Instant::now();
    // whether it has looked for the plug-in once: a hook the app gave up on before then still runs (relayed requests
    // refused), as it would had it found the plug-in free
    let mut looked = false;
    let mut pending = loop {
        // a slice of the plug-in's queued work is waited for, and gives way at its end
        let until = std::time::Instant::now() + super::plugin_jobs::HOOK_WAIT;
        // (asked on every look while a slice runs: once the app gave up on it while it waited, it never runs)
        let r = super::plugin_jobs::begin_hook(library, plugin, &mut host, until, |m| {
            if looked && task.is_abandoned() {
                return Err(lcc_plugins::Error::Failed("the app stopped waiting for it after Quit Anyway or Switch Anyway".into()));
            }
            looked = true;
            m.program_end_call(plugin, run, program, status, code, dir)
        });
        match r {
            Ok(p) => break p,
            Err(lcc_plugins::Error::Busy(..)) if started.elapsed() < BUSY_WAIT && !task.is_abandoned() => {
                std::thread::sleep(Duration::from_millis(200))
            }
            Err(e) => {
                log::warn!("{plugin}: program.end for {run} could not run: {e}");
                return;
            }
        }
    };
    let outcome = pending.run(&mut host);
    // the manager logs a failed hook in the plug-in's log
    let _ = manager_for(library).get_or_insert_with(Manager::in_memory).end(pending, Some(outcome));
}

/// Where background hooks of plug-ins go ([`crate::plugin_background`]): the session's library
/// (plug-in data is per library), a host relaying catalog requests to its thread like a
/// `program.end` hook's, and its activity stack for the row a running hook shows.
#[derive(Clone)]
pub(crate) struct BackgroundTo {
    library: String,
    host: RelayHost,
    activity: crate::activity::Activity,
}

impl BackgroundTo {
    /// For session `s` and the library it has open now.
    pub(crate) fn of(s: &Session) -> BackgroundTo {
        BackgroundTo { library: s.plugin_library.clone(), host: RelayHost::new(relay_sender(), s), activity: s.activity.clone() }
    }

    /// The library generation it was made for ([`Session::library_generation`]).
    pub(crate) fn library_generation(&self) -> u64 {
        self.host.library_generation()
    }

    /// The plug-in library its hooks' data is kept in.
    pub(crate) fn library(&self) -> &str {
        &self.library
    }

    /// Calls plug-in `plugin`'s hook for `event` here (a background-service worker), with an activity-stack row while
    /// it runs; waits while the plug-in is busy (a slice of its queued work, another hook), up to [`BUSY_WAIT`].
    /// Failures go to its log (the manager logs a failed hook) and come back for the service's log. The row's ✕ (and
    /// Quit) stops it while it waits ([`HOOK_STOPPED`]); once the call runs it can't be interrupted, so the row loses
    /// its ✕. Quit Anyway still reaches it: its host calls fail with "shutting down" from then on, it gets the plug-in
    /// window ([`crate::activity::PLUGIN_QUIT_WINDOW`]), and past it the app stops waiting; the plug-in's log and the
    /// app's say which. Once the app is quitting, or closing this catalog, no hook starts ([`HOOK_QUITTING`],
    /// [`HOOK_SWITCHING`]).
    pub(crate) fn deliver(&self, plugin: &str, plugin_name: &str, event: &crate::plugin_background::Event) -> Result<(), String> {
        use crate::plugin_background::Event;
        match self.activity.winding_down() {
            Some(StopReason::Switch) => return Err(HOOK_SWITCHING.into()),
            Some(_) => return Err(HOOK_QUITTING.into()),
            None => {}
        }
        let (label, what) = match event {
            // the plug-in's name isn't translated, the text around it is
            Event::Watch { id, .. } => ("Handling new files ({plugin})", format!("watch hook ({id})")),
            Event::Timer { id } => ("Running a timer ({plugin})", format!("timer hook ({id})")),
        };
        let guard = self.activity.start("pluginBackground", label, Cancel::Yes);
        guard.name("plugin", plugin_name);
        {
            let (library, plugin, what, window) = (self.library.clone(), plugin.to_string(), what.clone(), self.activity.plugin_window());
            guard.wind_down(move |why| {
                let (prefix, told) = super::plugin_jobs::told(why);
                super::plugin_jobs::quit_log(
                    &library,
                    &plugin,
                    format!("{prefix}: the {what} didn't end within {window:?} of being told {told}; the app stopped waiting for it"),
                );
            });
        }
        HOOKS.fetch_add(1, Ordering::Relaxed);
        // the window draws its row, and looks for the hook's requests from now on
        wake();
        let task = guard.handle();
        let r = self.deliver_now(plugin, event, &|| guard.is_cancelled(), &|| guard.stop_only_for_quit(), Some(&task));
        HOOKS.fetch_sub(1, Ordering::Relaxed);
        let in_time = guard.finish_in_time();
        if let Some(why) = guard.stop_reason().filter(|w| w.by_app())
            && r.as_ref().err().is_none_or(|e| e != HOOK_STOPPED)
        {
            let how = if in_time { "ended within its window" } else { "ended after its window" };
            super::plugin_jobs::quit_log(&self.library, plugin, format!("{}: the {what} {how}", super::plugin_jobs::told(why).0));
        }
        drop(guard);
        r
    }

    /// The app is quitting (Quit Anyway) or closing this catalog (Switch Anyway): no hook starts.
    pub(crate) fn quitting(&self) -> bool {
        self.activity.winding_down().is_some()
    }

    /// `stopped()`: the wait for the plug-in ends; `running()`: called as the hook starts, when the user can no longer
    /// stop it (`stopped()` is asked once more after, for a stop that came just before). `task`: the hook's row; once
    /// stopped (Quit Anyway) the running hook's host calls fail, and once the app gave up on it its relayed requests
    /// are refused.
    pub(crate) fn deliver_now(
        &self,
        plugin: &str,
        event: &crate::plugin_background::Event,
        stopped: &dyn Fn() -> bool,
        running: &dyn Fn(),
        task: Option<&TaskHandle>,
    ) -> Result<(), String> {
        use crate::plugin_background::Event;
        let mut host = HookHost(self.host.clone(), task.cloned());
        let started = std::time::Instant::now();
        let mut pending = loop {
            let until = std::time::Instant::now() + super::plugin_jobs::HOOK_WAIT;
            // (asked again on every look while the plug-in is busy: a stop ends the wait there)
            let r = super::plugin_jobs::begin_hook(&self.library, plugin, &mut host, until, |m| {
                if stopped() {
                    return Err(lcc_plugins::Error::Failed(HOOK_STOPPED.into()));
                }
                match event {
                    Event::Watch { id, files, .. } => m.watch_call(plugin, id, files),
                    Event::Timer { id } => m.timer_call(plugin, id),
                }
            });
            match r {
                Ok(p) => break p,
                Err(lcc_plugins::Error::Busy(..)) if started.elapsed() < BUSY_WAIT && !stopped() => std::thread::sleep(Duration::from_millis(200)),
                Err(lcc_plugins::Error::Busy(..)) if stopped() => return Err(HOOK_STOPPED.into()),
                Err(e) => return Err(e.to_string()),
            }
        };
        // a started call can't be interrupted by ✕: the row loses it; Quit Anyway still reaches it (host calls fail,
        // through `HookStop`) and waits for it within the plug-in window
        running();
        // a ✕ that came in before the row lost it: the call is handed back unrun
        if stopped() {
            let _ = manager_for(&self.library).get_or_insert_with(Manager::in_memory).end(pending, None);
            return Err(HOOK_STOPPED.into());
        }
        let outcome = match task {
            Some(t) => pending.run_stoppable(&mut host, &HookStop(t.clone())),
            None => pending.run(&mut host),
        };
        manager_for(&self.library).get_or_insert_with(Manager::in_memory).end(pending, Some(outcome)).map(|_| ()).map_err(|e| e.to_string())
    }
}

/// What stops a running background hook ([`lcc_plugins::PendingCall::run_stoppable`]): its row, once Quit Anyway asked
/// it to stop. A hook reports no progress.
struct HookStop(TaskHandle);

impl lcc_plugins::JobReporter for HookStop {
    fn progress(&self, _: u64, _: u64, _: lcc_plugins::JobUnit) {}
    fn detail(&self, _: &str) {}
    fn item_done(&self) {}
    fn item_failed(&self, _: &str) {}
    fn cancelled(&self) -> bool {
        self.0.is_cancelled()
    }
    fn shutting_down(&self) -> bool {
        self.0.stop_reason() == Some(StopReason::Shutdown)
    }
    fn switching_catalogs(&self) -> bool {
        self.0.stop_reason() == Some(StopReason::Switch)
    }
}

/// Adds `line` to plug-in `id`'s log (the background service's notes: a folder it can't look in).
pub(crate) fn background_log(id: &str, line: &str) {
    super::plugins::plugin_log(id, line);
}

/// What should run in the background now ([`lcc_plugins::Manager::background_plan`]): taken under
/// the plug-in manager's lock, the folders checked after it is released (resolving a path on a
/// share that stopped answering can take long; the UI's plug-in commands wait on that lock).
pub(crate) fn background_plan() -> Vec<lcc_plugins::background::Planned> {
    let candidates = super::plugins::manager().as_ref().map(Manager::background_candidates).unwrap_or_default();
    candidates.into_iter().filter_map(lcc_plugins::background::Candidate::checked).collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::cmd::plugins::relay_host;
    use crate::cmd::plugins::tests::turn;

    /// A `program.end` (or watch, or timer) hook reaches the session for `library.remove` as it does
    /// for the other catalog writes: refused while nothing answers the session's requests (with
    /// that reason, not "not available"), and answered by the session once something does.
    #[test]
    fn a_hook_removes_photos_through_the_session_like_its_other_catalog_writes() {
        let _turn = turn();
        let mut s = Session::with_demo();
        let id = s.visible_cloned().first().map(|p| p.0).unwrap();
        forget_answered();
        let (relay, requests) = relay_host(&s);
        let mut host = hook_host(relay);
        let e = host.library_remove(&json!({"ids": [id.to_string()]})).unwrap_err();
        assert!(e.contains("can't be reached"), "refused for the reason a hook's other writes are: {e}");
        ANSWERED.store(true, Ordering::Relaxed);
        let worker = std::thread::spawn(move || host.library_remove(&json!({"ids": [id.to_string()]})));
        let asked = requests.recv_timeout(Duration::from_secs(10)).unwrap();
        asked.answer(&mut s);
        let r = worker.join().unwrap().unwrap();
        forget_answered();
        assert_eq!(r["removed"], 1, "{r}");
        assert!(s.catalog.photo(lcc_catalog::PhotoId(id)).is_some_and(|p| !p.in_library()), "moved to Recently Deleted");
    }
}
