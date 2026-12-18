use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(30);

fn demo(size: [f32; 2]) -> Headless {
    let app = LccApp::new(lcc_engine::Session::new(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, size, 1.0);
    h.settle(T);
    h
}

fn open(h: &mut Headless, command: &str, params: serde_json::Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    assert!(h.app.ui.dialog.is_some(), "{command} opens a dialog");
    h.settle(T);
}

fn dialog_width(h: &Headless) -> f32 {
    let dialog = h.app.ui.dialog.as_ref().expect("a dialog");
    let id = crate::panels::dialogs::window_id(dialog);
    h.view.ctx.memory(|m| m.area_rect(id)).map(|r| r.width()).expect("the dialog's window")
}

#[test]
fn small_dialogs_stay_their_size_after_a_wide_one() {
    let mut h = demo([3200.0, 1400.0]);

    open(&mut h, "dialog.presetsManager", json!({}));
    let wide = dialog_width(&h);
    assert!(wide >= 600.0, "the Presets Manager is wide: {wide}");
    h.app.ui.dialog = None;
    h.settle(T);
    for command in ["dialog.newAlbum", "dialog.newFolder"] {
        open(&mut h, command, json!({"name": "Ceremony"}));
        let w = dialog_width(&h);
        assert!(w < 560.0, "{command}: {w} points wide after a {wide}-point dialog, on a 3200-point window");

        if let Some(crate::state::Dialog::NewAlbum { name, .. }) = h.app.ui.dialog.as_mut() {
            *name = "A very long collection name for the ceremony and the speeches after it".into();
        }
        h.settle(T);
        assert!(dialog_width(&h) < 560.0, "{command}: {} after a long name", dialog_width(&h));
        h.app.ui.dialog = None;
        h.settle(T);
    }

    open(&mut h, "dialog.presetsManager", json!({}));
    assert!(dialog_width(&h) >= 600.0, "{} vs {wide}", dialog_width(&h));
}

#[test]
fn no_dialog_is_wider_than_a_small_window() {
    let mut h = demo([800.0, 600.0]);
    for command in ["dialog.presetsManager", "dialog.newAlbum"] {
        open(&mut h, command, json!({}));
        assert!(dialog_width(&h) <= 800.0, "{command}: {} fits an 800-point window", dialog_width(&h));
        h.app.ui.dialog = None;
        h.settle(T);
    }
}

/// The Export dialog keeps its width while the pointer moves over it (it once grew with every frame: a full-width
/// row fed the window's own width back into it).
#[test]
fn the_export_dialog_keeps_its_width_while_the_pointer_moves() {
    for dense in [false, true] {
        let mut h = demo([1600.0, 1000.0]);
        h.app.ui.settings.compact_layout = dense;
        open(&mut h, "dialog.export", json!({}));
        h.step();
        h.step();
        let first = dialog_width(&h);
        for i in 0..60 {
            let y = 200.0 + (i % 20) as f32 * 25.0;
            h.events.push(egui::Event::PointerMoved(egui::pos2(800.0, y)));
            h.step();
        }
        let last = dialog_width(&h);
        assert!((last - first).abs() < 0.5, "dense={dense}: the Export dialog went from {first} to {last} points wide");
    }
}

/// The Export dialog keeps its width while the pointer moves over it (it once grew with every frame: a full-width
/// row fed the window's own width back into it).
#[test]
fn the_export_dialog_keeps_its_width_while_the_pointer_moves() {
    for dense in [false, true] {
        let mut h = demo([1600.0, 1000.0]);
        h.app.ui.settings.compact_layout = dense;
        open(&mut h, "dialog.export", json!({}));
        h.step();
        h.step();
        let first = dialog_width(&h);
        for i in 0..60 {
            let y = 200.0 + (i % 20) as f32 * 25.0;
            h.events.push(egui::Event::PointerMoved(egui::pos2(800.0, y)));
            h.step();
        }
        let last = dialog_width(&h);
        assert!((last - first).abs() < 0.5, "dense={dense}: the Export dialog went from {first} to {last} points wide");
    }
}
