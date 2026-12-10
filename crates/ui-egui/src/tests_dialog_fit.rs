use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);

fn demo(size: [f32; 2]) -> Headless {
    let services = Services { png: None, write_shared: Some(std::sync::Arc::new(|_: &str, _: &[u8]| Ok(()))), ..Default::default() };
    let app = LccApp::new(lcc_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, size, 1.0);

    h.settle(T);
    h
}

fn rect(h: &Headless, id: &str) -> egui::Rect {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r).unwrap_or_else(|| panic!("no widget {id}"))
}

fn open(h: &mut Headless, command: &str) {
    let r = h.request("engine.execute", json!({"command": command, "params": {}}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    assert!(h.app.ui.dialog.is_some(), "{command} opens a dialog");
    h.settle(T);
}

fn assert_fits(h: &Headless, what: &str) {
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, h.size);
    if matches!(h.app.ui.dialog, Some(crate::state::Dialog::Settings { .. })) {

        for id in ["settings:back", "settings:rows"] {
            let r = rect(h, id);
            assert!(screen.contains_rect(r), "{what}: {id} {r:?} runs off the {screen:?} window");
        }
        return;
    }
    let dialog = rect(h, "dialog:window");
    assert!(screen.contains_rect(dialog), "{what}: dialog {dialog:?} runs off the {screen:?} window");
    let mut buttons = vec!["button:dialogOk"];
    if h.app.widgets.iter().any(|(w, _)| w == "button:dialogCancel") {
        buttons.push("button:dialogCancel");
    }
    for b in buttons {
        let r = rect(h, b);
        assert!(dialog.contains_rect(r), "{what}: {b} {r:?} is outside the dialog {dialog:?}");
    }
}

fn export_dialog(size: [f32; 2]) -> Headless {
    let mut h = demo(size);
    open(&mut h, "dialog.export");
    if let Some(crate::state::Dialog::Export { opts, full_size, resize, dir, .. }) = &mut h.app.ui.dialog {
        opts.destination_mode = lcc_engine::export::DestinationMode::SpecificFolder;
        *full_size = false;
        *resize = lcc_engine::export::Resize::long_edge(64);
        *dir = "/lc-test-out".into();
    }
    h.settle(T);
    h
}

#[test]
fn export_dialog_fits_a_short_window_and_its_button_exports() {
    for size in [[1366.0, 690.0], [1366.0, 520.0]] {
        let mut h = export_dialog(size);
        assert_fits(&h, &format!("Export at {size:?}"));
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, h.size);
        assert!(screen.contains_rect(rect(&h, "button:dialogCancel")), "Cancel is on screen at {size:?}");
        let r = h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        h.step();
        assert!(h.app.ui.dialog.is_none(), "Export closed the dialog at {size:?}");
        assert!(h.app.export.is_some() || h.app.last_export_result.is_some(), "Export started at {size:?}");
        assert!(h.step_until(Duration::from_secs(60), |h| h.app.export.is_none()));
    }
}

#[test]
fn long_dialogs_fit_a_short_window_and_a_list_shrinks() {
    let mut h = demo([1000.0, 320.0]);

    {
        for command in [
            "dialog.copySettings",
            "dialog.pasteSettings",
            "dialog.createPreset",
            "dialog.contactSheet",
            "dialog.timelapse",
            "app.settings",
            "app.shortcuts",
            "app.whatsNew",
            "app.about",
            "app.systemInfo",
            "dialog.smartAlbum",
        ] {
            open(&mut h, command);
            assert_fits(&h, command);
            h.app.ui.dialog = None;
            h.settle(T);
        }
    }

    {
        let r = h.request("ui.menu.invoke", json!({"id": "dialog.qualityScan"}), T);
        assert_eq!(r["ok"], true, "{r}");
        assert!(matches!(h.app.ui.dialog, Some(crate::state::Dialog::QualityScanner { .. })), "{:?}", h.app.ui.dialog);
        h.settle(T);
        assert_fits(&h, "dialog.qualityScan");
        h.app.ui.dialog = None;
        h.settle(T);
    }

    {
        open(&mut h, "app.shortcuts");

        let room = crate::dialog_frame::max_window_height(&h.view.ctx);
        assert!(room < 460.0, "the list has less room than it would like: {room}");
        let dialog = rect(&h, "dialog:window");
        assert!(dialog.height() <= 320.0, "{dialog:?}");
    }
}

#[test]
fn gpu_status_never_moves_the_performance_controls() {
    let mut h = demo([1300.0, 820.0]);
    let r = h.request("ui.key", json!({"key": ",", "cmd": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.clickWidget", json!({"id": "button:settingsTab-performance"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let mut seen = vec![];
    for gpu in [true, false, true] {

        h.app.ui.settings.gpu = gpu;
        h.step();
        h.step();
        seen.push((gpu, rect(&h, "button:settingsMemory-2"), lcc_engine::gpu::unavailable_reason()));
    }
    let first = seen[0].1;
    assert!(seen.iter().all(|(_, r, _)| *r == first), "the memory buttons moved: {seen:?}");
}

#[test]
fn export_saves_the_typed_preset_name() {
    let mut h = export_dialog([1400.0, 1000.0]);
    if let Some(crate::state::Dialog::Export { preset_name, .. }) = &mut h.app.ui.dialog {
        *preset_name = "Client Web".into();
    }
    h.settle(T);
    let r = h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert!(h.app.ui.dialog.is_none());
    assert!(h.app.session.export_presets.iter().any(|p| p.name == "Client Web"), "saved without pressing Add");
    assert!(h.step_until(Duration::from_secs(60), |h| h.app.export.is_none()));
}
