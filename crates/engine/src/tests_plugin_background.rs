//! Plug-ins' background work end to end: a command starts a watch or timer, the service
//! ([`crate::plugin_background::Service`]) finds what is due, and the plug-in's hook runs with an activity-stack row,
//! its catalog requests answered on the session's thread.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::Session;
use crate::cmd::plugin_programs::{BackgroundTo, answer_requests, background_plan, forget_answered};
use crate::plugin_background::{Event, POLL_NOTIFIED, SETTLE_GAP, Service};

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lcc-plugin-background-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("in")).unwrap();
    d.canonicalize().unwrap()
}

/// A file written a minute ago: the watched-folder rule waits for a file to be left alone for
/// `lcc_watch::QUIET` (against the real clock; these tests move the service's clock by hand).
fn write_old(path: &Path, bytes: &[u8]) {
    std::fs::write(path, bytes).unwrap();
    let f = std::fs::File::options().write(true).open(path).unwrap();
    f.set_modified(std::time::SystemTime::now() - Duration::from_secs(60)).unwrap();
}

/// A module that logs each request it gets, then sends `requests` to the host in turn and answers with the last reply.
fn calls_module(manifest: &Value, requests: &[Value]) -> Vec<u8> {
    let manifest = manifest.to_string();
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let texts: Vec<String> = requests.iter().map(Value::to_string).collect();
    let data: String = texts.iter().enumerate().map(|(k, t)| format!("(data (i32.const {}) \"{}\")\n", 8192 + 1024 * k, esc(t))).collect();
    let body: String = texts
        .iter()
        .enumerate()
        .map(|(k, t)| {
            format!("(local.set $n (call $call (i32.const {}) (i32.const {})))\n(call $response (i32.const 32768))\n", 8192 + 1024 * k, t.len())
        })
        .collect();
    let src = format!(
        r#"(module
  (import "host" "call" (func $call (param i32 i32) (result i32)))
  (import "host" "response" (func $response (param i32)))
  (import "host" "log" (func $log (param i32 i32)))
  (memory (export "memory") 2)
  (data (i32.const 16) "{m}")
  {data}
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64) (i64.or (i64.shl (i64.const {ml}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param i32) (result i32) (i32.const 65536))
  (func (export "lcc_handle") (param $ptr i32) (param $len i32) (result i64) (local $n i32)
    (call $log (local.get $ptr) (local.get $len))
    {body}
    (i64.or (i64.shl (i64.extend_i32_u (local.get $n)) (i64.const 32)) (i64.const 32768))))"#,
        m = esc(&manifest),
        ml = manifest.len()
    );
    wat::parse_str(&src).unwrap()
}

fn install(bytes: &[u8], grant: Value) {
    let mut g = crate::cmd::plugins::manager();
    let m = g.get_or_insert_with(lcc_plugins::Manager::in_memory);
    m.install_bytes_by_user(bytes, Some(serde_json::from_value(grant).unwrap()), false).unwrap();
}

fn log_of(s: &mut Session, id: &str) -> String {
    s.execute("plugin.log", &json!({"id": id}))
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["text"].as_str().unwrap_or("").to_string() + "\n")
        .collect()
}

/// The plan for plug-in `id` only (other tests' plug-ins share the manager).
fn plan_of(id: &str) -> Vec<lcc_plugins::background::Planned> {
    background_plan().into_iter().filter(|p| p.plugin == id).collect()
}

