//! A tool key starts or stops its tool; whether the right column is on screen stays the user's choice.

use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::shortcuts::KeymapSet;
use crate::state::RightPanel;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

/// Key, Shift, the tool it starts.
type Key = (&'static str, bool, RightPanel);

const PANEL_KEYS: [(KeymapSet, [Key; 3]); 2] = [
    (KeymapSet::Classic, [("R", false, RightPanel::Crop), ("Q", false, RightPanel::Remove), ("W", true, RightPanel::Masking)]),
    (KeymapSet::Alternative, [("C", false, RightPanel::Crop), ("H", false, RightPanel::Remove), ("M", false, RightPanel::Masking)]),
];

const ARMING_KEYS: [(KeymapSet, [Key; 3]); 2] = [
    (KeymapSet::Classic, [("K", false, RightPanel::Masking), ("M", false, RightPanel::Masking), ("M", true, RightPanel::Masking)]),
    (KeymapSet::Alternative, [("B", false, RightPanel::Masking), ("L", false, RightPanel::Masking), ("R", false, RightPanel::Masking)]),
];

/// The three ways the right column goes off screen.
const HIDE: [&str; 3] = ["edge", "fold", "tab"];

fn develop(set: KeymapSet) -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1300.0, 1400.0], 1.0);
    h.app.ui.settings.keymap_set = set;
    let r = h.request("ui.set", json!({"module": "develop", "view": "detail", "right": "edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    h
}

fn exec(h: &mut Headless, command: &str, params: Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    h.settle(SETTLE);
}

fn press(h: &mut Headless, key: &str, shift: bool) {
    let r = h.request("ui.key", json!({"key": key, "shift": shift}), T);
    assert_eq!(r["ok"], true, "{key}: {r}");
    h.settle(SETTLE);
}

fn hide(h: &mut Headless, how: &str) {
    match how {
        "edge" => exec(h, "panel.toggle", json!({"edge": "right", "show": false})),
        "fold" => exec(h, "view.rightPanel", json!({})),
        _ => exec(h, "panel.sides", json!({"show": false})),
    }
    assert!(!on_screen(h), "{how}: the column is hidden");
}

/// Whether the Develop right column is drawn: its tool row is.
fn on_screen(h: &Headless) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == "icon:toolsEdit")
}

fn column(h: &Headless) -> (bool, bool, f32) {
    (h.app.ui.right_edge, h.app.ui.right_collapsed, h.app.ui.right_width)
}

#[test]
fn a_tool_key_leaves_a_hidden_column_hidden_on_both_presses() {
    for (set, keys) in PANEL_KEYS.into_iter().chain(ARMING_KEYS) {
        for how in HIDE {
            for (key, shift, tool) in keys {
                let mut h = develop(set);
                hide(&mut h, how);
                let before = column(&h);
                press(&mut h, key, shift);
                let what = format!("{set:?} {how} shift={shift} {key}");
                assert_eq!(h.app.ui.right, tool, "{what} starts its tool");
                assert_eq!(column(&h), before, "{what}: the column stays as it was");
                assert!(!on_screen(&h), "{what}: nothing is drawn");
                press(&mut h, key, shift);
                assert_eq!(h.app.ui.right, RightPanel::Edit, "{what} again puts the tool away");
                assert_eq!(column(&h), before, "{what} again: the column stays as it was");
                assert!(!on_screen(&h), "{what} again: nothing is drawn");
            }
        }
    }
}

#[test]
fn showing_the_column_afterwards_shows_the_tool_in_use() {
    for (set, keys) in PANEL_KEYS {
        for (key, shift, tool) in keys {
            let mut h = develop(set);
            hide(&mut h, "edge");
            press(&mut h, key, shift);
            exec(&mut h, "panel.toggle", json!({"edge": "right", "show": true}));
            assert_eq!(h.app.ui.right, tool, "{set:?} {key}");
            assert!(on_screen(&h), "{set:?} {key}: the column is back");
        }
    }
}

#[test]
fn a_tool_key_leaves_a_shown_column_as_it_was() {
    for (set, keys) in PANEL_KEYS {
        for (key, shift, tool) in keys {
            let mut h = develop(set);
            let before = column(&h);
            press(&mut h, key, shift);
            assert_eq!((h.app.ui.right, column(&h)), (tool, before), "{set:?} {key}");
            assert!(on_screen(&h), "{set:?} {key}");
        }
    }
}

#[test]
fn the_window_menu_still_shows_the_tools_panel_and_a_script_does_not() {
    for (id, tool) in [
        ("panel.crop", RightPanel::Crop),
        ("panel.remove", RightPanel::Remove),
        ("panel.masking", RightPanel::Masking),
        ("panel.redeye", RightPanel::RedEye),
    ] {
        for how in HIDE {
            let mut h = develop(KeymapSet::Classic);
            hide(&mut h, how);
            exec(&mut h, id, json!({}));
            assert_eq!(h.app.ui.right, tool);
            assert!(!on_screen(&h), "{how}: {id} run by a script keeps the column hidden");
            exec(&mut h, id, json!({}));
            crate::menubar::run_item(&mut h.app, id, Value::Null).unwrap();
            h.settle(SETTLE);
            assert_eq!(h.app.ui.right, tool);
            assert!(on_screen(&h), "{how}: {id} from the menu shows the column");
            crate::menubar::run_item(&mut h.app, id, Value::Null).unwrap();
            h.settle(SETTLE);
            assert_eq!(h.app.ui.right, RightPanel::Edit, "{id}: the menu item toggles");
        }
    }
}

