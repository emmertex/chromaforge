//! Esc in each window over the photos is that window's Cancel or Close, reaches only the one on top, and does nothing
//! where the answer would be kept (Allow Permission).

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::keyboard::modal_open;
use crate::panels::library_problem::{LibraryProblem, RecentLibrary};
use crate::panels::plugins;
use crate::{LccApp, QuitPrompt, Services};

const T: Duration = Duration::from_secs(20);

fn demo() -> Headless {
    let services = Services { png: None, ..Default::default() };
    let mut h = Headless::new(LccApp::new(lcc_engine::Session::with_demo(), services), [1400.0, 1000.0], 1.0);
    h.settle(Duration::from_secs(120));
    h
}

fn ask(h: &mut Headless, what: &str, p: serde_json::Value) {
    let r = h.request(what, p, T);
    assert_eq!(r["ok"], true, "{what}: {r}");
    h.step();
    h.step();
}

fn key(h: &mut Headless, key: &str) {
    ask(h, "ui.key", json!({"key": key}));
}

fn click(h: &mut Headless, id: &str) {
    ask(h, "ui.clickWidget", json!({"id": id}));
}

fn has(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

#[test]
fn esc_in_the_identity_plate_editor_leaves_the_field_then_takes_the_changes_back() {
    let mut h = demo();
    h.app.run("view.identityPlate", json!({"text": "Before"})).unwrap();
    let before = h.app.ui.identity_plate.clone();
    h.app.run("dialog.identityPlateSetup", json!({})).unwrap();
    h.app.run("dialog.identityPlateSetup", json!({"personalized": true})).unwrap();
    h.app.run("view.identityPlate", json!({"kind": "text", "bold": !before.bold})).unwrap();
    h.settle(T);
    click(&mut h, "field:identityPlateText");
    ask(&mut h, "ui.text", json!({"text": "After"}));
    assert_ne!(h.app.ui.identity_plate.text, "Before", "the field changes the plate at once");

    key(&mut h, "Escape");
    assert!(h.app.ui.identity_plate.setup.is_some(), "the first Esc leaves the field");
    h.app.run("view.identityPlate", json!({"text": "After"})).unwrap();
    key(&mut h, "Escape");
    assert!(h.app.ui.identity_plate.setup.is_none(), "the next one closes the window");
    assert!(h.app.ui.identity_plate == before, "as Cancel does, the plate is as it was: {:?}", h.app.ui.identity_plate);
}

#[test]
fn esc_in_the_camera_roll_question_is_not_now() {
    let mut h = demo();
    h.app.ui.camera_roll_asked = false;
    let looked = std::rc::Rc::new(std::cell::Cell::new(false));
    let l = looked.clone();
    h.app.services.camera_roll = Some(Box::new(move || {
        l.set(true);
        Err("no camera roll here".into())
    }));
    h.step();
    h.step();
    assert!(has(&h, "button:cameraRollAdd"));
    key(&mut h, "Escape");
    assert!(h.app.ui.camera_roll_asked, "answered, so it isn't asked again");
    assert!(!modal_open(&h.app));
    assert!(!looked.get(), "nothing was added or asked of the system");
}

#[test]
fn esc_in_the_install_window_installs_nothing() {
    const ID: &str = "test.uisigned";
    let _plugin = crate::tests_plugin_guard::Installed::claim(ID);
    let mut h = demo();
    let dir = lcc_testkit::TempDir::new("lcc-ui-esc-install");
    let path = dir.join("p.wasm");
    std::fs::write(&path, crate::tests_plugin_signing::module("1.0.0")).unwrap();
    ask(&mut h, "engine.execute", json!({"command": "plugins.install", "params": {"path": path}}));
    assert!(has(&h, "button:pluginInstall"), "the window asks before it installs");
    key(&mut h, "Escape");
    assert!(!has(&h, "button:pluginInstall"), "Esc closes it");
    assert!(has(&h, "plugin-manager:close"), "and leaves the manager it opened over");
    assert!(lcc_engine::cmd::plugins::manager().as_ref().is_some_and(|m| m.get(ID).is_none()), "as Cancel does, it installs nothing");
}

#[test]
fn esc_in_a_plugins_own_window_runs_nothing_and_leaves_the_manager_open() {
    let mut h = demo();
    // (its plug-in isn't there: running the command says so in a message)
    plugins::show_for_test(&h.view.ctx, "dialog");
    h.step();
    h.step();
    click(&mut h, "button:pluginRun");
    assert!(!h.app.ui.toasts.is_empty(), "Run runs the command");

    h.app.ui.toasts.clear();
    h.app.run("plugins.manager", json!({"open": true})).unwrap();
    h.settle(T);
    // (the state it puts in has the manager closed)
    plugins::show_for_test(&h.view.ctx, "dialog");
    h.app.run("plugins.manager", json!({"open": true})).unwrap();
    h.settle(T);
    assert!(has(&h, "button:pluginRun") && has(&h, "plugin-manager:close"));
    key(&mut h, "Escape");
    assert!(!has(&h, "button:pluginRun"), "Esc closes the window on top");
    assert!(has(&h, "plugin-manager:close"), "and only that one");
    assert!(h.app.ui.toasts.is_empty(), "as Cancel does, it runs nothing");
    key(&mut h, "Escape");
    assert!(!modal_open(&h.app), "the next Esc closes the manager");
}

#[test]
fn esc_over_allow_permission_answers_nothing_and_closes_nothing_beneath() {
    let request = || lcc_plugins::Request { group: lcc_plugins::Group::Catalog, value: None };
    for beneath in ["the manager", "an update's question"] {
        let mut h = demo();
        if beneath == "the manager" {
            h.app.run("plugins.manager", json!({"open": true})).unwrap();
        } else {
            plugins::show_for_test(&h.view.ctx, "update");
        }
        h.settle(T);
        let ask =
            lcc_engine::cmd::plugins::PluginAsk { plugin: "p".into(), plugin_name: "P".into(), request: request(), rerun: json!({}), prepare: false };
        h.app.session.plugin_asks.push(ask);
        h.settle(T);
        assert!(has(&h, "button:pluginAskDeny"));
        key(&mut h, "Escape");
        assert!(has(&h, "button:pluginAskDeny"), "over {beneath}: Allow Permission waits for its buttons");
        assert!(has(&h, "plugin-manager:close"), "over {beneath}: Esc doesn't reach the window beneath");
        assert!(h.app.ui.toasts.is_empty(), "over {beneath}: nothing was denied");
        click(&mut h, "button:pluginAskDeny");
        if beneath == "an update's question" {
            key(&mut h, "Escape");
            assert!(!has(&h, "button:pluginUpdateCancel") && has(&h, "plugin-manager:close"), "Esc cancels the question alone");
        }
        key(&mut h, "Escape");
        assert!(!modal_open(&h.app), "once it is answered, Esc closes the window over {beneath}");
    }
}

#[test]
fn a_question_over_the_catalog_list_keeps_the_keys_from_the_list() {
    let list = |h: &mut Headless| {
        let mut p = LibraryProblem::choose_later(&h.app.ui.settings);
        let c = p.chooser.as_mut().unwrap();
        c.over = Some(1);
        c.libraries = ["/nowhere/a", "/nowhere/b"].map(|path| RecentLibrary { path: path.into(), ..Default::default() }).to_vec();
        c.selected = Some(0);
        c.asked = true;
        h.app.library_problem = Some(p);
        h.step();
        h.step();
    };
    type Step = fn(&mut Headless);
    let over: [(&str, Step, Step); 3] = [
        ("the quit question", |h| h.app.quit_prompt = Some(QuitPrompt::Unsaved("changes not saved".into())), |h| h.app.quit_prompt = None),
        ("a notice", |h| h.app.notices.push("settings file unreadable".into()), |h| h.app.notices.clear()),
        (
            "Restore Catalog from Backup",
            |h| h.app.catalog_ui.dialog = Some(crate::catalog_ui::CatalogDialog::RestoreCatalog(crate::tests_all_windows::backups())),
            |h| h.app.catalog_ui.dialog = None,
        ),
    ];
    for (name, open, close) in over {
        let mut h = demo();
        list(&mut h);
        let was = h.app.library_problem.clone();
        open(&mut h);
        h.step();
        h.step();
        for k in ["ArrowDown", "Enter", "Escape"] {
            key(&mut h, k);
            assert!(h.app.library_problem == was, "{name}: {k} reached the list beneath it");
        }
        close(&mut h);
        h.step();
        h.step();
        key(&mut h, "ArrowDown");
        let selected = h.app.library_problem.as_ref().and_then(|p| p.chooser.as_ref()).and_then(|c| c.selected);
        assert_eq!(selected, Some(1), "{name}: once it is gone, the list has its keys again");
        key(&mut h, "Escape");
        assert!(h.app.library_problem.is_none(), "{name}: and Esc keeps the catalog that is open");
    }
}

#[test]
fn esc_on_the_key_list_or_getting_started_at_launch_does_not_quit() {
    let over: [(&str, fn(&mut Headless)); 2] =
        [("the key list", |h| h.app.help.open = true), ("Getting Started", |h| crate::onboarding::open(&mut h.app, 0))];
    for (name, open) in over {
        let mut h = demo();
        // (no catalog behind it: Esc on the list itself quits)
        h.app.library_problem = Some(LibraryProblem::choose_later(&h.app.ui.settings));
        h.step();
        h.step();
        open(&mut h);
        h.step();
        h.step();
        key(&mut h, "Escape");
        assert!(!h.app.help.open && h.app.onboarding.wizard.is_none(), "Esc closes {name}");
        assert!(!h.quit_requested(), "Esc on {name} reached the list beneath it");
        key(&mut h, "Escape");
        assert!(h.quit_requested(), "once {name} is gone, Esc on the list quits");
    }
}
