//! Switching module is a step of the history, as in Lightroom Classic (Edit ▸ Undo Module Change):
//! Undo goes back to the module the person came from, Redo returns.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::module::ModuleId;
use crate::{LccApp, Services};

const SETTLE: Duration = Duration::from_secs(120);

fn library() -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1300.0, 900.0], 1.0);
    h.settle(SETTLE);
    // start in the Library with a history of its own
    h.app.run("module.switch", json!({"module": "library"})).unwrap();
    h.settle(SETTLE);
    h.app.session.undo.clear();
    h.app.session.redo.clear();
    h
}

#[test]
fn switching_module_is_an_undo_step_and_undo_goes_back() {
    let mut h = library();
    assert_eq!(h.app.ui.module, ModuleId::Library);
    h.app.run("module.switch", json!({"module": "develop"})).unwrap();
    h.settle(SETTLE);
    assert_eq!(h.app.ui.module, ModuleId::Develop);
    assert_eq!(h.app.session.undo.last().map(|e| e.label.as_str()), Some("Module Change"));

    h.app.run("edit.undo", json!({})).unwrap();
    h.settle(SETTLE);
    assert_eq!(h.app.ui.module, ModuleId::Library, "Undo returns to the module the person came from");

    h.app.run("edit.redo", json!({})).unwrap();
    h.settle(SETTLE);
    assert_eq!(h.app.ui.module, ModuleId::Develop, "Redo goes to it again");
}

#[test]
fn undoing_a_module_change_adds_no_step_of_its_own() {
    let mut h = library();
    h.app.run("module.switch", json!({"module": "develop"})).unwrap();
    h.settle(SETTLE);
    let steps = h.app.session.undo.len();
    h.app.run("edit.undo", json!({})).unwrap();
    h.settle(SETTLE);
    assert_eq!(h.app.session.undo.len(), steps - 1, "the switch back that Undo makes is not a step");
    assert!(!h.app.session.redo.is_empty(), "so Redo can bring Develop back");
}

#[test]
fn the_apps_own_moves_of_the_view_are_not_steps() {
    let mut h = library();
    let vis = h.app.session.visible_cloned();
    let steps = h.app.session.undo.len();
    h.app.without_view_steps(|app| app.run("library.select", json!({"ids": [vis[1].0]})).unwrap());
    assert_eq!(h.app.session.undo.len(), steps, "what an import does to show its photos is not the person's navigation");
    h.app.run("library.select", json!({"ids": [vis[2].0]})).unwrap();
    assert_eq!(h.app.session.undo.len(), steps + 1, "the person's own selecting is");
}

fn flag_with_auto_advance(h: &mut Headless) {
    h.app.ui.auto_advance = true;
    crate::menubar::run_item(&mut h.app, "photo.cycleFlag", serde_json::Value::Null).unwrap();
    h.settle(SETTLE);
}

#[test]
fn auto_advance_after_a_flag_is_not_a_step_of_its_own() {
    let mut h = library();
    h.app.ui.view = crate::state::ViewMode::PhotoGrid;
    let vis = h.app.session.visible_cloned();
    h.app.run("library.select", json!({"ids": [vis[0].0]})).unwrap();
    h.app.session.undo.clear();
    flag_with_auto_advance(&mut h);
    assert_eq!(h.app.session.active(), Some(vis[1]), "Auto Advance moved on");
    assert_eq!(h.app.session.undo.len(), 1, "the flag is the only step");
    assert_ne!(h.app.session.undo.last().map(|e| e.label.as_str()), Some("Selection"), "Edit reads Undo Set Flag, not Undo Selection");

    h.app.run("edit.undo", json!({})).unwrap();
    h.settle(SETTLE);
    assert_eq!(h.app.session.active(), Some(vis[0]), "one Undo takes back the flag and shows the photo it was set on");
    assert!(h.app.session.undo.is_empty());

    h.app.run("edit.redo", json!({})).unwrap();
    h.settle(SETTLE);
    assert_eq!(h.app.session.undo.len(), 1, "Redo sets the flag again");
}

#[test]
fn a_move_by_hand_after_an_auto_advanced_flag_is_still_a_step() {
    let mut h = library();
    h.app.ui.view = crate::state::ViewMode::PhotoGrid;
    let vis = h.app.session.visible_cloned();
    h.app.run("library.select", json!({"ids": [vis[0].0]})).unwrap();
    h.app.session.undo.clear();
    flag_with_auto_advance(&mut h);
    h.app.run("library.select", json!({"ids": [vis[3].0]})).unwrap();
    assert_eq!(h.app.session.undo.len(), 2, "the person's own selecting is a step");
}

#[test]
fn auto_advance_in_compare_and_survey_adds_no_step_either() {
    for view in [crate::state::ViewMode::Compare, crate::state::ViewMode::Survey] {
        let mut h = library();
        h.app.ui.view = view;
        let vis = h.app.session.visible_cloned();
        h.app.run("library.select", json!({"ids": [vis[0].0, vis[1].0, vis[2].0], "active": vis[0].0})).unwrap();
        h.app.session.undo.clear();
        flag_with_auto_advance(&mut h);
        assert_eq!(h.app.session.undo.len(), 1, "{view:?}: the flag is the only step");
        assert_ne!(h.app.session.active(), Some(vis[0]), "{view:?}: Auto Advance still moved on");
    }
}

#[test]
fn undo_after_an_auto_advanced_change_to_a_range_selects_the_range_again() {
    let mut h = library();
    h.app.ui.view = crate::state::ViewMode::PhotoGrid;
    let vis = h.app.session.visible_cloned();
    h.app.run("library.select", json!({"ids": [vis[0].0, vis[1].0, vis[2].0], "active": vis[1].0})).unwrap();
    h.app.session.undo.clear();
    flag_with_auto_advance(&mut h);
    assert_ne!(h.app.session.active(), Some(vis[1]), "Auto Advance moved the active photo on");
    h.app.run("edit.undo", json!({})).unwrap();
    h.settle(SETTLE);
    assert_eq!(h.app.session.selection.ids, [vis[0], vis[1], vis[2]], "Undo brings the range back");
    assert_eq!(h.app.session.active(), Some(vis[1]), "with the photo that was most selected");
}
