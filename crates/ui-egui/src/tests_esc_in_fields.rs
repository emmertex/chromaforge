//! Esc in a text field of a full-window screen (Settings, Import, Export) leaves the field first; the
//! next Esc closes the screen. A dialog form keeps closing on Esc from a field (issue #1388).

use crate::headless::Headless;
use crate::state::Dialog;
use crate::{LccApp, Services};
use serde_json::json;
use std::time::Duration;

const T: Duration = Duration::from_secs(20);

fn demo(size: [f32; 2], ui: serde_json::Value) -> Headless {
    let services = Services { png: None, ..Default::default() };
    let app = LccApp::new(lcc_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, size, 1.0);
    let r = h.request("ui.set", ui, T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(Duration::from_secs(120));
    h
}

fn req(h: &mut Headless, method: &str, params: serde_json::Value) {
    let r = h.request(method, params, T);
    assert_eq!(r["ok"], true, "{method}: {r}");
    h.step();
}

fn esc(h: &mut Headless) {
    req(h, "ui.key", json!({"key": "Escape"}));
    h.step();
    h.step();
}

fn open(h: &mut Headless) -> bool {
    h.app.ui.dialog.is_some()
}

fn settings(modern: bool) -> Headless {
    settings_tab(modern, "general")
}

fn settings_tab(modern: bool, page: &str) -> Headless {
    let mut h = demo([1400.0, 1000.0], json!({"view": "detail", "right": "edit"}));
    if modern {
        req(&mut h, "engine.execute", json!({"command": "view.modernLayout", "params": {"on": true}}));
    }
    req(&mut h, "engine.execute", json!({"command": "app.settings", "params": {"tab": page}}));
    h.settle(T);
    assert!(matches!(h.app.ui.dialog, Some(Dialog::Settings { .. })), "Settings is open");
    h
}

/// What the first Esc does in a field of a container.
#[derive(Clone, Copy, Debug, PartialEq)]
enum First {
    /// It leaves the field; the container stays, and the next Esc closes it.
    LeavesTheField,
    /// A dialog form keeps closing on Esc from a field (issue #1388).
    ClosesTheDialog,
}

type Row = (&'static str, fn() -> Headless, &'static str, First);

fn import_review() -> Headless {
    let mut h = demo([1400.0, 1000.0], json!({"view": "detail", "right": "edit"}));
    let file = lcc_engine::import::ImportCandidate { path: "/photos/new.jpg".into(), ..Default::default() };
    h.app.ui.dialog = Some(Dialog::Import { opts: Box::new(crate::import::ImportDialog::new(vec![file])) });
    h.settle(T);
    h
}

fn export_screen() -> Headless {
    let mut h = demo([1400.0, 1000.0], json!({"view": "detail", "right": "edit"}));
    req(&mut h, "command", json!({"command": "dialog.export"}));
    if let Some(Dialog::Export { opts, .. }) = &mut h.app.ui.dialog {
        opts.destination_mode = lcc_engine::export::DestinationMode::SpecificFolder;
    }
    h.settle(T);
    h
}

fn new_collection() -> Headless {
    let mut h = demo([1400.0, 1000.0], json!({"view": "detail", "right": "edit"}));
    req(&mut h, "command", json!({"command": "dialog.newAlbum"}));
    h.settle(T);
    h
}

/// One row per container that can show a text field in a headless run: Esc in a field, then Esc again.
#[test]
fn the_first_esc_in_a_field_of_each_container() {
    let rows: [Row; 6] = [
        ("Settings window: search", || settings(false), "settingsSearch", First::LeavesTheField),
        ("Settings sheet: search", || settings(true), "settingsSearch", First::LeavesTheField),
        ("Settings page: an External Editing field", || settings_tab(false, "external"), "field:externalEditor", First::LeavesTheField),
        ("Import: keywords", import_review, "field:importKeywords", First::LeavesTheField),
        ("Export: folder", export_screen, "field:exportFolder", First::LeavesTheField),
        ("New Collection (a dialog form)", new_collection, "field:albumName", First::ClosesTheDialog),
    ];
    let mut wrong = Vec::new();
    for (what, make, field, first) in rows {
        let mut h = make();
        req(&mut h, "ui.clickWidget", json!({"id": field}));
        req(&mut h, "ui.text", json!({"text": "x"}));
        if !h.view.ctx.egui_wants_keyboard_input() {
            wrong.push(format!("{what}: the field never had the keys"));
            continue;
        }
        esc(&mut h);
        match first {
            First::LeavesTheField => {
                if !open(&mut h) {
                    wrong.push(format!("{what}: the first Esc closed the screen"));
                    continue;
                }
                if h.view.ctx.egui_wants_keyboard_input() {
                    wrong.push(format!("{what}: the first Esc left the field with the keys"));
                }
                esc(&mut h);
                if open(&mut h) {
                    wrong.push(format!("{what}: the next Esc did not close the screen"));
                }
            }
            First::ClosesTheDialog => {
                if open(&mut h) {
                    wrong.push(format!("{what}: the dialog stayed open on Esc"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// With no field focused one Esc still closes Settings.
#[test]
fn esc_with_no_field_focused_closes_settings() {
    let mut h = settings(false);
    esc(&mut h);
    assert!(!open(&mut h), "Esc closed Settings");
}

/// A popup open over Settings takes the first Esc, with the search field not involved.
#[test]
fn esc_with_a_dropdown_open_in_settings_closes_only_the_dropdown() {
    let mut h = settings(false);
    req(&mut h, "ui.clickWidget", json!({"id": "combo:settingsLanguage"}));
    assert!(egui::Popup::is_any_open(&h.view.ctx), "the language list is open");
    esc(&mut h);
    assert!(!egui::Popup::is_any_open(&h.view.ctx), "the first Esc closes the list");
    assert!(open(&mut h), "Settings stays open");
    esc(&mut h);
    assert!(!open(&mut h), "the next Esc closes Settings");
}

/// While Settings takes Esc for its field, nothing behind it moves: the loupe stays and so does the selection.
#[test]
fn esc_in_a_settings_field_leaves_the_photos_behind_alone() {
    let mut h = demo([1400.0, 1000.0], json!({"view": "detail", "right": "edit"}));
    h.app.ui.view = crate::state::ViewMode::Detail;
    let selected = h.app.session.selected();
    req(&mut h, "engine.execute", json!({"command": "app.settings", "params": {"tab": "general"}}));
    h.settle(T);
    req(&mut h, "ui.clickWidget", json!({"id": "settingsSearch"}));
    req(&mut h, "ui.text", json!({"text": "x"}));
    for step in ["leaves the field", "closes Settings"] {
        esc(&mut h);
        assert_eq!(h.app.ui.view, crate::state::ViewMode::Detail, "Esc that {step} keeps the loupe");
        assert_eq!(h.app.session.selected(), selected, "Esc that {step} keeps the selection");
    }
    assert!(!open(&mut h), "Settings closed");
}

/// Modern Back (the Android key) with the cursor in a Settings field leaves the field first, then closes Settings.
#[test]
fn back_in_a_settings_field_leaves_the_field_first() {
    let mut h = settings(true);
    req(&mut h, "ui.clickWidget", json!({"id": "settingsSearch"}));
    req(&mut h, "ui.text", json!({"text": "x"}));
    let view = h.app.ui.view;
    req(&mut h, "ui.key", json!({"key": "BrowserBack"}));
    h.step();
    h.step();
    assert!(open(&mut h), "the first Back only leaves the field");
    assert!(!h.view.ctx.egui_wants_keyboard_input(), "the field let go of the keys");
    h.settle(T);
    req(&mut h, "ui.key", json!({"key": "BrowserBack"}));
    h.step();
    h.step();
    assert!(!open(&mut h), "the next Back closes Settings");
    assert_eq!(h.app.ui.view, view, "the screen behind is unchanged");
}
