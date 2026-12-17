//! A panel shows only in the module that owns it: Develop's panels never show in Library, Library's
//! never in Develop, whichever key, menu item or command opens them and in either layout.

use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::module::ModuleId;
use crate::state::{RightPanel, ViewMode};
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn ask(h: &mut Headless, method: &str, params: Value) -> Value {
    let r = h.request(method, params, T);
    h.settle(SETTLE);
    r
}

fn run(h: &mut Headless, command: &str) -> Value {
    ask(h, "engine.execute", json!({"command": command, "params": {}}))
}

fn key(h: &mut Headless, key: &str, cmd: bool, shift: bool) {
    let r = ask(h, "ui.key", json!({"key": key, "cmd": cmd, "shift": shift}));
    assert_eq!(r["ok"], true, "{r}");
}

/// The demo library with a photo chosen, in Library's grid.
fn library() -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1300.0, 1000.0], 1.0);
    let id = h.app.session.visible_cloned()[0].0;
    assert_eq!(run(&mut h, "view.photoGrid")["ok"], true);
    assert_eq!(ask(&mut h, "engine.execute", json!({"command": "library.select", "params": {"ids": [id]}}))["ok"], true);
    assert_eq!(h.app.ui.module, ModuleId::Library);
    h
}

fn develop() -> Headless {
    let mut h = library();
    assert_eq!(run(&mut h, "module.develop")["ok"], true);
    assert_eq!(h.app.ui.module, ModuleId::Develop);
    h
}

#[test]
fn a_section_key_in_librarys_grid_opens_nothing() {
    let mut h = library();
    let before = h.app.ui.right;
    key(&mut h, "4", true, false);
    assert!(!h.app.ui.right.is_edit_tool(), "Cmd+4 in the grid left {:?} in Library's right column", h.app.ui.right);
    assert_eq!(h.app.ui.right, before, "the right column stays as it was");
    assert_eq!(h.app.ui.module, ModuleId::Library);
}

#[test]
fn a_section_key_in_librarys_loupe_opens_nothing_and_keeps_the_module() {
    let mut h = library();
    assert_eq!(run(&mut h, "view.loupe")["ok"], true);
    assert_eq!(h.app.ui.view, ViewMode::Detail);
    let before = h.app.ui.right;
    key(&mut h, "4", true, false);
    assert_eq!(h.app.ui.module, ModuleId::Library, "a section key does not move the module");
    assert_eq!(h.app.ui.right, before, "the right column stays as it was");
}

#[test]
fn no_develop_panel_command_leaves_a_develop_panel_in_librarys_other_views() {
    let mut h = library();
    for view in ["view.compare", "view.survey", "view.people"] {
        assert_eq!(h.request("engine.execute", json!({"command": view, "params": {}}), T)["ok"], true, "{view}");
        for id in ["section.grading", "section.geometry"] {
            h.request("engine.execute", json!({"command": id, "params": {}}), T);
            h.settle(Duration::from_secs(5));
            assert!(!h.app.ui.right.is_edit_tool(), "{id} in {view} left {:?}", h.app.ui.right);
        }
    }
}

#[test]
fn a_develop_tool_key_in_library_enters_develop_and_arms_the_tool() {
    // Q is Remove, M is Linear Gradient (the Classic keymap)
    let mut h = library();
    key(&mut h, "Q", false, false);
    assert_eq!(h.app.ui.module, ModuleId::Develop, "Q enters Develop");
    assert_eq!(h.app.ui.right, RightPanel::Remove);

    let mut h = library();
    key(&mut h, "M", false, false);
    assert_eq!(h.app.ui.module, ModuleId::Develop, "M enters Develop");
    assert_eq!(h.app.ui.tool, "linear", "M arms Linear Gradient");
}

#[test]
fn the_develop_panel_menu_items_are_disabled_in_library() {
    let h = library();
    for id in ["panel.edit", "panel.crop", "panel.remove", "panel.masking", "panel.redeye", "panel.profiles"] {
        assert!(!crate::menus::ui_enabled(&h.app, id), "{id} is off in Library");
    }
    let h = develop();
    for id in ["panel.edit", "panel.crop", "panel.remove", "panel.masking"] {
        assert!(crate::menus::ui_enabled(&h.app, id), "{id} is on in Develop");
    }
}

