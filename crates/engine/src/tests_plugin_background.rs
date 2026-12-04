//! Plug-ins' background work end to end: a command starts a watch or a timer, the service
//! ([`crate::plugin_background::Service`]) finds what is due, and the plug-in's hook runs with a row
//! in the activity stack, its catalog requests answered on the session's thread.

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

/// A module that logs each request it gets, then sends `requests` to the host in turn and answers
/// with the last reply.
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

/// A command starts a watch; a file written into the folder reaches the plug-in's `watch` hook
/// once it has settled, and the user's Stop ends the watch. The hook can't start more.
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
    std::fs::write(dir.join("in").join("a.cr3"), b"raw bytes").unwrap();
    std::fs::write(dir.join("in").join("a.xmp"), b"sidecar").unwrap();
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

/// A timer's hook shows a row in the activity stack while it runs, and its catalog requests are
/// answered on the session's thread.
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

/// A ✕ that lands as the plug-in becomes free, before the row loses its ✕, still stops the hook: it never runs, and
/// the plug-in is free for the next one.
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
    let r = to.deliver_now("t.late", &event, &|| stopped.load(std::sync::atomic::Ordering::SeqCst), &|| {
        stopped.store(true, std::sync::atomic::Ordering::SeqCst)
    });
    let err = r.unwrap_err();
    assert!(err.contains(crate::cmd::plugin_programs::HOOK_STOPPED), "{err}");
    let log = log_of(&mut s, "t.late");
    assert!(!log.contains(r#""hook":"timer""#), "the stopped hook never ran: {log}");
    // (the module's `timer.start` is refused inside a hook: the call fails, but it ran)
    let _ = to.deliver_now("t.late", &event, &|| false, &|| {});
    let log = log_of(&mut s, "t.late");
    assert!(log.contains(r#""hook":"timer""#), "the plug-in was left free, and the next hook runs: {log}");
    s.execute("plugin.uninstall", &json!({"id": "t.late"})).unwrap();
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