fn files(due: &[crate::plugin_background::Due]) -> Vec<String> {
    due.iter()
        .filter_map(|d| match &d.event {
            Event::Watch { files, .. } => Some(files.iter().map(|(p, _)| p.file_name().unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>()),
            Event::Timer { .. } => None,
        })
        .flatten()
        .collect()
}

/// A command starts a watch; a file written into the folder reaches the plug-in's `watch` hook once settled; the
/// user's Stop ends the watch. The hook can't start more.
#[test]
fn a_watched_folder_hands_its_new_files_to_the_plugin() {
    let _guard = crate::cmd::plugins::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = crate::cmd::plugins::tests::turn();
    crate::cmd::plugins::use_in_memory_manager();
    let dir = temp_dir("watch");
    let inn = dir.join("in").display().to_string();
    let manifest = json!({"id": "t.watch", "name": "Watcher", "version": "1.0.0", "requires": ["watch"], "hooks": {"watch": true},
        "permissions": {"fs": [{"path": dir.display().to_string()}]}, "commands": [{"id": "go", "label": "Go"}]});
    let start = json!({"method": "watch.start", "params": {"id": "in", "path": inn, "patterns": ["*.cr3"]}});
    install(&calls_module(&manifest, &[start]), json!({"fs": [{"path": dir.display().to_string()}]}));
    let mut s = Session::new().with_fs();
    let r = s.execute("plugin.run", &json!({"plugin": "t.watch", "command": "go"})).unwrap();
    assert_eq!(r["id"], "in", "{r}");
    let listed = s.execute("plugin.list", &json!({})).unwrap();
    let me = listed["plugins"].as_array().unwrap().iter().find(|p| p["id"] == "t.watch").cloned().unwrap();
    assert_eq!(me["background"], json!([{"kind": "watch", "id": "in", "path": inn, "recursive": false, "patterns": ["*.cr3"], "state": "active"}]));

    let t0 = Instant::now();
    let mut service = Service::default();
    service.plan(&plan_of("t.watch"), t0);
    write_old(&dir.join("in").join("a.cr3"), b"raw bytes");
    write_old(&dir.join("in").join("a.xmp"), b"sidecar");
    let t1 = t0 + POLL_NOTIFIED;
    assert!(files(&service.due(t1)).is_empty(), "seen once");
    let due = service.due(t1 + SETTLE_GAP);
    assert_eq!(files(&due), ["a.cr3"]);
    let to = BackgroundTo::of(&s);
    // the hook answers with what its own watch.start got: refused, a hook can't start one
    let e = to.deliver(&due[0].plugin, &due[0].plugin_name, &due[0].event).unwrap_err();
    assert!(e.contains("starts from a command"), "{e}");
    let log = log_of(&mut s, "t.watch");
    let file = dir.join("in").join("a.cr3");
    assert!(log.contains(r#""hook":"watch""#) && log.contains(&serde_json::to_string(&file).unwrap()), "{log}");
    assert!(log.contains("starts from a command"), "the hook can't start a watch: {log}");
    assert!(s.activity.list().iter().all(|t| t.kind != "pluginBackground"), "its row went with it");

    // Stop, as the Plug-in Manager's button: nothing runs any more
    for bad in [
        json!({"id": "t.watch", "kind": "folder", "name": "in"}),
        json!({"id": "t.watch", "kind": "watch"}),
        json!({"id": "nobody", "kind": "watch", "name": "in"}),
    ] {
        assert!(s.execute("plugin.stopBackground", &bad).is_err(), "{bad}");
    }
    let r = s.execute("plugin.stopBackground", &json!({"id": "t.watch", "kind": "watch", "name": "in"})).unwrap();
    assert_eq!(r["stopped"], true);
    service.plan(&plan_of("t.watch"), t1 + SETTLE_GAP);
    assert!(service.running().is_empty());
    s.execute("plugin.uninstall", &json!({"id": "t.watch"})).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A timer's hook shows an activity-stack row while it runs; its catalog requests are answered on the session's thread.
#[test]
fn a_timer_hook_runs_with_an_activity_row() {
    let _guard = crate::cmd::plugins::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = crate::cmd::plugins::tests::turn();
    crate::cmd::plugins::use_in_memory_manager();
    let manifest = json!({"id": "t.timer", "name": "Ticker", "version": "1.0.0", "requires": ["timers"], "hooks": {"timer": true},
        "permissions": {"catalog": true}, "commands": [{"id": "go", "label": "Go"}]});
    let calls = [json!({"method": "timer.start", "params": {"id": "tick", "everySeconds": 10}}), json!({"method": "catalog.stats", "params": {}})];
    install(&calls_module(&manifest, &calls), json!({"catalog": true}));
    let mut s = Session::new();
    s.execute("plugin.run", &json!({"plugin": "t.timer", "command": "go"})).unwrap();
    let t0 = Instant::now();
    let mut service = Service::default();
    service.plan(&plan_of("t.timer"), t0);
    assert!(service.due(t0 + Duration::from_secs(9)).is_empty());
    let mut due = service.due(t0 + Duration::from_secs(10));
    assert_eq!(due.len(), 1);
    let d = due.remove(0);
    assert_eq!(d.event, Event::Timer { id: "tick".into() });
    // the session answers relayed requests from now on (the app does, every frame)
    answer_requests(&mut s);
    let to = BackgroundTo::of(&s);
    let (plugin, name, event) = (d.plugin.clone(), d.plugin_name.clone(), d.event.clone());
    let worker = std::thread::spawn(move || to.deliver(&plugin, &name, &event));
    let until = Instant::now() + Duration::from_secs(30);
    let mut seen_row = false;
    // the hook waits on its catalog request: while it does, it is running, and its row has no ✕
    let mut seen_running = false;
    while !worker.is_finished() && Instant::now() < until {
        let row = s.activity.list().into_iter().find(|t| t.kind == "pluginBackground");
        seen_row |= row.is_some();
        seen_running |= row.is_some_and(|t| !t.cancellable);
        if seen_running {
            answer_requests(&mut s);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    worker.join().unwrap().unwrap();
    assert!(seen_row, "a row while the hook ran");
    assert!(seen_running, "a running hook can't be stopped, and its row says so");
    assert!(s.activity.list().iter().all(|t| t.kind != "pluginBackground"));
    let log = log_of(&mut s, "t.timer");
    assert!(log.contains(r#""hook":"timer""#), "{log}");
    assert!(!log.contains("timer failed"), "its catalog request was answered: {log}");
    forget_answered();
    s.execute("plugin.uninstall", &json!({"id": "t.timer"})).unwrap();
}

/// A hook waiting for its plug-in to be free stops when its row is cancelled, and never runs.
#[test]
fn a_hook_waiting_for_a_busy_plugin_stops_when_its_row_is_cancelled() {
    let _guard = crate::cmd::plugins::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = crate::cmd::plugins::tests::turn();
    crate::cmd::plugins::use_in_memory_manager();
    let manifest = json!({"id": "t.held", "name": "Held", "version": "1.0.0", "requires": ["timers"], "hooks": {"timer": true},
        "commands": [{"id": "go", "label": "Go"}]});
    let calls = [json!({"method": "timer.start", "params": {"id": "tick", "everySeconds": 10}})];
    install(&calls_module(&manifest, &calls), json!({}));
    let mut s = Session::new();
    s.execute("plugin.run", &json!({"plugin": "t.held", "command": "go"})).unwrap();
    // another call of the plug-in is out: the hook waits for it
    let held = crate::cmd::plugins::manager().get_or_insert_with(lcc_plugins::Manager::in_memory).timer_call("t.held", "tick").unwrap();
    let to = BackgroundTo::of(&s);
    let event = Event::Timer { id: "tick".into() };
    let worker = std::thread::spawn(move || to.deliver("t.held", "Held", &event));
    let until = Instant::now() + Duration::from_secs(10);
    let row = loop {
        if let Some(t) = s.activity.list().into_iter().find(|t| t.kind == "pluginBackground") {
            break t;
        }
        assert!(Instant::now() < until, "a row while the hook waits");
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!(row.cancellable, "the waiting hook can be stopped");
    std::thread::sleep(Duration::from_millis(300));
    assert!(!worker.is_finished(), "still waiting for the plug-in");
    s.activity.cancel(row.id).unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    while !worker.is_finished() {
        assert!(Instant::now() < until, "the stop ends the wait");
        std::thread::sleep(Duration::from_millis(5));
    }
    let err = worker.join().unwrap().unwrap_err();
    assert!(err.contains(crate::cmd::plugin_programs::HOOK_STOPPED), "{err}");
    assert!(s.activity.list().iter().all(|t| t.kind != "pluginBackground"));
    let _ = crate::cmd::plugins::manager().get_or_insert_with(lcc_plugins::Manager::in_memory).end(held, None);
    let log = log_of(&mut s, "t.held");
    assert!(!log.contains(r#""hook":"timer""#), "the stopped hook never ran: {log}");
    s.execute("plugin.uninstall", &json!({"id": "t.held"})).unwrap();
}

/// A ✕ landing as the plug-in becomes free, before the row loses its ✕, still stops the hook: it never runs and the
/// plug-in is free for the next one.
#[test]
fn a_hook_stopped_as_its_call_begins_never_runs() {
    let _guard = crate::cmd::plugins::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = crate::cmd::plugins::tests::turn();
    crate::cmd::plugins::use_in_memory_manager();
    let manifest = json!({"id": "t.late", "name": "Late", "version": "1.0.0", "requires": ["timers"], "hooks": {"timer": true},
        "commands": [{"id": "go", "label": "Go"}]});
    let calls = [json!({"method": "timer.start", "params": {"id": "tick", "everySeconds": 10}})];
    install(&calls_module(&manifest, &calls), json!({}));
    let mut s = Session::new();
    s.execute("plugin.run", &json!({"plugin": "t.late", "command": "go"})).unwrap();
    let to = BackgroundTo::of(&s);
    let event = Event::Timer { id: "tick".into() };
    // the ✕ comes in just before the row is locked
    let stopped = std::sync::atomic::AtomicBool::new(false);
    let r = to.deliver_now(
        "t.late",
        &event,
        &|| stopped.load(std::sync::atomic::Ordering::SeqCst),
        &|| stopped.store(true, std::sync::atomic::Ordering::SeqCst),
        None,
    );
    let err = r.unwrap_err();
    assert!(err.contains(crate::cmd::plugin_programs::HOOK_STOPPED), "{err}");
    let log = log_of(&mut s, "t.late");
    assert!(!log.contains(r#""hook":"timer""#), "the stopped hook never ran: {log}");
    // (the module's `timer.start` is refused inside a hook: the call fails, but it ran)
    let _ = to.deliver_now("t.late", &event, &|| false, &|| {}, None);
    let log = log_of(&mut s, "t.late");
    assert!(log.contains(r#""hook":"timer""#), "the plug-in was left free, and the next hook runs: {log}");
    s.execute("plugin.uninstall", &json!({"id": "t.late"})).unwrap();
}

/// A call that can't run (here: the app is quitting) says so in the plug-in's own log, with how many files it held
/// (they are not offered again), not only in the app's: a refused or never-started call leaves no other trace there.
#[test]
fn a_call_that_never_ran_is_said_in_the_plugins_log() {
    let _guard = crate::cmd::plugins::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = crate::cmd::plugins::tests::turn();
    crate::cmd::plugins::use_in_memory_manager();
    let mut s = Session::new();
    reading_timer(&mut s, "t.nolog");
    let to = BackgroundTo::of(&s);
    s.activity.cancel_all_for(crate::activity::StopReason::Shutdown);
    let due = |event| crate::plugin_background::Due {
        plugin: "t.nolog".into(),
        plugin_name: "Ticker".into(),
        event,
        busy: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
    };
    let files = vec![(PathBuf::from("/in/a.cr3"), 1), (PathBuf::from("/in/b.cr3"), 2)];
    crate::plugin_background::deliver_logged(&to, &due(Event::Watch { id: "in".into(), path: "/in".into(), files }));
    crate::plugin_background::deliver_logged(&to, &due(Event::Timer { id: "tick".into() }));
    let log = log_of(&mut s, "t.nolog");
    let quitting = crate::cmd::plugin_programs::HOOK_QUITTING;
    assert!(log.contains(&format!("watch \"in\": the call for 2 new files failed ({quitting}); they are not offered again")), "{log}");
    assert!(log.contains(&format!("timer \"tick\": its call failed ({quitting})")), "{log}");
    s.execute("plugin.uninstall", &json!({"id": "t.nolog"})).unwrap();
}

/// Settled files a watch still holds for its hook are not handed over when its plan changes (it looks afresh) or it
/// stops; the plug-in's log says how many.
#[test]
fn files_held_for_a_changed_or_stopped_watch_are_said_in_the_log() {
    let _guard = crate::cmd::plugins::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = crate::cmd::plugins::tests::turn();
    crate::cmd::plugins::use_in_memory_manager();
    let dir = temp_dir("held");
    let inn = dir.join("in").display().to_string();
    let manifest = json!({"id": "t.held", "name": "Held", "version": "1.0.0", "requires": ["watch"], "hooks": {"watch": true},
        "permissions": {"fs": [{"path": dir.display().to_string()}]}, "commands": [{"id": "go", "label": "Go"}]});
    let start = json!({"method": "watch.start", "params": {"id": "in", "path": inn}});
    install(&calls_module(&manifest, &[start]), json!({"fs": [{"path": dir.display().to_string()}]}));
    let mut s = Session::new().with_fs();
    s.execute("plugin.run", &json!({"plugin": "t.held", "command": "go"})).unwrap();
    // one file in the hook's hands (never ended: busy), a second settled and held behind it
    let hold = |service: &mut Service, t: Instant, name: &str| {
        write_old(&dir.join("in").join(name), b"raw");
        assert!(files(&service.due(t + POLL_NOTIFIED)).is_empty());
        service.due(t + POLL_NOTIFIED + SETTLE_GAP)
    };
    let t0 = Instant::now();
    let mut service = Service::default();
    service.plan(&plan_of("t.held"), t0);
    let first = hold(&mut service, t0, "a.cr3");
    assert_eq!(files(&first), ["a.cr3"]);
    let t1 = t0 + (POLL_NOTIFIED + SETTLE_GAP) * 2;
    assert!(hold(&mut service, t1, "b.cr3").is_empty(), "the hook still runs: b is held");
    assert!(!log_of(&mut s, "t.held").contains("waiting for its hook"));
    // the plan changes: the watch looks afresh, and says what it dropped
    let mut changed = plan_of("t.held");
    changed[0].watches[0].patterns = vec!["*.cr3".into()];
    service.plan(&changed, t1 + POLL_NOTIFIED * 2);
    let log = log_of(&mut s, "t.held");
    assert!(log.contains("watch \"in\" was changed: 1 new files that were waiting for its hook are not handed over"), "{log}");
    // again held, then the watch stops
    let first = hold(&mut service, t1 + POLL_NOTIFIED * 4, "c.cr3");
    assert_eq!(files(&first), ["c.cr3"]);
    let t2 = t1 + POLL_NOTIFIED * 8;
    assert!(hold(&mut service, t2, "d.cr3").is_empty());
    service.plan(&[], t2 + POLL_NOTIFIED * 4);
    let log = log_of(&mut s, "t.held");
    assert!(log.contains("watch \"in\" stopped: 1 new files that were waiting for its hook are not handed over"), "{log}");
    s.execute("plugin.uninstall", &json!({"id": "t.held"})).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The folder the service watches is the plug-in's to read: a watch is planned only while it is.
#[test]
fn a_revoked_folder_stops_its_watch() {
    let _guard = crate::cmd::plugins::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = crate::cmd::plugins::tests::turn();
    crate::cmd::plugins::use_in_memory_manager();
    let dir = temp_dir("revoke");
    let manifest = json!({"id": "t.revoke", "name": "R", "version": "1.0.0", "requires": ["watch"], "hooks": {"watch": true},
        "permissions": {"fs": [{"path": dir.display().to_string()}]}, "commands": [{"id": "go", "label": "Go"}]});
    let start = json!({"method": "watch.start", "params": {"id": "in", "path": dir.join("in").display().to_string()}});
    install(&calls_module(&manifest, &[start]), json!({"fs": [{"path": dir.display().to_string()}]}));
    let mut s = Session::new();
    s.execute("plugin.run", &json!({"plugin": "t.revoke", "command": "go"})).unwrap();
    assert_eq!(plan_of("t.revoke").len(), 1);
    s.execute("plugin.revoke", &json!({"id": "t.revoke", "group": "fs", "value": dir.display().to_string()})).unwrap();
    assert!(plan_of("t.revoke").is_empty());
    s.execute("plugin.uninstall", &json!({"id": "t.revoke"})).unwrap();
    let _ = std::fs::remove_dir_all(Path::new(&dir));
}

/// The plug-in's log lines that start with `quit:`.
fn quit_lines(s: &mut Session, id: &str) -> Vec<String> {
    log_of(s, id).lines().filter(|l| l.starts_with("quit:")).map(str::to_string).collect()
}

/// A timer plug-in `id` whose hook makes two catalog reads (the first waits for the session: the test's hold on the
/// hook while it runs). Started by its command: timer `tick`.
fn reading_timer(s: &mut Session, id: &str) {
    let manifest = json!({"id": id, "name": "Ticker", "version": "1.0.0", "requires": ["timers"], "hooks": {"timer": true},
        "permissions": {"catalog": true}, "commands": [{"id": "go", "label": "Go"}]});
    let calls = [
        json!({"method": "timer.start", "params": {"id": "tick", "everySeconds": 10}}),
        json!({"method": "catalog.stats", "params": {}}),
        json!({"method": "catalog.stats", "params": {}}),
    ];
    install(&calls_module(&manifest, &calls), json!({"catalog": true}));
    s.execute("plugin.run", &json!({"plugin": id, "command": "go"})).unwrap();
}

/// Delivers plug-in `id`'s timer hook on a worker and waits until it runs (its row has lost its ✕): the worker and row.
fn running_hook(s: &mut Session, id: &str) -> (std::thread::JoinHandle<Result<(), String>>, crate::activity::TaskInfo) {
    // the session answers relayed requests from now on (the app does, every frame)
    answer_requests(s);
    let to = BackgroundTo::of(s);
    let id = id.to_string();
    let worker = std::thread::spawn(move || to.deliver(&id, "Ticker", &Event::Timer { id: "tick".into() }));
    let until = Instant::now() + Duration::from_secs(30);
    let row = loop {
        if let Some(t) = s.activity.list().into_iter().find(|t| t.kind == "pluginBackground" && !t.cancellable) {
            break t;
        }
        assert!(Instant::now() < until, "the hook runs");
        std::thread::sleep(Duration::from_millis(5));
    };
    (worker, row)
}

/// Answers the hook's requests until its worker ends: what it returned.
fn finish(s: &mut Session, worker: std::thread::JoinHandle<Result<(), String>>) -> Result<(), String> {
    let until = Instant::now() + Duration::from_secs(30);
    while !worker.is_finished() {
        assert!(Instant::now() < until, "the hook ends");
        answer_requests(s);
        std::thread::sleep(Duration::from_millis(5));
    }
    worker.join().unwrap()
}

/// A running background hook can't be stopped by the user, but Quit Anyway reaches it: the prompt counts it as
/// stoppable plug-in work, its next host call fails with "shutting down", it is waited for, and its log says it ended
/// within its window.
#[test]
fn quit_anyway_reaches_a_running_background_hook_and_its_calls_fail() {
    let _guard = crate::cmd::plugins::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = crate::cmd::plugins::tests::turn();
    crate::cmd::plugins::use_in_memory_manager();
    let mut s = Session::new();
    s.activity.set_plugin_window(Duration::from_secs(60));
    reading_timer(&mut s, "t.quithook");
    let (worker, row) = running_hook(&mut s, "t.quithook");
    assert!(s.activity.cancel(row.id).is_err(), "no ✕ while it runs");
    assert!(s.activity.running_cancellable().iter().any(|t| t.id == row.id), "Quit counts it as work it can stop");
    assert!(!s.activity.running_must_finish().iter().any(|t| t.id == row.id), "not as one that can't be stopped");
    assert!(s.activity.cancel_all_for(crate::activity::StopReason::Shutdown) >= 1);
    assert!(s.activity.quit_waits_for().iter().any(|t| t.id == row.id), "Quit Anyway waits for it");
    let e = finish(&mut s, worker).unwrap_err();
    assert!(e.contains("shutting down"), "its next host call failed: {e}");
    let lines = quit_lines(&mut s, "t.quithook");
    assert!(lines.iter().any(|l| l == "quit: the timer hook (tick) ended within its window"), "{lines:?}");
    assert!(s.activity.list().iter().all(|t| t.kind != "pluginBackground"));
    forget_answered();
    s.execute("plugin.uninstall", &json!({"id": "t.quithook"})).unwrap();
}

/// A background hook still running when its window after Quit Anyway lapses is given up on: Quit Anyway stops waiting,
/// and its log says so at once and again when it ends.
#[test]
fn a_background_hook_past_its_window_after_quit_anyway_is_given_up_on() {
    let _guard = crate::cmd::plugins::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = crate::cmd::plugins::tests::turn();
    crate::cmd::plugins::use_in_memory_manager();
    let mut s = Session::new();
    s.activity.set_plugin_window(Duration::from_millis(50));
    reading_timer(&mut s, "t.latehook");
    let (worker, row) = running_hook(&mut s, "t.latehook");
    s.activity.cancel_all_for(crate::activity::StopReason::Shutdown);
    let until = Instant::now() + Duration::from_secs(10);
    let mut given_up = Vec::new();
    while !given_up.contains(&row.id) {
        assert!(Instant::now() < until, "the window lapses");
        given_up.extend(s.activity.abandon_lapsed().into_iter().map(|t| t.id));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!s.activity.quit_waits_for().iter().any(|t| t.id == row.id), "Quit Anyway no longer waits for it");
    let lines = quit_lines(&mut s, "t.latehook");
    assert!(lines.iter().any(|l| l.contains("timer hook (tick) didn't end within")), "{lines:?}");
    let _ = finish(&mut s, worker);
    assert!(quit_lines(&mut s, "t.latehook").iter().any(|l| l.contains("ended after its window")), "{:?}", quit_lines(&mut s, "t.latehook"));
    forget_answered();
    s.execute("plugin.uninstall", &json!({"id": "t.latehook"})).unwrap();
}

/// Once Switch Anyway begins closing the catalog, no background hook starts for it; once the switch is over, hooks
/// start again.
#[test]
fn no_background_hook_starts_while_its_catalog_is_closing() {
    let _guard = crate::cmd::plugins::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = crate::cmd::plugins::tests::turn();
    crate::cmd::plugins::use_in_memory_manager();
    let mut s = Session::new();
    reading_timer(&mut s, "t.noswitch");
    let to = BackgroundTo::of(&s);
    s.activity.cancel_all_for(crate::activity::StopReason::Switch);
    assert!(to.quitting(), "the service holds back during the switch");
    let e = to.deliver("t.noswitch", "Ticker", &Event::Timer { id: "tick".into() }).unwrap_err();
    assert_eq!(e, crate::cmd::plugin_programs::HOOK_SWITCHING);
    assert!(s.activity.list().iter().all(|t| t.kind != "pluginBackground"), "no row");
    assert!(!log_of(&mut s, "t.noswitch").contains(r#""hook":"timer""#), "the hook never ran");
    s.activity.switch_over();
    assert!(!to.quitting(), "the switch is over");
    s.execute("plugin.uninstall", &json!({"id": "t.noswitch"})).unwrap();
}

/// Once the app is quitting, no background hook starts: no row, and the plug-in never hears of it.
#[test]
fn no_background_hook_starts_once_the_app_is_quitting() {
    let _guard = crate::cmd::plugins::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = crate::cmd::plugins::tests::turn();
    crate::cmd::plugins::use_in_memory_manager();
    let mut s = Session::new();
    reading_timer(&mut s, "t.nohook");
    let to = BackgroundTo::of(&s);
    assert!(!to.quitting());
    s.activity.cancel_all_for(crate::activity::StopReason::Shutdown);
    assert!(to.quitting(), "the service sees the quit");
    let e = to.deliver("t.nohook", "Ticker", &Event::Timer { id: "tick".into() }).unwrap_err();
    assert_eq!(e, crate::cmd::plugin_programs::HOOK_QUITTING);
    assert!(s.activity.list().iter().all(|t| t.kind != "pluginBackground"), "no row");
    let log = log_of(&mut s, "t.nohook");
    assert!(!log.contains(r#""hook":"timer""#), "the hook never ran: {log}");
    s.execute("plugin.uninstall", &json!({"id": "t.nohook"})).unwrap();
}

/// A timer plug-in whose command starts timer `tick` and whose hook runs program `bg` (`hooks: true`), replying with
/// what came back. (The hook's request is the one starting `{"e`: `{"everySeconds": …, "hook": "timer"}`.)
fn running_program_module(id: &str) -> Vec<u8> {
    let manifest = json!({"id": id, "name": "Runner", "version": "1.0.0", "requires": ["timers", "programs", "programRun"],
        "hooks": {"timer": true}, "permissions": {"programs": [program_bg()]}, "commands": [{"id": "go", "label": "Go"}]})
    .to_string();
    let start = json!({"method": "timer.start", "params": {"id": "tick", "everySeconds": 10}}).to_string();
    let run = json!({"method": "program.run", "params": {"program": "bg"}}).to_string();
    let ok = r#"{"ok":{"message":"timer on"}}"#;
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let src = format!(
        r#"(module
  (import "host" "call" (func $call (param i32 i32) (result i32)))
  (import "host" "response" (func $response (param i32)))
  (import "host" "log" (func $log (param i32 i32)))
  (memory (export "memory") 2)
  (data (i32.const 16) "{m}") (data (i32.const 8192) "{start}") (data (i32.const 9216) "{run}") (data (i32.const 10240) "{ok}")
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64) (i64.or (i64.shl (i64.const {ml}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param i32) (result i32) (i32.const 65536))
  (func (export "lcc_handle") (param $ptr i32) (param $len i32) (result i64) (local $n i32)
    (call $log (local.get $ptr) (local.get $len))
    (if (i32.eq (i32.load8_u (i32.add (local.get $ptr) (i32.const 2))) (i32.const 101)) (then
      (local.set $n (call $call (i32.const 9216) (i32.const {rl})))
      (call $response (i32.const 32768))
      (return (i64.or (i64.shl (i64.extend_i32_u (local.get $n)) (i64.const 32)) (i64.const 32768)))))
    (drop (call $call (i32.const 8192) (i32.const {sl})))
    (i64.or (i64.shl (i64.const {ol}) (i64.const 32)) (i64.const 10240))))"#,
        m = esc(&manifest),
        ml = manifest.len(),
        start = esc(&start),
        sl = start.len(),
        run = esc(&run),
        rl = run.len(),
        ok = esc(ok),
        ol = ok.len(),
    );
    wat::parse_str(&src).unwrap()
}

fn program_bg() -> Value {
    json!({"id": "bg", "name": "Background", "macBundleIds": ["org.example.bg"], "windowsExe": "bg.exe", "linuxExe": "bg", "hooks": true})
}

/// A `program.run` wait in a background hook at Quit Anyway ends through its stop: the hook ends (window not spent
/// waiting for the program); the run folder stays with the program until it exits.
#[test]
fn quit_anyway_ends_a_program_run_wait_in_a_background_hook_and_leaves_the_folder_to_the_program() {
    let _guard = crate::cmd::plugins::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = crate::cmd::plugins::tests::turn();
    crate::cmd::plugins::use_in_memory_manager();
    let root = temp_dir("runs");
    crate::cmd::plugins::manager().get_or_insert_with(lcc_plugins::Manager::in_memory).set_runs_root(Some(root.clone()));
    let desktop = std::sync::Arc::new(crate::desktop::Recorder::default());
    let mut s = Session::new();
    s.desktop = desktop.clone();
    s.activity.set_plugin_window(Duration::from_secs(60));
    install(&running_program_module("t.runhook"), json!({"programs": [program_bg()]}));
    s.execute("plugin.run", &json!({"plugin": "t.runhook", "command": "go"})).unwrap();
    answer_requests(&mut s);
    let to = BackgroundTo::of(&s);
    let worker = std::thread::spawn(move || to.deliver("t.runhook", "Runner", &Event::Timer { id: "tick".into() }));
    let until = Instant::now() + Duration::from_secs(30);
    let tmp = loop {
        let started = desktop.requests().into_iter().find_map(|r| match r {
            crate::desktop::Request::StartProgram { tmp, .. } => Some(tmp),
            _ => None,
        });
        if let Some(tmp) = started {
            break tmp;
        }
        assert!(Instant::now() < until && !worker.is_finished(), "the hook starts the program: {}", log_of(&mut s, "t.runhook"));
        std::thread::sleep(Duration::from_millis(5));
    };
    std::thread::sleep(Duration::from_millis(100));
    assert!(!worker.is_finished(), "the hook waits for the program");
    s.activity.cancel_all_for(crate::activity::StopReason::Shutdown);
    let e = finish(&mut s, worker).unwrap_err();
    assert!(e.contains("shutting down"), "the wait ended with the quit: {e}");
    assert!(tmp.exists(), "the run folder stays while the program runs");
    let lines = quit_lines(&mut s, "t.runhook");
    assert!(lines.iter().any(|l| l == "quit: the timer hook (tick) ended within its window"), "{lines:?}");
    desktop.finish_programs();
    let until = Instant::now() + Duration::from_secs(10);
    while tmp.exists() {
        assert!(Instant::now() < until, "the folder goes once the program exits");
        std::thread::sleep(Duration::from_millis(20));
    }
    forget_answered();
    crate::cmd::plugins::manager().get_or_insert_with(lcc_plugins::Manager::in_memory).set_runs_root(None);
    s.execute("plugin.uninstall", &json!({"id": "t.runhook"})).unwrap();
    let _ = std::fs::remove_dir_all(&root);
}