#[test]
fn h_in_masking_with_the_column_hidden_starts_remove() {
    for how in HIDE {
        let mut h = develop(KeymapSet::Alternative);
        hide(&mut h, how);
        press(&mut h, "M", false);
        press(&mut h, "H", false);
        assert_eq!(h.app.ui.right, RightPanel::Remove, "{how}: no pins to toggle off screen");
        assert!(!on_screen(&h), "{how}");
    }
}

#[test]
fn h_keeps_toggling_pins_in_a_column_peeked_from_the_edge() {
    for panel in ["M", "H"] {
        let mut h = develop(KeymapSet::Alternative);
        hide(&mut h, "fold");
        exec(&mut h, "panel.autoShow", json!({"edge": "right", "on": true}));
        press(&mut h, panel, false);
        let tool = h.app.ui.right;
        h.request("ui.move", json!({"x": 1299.0, "y": 450.0}), T);
        h.settle(SETTLE);
        assert!(on_screen(&h), "{panel}: the column peeks");
        press(&mut h, "H", false);
        assert_eq!(h.app.ui.right, tool, "{panel}: H toggles the pins of the panel on screen");
    }
}

#[test]
fn h_in_remove_keeps_toggling_pins_in_the_modern_layout() {
    let mut h = develop(KeymapSet::Alternative);
    hide(&mut h, "edge");
    h.app.ui.modern.enabled = true;
    h.settle(SETTLE);
    press(&mut h, "H", false);
    press(&mut h, "H", false);
    assert_eq!(h.app.ui.right, RightPanel::Remove, "the Classic column setting does not count");
}

/// Classic binds no plain H, so the pin toggles are all it does there.
#[test]
fn h_toggles_the_pins_of_a_hidden_column_where_it_is_not_the_remove_key() {
    for how in HIDE {
        let mut h = develop(KeymapSet::Classic);
        hide(&mut h, how);
        press(&mut h, "Q", false);
        let spots = h.app.ui.spot_pins;
        press(&mut h, "H", false);
        assert_eq!((h.app.ui.right, h.app.ui.spot_pins), (RightPanel::Remove, !spots), "{how}: spot pins");
        press(&mut h, "W", true);
        let masks = h.app.ui.mask_pins;
        press(&mut h, "H", false);
        assert_eq!(h.app.ui.right, RightPanel::Masking, "{how}");
        assert_ne!(h.app.ui.mask_pins, masks, "{how}: mask pins");
    }
}

#[test]
fn a_menu_row_for_a_tool_in_use_off_screen_shows_its_panel_rather_than_ending_it() {
    for (id, tool) in [
        ("panel.crop", RightPanel::Crop),
        ("panel.remove", RightPanel::Remove),
        ("panel.masking", RightPanel::Masking),
        ("panel.redeye", RightPanel::RedEye),
    ] {
        for how in HIDE {
            let mut h = develop(KeymapSet::Classic);
            hide(&mut h, how);
            exec(&mut h, id, json!({}));
            crate::menubar::run_item(&mut h.app, id, Value::Null).unwrap();
            h.settle(SETTLE);
            assert_eq!(h.app.ui.right, tool, "{how}: {id} stays in use");
            assert!(on_screen(&h), "{how}: {id} shows its panel");
            crate::menubar::run_item(&mut h.app, id, Value::Null).unwrap();
            h.settle(SETTLE);
            assert_eq!(h.app.ui.right, RightPanel::Edit, "{how}: {id} on screen toggles off");
        }
    }
}

/// The grid badge runs the tool's command with `show: true` from Library, whose column is its own.
#[test]
fn asking_for_a_tools_panel_from_library_opens_develops_column_only() {
    for how in HIDE {
        let mut h = develop(KeymapSet::Classic);
        hide(&mut h, how);
        exec(&mut h, "module.library", json!({}));
        exec(&mut h, "panel.toggle", json!({"edge": "right", "show": false}));
        let library = column(&h);
        exec(&mut h, "panel.crop", json!({"show": true}));
        assert_eq!(h.app.ui.right, RightPanel::Crop, "{how}");
        assert!(on_screen(&h), "{how}: Develop opens with the tool's panel");
        exec(&mut h, "module.library", json!({}));
        assert_eq!(column(&h), library, "{how}: Library's column is as it was");
    }
}

#[test]
fn showing_the_panel_of_a_tool_in_use_leaves_the_tool_alone() {
    let mut h = develop(KeymapSet::Classic);
    exec(&mut h, "panel.profiles", json!({}));
    hide(&mut h, "edge");
    exec(&mut h, "panel.crop", json!({}));
    h.app.ui.tool = "guided".into();
    exec(&mut h, "panel.crop", json!({"show": true}));
    assert_eq!((h.app.ui.right, h.app.ui.tool.as_str()), (RightPanel::Crop, "guided"), "what was armed stays armed");
    exec(&mut h, "panel.crop", json!({}));
    assert_eq!(h.app.ui.right, RightPanel::Profiles, "closing still goes back to where the tool was opened from");
}
