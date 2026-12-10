//! Plug-in permissions in the UI: the install dialog only lists what a plug-in may ask for, a
//! command the user starts asks for a permission it needs (Allow runs it again, Deny is
//! remembered), and only the user's own clicks allow: the control channel's are ignored, and say
//! so.

use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};

use lcc_ui_egui::headless::Headless;
use lcc_ui_egui::{LccApp, Services};

const T: Duration = Duration::from_secs(20);

fn turn() -> MutexGuard<'static, ()> {
    static TURN: Mutex<()> = Mutex::new(());
    TURN.lock().unwrap_or_else(PoisonError::into_inner)
}

fn app() -> Headless {
    // install into memory, never into the real user's settings folder
    lcc_engine::cmd::plugins::use_in_memory_manager();
    let services = Services { png: None, ..Default::default() };
    lcc_engine::scene_disk::use_build_dir();
    let app = LccApp::new(lcc_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    h.step();
    h
}

fn exec(h: &mut Headless, command: &str, params: Value) -> Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    for _ in 0..4 {
        h.step();
    }
    r["result"].clone()
}

/// A click through the control channel (`ui.clickWidget`): an agent's or a script's.
fn agent_click(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "ui.clickWidget {id}: {r}");
    h.settle(T);
}

fn has_widget(h: &mut Headless, id: &str) -> bool {
    let w = h.request("ui.widgets", json!({}), T);
    w["result"].as_array().into_iter().flatten().any(|x| x["id"] == id)
}

/// How long the permission prompt is up before Allow takes a press (`ALLOW_AFTER` in
/// `panels/plugins.rs`), in seconds. The held-press case relies on it plus a few frames staying
/// under egui's `max_click_duration` (0.8 s): past that, egui drops the long press as a click by
/// itself, and the case would pass for the wrong reason.
const ALLOW_AFTER: f64 = 0.5;

/// Runs frames until the permission prompt's Allow takes a press: [`ALLOW_AFTER`] from now, so
/// from any moment the prompt came up.
fn wait_for_allow(h: &mut Headless) {
    let until = h.time() + ALLOW_AFTER + 0.05;
    assert!(h.step_until(T, |h| h.time() >= until), "time runs on");
}

