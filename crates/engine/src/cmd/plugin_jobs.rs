//! Plug-in jobs: a command declared `"job": true` runs on a worker of its own with a row in the
//! activity stack ("{command} ({plugin})"), so the window stays responsive. Its `job.*` host calls
//! move the row's bar, count and detail line; counting photos makes the row a batch, with the time
//! left and a summary at the end. The row's ✕ (or `activity.cancel`) stops the job between calls:
//! `job.cancelled` says so, every other host call fails with "cancelled", and a reply
//! `{continue: state}` is not called again.
//!
//! A job may read the catalog; its `metadata.setStandard` and `library.add` are held and applied
//! when it ends, as one undo step ([`super::plugin_held`]). Its reads are
//! relayed to the session's thread like a `program.end` hook's
//! ([`super::plugin_programs::answer_requests`]); a session nobody answers for (headless MCP or
//! CLI) refuses them at once, so those run a job with `wait: true`, on the caller's thread.
//!
//! When a job ends, how it went waits in [`take_finished`] for the app to show it (the last
//! reply's `message`, or the error, which the plug-in's log has too).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use lcc_plugins::{HostApi, JobReporter, JobUnit, Manager, PendingCall, StartRequest};
use serde_json::{Value, json};

use super::plugin_held::{self, Held, Holding};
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
    fn new(s: &Session, call: &PendingCall) -> Row {
        let guard = s.activity.start_batch("pluginJob", LABEL, Cancel::Yes);
        guard.name("command", call.job_label().unwrap_or_default());
        guard.name("plugin", call.plugin_name());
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

const NO_WRITES: &str = "writes to the catalog other than metadata.setStandard and library.add aren't available in a job yet";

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
        let ok = outcome.value.is_ok();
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