#[test]
fn in_develop_a_section_key_still_opens_its_section() {
    let mut h = develop();
    key(&mut h, "4", true, false);
    assert_eq!(h.app.ui.module, ModuleId::Develop);
    assert_eq!(h.app.ui.right, RightPanel::Edit);
    assert!(h.app.ui.open_sections.iter().any(|s| s == "grading"), "Color Grading is open: {:?}", h.app.ui.open_sections);
}

#[test]
fn in_develop_a_section_key_brings_back_a_hidden_right_column() {
    // F8 folds the right side, Tab hides the side panels
    for hide in ["F8", "Tab"] {
        let mut h = develop();
        key(&mut h, hide, false, false);
        assert!(h.app.ui.right_collapsed || !h.app.ui.right_edge, "{hide} hid the right column");
        key(&mut h, "4", true, false);
        assert!(!h.app.ui.right_collapsed && h.app.ui.right_edge, "Cmd+4 shows the right column after {hide}, as F8 does");
        assert_eq!(h.app.ui.right, RightPanel::Edit);
        assert!(h.app.ui.open_sections.iter().any(|s| s == "grading"), "and opens Color Grading after {hide}");
    }
}

#[test]
fn a_library_panel_key_in_develop_switches_to_library_and_opens_it() {
    for (k, panel) in [("I", RightPanel::Info), ("V", RightPanel::Versions)] {
        let mut h = develop();
        key(&mut h, k, false, k == "V");
        assert_eq!(h.app.ui.module, ModuleId::Library, "{k}: the panel is Library's, so the module follows");
        assert_eq!(h.app.ui.right, panel, "{k}: and it shows there");
    }
    let mut h = develop();
    run(&mut h, "panel.activity");
    assert_eq!((h.app.ui.module, h.app.ui.right), (ModuleId::Library, RightPanel::Activity));
}

#[test]
fn a_library_accelerator_with_a_modifier_does_nothing_in_develop() {
    // ⌘K and ⇧⌘K are Library's own
    let mut h = develop();
    let before = h.app.ui.right;
    key(&mut h, "K", true, false);
    run(&mut h, "panel.editKeywords");
    assert_eq!(h.app.ui.module, ModuleId::Develop, "the module stays");
    assert_eq!(h.app.ui.right, before, "no Library panel in Develop's right column");
}

#[test]
fn in_modern_the_same_rules_hold() {
    let mut h = develop();
    assert_eq!(run(&mut h, "view.modernLayout")["ok"], true);
    assert!(crate::modern::on(&h.app));
    run(&mut h, "panel.info");
    assert_eq!(h.app.ui.module, ModuleId::Library, "as in Classic, Info switches to its module");

    let mut h = library();
    assert_eq!(run(&mut h, "view.modernLayout")["ok"], true);
    run(&mut h, "section.grading");
    assert!(!h.app.ui.right.is_edit_tool(), "Modern Library shows no Develop panel");
    assert_eq!(h.app.ui.module, ModuleId::Library);
}

#[test]
fn a_modern_dock_tool_in_library_enters_develop() {
    let mut h = library();
    assert_eq!(run(&mut h, "view.modernLayout")["ok"], true);
    let r = ask(&mut h, "engine.execute", json!({"command": "modern.group", "params": {"group": "crop"}}));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.module, ModuleId::Develop, "Crop is a Develop tool");
    assert_eq!(h.app.ui.right, RightPanel::Crop);
}

#[test]
fn a_library_panel_key_in_develops_reference_view_still_goes_to_library() {
    let mut h = develop();
    let r = h.request("engine.execute", json!({"command": "view.reference", "params": {}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(Duration::from_secs(5));
    assert_eq!(h.app.ui.view, ViewMode::Reference);
    let r = h.request("ui.key", json!({"key": "I", "cmd": false, "shift": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(Duration::from_secs(5));
    assert_eq!((h.app.ui.module, h.app.ui.right), (ModuleId::Library, RightPanel::Info), "Reference keeps Develop, but the panel is Library's");
}