fn on_screen(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

fn painted(h: &Headless, text: &str) -> bool {
    h.painted_text().iter().any(|t| t.contains(text))
}

fn state(h: &mut Headless, id: &str, group: &str) -> Value {
    let list = exec(h, "plugin.list", json!({}));
    let p = list["plugins"].as_array().unwrap().iter().find(|p| p["id"] == id).cloned().unwrap_or(Value::Null);
    p["requests"].as_array().into_iter().flatten().find(|r| r["group"] == group).cloned().unwrap_or(Value::Null)
}

fn folder(name: &str) -> lcc_testkit::TempDir {
    let dir = lcc_testkit::TempDir::new(&format!("plugin-permissions-ui-{name}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A plug-in `id` asking for `catalog` and `metadataWrite` whose command `go` sends `request`
/// and returns the reply, written to `dir/<id>.wasm`.
fn module_file(dir: &Path, id: &str, request: &str) -> String {
    let manifest = json!({"id": id, "name": "Asker", "version": "1.0.0", "permissions": {"catalog": true, "metadataWrite": true},
        "commands": [{"id": "go", "label": "Go"}]})
    .to_string();
    write_module(dir, id, &manifest, request)
}

/// A plug-in `id` with `manifest`, whose command `go` sends `request` (as [`module_file`]).
fn write_module(dir: &Path, id: &str, manifest: &str, request: &str) -> String {
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let src = format!(
        r#"(module
  (import "host" "call" (func $call (param i32 i32) (result i32)))
  (import "host" "response" (func $response (param i32)))
  (memory (export "memory") 2)
  (data (i32.const 16) "{m}") (data (i32.const 8192) "{r}")
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64) (i64.or (i64.shl (i64.const {ml}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param i32) (result i32) (i32.const 65536))
  (func (export "lcc_handle") (param i32 i32) (result i64) (local $n i32)
    (local.set $n (call $call (i32.const 8192) (i32.const {rl})))
    (call $response (i32.const 16384))
    (i64.or (i64.shl (i64.extend_i32_u (local.get $n)) (i64.const 32)) (i64.const 16384))))"#,
        m = esc(manifest),
        r = esc(request),
        ml = manifest.len(),
        rl = request.len()
    );
    let path = dir.join(format!("{id}.wasm"));
    std::fs::write(&path, wat::parse_str(&src).unwrap()).unwrap();
    path.display().to_string()
}

/// A plug-in `id` asking for `catalog` whose command `go` has a prepare step that makes a catalog
/// call and answers with the reply, written to `dir/<id>.wasm`. Refused, the reply is an error; let
/// through, it is a catalog answer that is no prepare answer, which the host logs and shows.
fn prepare_module_file(dir: &Path, id: &str) -> String {
    let manifest = json!({"id": id, "name": "Preparer", "version": "1.0.0", "permissions": {"catalog": true},
        "commands": [{"id": "go", "label": "Go", "prepare": true}]})
    .to_string();
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let request = r#"{"method":"catalog.stats","params":{}}"#;
    let src = format!(
        r#"(module
  (import "host" "call" (func $call (param i32 i32) (result i32)))
  (import "host" "response" (func $response (param i32)))
  (memory (export "memory") 2)
  (data (i32.const 16) "{m}") (data (i32.const 8192) "{r}")
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64) (i64.or (i64.shl (i64.const {ml}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param i32) (result i32) (i32.const 65536))
  (func (export "lcc_handle") (param i32 i32) (result i64) (local $n i32)
    (local.set $n (call $call (i32.const 8192) (i32.const {rl})))
    (call $response (i32.const 16384))
    (i64.or (i64.shl (i64.extend_i32_u (local.get $n)) (i64.const 32)) (i64.const 16384))))"#,
        m = esc(&manifest),
        r = esc(request),
        ml = manifest.len(),
        rl = request.len()
    );
    let path = dir.join(format!("{id}.wasm"));
    std::fs::write(&path, wat::parse_str(&src).unwrap()).unwrap();
    path.display().to_string()
}

/// AC-4: the install dialog lists what the plug-in may ask for, with nothing to tick, and a fresh
/// install has nothing granted.
#[test]
fn the_install_dialog_only_lists_the_permissions() {
    let _turn = turn();
    let dir = folder("install");
    let id = "test.perm.install";
    let path = module_file(&dir, id, r#"{"method":"catalog.stats","params":{}}"#);
    let mut h = app();
    h.view.ctx.enable_accesskit();
    exec(&mut h, "plugins.install", json!({"path": path}));
    assert!(has_widget(&mut h, "button:pluginInstall"), "the dialog opened");
    assert!(
        painted(&h, "It may ask for these permissions") && painted(&h, "Read the catalog") && painted(&h, "Write photo metadata"),
        "{:?}",
        h.painted_text()
    );
    // the old dialog ticked each permission; plain egui checkboxes carry no widget id, so look at
    // what a screen reader sees
    assert!(!painted(&h, "Tick the ones you allow"), "the old prompt is gone: {:?}", h.painted_text());
    let update = h.view.access.as_ref().expect("the access tree is on");
    // (the app has checkboxes of its own, "Auto Sync" among them: only a permission's matters)
    let ticks: Vec<_> = update
        .nodes
        .iter()
        .filter(|(_, n)| n.role() == egui::accesskit::Role::CheckBox)
        .filter_map(|(_, n)| n.label())
        .filter(|l| l.contains("Read the catalog") || l.contains("Write photo metadata"))
        .collect();
    assert!(ticks.is_empty(), "nothing to tick: {ticks:?}");
    assert!(h.click_as_user("button:pluginInstall"), "Install on screen");
    assert_eq!(state(&mut h, id, "catalog")["state"], "never", "a fresh install has nothing granted");
    assert_eq!(state(&mut h, id, "metadataWrite")["state"], "never");
    exec(&mut h, "plugin.uninstall", json!({"id": id}));
    let _ = std::fs::remove_dir_all(&dir);
}

/// AC-3: on the Permissions tab an agent's click on Allow changes nothing and says why; the
/// user's allows; an agent's Forbidden takes it back.
#[test]
fn only_the_users_click_allows_on_the_permissions_tab() {
    let _turn = turn();
    let dir = folder("tab");
    let id = "test.perm.tab";
    let path = module_file(&dir, id, r#"{"method":"catalog.stats","params":{}}"#);
    let mut h = app();
    exec(&mut h, "plugin.install", json!({"path": path}));
    exec(&mut h, "plugins.page", json!({"id": id, "tab": "permissions"}));
    assert!(painted(&h, "Allowed") && painted(&h, "Forbidden"), "the row leads with the pair: {:?}", h.painted_text());
    assert!(!painted(&h, "not asked yet"), "a row with nothing decided shows no state text: {:?}", h.painted_text());
    let allow = format!("pluginAllow:{id}:0");
    agent_click(&mut h, &allow);
    assert_eq!(state(&mut h, id, "catalog")["state"], "never", "an agent's click allows nothing");
    let notes = exec(&mut h, "plugin.log", json!({"id": id}));
    let says_why = notes
        .as_array()
        .unwrap()
        .iter()
        .any(|l| l["source"] == "host" && l["text"].as_str().is_some_and(|t| t.contains("Only you can allow a permission")));
    assert!(says_why, "the plug-in's log says why: {notes}");
    assert!(h.click_as_user(&allow));
    assert_eq!(state(&mut h, id, "catalog")["state"], "allowed", "the user's click allows");
    agent_click(&mut h, &format!("pluginRevoke:{id}:0"));
    assert_eq!(state(&mut h, id, "catalog")["state"], "denied", "an agent's Forbidden takes the allow back and records the no");
    exec(&mut h, "plugins.manager", json!({"open": false}));
    exec(&mut h, "plugin.uninstall", json!({"id": id}));
    let _ = std::fs::remove_dir_all(&dir);
}

/// AC-2, AC-3, AC-5: the pair is a toggle. Forbidden records the user's no (`plugin.list` says denied,
/// with the date), on an undecided permission or on an allowed one (which is taken back first); the
/// user's Allowed then allows it. An agent's Forbidden can say no but never yes.
#[test]
fn forbidden_records_a_no_and_allowed_takes_it_back() {
    let _turn = turn();
    let dir = folder("toggle");
    let id = "test.perm.toggle";
    let path = module_file(&dir, id, r#"{"method":"catalog.stats","params":{}}"#);
    let mut h = app();
    exec(&mut h, "plugin.install", json!({"path": path}));
    exec(&mut h, "plugins.page", json!({"id": id, "tab": "permissions"}));
    let forbid = format!("pluginRevoke:{id}:0");
    agent_click(&mut h, &forbid);
    let s = state(&mut h, id, "catalog");
    assert_eq!(s["state"], "denied", "Forbidden on an undecided permission records the no: {s}");
    assert!(painted(&h, "denied on"), "the row shows the date: {:?}", h.painted_text());
    assert!(h.click_as_user(&format!("pluginAllow:{id}:0")), "Allowed on screen");
    assert_eq!(state(&mut h, id, "catalog")["state"], "allowed", "the user's Allowed allows");
    agent_click(&mut h, &forbid);
    assert_eq!(state(&mut h, id, "catalog")["state"], "denied", "Forbidden on an allowed permission takes it back and records the no");
    exec(&mut h, "plugins.manager", json!({"open": false}));
    exec(&mut h, "plugin.uninstall", json!({"id": id}));
    let _ = std::fs::remove_dir_all(&dir);
}

/// AC-4: a permission that can't be granted (a folder holding the app's settings) shows both sides
/// off, with the reason after its name, and neither a click of the user's nor an agent's grants it.
#[test]
fn a_refused_permission_shows_both_sides_off() {
    let _turn = turn();
    let dir = folder("refused");
    let id = "test.perm.refused";
    let settings = dir.join("settings");
    std::fs::create_dir_all(&settings).unwrap();
    // restores the protected folders even if an assert below fails
    struct Unprotect;
    impl Drop for Unprotect {
        fn drop(&mut self) {
            lcc_engine::cmd::plugins::manager().as_mut().unwrap().set_protected(Vec::new());
        }
    }
    let manifest = json!({"id": id, "name": "Refused", "version": "1.0.0",
        "permissions": {"fs": [{"path": settings.display().to_string(), "write": false}]}, "commands": [{"id": "go", "label": "Go"}]})
    .to_string();
    let path = write_module(&dir, id, &manifest, r#"{"method":"catalog.stats","params":{}}"#);
    // (after app(), which makes the in-memory manager this test uses)
    let mut h = app();
    lcc_engine::cmd::plugins::manager().as_mut().unwrap().set_protected(vec![settings.clone()]);
    let _unprotect = Unprotect;
    h.view.ctx.enable_accesskit();
    exec(&mut h, "plugin.install", json!({"path": path}));
    exec(&mut h, "plugins.page", json!({"id": id, "tab": "permissions"}));
    let reason = state(&mut h, id, "fs")["reason"].as_str().unwrap_or("").to_string();
    assert!(!reason.is_empty(), "the refusal says why");
    assert!(painted(&h, &reason), "the reason is shown after the label: {:?}", h.painted_text());
    // both sides are off: a screen reader sees them disabled
    let tree = h.view.access.as_ref().expect("the access tree is on");
    let sides: Vec<_> = tree
        .nodes
        .iter()
        .filter(|(_, n)| n.role() == egui::accesskit::Role::Button)
        .filter_map(|(_, n)| n.label().map(|l| (l.to_string(), n.is_disabled())))
        .filter(|(l, _)| l == "Allowed" || l == "Forbidden")
        .collect();
    assert_eq!(sides.len(), 2, "both sides are shown: {sides:?}");
    assert!(sides.iter().all(|(_, off)| *off), "both sides are off: {sides:?}");
    assert_eq!(state(&mut h, id, "fs")["state"], "refused");
    agent_click(&mut h, &format!("pluginAllow:{id}:0"));
    assert!(h.click_as_user(&format!("pluginAllow:{id}:0")), "the disabled Allowed is on screen");
    assert_eq!(state(&mut h, id, "fs")["state"], "refused", "a refused permission can't be allowed");
    // the engine refuses the grant itself too, whatever the button does
    let r = h.request(
        "engine.execute",
        json!({"command": "plugin.grant", "params": {"id": id, "grant": {"fs": [{"path": settings.display().to_string(), "write": false}]}}}),
        T,
    );
    assert_ne!(r["ok"], true, "a grant of a refused folder is refused: {r}");
    assert_eq!(state(&mut h, id, "fs")["state"], "refused");
    exec(&mut h, "plugins.manager", json!({"open": false}));
    exec(&mut h, "plugin.uninstall", json!({"id": id}));
    let _ = std::fs::remove_dir_all(&dir);
}

/// AC-6, AC-7: a command the user starts that needs a permission they were never asked about
/// shows a prompt; an agent's Allow is ignored, the user's grants it and runs the command again.
/// Deny is remembered: the tab shows the date, and the next run asks nothing.
#[test]
fn a_command_asks_for_what_it_needs_and_remembers_a_no() {
    let _turn = turn();
    let dir = folder("ask");
    let id = "test.perm.ask";
    let mut h = app();
    let photo = h.app.session.visible_cloned()[0].0;
    let request = json!({"method": "metadata.setStandard", "params": {"ids": [photo.to_string()], "title": "Asked for"}}).to_string();
    let path = module_file(&dir, id, &request);
    exec(&mut h, "plugin.install", json!({"path": path}));
    let run = |h: &mut Headless| {
        let _ = h.request("engine.execute", json!({"command": "plugins.runItem", "params": {"plugin": id, "command": "go"}}), T);
        h.settle(T);
    };
    run(&mut h);
    assert!(has_widget(&mut h, "button:pluginAskAllow"), "the prompt is up");
    assert!(painted(&h, "Asker asks to: Write photo metadata"), "it names the plug-in and the permission: {:?}", h.painted_text());
    // (once Allow takes a press, so it's the agent's click that is refused, not an early one)
    wait_for_allow(&mut h);
    agent_click(&mut h, "button:pluginAskAllow");
    assert!(has_widget(&mut h, "button:pluginAskAllow"), "an agent's Allow leaves the prompt up");
    assert_eq!(state(&mut h, id, "metadataWrite")["state"], "never", "and allows nothing");
    assert!(h.click_as_user("button:pluginAskAllow"));
    assert!(!has_widget(&mut h, "button:pluginAskAllow"), "answered");
    assert_eq!(state(&mut h, id, "metadataWrite")["state"], "allowed");
    let meta = exec(&mut h, "photo.inspect", json!({"id": photo}));
    assert_eq!(meta["meta"]["title"], "Asked for", "Allow ran the command again");
    // revoked, it asks again; Deny is remembered
    exec(&mut h, "plugin.revoke", json!({"id": id, "group": "metadataWrite"}));
    run(&mut h);
    assert!(has_widget(&mut h, "button:pluginAskDeny"), "asked again after a revoke");
    agent_click(&mut h, "button:pluginAskDeny");
    assert!(!has_widget(&mut h, "button:pluginAskDeny"), "answered");
    let denied = state(&mut h, id, "metadataWrite");
    assert_eq!(denied["state"], "denied", "{denied}");
    exec(&mut h, "plugins.page", json!({"id": id, "tab": "permissions"}));
    assert!(painted(&h, "denied on"), "the tab shows the date: {:?}", h.painted_text());
    assert!(has_widget(&mut h, &format!("pluginAllow:{id}:1")), "with Allow");
    exec(&mut h, "plugins.manager", json!({"open": false}));
    run(&mut h);
    assert!(!has_widget(&mut h, "button:pluginAskAllow"), "a denied permission isn't asked again");
    exec(&mut h, "plugin.uninstall", json!({"id": id}));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A prepare step the user started (a command with `prepare`) leaves the same prompt; an agent's
/// Allow does nothing, the user's grants it and starts the command again, which now gets through.
#[test]
fn a_prepare_step_asks_and_allow_starts_the_command_again() {
    let _turn = turn();
    let dir = folder("prepare");
    let id = "test.perm.prepare";
    let path = prepare_module_file(&dir, id);
    let mut h = app();
    exec(&mut h, "plugin.install", json!({"path": path}));
    let _ = h.request("engine.execute", json!({"command": "plugins.runItem", "params": {"plugin": id, "command": "go"}}), T);
    h.settle(T);
    assert!(has_widget(&mut h, "button:pluginAskAllow"), "the prepare step left a prompt");
    assert!(painted(&h, "Preparer asks to: Read the catalog"), "it names the plug-in and the permission: {:?}", h.painted_text());
    let log = |h: &mut Headless| -> Vec<String> {
        exec(h, "plugin.log", json!({"id": id})).as_array().unwrap().iter().filter_map(|l| l["text"].as_str().map(str::to_string)).collect()
    };
    assert!(log(&mut h).last().is_some_and(|l| l.contains("permission `catalog` not granted")), "the prepare step was refused: {:?}", log(&mut h));
    // (once Allow takes a press, so it's the agent's click that is refused, not an early one)
    wait_for_allow(&mut h);
    agent_click(&mut h, "button:pluginAskAllow");
    assert!(has_widget(&mut h, "button:pluginAskAllow"), "an agent's Allow leaves the prompt up");
    assert_eq!(state(&mut h, id, "catalog")["state"], "never");
    assert!(h.click_as_user("button:pluginAskAllow"));
    assert!(!has_widget(&mut h, "button:pluginAskAllow"), "answered, and not asked again");
    assert_eq!(state(&mut h, id, "catalog")["state"], "allowed");
    // Allow started the command again: its prepare step ran with the permission and got as far as an answer
    let after = log(&mut h);
    let granted = after.iter().position(|l| l == "allowed catalog").expect("the grant is logged");
    assert!(after[granted..].iter().any(|l| l.contains("the answer must be")), "the prepare step ran again: {after:?}");
    exec(&mut h, "plugin.uninstall", json!({"id": id}));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A plug-in `id` asking for `catalog` whose command `go` reads the catalog: installed, and the
/// command started as from its menu item; returns once its prompt is on screen (not settled), with
/// the time it came up.
fn prompt_for(h: &mut Headless, dir: &Path, id: &str) -> f64 {
    let path = module_file(dir, id, r#"{"method":"catalog.stats","params":{}}"#);
    exec(h, "plugin.install", json!({"path": path}));
    let _ = h.request("engine.execute", json!({"command": "plugins.runItem", "params": {"plugin": id, "command": "go"}}), T);
    assert!(h.step_until(T, |h| on_screen(h, "button:pluginAskAllow")), "the prompt is up");
    h.time()
}

/// Allow takes no press in the prompt's first half second: a click already on its way as the
/// prompt appears allows nothing and isn't kept for later, nor is a press made then and released
/// after; a click once it has been up that long allows. Deny is never held back.
#[test]
fn allow_takes_no_press_in_the_prompts_first_half_second() {
    let _turn = turn();
    let dir = folder("arming");
    let mut h = app();
    // Deny answers as the prompt appears
    let no = "test.perm.no";
    let shown = prompt_for(&mut h, &dir, no);
    assert!(h.press_as_user("button:pluginAskDeny", true) && h.press_as_user("button:pluginAskDeny", false));
    assert!(h.time() - shown < ALLOW_AFTER, "clicked {:.3} s after the prompt came up", h.time() - shown);
    h.settle(T);
    assert!(!has_widget(&mut h, "button:pluginAskDeny"), "Deny answers at once");
    assert_eq!(state(&mut h, no, "catalog")["state"], "denied");
    // a click on Allow as the prompt appears
    let early = "test.perm.early";
    let shown = prompt_for(&mut h, &dir, early);
    assert!(h.press_as_user("button:pluginAskAllow", true) && h.press_as_user("button:pluginAskAllow", false));
    assert!(h.time() - shown < ALLOW_AFTER, "clicked {:.3} s after the prompt came up", h.time() - shown);
    wait_for_allow(&mut h);
    h.settle(T);
    assert!(has_widget(&mut h, "button:pluginAskAllow"), "the early click leaves the prompt up");
    assert_eq!(state(&mut h, early, "catalog")["state"], "never", "and allows nothing, now or later");
    assert!(h.click_as_user("button:pluginAskAllow"));
    assert!(!has_widget(&mut h, "button:pluginAskAllow"), "a click once it's been up allows");
    assert_eq!(state(&mut h, early, "catalog")["state"], "allowed");
    // pressed as it appears, released once Allow would take a press
    let held = "test.perm.held";
    let shown = prompt_for(&mut h, &dir, held);
    assert!(h.press_as_user("button:pluginAskAllow", true));
    assert!(h.time() - shown < ALLOW_AFTER, "pressed {:.3} s after the prompt came up", h.time() - shown);
    wait_for_allow(&mut h);
    assert!(h.press_as_user("button:pluginAskAllow", false));
    h.settle(T);
    assert!(has_widget(&mut h, "button:pluginAskAllow"), "a release late for an early press leaves the prompt up");
    assert_eq!(state(&mut h, held, "catalog")["state"], "never", "and allows nothing");
    assert!(h.click_as_user("button:pluginAskDeny"));
    for id in [no, early, held] {
        exec(&mut h, "plugin.uninstall", json!({"id": id}));
    }
    let _ = std::fs::remove_dir_all(&dir);
}
