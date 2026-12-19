use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::tests_plugin_guard::Installed;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(60);

fn job_module(id: &str, requests: &[&str], reply: &str) -> Vec<u8> {
    spinning_job(id, requests, 0, reply)
}

/// Turns of [`spinning_job`]'s empty loop that take a good second.
const SLOW: u32 = 150_000_000;

/// [`job_module`] that runs `spin` turns of an empty loop before it replies (without looking at host calls).
fn spinning_job(id: &str, requests: &[&str], spin: u32, reply: &str) -> Vec<u8> {
    let manifest =
        format!(r#"{{"id":"{id}","name":"Job Test","version":"1.0.0","requires":["jobs"],"commands":[{{"id":"go","label":"Go Far","job":true}}]}}"#);
    let esc = |s: &str| s.replace('"', "\\\"");
    let data: String = requests.iter().enumerate().map(|(k, r)| format!("(data (i32.const {}) \"{}\")", 8192 + 1024 * k, esc(r))).collect();
    let calls: String =
        requests.iter().enumerate().map(|(k, r)| format!("(drop (call $call (i32.const {}) (i32.const {})))", 8192 + 1024 * k, r.len())).collect();
    let src = format!(
        r#"(module (import "host" "call" (func $call (param i32 i32) (result i32))) (memory (export "memory") 4)
  (data (i32.const 16) "{m}") (data (i32.const 4096) "{r}") {data}
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64) (i64.or (i64.shl (i64.const {ml}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param i32) (result i32) (i32.const 65536))
  (func (export "lcc_handle") (param i32 i32) (result i64) (local $i i32) {calls}
    (block $done (loop $spin (br_if $done (i32.ge_u (local.get $i) (i32.const {spin}))) (local.set $i (i32.add (local.get $i) (i32.const 1))) (br $spin)))
    (i64.or (i64.shl (i64.const {rl}) (i64.const 32)) (i64.const 4096))))"#,
        m = esc(&manifest),
        r = esc(reply),
        ml = manifest.len(),
        rl = reply.len(),
        spin = spin
    );
    wat::parse_str(&src).unwrap()
}

/// The app with plug-in `id` installed; the plug-in goes when the guard does, after the app (bind it as `(_plugin, mut h)`).
fn demo_with(id: &str, module: &[u8]) -> (Installed, Headless) {
    let plugin = Installed::new(id, module);
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.settle(T);
    (plugin, h)
}

