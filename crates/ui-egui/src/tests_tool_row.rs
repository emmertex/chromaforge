use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::state::RightPanel;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn develop() -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1300.0, 1400.0], 1.0);
    let r = h.request("ui.set", json!({"module": "develop", "view": "detail", "right": "edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    h
}

fn rect(h: &Headless, id: &str) -> Option<egui::Rect> {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r)
}

fn click(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.settle(SETTLE);
}

#[test]
fn a_tools_drawer_opens_in_the_panels_place_and_closes_from_its_button() {
    let mut h = develop();
    click(&mut h, "icon:crop");
    assert_eq!(h.app.ui.right, RightPanel::Crop);
    let close = rect(&h, "button:cropClose").expect("the drawer");
    let crop = rect(&h, "icon:crop").expect("the row stays");
    assert!(crop.bottom() <= close.top(), "the drawer is under the row");

    click(&mut h, "icon:crop");
    assert_eq!(h.app.ui.right, RightPanel::Edit);
    assert!(rect(&h, "button:cropClose").is_none());
    assert!(rect(&h, "section:light").is_some(), "the panels are back");

    let r = h.request("engine.execute", json!({"command": "panel.masking"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("engine.execute", json!({"command": "panel.masking"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.right, RightPanel::Edit);

    assert!(rect(&h, "section:light").is_some(), "Basic with no tool in use");
    for tool in ["crop", "remove", "redeye", "masking"] {
        click(&mut h, &format!("icon:{tool}"));
        assert!(h.app.ui.right != RightPanel::Edit, "{tool} is in use");
        assert!(rect(&h, "section:light").is_none(), "{tool}: no Basic panel under its drawer");
        assert!(rect(&h, "icon:crop").is_some(), "{tool}: the tool row stays");
        click(&mut h, &format!("icon:{tool}"));
        assert_eq!(h.app.ui.right, RightPanel::Edit, "{tool} put away");
        assert!(rect(&h, "section:light").is_some(), "{tool}: the panels are back");
    }

    let edit = rect(&h, "icon:toolsEdit").expect("the Edit button");
    let crop = rect(&h, "icon:crop").expect("Crop");
    assert!(edit.right() <= crop.left(), "first in the row");
    click(&mut h, "icon:masking");
    assert_eq!(h.app.ui.right, RightPanel::Masking);
    click(&mut h, "icon:toolsEdit");
    assert_eq!(h.app.ui.right, RightPanel::Edit);

    click(&mut h, "icon:toolsEdit");
    assert_eq!(h.app.ui.right, RightPanel::Edit);
}

#[test]
fn presets_and_the_fold_button_bring_the_tools_back() {
    let mut h = develop();

    let presets = |h: &mut Headless| {
        let r = h.request("engine.execute", json!({"command": "panel.presets"}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
    };
    let left_of_tools = |h: &Headless| {
        let (panel, crop) = (rect(h, "classicPanel:presets").expect("the Presets panel"), rect(h, "icon:crop").expect("the tools"));
        panel.right() <= crop.left()
    };
    presets(&mut h);
    assert!(crate::panels::presets::shown(&h.app) && h.app.ui.left_panel, "the presets are on screen");
    assert!(left_of_tools(&h), "in the left column, beside the tools");
    assert_eq!(h.app.ui.right, RightPanel::Edit);
    presets(&mut h);
    assert!(!crate::panels::presets::shown(&h.app), "a second time folds the panel");
    assert!(rect(&h, "icon:crop").is_some() && h.app.ui.right == RightPanel::Edit, "and the tools are untouched");

    let r = h.request("engine.execute", json!({"command": "panel.edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.ui.right, RightPanel::None);
    click(&mut h, "icon:collapseRight");
    assert_eq!(h.app.ui.right, RightPanel::Edit);
    assert!(!h.app.ui.right_collapsed && rect(&h, "icon:crop").is_some());

    let run = |h: &mut Headless, command: &str, params: serde_json::Value| {
        let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
        assert_eq!(r["ok"], true, "{command}: {r}");
        h.settle(SETTLE);
    };
    run(&mut h, "panel.sides", json!({"show": false}));
    assert!(rect(&h, "icon:crop").is_none(), "Tab hid the tools");
    click(&mut h, "icon:collapseRight");
    assert!(rect(&h, "icon:crop").is_some(), "one click on the button brings them back");
    click(&mut h, "icon:collapseRight");
    assert!(rect(&h, "icon:crop").is_none(), "and the next folds them away");
    run(&mut h, "panel.toggle", json!({"edge": "right", "show": true}));
    assert!(rect(&h, "icon:crop").is_some(), "showing the edge unfolds it");
}

#[test]
fn the_rows_buttons_hide_and_move_as_the_tools_do() {
    let mut h = develop();
    let run = |h: &mut Headless, command: &str, params: serde_json::Value| {
        let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
        assert_eq!(r["ok"], true, "{command}: {r}");
        h.settle(SETTLE);
    };
    assert!(rect(&h, "icon:profileBrowser").is_some(), "Browse Profiles shows by default");
    run(&mut h, "panel.show", json!({"panel": "profiles", "visible": false}));
    assert!(rect(&h, "icon:profileBrowser").is_none(), "hidden from the row");
    assert!(rect(&h, "icon:crop").is_some() && rect(&h, "icon:toolsEdit").is_some(), "the rest stay");
    run(&mut h, "panel.show", json!({"panel": "profiles", "visible": true}));
    assert!(rect(&h, "icon:profileBrowser").is_some(), "and back");

    run(&mut h, "panel.order", json!({"order": ["profiles", "masking", "crop", "remove", "redEye"]}));
    let x = |h: &Headless, id: &str| rect(h, id).unwrap_or_else(|| panic!("{id}")).center().x;
    assert!(x(&h, "icon:toolsEdit") < x(&h, "icon:profileBrowser"), "Edit stays first");
    assert!(x(&h, "icon:profileBrowser") < x(&h, "icon:masking"), "Browse Profiles moved left");
    assert!(x(&h, "icon:masking") < x(&h, "icon:crop"), "Masking before Crop");

    click(&mut h, "icon:profileBrowser");
    assert_eq!(h.app.ui.right, RightPanel::Profiles);
}

#[test]
fn a_detached_mask_list_floats_and_leaves_feather_in_the_panel() {
    let mut h = develop();
    let run = |h: &mut Headless, command: &str, params: serde_json::Value| -> serde_json::Value {
        let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
        assert_eq!(r["ok"], true, "{command}: {r}");
        h.settle(SETTLE);
        r["result"].clone()
    };
    run(&mut h, "panel.masking", json!({}));
    run(&mut h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.5], "rx": 0.2, "ry": 0.2}));
    let id = h.app.session.active_mask.expect("the new mask is selected");
    let row = format!("mask:{id}");
    assert!(rect(&h, "window:maskList").is_none(), "docked by default");
    let panel_row = rect(&h, &row).expect("the mask's row in the panel");
    assert!(rect(&h, "slider:maskFeather").is_some() && rect(&h, "slider:refine").is_some(), "Feather and Refine Edges");
    assert_eq!(run(&mut h, "view.masksDetached", json!({"on": true}))["on"], true);
    let window = rect(&h, "window:maskList").expect("the list's own window");
    let row_now = rect(&h, &row).expect("the mask's row");
    assert!(window.contains(row_now.center()), "the row is in the window");
    assert!(row_now.center().x < panel_row.left(), "over the photo, left of the panel");
    let feather = rect(&h, "slider:maskFeather").expect("Feather stays");
    assert!(!window.contains(feather.center()), "in the panel, not the window");
    assert!(rect(&h, "slider:refine").is_some(), "Refine Edges stays");

    click(&mut h, &row);
    assert_eq!(h.app.session.active_mask, Some(id));

    assert_eq!(run(&mut h, "view.masksDetached", json!({}))["on"], false);
    assert!(rect(&h, "window:maskList").is_none());
    assert!(rect(&h, &row).is_some_and(|r| (r.center().x - panel_row.center().x).abs() < 1.0), "back in the panel");

    let r = h.request("engine.execute", json!({"command": "view.masksDetached", "params": {"on": "yes"}}), T);
    assert_ne!(r["ok"], true, "{r}");
    assert!(!h.app.ui.settings.masks_detached);
}

const ROW: [&str; 7] = ["toolsEdit", "crop", "remove", "redeye", "masking", "profileBrowser", "toolsReset"];

fn exec(h: &mut Headless, command: &str, params: serde_json::Value) -> serde_json::Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    h.settle(SETTLE);
    r
}

fn in_layout(compact: bool) -> Headless {
    let mut h = develop();
    let r = exec(&mut h, "view.compactLayout", json!({"on": compact}));
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert_eq!(h.app.compact(), compact, "the layout under test");
    h
}

#[test]
fn both_layouts_show_the_same_seven_buttons() {
    for compact in [false, true] {
        let h = in_layout(compact);
        for id in ROW {
            assert!(rect(&h, &format!("icon:{id}")).is_some(), "compact {compact}: {id} is in the row");
        }
    }
}

#[test]
fn every_button_but_edit_hides_in_both_layouts() {
    let keys = [
        ("crop", "crop"),
        ("remove", "remove"),
        ("redEye", "redeye"),
        ("masking", "masking"),
        ("profiles", "profileBrowser"),
        ("reset", "toolsReset"),
    ];
    for compact in [false, true] {
        let mut h = in_layout(compact);
        for (key, id) in keys {
            let r = exec(&mut h, "panel.show", json!({"panel": key, "visible": false}));
            assert_eq!(r["ok"], true, "{r}");
            assert!(rect(&h, &format!("icon:{id}")).is_none(), "compact {compact}: {id} is hidden");
            assert_eq!(h.app.ui.right, RightPanel::Edit, "compact {compact}: hiding {id} keeps the panel");
        }
        assert!(rect(&h, "icon:toolsEdit").is_some(), "compact {compact}: Edit stays");
    }
}

#[test]
fn edit_cannot_be_hidden() {
    for compact in [false, true] {
        let mut h = in_layout(compact);
        for params in [json!({"panel": "edit", "visible": false}), json!({"panel": "edit"})] {
            let r = exec(&mut h, "panel.show", params.clone());
            assert_eq!(r["ok"], false, "compact {compact}: {params}: {r}");
            assert_eq!(h.app.ui.right, RightPanel::Edit);
            assert!(rect(&h, "icon:toolsEdit").is_some(), "compact {compact}: Edit stays");
        }
    }
}

#[test]
fn hiding_the_tool_in_use_goes_back_to_the_edit_panels() {
    let tools = [
        ("crop", "panel.crop"),
        ("remove", "panel.remove"),
        ("redEye", "panel.redeye"),
        ("masking", "panel.masking"),
        ("profiles", "panel.profiles"),
    ];
    for compact in [false, true] {
        let mut h = in_layout(compact);
        for (key, command) in tools {
            let r = exec(&mut h, command, json!({}));
            assert_eq!(r["ok"], true, "{command}: {r}");
            assert!(h.app.ui.right != RightPanel::Edit, "{command} is in use");
            let r = exec(&mut h, "panel.show", json!({"panel": key, "visible": false}));
            assert_eq!(r["ok"], true, "{r}");
            assert_eq!(h.app.ui.right, RightPanel::Edit, "compact {compact}: hiding {key} keeps the panel open");
            assert!(rect(&h, "section:light").is_some(), "compact {compact}: {key}: the panels are back");
            exec(&mut h, "panel.edit", json!({}));
            assert_eq!(h.app.ui.right, RightPanel::None, "compact {compact}: closing Edit does not bring {key} back");
            exec(&mut h, "panel.edit", json!({}));
        }
    }
}

#[test]
fn every_button_opens_the_same_menu_in_both_layouts() {
    for compact in [false, true] {
        for id in ROW {
            let mut h = in_layout(compact);
            let r = h.request("ui.clickWidget", json!({"id": format!("icon:{id}"), "button": "right"}), T);
            assert_eq!(r["ok"], true, "{r}");
            h.settle(SETTLE);
            for key in ["crop", "remove", "redEye", "masking", "profiles", "reset"] {
                assert!(rect(&h, &format!("menu:toolRow-{key}")).is_some(), "compact {compact}: {id}'s menu lists {key}");
            }
            assert!(rect(&h, "menu:toolRow-edit").is_none(), "compact {compact}: {id}'s menu offers no way to hide Edit");
        }
    }
}

#[test]
fn reset_stays_last_whatever_the_saved_order_says() {
    for compact in [false, true] {
        let mut h = in_layout(compact);
        let r = exec(&mut h, "panel.order", json!({"order": ["reset", "masking", "crop"], "group": "develop.tools"}));
        assert_eq!(r["ok"], true, "{r}");
        let x = |id: &str| rect(&h, &format!("icon:{id}")).unwrap_or_else(|| panic!("{id}")).center().x;
        assert!(x("masking") < x("toolsReset") && x("profileBrowser") < x("toolsReset"), "compact {compact}: Reset is last");
    }
}

#[test]
fn a_tool_hidden_after_edit_covered_it_does_not_come_back() {
    let mut h = develop();
    exec(&mut h, "panel.crop", json!({}));
    exec(&mut h, "panel.edit", json!({}));
    exec(&mut h, "panel.show", json!({"panel": "crop", "visible": false}));
    exec(&mut h, "panel.edit", json!({}));
    assert_eq!(h.app.ui.right, RightPanel::None);
}

#[test]
fn closing_a_tool_does_not_bring_back_hidden_profiles() {
    let mut h = develop();
    exec(&mut h, "panel.profiles", json!({}));
    exec(&mut h, "panel.crop", json!({}));
    exec(&mut h, "panel.show", json!({"panel": "profiles", "visible": false}));
    exec(&mut h, "panel.crop", json!({}));
    assert_eq!(h.app.ui.right, RightPanel::Edit);
}

#[test]
fn a_tool_in_use_has_its_button_however_it_was_started() {
    let starts = [("crop", "crop", "R"), ("remove", "remove", "Q"), ("masking", "masking", "M"), ("masking", "masking", "K")];
    for compact in [false, true] {
        for (key, id, press) in starts {
            let mut h = in_layout(compact);
            exec(&mut h, "panel.show", json!({"panel": key, "visible": false}));
            let r = h.request("ui.key", json!({"key": press}), T);
            assert_eq!(r["ok"], true, "{r}");
            h.settle(SETTLE);
            assert!(rect(&h, &format!("icon:{id}")).is_some(), "compact {compact}: {press} brings the {key} button back");
            exec(&mut h, "panel.edit", json!({}));
            assert!(!h.app.ui.hidden_panels.iter().any(|p| p.key() == key), "compact {compact}: {key} stays shown after {press}");
        }
        for (key, id) in [("profiles", "profileBrowser"), ("redEye", "redeye")] {
            let mut h = in_layout(compact);
            exec(&mut h, "panel.show", json!({"panel": key, "visible": false}));
            exec(&mut h, if key == "profiles" { "panel.profiles" } else { "panel.redeye" }, json!({}));
            assert!(rect(&h, &format!("icon:{id}")).is_some(), "compact {compact}: the {key} button is back");
        }
    }
}

#[test]
fn hiding_the_tool_in_use_leaves_a_hidden_column_hidden() {
    for how in ["edge", "fold"] {
        let mut h = develop();
        exec(&mut h, "panel.crop", json!({}));
        if how == "edge" {
            exec(&mut h, "panel.sides", json!({"show": false}));
        } else {
            click(&mut h, "icon:collapseRight");
        }
        assert!(rect(&h, "icon:crop").is_none(), "{how}: the column is hidden");
        let before = (h.app.ui.right_edge, h.app.ui.right_collapsed);
        let r = exec(&mut h, "panel.show", json!({"panel": "crop", "visible": false}));
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!((h.app.ui.right_edge, h.app.ui.right_collapsed), before, "{how}: the column stays as it was");
        assert_eq!(h.app.ui.right, RightPanel::Edit, "{how}: the tool is put away");
    }
}
