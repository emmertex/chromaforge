//! The windows the app keeps across restarts, in the app itself (docs/dialog-windows.md).

use std::time::Duration;

use egui::{Rect, Vec2, vec2};
use serde_json::json;

use super::*;
use crate::headless::Headless;
use crate::{LccApp, Services, UiState};

const T: Duration = Duration::from_secs(60);
const SIZE: [f32; 2] = [1600.0, 1000.0];

fn start(ui: UiState, size: [f32; 2]) -> Headless {
    let mut app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    app.ui = ui;
    let mut h = Headless::new(app, size, 1.0);
    h.settle(T);
    h
}

/// What the settings file would hold.
fn file(h: &Headless) -> Value {
    serde_json::to_value(&h.app.ui).expect("the settings")
}

fn restart(h: &Headless) -> Headless {
    start(serde_json::from_value(file(h)).expect("read back"), SIZE)
}

fn run(h: &mut Headless, command: &str, params: Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    for _ in 0..6 {
        h.step();
    }
}

/// Opens the window `which`, and says its egui id.
fn open(h: &mut Headless, which: &str) -> Id {
    match which {
        "settings" => run(h, "app.settings", json!({"tab": "general"})),
        "histogram" => run(h, "view.histogram.float", json!({"on": true})),
        "masks" => {
            run(h, "module.develop", json!({}));
            // (the command would close the panel a restart opened again)
            if h.app.ui.right != crate::state::RightPanel::Masking {
                run(h, "panel.masking", json!({}));
            }
            for x in [0.3, 0.5, 0.7] {
                run(h, "mask.add", json!({"kind": "radial", "center": [x, 0.5], "rx": 0.2, "ry": 0.2}));
            }
            run(h, "view.masksDetached", json!({"on": true}));
        }
        manager => run(h, &format!("dialog.{manager}"), json!({})),
    }
    Id::new(match which {
        "settings" => crate::settings_screen::LAYER,
        "histogram" => "histogramWindow",
        "masks" => "maskListWindow",
        "presetsManager" => crate::panels::presets_manager::WINDOW,
        _ => crate::panels::profile_manager::WINDOW,
    })
}

fn rect(h: &Headless, id: Id) -> Rect {
    h.view.ctx.memory(|m| m.area_rect(id)).expect("the window")
}