fn has(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

fn start(h: &mut Headless, plugin: &str) -> u64 {
    let r = h.request("engine.execute", json!({"command": "plugins.runItem", "params": {"plugin": plugin, "command": "go"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    r["result"]["job"].as_u64().unwrap_or_else(|| panic!("the menu item returns at once with the job's id: {r}"))
}

fn until(h: &mut Headless, what: &str, mut f: impl FnMut(&mut Headless) -> bool) {
    let t = Instant::now();
    while !f(h) {
        assert!(t.elapsed() < Duration::from_secs(20), "{what}: not within 20 s");
        std::thread::sleep(Duration::from_millis(20));
        h.step();
    }
}

fn row(h: &mut Headless, id: u64) -> Option<Value> {
    let inspect = h.request("ui.inspect", json!({}), T);
    inspect["result"]["activity"].as_array()?.iter().find(|t| t["id"] == id).cloned()
}

#[test]
fn a_job_shows_its_progress_and_its_cross_stops_it() {
    let (_plugin, mut h) = demo_with(
        "test.uijob",
        &job_module(
            "test.uijob",
            &[r#"{"method":"job.progress","params":{"done":1,"total":3}}"#, r#"{"method":"job.detail","params":{"text":"a.jpg"}}"#],
            r#"{"ok":{"continue":1}}"#,
        ),
    );
    let id = start(&mut h, "test.uijob");
    until(&mut h, "the row with its progress", |h| row(h, id).is_some_and(|r| r["detail"] == "a.jpg"));
    let r = row(&mut h, id).unwrap();
    assert_eq!(r["label"], "Go Far (Job Test)", "{r}");
    assert_eq!((r["done"].as_u64(), r["total"].as_u64()), (Some(1), Some(3)), "{r}");

    let cross = format!("activity:cancel:{id}");
    until(&mut h, "the row's ✕", |h| has(h, &cross));
    assert_eq!(h.request("ui.clickWidget", json!({"id": cross}), T)["ok"], true);
    until(&mut h, "the row gone", |h| !h.app.session.activity.list().iter().any(|t| t.id == id));
    let log = h.app.session.execute("plugin.log", &json!({"id": "test.uijob"})).unwrap();
    assert!(log.as_array().unwrap().iter().any(|l| l["text"] == "command cancelled"), "{log}");
    assert!(h.app.ui.toast().is_none_or(|t| !t.text.contains("failed")), "a stop isn't a failure: {:?}", h.app.ui.toast().map(|t| &t.text));
}

#[test]
fn a_job_ends_with_its_message_or_its_error() {
    {
        // (a plug-in at a time: the guard holds the plug-in tests' turn)
        let (_plugin, mut h) = demo_with("test.uidone", &job_module("test.uidone", &[], r#"{"ok":{"message":"Sent 3 photos"}}"#));
        let id = start(&mut h, "test.uidone");
        until(&mut h, "the message", |h| h.app.ui.toasts.iter().any(|t| t.text == "Sent 3 photos"));
        assert!(!h.app.session.activity.list().iter().any(|t| t.id == id), "its row is gone");
    }

    let (_plugin, mut h) = demo_with("test.uifail", &job_module("test.uifail", &[], r#"{"error":"the server said no"}"#));
    start(&mut h, "test.uifail");
    until(&mut h, "the error", |h| h.app.ui.toasts.iter().any(|t| t.text.contains("Go Far") && t.text.contains("the server said no")));
}

#[test]
fn quit_asks_while_a_job_runs_and_quit_anyway_stops_it() {
    let (_plugin, mut h) = demo_with(
        "test.uiquit",
        &job_module("test.uiquit", &[r#"{"method":"job.progress","params":{"done":1,"total":0}}"#], r#"{"ok":{"continue":1}}"#),
    );
    let id = start(&mut h, "test.uiquit");
    until(&mut h, "the job's row", |h| row(h, id).is_some());
    assert!(!crate::panels::notices::may_close(&mut h.app), "Quit asks while a job runs");
    match &h.app.quit_prompt {
        Some(crate::QuitPrompt::Tasks(text)) => {
            assert!(text.contains("Go Far (Job Test)"), "the prompt names the job and its plug-in: {text:?}");
            assert!(text.contains("shutting down") && text.contains("few seconds"), "and says what quitting does to it: {text:?}");
        }
        other => panic!("Quit asks about the running job: {other:?}"),
    }
    h.step();
    let anyway = "button:quitAnyway";
    until(&mut h, "Quit Anyway", |h| has(h, anyway));
    assert_eq!(h.request("ui.clickWidget", json!({"id": anyway}), T)["ok"], true);
    until(&mut h, "the job stopped", |h| !h.app.session.activity.list().iter().any(|t| t.id == id));
    let log = h.app.session.execute("plugin.log", &json!({"id": "test.uiquit"})).unwrap();
    assert!(log.as_array().unwrap().iter().any(|l| l["text"] == "command cancelled"), "{log}");
    assert!(log.as_array().unwrap().iter().any(|l| l["text"] == "quit: job \"Go Far\" stopped within its window"), "{log}");
}

fn quit_text(h: &Headless) -> String {
    match &h.app.quit_prompt {
        Some(crate::QuitPrompt::Tasks(text)) => text.clone(),
        other => panic!("the quit prompt about tasks is open: {other:?}"),
    }
}

#[test]
fn a_job_that_ends_while_quit_asks_leaves_the_prompt_and_quit_still_quits() {
    let (_plugin, mut h) = demo_with("test.uiends", &spinning_job("test.uiends", &[], SLOW, r#"{"ok":{"message":"Finished on its own"}}"#));
    // whatever else the demo was doing has settled, so the prompt is about the job alone
    until(&mut h, "no other task", |h| h.app.session.activity.list().is_empty());
    let id = start(&mut h, "test.uiends");
    assert!(!crate::panels::notices::may_close(&mut h.app), "Quit asks while a job runs");
    h.step();
    assert!(quit_text(&h).contains("Go Far"), "{}", quit_text(&h));
    until(&mut h, "the job's normal end", |h| h.app.ui.toasts.iter().any(|t| t.text == "Finished on its own"));
    assert!(!h.app.session.activity.list().iter().any(|t| t.id == id));
    h.step();
    assert_eq!(quit_text(&h), "The tasks have finished. Quit now?", "the prompt follows the work still running");
    let log = h.app.session.execute("plugin.log", &json!({"id": "test.uiends"})).unwrap();
    assert!(!log.as_array().unwrap().iter().any(|l| l["text"].as_str().is_some_and(|t| t.starts_with("quit:"))), "it ended normally: {log}");
    assert_eq!(h.request("ui.clickWidget", json!({"id": "button:quitAnyway"}), T)["ok"], true);
    until(&mut h, "the app to quit", |h| h.quit_requested() || h.app.ui.quit);
}

#[test]
fn quit_anyway_stops_waiting_for_a_job_past_its_window() {
    let (_plugin, mut h) = demo_with("test.uilate", &spinning_job("test.uilate", &[], SLOW, r#"{"ok":{"message":"Too late"}}"#));
    h.app.session.activity.set_plugin_window(Duration::from_millis(50));
    let id = start(&mut h, "test.uilate");
    assert!(!crate::panels::notices::may_close(&mut h.app));
    h.step();
    assert_eq!(h.request("ui.clickWidget", json!({"id": "button:quitAnyway"}), T)["ok"], true);
    until(&mut h, "the app to quit", |h| h.quit_requested() || h.app.ui.quit);
    assert!(
        h.app.session.activity.list().iter().any(|t| t.id == id),
        "the app quit while the job still ran: past its window, and before the app's own timer"
    );
    let log = h.app.session.execute("plugin.log", &json!({"id": "test.uilate"})).unwrap();
    assert!(log.as_array().unwrap().iter().any(|l| l["text"].as_str().is_some_and(|t| t.contains("didn't reply within"))), "{log}");
    // (the job ends on its own; the plug-in is free again before the next test)
    until(&mut h, "the job's end", |h| !h.app.session.activity.list().iter().any(|t| t.id == id));
}

/// Quit prompt: names a plug-in's queued work once however many items; says queued work is lost; counts a running
/// background hook (no ✕) with the plug-ins Quit tells, not with unstoppable tasks; work ending while it asks leaves
/// the list at once.
#[test]
fn quit_names_queued_work_once_and_a_running_background_hook_with_the_plugins() {
    use lcc_engine::activity::{Activity, Cancel};
    let a = Activity::default();
    let item = || {
        let g = a.start_batch("pluginJob", "{command} ({plugin})", Cancel::Yes);
        g.name("command", "Spin");
        g.name("plugin", "Spawn Test");
        g.name("queued", "Spawn Test");
        g
    };
    let (first, second) = (item(), item());
    let hook = a.start("pluginBackground", "Running a timer ({plugin})", Cancel::Yes);
    hook.name("plugin", "Ticker");
    hook.stop_only_for_quit();
    let text = crate::panels::notices::tasks_question(&a).unwrap_or_default();
    assert!(text.contains("2 plug-ins are still working: queued work of Spawn Test, Running a timer (Ticker)."), "{text}");
    assert_eq!(text.matches("Spawn Test").count(), 1, "the queue is named once: {text}");
    assert!(text.contains("Queued work that hasn't started yet is lost."), "{text}");
    assert!(!text.contains("can't be stopped"), "the running hook is told of the quit: {text}");
    drop(hook);
    let text = crate::panels::notices::tasks_question(&a).unwrap_or_default();
    assert!(text.starts_with("1 plug-in is still working: queued work of Spawn Test."), "the ended hook left the list: {text}");
    drop(second);
    let text = crate::panels::notices::tasks_question(&a).unwrap_or_default();
    assert!(text.contains("queued work of Spawn Test"), "{text}");
    assert!(!text.contains("hasn't started yet"), "with only the running item left, nothing queued is lost: {text}");
    drop(first);
    assert_eq!(crate::panels::notices::tasks_question(&a), None, "nothing left to ask about");
}

/// Opens the Plug-in Manager window and drops `path` on it.
fn drop_on_manager(h: &mut Headless, path: &str) {
    assert_eq!(h.request("engine.execute", json!({"command": "plugins.manager", "params": {"open": true}}), T)["ok"], true);
    h.step();
    let ctx = crate::panels::plugins::app_context(&h.app);
    assert!(crate::panels::plugins::take_drop(&mut h.app, &ctx, &[path.to_string()]), "the open window takes a dropped module");
    h.step();
}

#[test]
fn a_module_that_wont_install_stays_on_screen_until_dismissed() {
    let (_plugin, mut h) = demo_with("test.uidrop", &job_module("test.uidrop", &[], r#"{"ok":{}}"#));
    drop_on_manager(&mut h, "/no/such/folder/plug-in.wasm");
    for _ in 0..30 {
        h.step();
    }
    let kept = h.app.ui.toasts.iter().find(|t| matches!(t.kind, crate::ToastKind::Sticky)).cloned();
    let kept = kept.unwrap_or_else(|| panic!("no plug-in to log to: the failure is a message that waits for the user: {:?}", h.app.ui.toasts));
    let log = h.app.session.execute("plugin.log", &json!({"id": "test.uidrop"})).unwrap();
    assert!(log.as_array().unwrap().iter().all(|l| l["text"] != kept.text.as_str()), "it isn't in an unrelated plug-in's log: {log}");
    h.app.ui.dismiss_toast(kept.key.as_deref().unwrap());
    h.step();
    assert!(h.app.ui.toasts.is_empty(), "dismissed, it goes: {:?}", h.app.ui.toasts);
}

#[test]
fn an_already_installed_module_is_noted_in_the_plug_ins_log_not_shown_over_the_window() {
    let module = job_module("test.uisame", &[], r#"{"ok":{}}"#);
    let (_plugin, mut h) = demo_with("test.uisame", &module);
    let dir = std::env::temp_dir().join(format!("lcc-uisame-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("same.wasm");
    std::fs::write(&file, &module).unwrap();
    drop_on_manager(&mut h, file.to_str().unwrap());
    let _ = std::fs::remove_dir_all(&dir);
    let log = h.app.session.execute("plugin.log", &json!({"id": "test.uisame"})).unwrap();
    let line = log.as_array().unwrap().iter().find(|l| l["text"].as_str().is_some_and(|t| t.contains("is already installed")));
    assert!(line.is_some_and(|l| l["source"] == "host"), "the plug-in's log has it, from the host: {log}");
    assert!(h.app.ui.toasts.is_empty(), "nothing left on screen to dismiss: {:?}", h.app.ui.toasts);
}

/// A plug-in whose one command (`go`, not a job) gets `reply` to every call; `prepare`: it is asked first.
fn command_module(id: &str, prepare: bool, reply: &str) -> Vec<u8> {
    let manifest = format!(r#"{{"id":"{id}","name":"Command Test","version":"1.0.0","commands":[{{"id":"go","label":"Go","prepare":{prepare}}}]}}"#);
    let esc = |s: &str| s.replace('"', "\\\"");
    let src = format!(
        r#"(module (memory (export "memory") 4)
  (data (i32.const 16) "{m}") (data (i32.const 4096) "{r}")
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64) (i64.or (i64.shl (i64.const {ml}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param i32) (result i32) (i32.const 65536))
  (func (export "lcc_handle") (param i32 i32) (result i64) (i64.or (i64.shl (i64.const {rl}) (i64.const 32)) (i64.const 4096))))"#,
        m = esc(&manifest),
        r = esc(reply),
        ml = manifest.len(),
        rl = reply.len()
    );
    wat::parse_str(&src).unwrap()
}

/// Select `n` photos the catalog has.
fn select_many(h: &mut Headless, n: usize) {
    let ids: Vec<lcc_catalog::PhotoId> = (0..n)
        .map(|i| {
            let id = h.app.session.catalog.alloc_photo_id();
            let source = lcc_catalog::Source::File { path: format!("no/such/{i}.jpg") };
            let photo = lcc_catalog::Photo::new(id, source, "p.jpg", "JPEG", 6, 4, "2026-10-09T00:00:00");
            h.app.session.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
            id
        })
        .collect();
    h.app.session.selection.ids = ids;
}

fn said(h: &Headless, what: &str) -> bool {
    h.app.ui.toasts.iter().any(|t| t.text.contains("selected photos; 2 were not") && t.text.contains(what))
}

fn run(h: &mut Headless, command: &str, plugin: &str) -> Value {
    let r = h.request("engine.execute", json!({"command": command, "params": {"plugin": plugin, "command": "go"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    r["result"].clone()
}

/// A command on more photos than a plug-in is given says how many were left out: a job, a message from the prepare
/// step (nothing runs, and the message may rest on part of the selection), and an answer that is no object.
#[test]
fn a_command_on_a_very_large_selection_says_what_was_left_out() {
    let many = lcc_engine::cmd::plugins::MAX_BATCH + 2;

    // (each part has its own plug-in, and the plug-in guard of the one before must be gone when the next is made: a guard
    // held to the end of the test, shadowed or not, waits for itself)
    {
        let (_plugin, mut h) = demo_with("test.many", &job_module("test.many", &[], r#"{"ok":{}}"#));
        select_many(&mut h, many);
        assert_eq!(run(&mut h, "plugins.runItem", "test.many")["selectionLeftOut"], 2);
        until(&mut h, "the job's note", |h| said(h, ""));
    }

    {
        let (_plugin, mut h) = demo_with("test.asks", &command_module("test.asks", true, r#"{"ok":{"message":"Nothing to do"}}"#));
        select_many(&mut h, many);
        assert_eq!(run(&mut h, "plugin.prepare", "test.asks")["selectionLeftOut"], 2);
        let r = run(&mut h, "plugin.run", "test.asks");
        assert!(r["ran"] == false && r["selectionLeftOut"] == 2, "{r}");
        assert_eq!(run(&mut h, "plugins.runItem", "test.asks")["selectionLeftOut"], 2);
        until(&mut h, "the note with the message", |h| said(h, "Nothing to do"));
    }

    {
        let (_plugin, mut h) = demo_with("test.text", &command_module("test.text", false, r#"{"ok":"All done"}"#));
        assert_eq!(run(&mut h, "plugin.run", "test.text"), "All done", "nothing left out, nothing added");
        select_many(&mut h, many);
        let r = run(&mut h, "plugin.run", "test.text");
        assert!(r["result"] == "All done" && r["selectionLeftOut"] == 2, "{r}");
        run(&mut h, "plugins.runItem", "test.text");
        until(&mut h, "the note with the answer", |h| said(h, "All done"));
    }
}