fn drag(h: &mut Headless, from: egui::Pos2, by: Vec2) {
    let r = h.request("ui.drag", json!({"x": from.x, "y": from.y, "toX": from.x + by.x, "toY": from.y + by.y}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..8 {
        h.step();
    }
}

/// Moves the window and makes it narrower; where it is then. (A drag has ten steps, each rounded to a point.)
fn arrange(h: &mut Headless, id: Id) -> Rect {
    let was = rect(h, id);
    drag(h, egui::pos2(was.center().x, was.top() + 9.0), vec2(-70.0, 20.0));
    let moved = rect(h, id);
    assert!((moved.min - was.min - vec2(-70.0, 20.0)).length() < 1.5, "moved: {was:?} to {moved:?}");
    drag(h, egui::pos2(moved.right() - 1.0, moved.center().y), vec2(-40.0, 0.0));
    let now = rect(h, id);
    assert!((now.width() - moved.width() + 40.0).abs() < 1.5, "narrower: {moved:?} to {now:?}");
    now
}

fn same(a: Rect, b: Rect) -> bool {
    (a.min - b.min).length() < 1.5 && (a.width() - b.width()).abs() < 1.5
}

const KEPT: [&str; 5] = ["settings", "presetsManager", "profileManager", "histogram", "masks"];

#[test]
fn settings_the_managers_the_histogram_and_the_masks_are_where_they_were_after_a_restart() {
    for which in KEPT {
        let mut h = start(UiState::default(), SIZE);
        let id = open(&mut h, which);
        let usual = rect(&h, id);
        assert!(h.app.ui.kept_windows.is_empty(), "{which}: nobody has moved it");
        let left = arrange(&mut h, id);
        let saved = file(&h);
        assert_eq!(saved["keptWindows"].as_object().map(|m| m.keys().cloned().collect::<Vec<_>>()), Some(vec![which.to_string()]));
        let mut h = restart(&h);
        let id = open(&mut h, which);
        let again = rect(&h, id);
        assert!(same(again, left), "{which}: {left:?}, then {again:?}");
        for _ in 0..20 {
            h.step();
        }
        assert_eq!(rect(&h, id), again, "{which}: and it stays");
        assert_eq!(file(&h)["keptWindows"], saved["keptWindows"], "{which}: opening it changes nothing");
        assert!(!same(usual, left), "{which}");
    }
}

#[test]
fn a_smaller_app_window_moves_a_kept_palette_in_and_a_larger_one_puts_it_back() {
    for which in ["histogram", "masks"] {
        let mut h = start(UiState::default(), SIZE);
        let id = open(&mut h, which);
        let left = arrange(&mut h, id);
        let saved = h.app.ui.kept_windows.clone();
        h.size = vec2(900.0, 560.0);
        for _ in 0..8 {
            h.step();
        }
        let small = rect(&h, id);
        assert!(Rect::from_min_size(egui::Pos2::ZERO, h.size).contains_rect(small), "{which}: {small:?}");
        assert_eq!(h.app.ui.kept_windows, saved, "{which}");
        h.size = SIZE.into();
        for _ in 0..8 {
            h.step();
        }
        let back = rect(&h, id);
        assert!(same(back, left), "{which}: {left:?}, then {back:?}");
    }
}

#[test]
fn a_mask_list_made_shorter_or_taller_than_its_list_keeps_that_height() {
    let mut h = start(UiState::default(), SIZE);
    let id = open(&mut h, "masks");
    let whole = rect(&h, id);
    let bottom = |r: Rect| egui::pos2(r.center().x, r.bottom() - 1.0);
    drag(&mut h, bottom(whole), vec2(0.0, -40.0));
    let short = rect(&h, id);
    assert!((whole.height() - short.height() - 40.0).abs() < 1.5, "{whole:?} to {short:?}");
    let mut again = restart(&h);
    let id = open(&mut again, "masks");
    assert!((rect(&again, id).height() - short.height()).abs() < 1.5, "{short:?}, then {:?}", rect(&again, id));
    // more room than three masks need: the window is as tall as they are, and grows into it with more of them
    drag(&mut again, bottom(short), vec2(0.0, 300.0));
    assert!((rect(&again, id).height() - whole.height()).abs() < 1.5, "{:?}", rect(&again, id));
    let mut h = restart(&again);
    let id = open(&mut h, "masks");
    let before = rect(&h, id).height();
    for x in [0.35, 0.45, 0.55, 0.65] {
        run(&mut h, "mask.add", json!({"kind": "radial", "center": [x, 0.5], "rx": 0.1, "ry": 0.1}));
    }
    assert!(rect(&h, id).height() > before + 60.0, "{before} to {:?}", rect(&h, id));
}

#[test]
fn the_reset_command_puts_every_window_back() {
    for which in KEPT {
        let mut h = start(UiState::default(), SIZE);
        let id = open(&mut h, which);
        let usual = rect(&h, id);
        let left = arrange(&mut h, id);
        run(&mut h, "view.resetWindows", json!({}));
        assert!(h.app.ui.kept_windows.is_empty(), "{which}");
        // (egui knows a palette by a new id after it)
        let id = if matches!(which, "histogram" | "masks") { id.with(("reset", 1_u64)) } else { id };
        let now = rect(&h, id);
        assert!(same(now, usual), "{which}: {usual:?}, left at {left:?}, then {now:?}");
        let mut h = restart(&h);
        let id = open(&mut h, which);
        assert!(same(rect(&h, id), usual), "{which}: after a restart too");
    }
    // one kept until the app quits
    let mut h = start(UiState::default(), SIZE);
    let actions = Id::new("actions-panel");
    run(&mut h, "panel.actions", json!({}));
    let usual = rect(&h, actions);
    drag(&mut h, egui::pos2(usual.center().x, usual.top() + 9.0), vec2(150.0, 90.0));
    assert!(!same(rect(&h, actions), usual));
    assert!(h.app.ui.kept_windows.is_empty(), "it isn't saved");
    run(&mut h, "view.resetWindows", json!({}));
    let now = rect(&h, actions.with(("reset", 1_u64)));
    assert!((now.min - usual.min).length() < 1.5, "{usual:?}, then {now:?}");
}

#[test]
fn the_sizes_an_earlier_version_saved_are_taken_over_once() {
    let old = json!({"presetsManagerSize": [700.0, 500.0], "profileManagerSize": [710.0, 510.0], "settings": {"settingsSize": [800.0, 600.0]}});
    let mut h = start(serde_json::from_value(old).expect("an older file"), SIZE);
    // (not lost by a run that doesn't open them, nor by one whose app window is so narrow that they open as sheets)
    h = restart(&h);
    h.size = vec2(420.0, 800.0);
    run(&mut h, "dialog.presetsManager", json!({}));
    run(&mut h, "dialog.profileManager", json!({}));
    h = restart(&h);
    for (which, width) in [("presetsManager", 700.0), ("profileManager", 710.0), ("settings", 800.0)] {
        let id = open(&mut h, which);
        let r = rect(&h, id);
        let frame = if which == "settings" { r.width() - width } else { 0.0 };
        assert!((r.width() - width - frame).abs() < 1.5 && (0.0..60.0).contains(&frame), "{which}: {r:?}");
        assert!((r.center() - egui::pos2(800.0, 500.0)).length() < 40.0, "{which}: in the middle: {r:?}");
        h.app.ui.dialog = None;
        h.step();
        h.step();
    }
    let now = file(&h);
    assert!(now.get("presetsManagerSize").is_none() && now.get("profileManagerSize").is_none(), "their own fields are gone");
    assert!(now["settings"].get("settingsSize").is_none());
    assert_eq!(now["keptWindows"]["presetsManager"]["size"], json!([700.0, 500.0]));
}

#[test]
fn a_reset_also_forgets_the_sizes_of_an_earlier_version() {
    let usual = {
        let mut h = start(UiState::default(), SIZE);
        KEPT[..3]
            .iter()
            .map(|which| {
                let id = open(&mut h, which);
                let r = rect(&h, id);
                h.app.ui.dialog = None;
                h.step();
                r
            })
            .collect::<Vec<_>>()
    };
    let old = json!({"presetsManagerSize": [700.0, 500.0], "profileManagerSize": [710.0, 510.0], "settings": {"settingsSize": [800.0, 600.0]}});
    let mut h = start(serde_json::from_value(old).expect("an older file"), SIZE);
    run(&mut h, "view.resetWindows", json!({}));
    for (which, usual) in KEPT.iter().zip(usual) {
        let id = open(&mut h, which);
        assert!(same(rect(&h, id), usual), "{which}: {usual:?}, then {:?}", rect(&h, id));
        h.app.ui.dialog = None;
        h.step();
    }
}

#[test]
fn a_damaged_size_of_an_earlier_version_is_left_out() {
    let ctx = egui::Context::default();
    for bad in [[f32::NAN, 500.0], [f32::INFINITY, 500.0], [-4.0, 500.0], [0.0, 0.0], [1e9, 500.0]] {
        let mut ui = UiState { presets_manager_size: Some(bad), profile_manager_size: Some(bad), ..Default::default() };
        ui.settings.settings_size = Some([f32::NAN, f32::MAX]);
        take_over(&ctx, &mut ui);
        assert!(ui.kept_windows.is_empty(), "{bad:?}: {:?}", ui.kept_windows);
        assert!(ui.presets_manager_size.is_none() && ui.profile_manager_size.is_none() && ui.settings.settings_size.is_none());
    }
}

#[test]
fn a_reset_while_the_app_is_hidden_is_in_its_next_screenshot() {
    // a dialog, and a palette, which egui has to forget too
    for which in ["presetsManager", "histogram"] {
        let mut h = start(UiState::default(), SIZE);
        let id = open(&mut h, which);
        let usual = rect(&h, id);
        let left = arrange(&mut h, id);
        // (a hidden app draws no frame of its own, only the screenshot's)
        crate::menus::run_ui_command(&mut h.app, "view.resetWindows", &json!({})).expect("a command").expect("runs");
        let id = if which == "histogram" { id.with(("reset", 1_u64)) } else { id };
        let main = h.view.ctx.clone();
        for _ in 0..3 {
            h.app.headless_screenshot(&main, false);
            let shadow = h.app.shadow.as_ref().expect("the screenshot's view");
            let now = shadow.ctx.memory(|m| m.area_rect(id)).expect("the window");
            assert!(same(now, usual), "{which}: {usual:?}, left at {left:?}, then {now:?}");
        }
        h.step();
        h.step();
        assert!(same(rect(&h, id), usual), "{which}: and in the window once it shows");
    }
}

#[test]
fn a_drag_is_written_to_the_settings_when_it_ends() {
    let ctx = egui::Context::default();
    let mut settings = KeptWindows::default();
    let key = Key::Saved("one".into());
    let mut frame = |events: Vec<egui::Event>, at: Option<egui::Pos2>| {
        ctx.begin_pass(egui::RawInput { events, ..Default::default() });
        sync(&ctx, &mut settings);
        if at.is_some() {
            give(&ctx, &key, |g| g.at = at);
        }
        ctx.end_pass().textures_delta.clear();
        settings.get("one").at
    };
    let button = |pressed| egui::Event::PointerButton {
        pos: egui::pos2(5.0, 5.0),
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    };
    frame(vec![button(true)], Some(egui::pos2(10.0, 10.0)));
    assert_eq!(frame(vec![], Some(egui::pos2(20.0, 20.0))), None, "still dragging");
    assert_eq!(frame(vec![button(false)], None), Some(egui::pos2(20.0, 20.0)));
}

#[test]
fn damaged_kept_windows_cost_nothing_else_in_the_settings() {
    for damage in [json!(7), json!("x"), json!([1, 2]), json!(null), json!({"settings": 4, "nobody": {"size": [1, 2]}, "": {}})] {
        let ui: UiState =
            serde_json::from_value(json!({"keptWindows": damage, "presetsManagerSize": "wide", "leftWidth": 301.0})).expect("still read");
        assert_eq!(ui.left_width, 301.0, "{damage}");
        let mut h = start(ui, SIZE);
        open(&mut h, "settings");
    }
    let many: serde_json::Map<String, Value> = (0..5000).map(|i| (format!("w{i}"), json!({"at": [1, 2]}))).collect();
    let kept: KeptWindows = serde_json::from_value(Value::Object(many)).expect("read");
    assert_eq!(kept.0.len(), MOST);
    let long: KeptWindows = serde_json::from_value(json!({"x".repeat(5000): {"at": [1, 2]}})).expect("read");
    assert!(long.is_empty());
}

fn plugin(id: &str, commands: &Value) -> Vec<u8> {
    let manifest = json!({"id": id, "name": "Window Test", "version": "1.0.0", "commands": commands}).to_string();
    let src = format!(
        r#"(module (memory (export "memory") 2)
  (data (i32.const 16) "{m}") (data (i32.const 8192) "{{}}")
  (func (export "lcc_abi_version") (result i32) (i32.const 1))
  (func (export "lcc_manifest") (result i64) (i64.or (i64.shl (i64.const {ml}) (i64.const 32)) (i64.const 16)))
  (func (export "lcc_alloc") (param i32) (result i32) (i32.const 65536))
  (func (export "lcc_handle") (param i32 i32) (result i64) (i64.or (i64.shl (i64.const 2) (i64.const 32)) (i64.const 8192))))"#,
        m = manifest.replace('"', "\\\""),
        ml = manifest.len()
    );
    wat::parse_str(&src).expect("a module")
}

#[test]
fn a_plug_ins_dialog_behaves_as_its_manifest_says() {
    const ID: &str = "test.uiwindows";
    let dialog = json!([{"key": "k", "label": "Name", "type": "text"}]);
    let commands = json!([
        {"id": "fixed", "label": "One", "dialog": dialog, "dialogKeeps": "fixed"},
        {"id": "quit", "label": "Two", "dialog": dialog, "dialogKeeps": "untilQuit"},
        {"id": "restart", "label": "Three", "dialog": dialog, "dialogKeeps": "acrossRestarts"},
        {"id": "none", "label": "Four", "dialog": dialog},
        {"id": "odd", "label": "Five", "dialog": dialog, "dialogKeeps": "forever"},
    ]);
    let _plugin = crate::tests_plugin_guard::Installed::new(ID, &plugin(ID, &commands));
    let id = Id::new("plugin-manager").with("dialog");
    let ask = |h: &mut Headless, command: &str| {
        run(h, "plugins.runItem", json!({"plugin": ID, "command": command}));
        rect(h, id)
    };
    let cancel = |h: &mut Headless| {
        let r = h.request("ui.key", json!({"key": "Escape"}), T);
        assert_eq!(r["ok"], true, "{r}");
        for _ in 0..4 {
            h.step();
        }
    };
    for (command, until_quit, restarts) in
        [("fixed", false, false), ("quit", true, false), ("restart", true, true), ("none", true, false), ("odd", true, false)]
    {
        let mut h = start(UiState::default(), SIZE);
        let usual = ask(&mut h, command);
        drag(&mut h, egui::pos2(usual.center().x, usual.top() + 9.0), vec2(-70.0, 20.0));
        let moved = rect(&h, id);
        assert!((moved.min - usual.min - vec2(-70.0, 20.0)).length() < 1.5, "{command}: {usual:?} to {moved:?}");
        drag(&mut h, egui::pos2(moved.right() - 1.0, moved.center().y), vec2(80.0, 0.0));
        let left = rect(&h, id);
        assert_eq!(left.width() - moved.width() > 70.0, until_quit, "{command}: only a fixed one can't be made wider");
        cancel(&mut h);
        let again = ask(&mut h, command);
        assert!(same(again, if until_quit { left } else { usual }), "{command}: {usual:?}, left at {left:?}, then {again:?}");
        assert_eq!(h.app.ui.kept_windows.is_empty(), !restarts, "{command}");
        let mut h = restart(&h);
        let again = ask(&mut h, command);
        assert!(same(again, if restarts { left } else { usual }), "{command}: {left:?}, then after a restart {again:?}");
    }
}

#[test]
fn a_removed_plug_ins_windows_are_forgotten_and_no_others() {
    const ID: &str = "test.uiwindowsgone";
    let mut ui = UiState::default();
    let given = Given { size: None, at: Some(egui::pos2(10.0, 60.0)) };
    // two plug-ins may use one name; the second was removed while the app wasn't running
    for name in [plugin_window(ID, "go"), plugin_window("test.neverthere", "go"), "settings".to_string()] {
        ui.kept_windows.set(&name, given);
    }
    let names = |h: &Headless| h.app.ui.kept_windows.0.keys().cloned().collect::<Vec<_>>();
    let mut h = {
        let _plugin = crate::tests_plugin_guard::Installed::new(ID, &plugin(ID, &json!([])));
        let mut h = start(ui, SIZE);
        for _ in 0..200 {
            if names(&h).len() == 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
            h.step();
        }
        assert_eq!(names(&h), [plugin_window(ID, "go"), "settings".to_string()]);
        h
    };
    // (it doesn't wait for the plug-in manager, which another test may be using)
    for _ in 0..200 {
        h.step();
        if names(&h).len() == 1 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(names(&h), ["settings"]);
    assert_eq!(given_at(&h, &plugin_window(ID, "go")), None, "nor is it written back");
}

fn given_at(h: &Headless, name: &str) -> Option<egui::Pos2> {
    given(&h.view.ctx, &Key::Saved(name.to_string())).at
}

#[test]
fn plug_ins_cant_fill_the_settings_with_windows() {
    let mut kept = KeptWindows::default();
    let given = Given { size: None, at: Some(egui::pos2(10.0, 60.0)) };
    kept.set("settings", given);
    for i in 0..500 {
        let name = plugin_window("test.many", &format!("c{i}"));
        kept.set(&name, given);
        assert_eq!(kept.get(&name), given, "the one in use is kept");
    }
    assert_eq!(kept.0.len(), MOST_OF_PLUGINS + 1);
    assert_eq!(kept.get("settings"), given);
    let longest = plugin_window(&"p".repeat(64), &"c".repeat(64));
    kept.set(&longest, given);
    assert_eq!(kept.get(&longest), given, "the longest ids a manifest may have");
}
