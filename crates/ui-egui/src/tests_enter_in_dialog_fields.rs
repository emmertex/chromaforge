//! Return in a text field of a dialog with several fields does what its confirm button does: the
//! Smart Collection dialog (name and rule values), Edit Capture Time, Color Label Names, Rename
//! Photos, New Preset and its folder, and the Export screen. Where the button is off (rules that
//! don't check) Return does nothing.

use crate::headless::Headless;
use crate::state::Dialog;
use crate::{LccApp, Services};
use serde_json::json;
use std::time::Duration;

const T: Duration = Duration::from_secs(20);

fn demo() -> Headless {
    let services = Services { png: None, ..Default::default() };
    let app = LccApp::new(lcc_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1400.0, 1000.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail", "right": "edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(Duration::from_secs(120));
    h
}

fn req(h: &mut Headless, method: &str, params: serde_json::Value) {
    let r = h.request(method, params, T);
    assert_eq!(r["ok"], true, "{method}: {r}");
    h.step();
}

fn dialog(command: &str, params: serde_json::Value) -> Headless {
    let mut h = demo();
    req(&mut h, "command", json!({"command": command, "params": params}));
    h.settle(T);
    assert!(h.app.ui.dialog.is_some(), "{command} opened a dialog");
    h
}

fn smart(rules: serde_json::Value) -> Headless {
    let mut h = dialog("dialog.smartAlbum", json!({"name": "Keepers"}));
    let Some(Dialog::SmartRules { rules: r, .. }) = &mut h.app.ui.dialog else { panic!("no rule editor") };
    *r = serde_json::from_value(json!({"rules": rules})).unwrap();
    h.settle(T);
    h
}

fn smart_albums(h: &Headless) -> usize {
    h.app.session.catalog.albums().filter(|a| a.smart.is_some() && a.name == "Keepers").count()
}

fn capture_time() -> Headless {
    let mut h = dialog("dialog.captureTime", json!({"mode": "set"}));
    if let Some(Dialog::CaptureTime { time, .. }) = &mut h.app.ui.dialog {
        *time = "2026-09-30 14:05:00".into();
    }
    h
}

fn export_screen() -> Headless {
    let mut h = dialog("dialog.export", json!({}));
    let folder = std::env::temp_dir().join(format!("enter-in-export-{}", std::process::id()));
    if let Some(Dialog::Export { opts, dir, .. }) = &mut h.app.ui.dialog {
        opts.destination_mode = lcc_engine::export::DestinationMode::SpecificFolder;
        *dir = folder.to_string_lossy().into_owned();
    }
    h.settle(T);
    h
}

fn rename() -> Headless {
    let mut h = demo();
    h.app.ui.dialog = Some(Dialog::Rename { template: "{name}".into(), start: 1, texts: Default::default() });
    h.settle(T);
    h
}

fn preset_folder() -> Headless {
    let mut h = demo();
    h.app.ui.dialog = Some(Dialog::CreatePresetFolder { name: "Looks".into(), parent: None });
    h.settle(T);
    h
}

/// Click the field, type nothing more, press Return.
fn enter_in(h: &mut Headless, field: &str) {
    req(h, "ui.clickWidget", json!({"id": field}));
    assert!(h.view.ctx.egui_wants_keyboard_input(), "{field} has the keys");
    req(h, "ui.key", json!({"key": "Enter"}));
    h.settle(T);
}

/// One row per field: Return in it does what the dialog's button does. Most dialogs close; the
/// Export screen starts the export, which a headless run has no writer for: it says so (the
/// toast), where without Return it stays quiet.
#[test]
fn return_in_a_field_of_each_dialog_confirms_it() {
    type Row = (&'static str, fn() -> Headless, &'static str, bool);
    let rows: [Row; 9] = [
        ("Smart Collection name", || smart(json!([{"field": "rating", "op": "gte", "value": 3}])), "field:smartName", false),
        ("Smart Collection rule value", || smart(json!([{"field": "title", "op": "contains", "value": "x"}])), "field:rules-0", false),
        ("Edit Capture Time", capture_time, "field:captureTime", false),
        ("Color Label Names", || dialog("dialog.labelNames", json!({})), "field:labelName-red", false),
        ("Rename Photos template", rename, "field:renameTemplate", false),
        ("New Preset name", || dialog("dialog.createPreset", json!({})), "field:presetName", false),
        ("New Preset folder name", preset_folder, "field:presetFolderName", false),
        ("Export: folder", export_screen, "field:exportFolder", true),
        ("Export: subfolder", export_screen, "field:exportSubfolder", true),
    ];
    let mut wrong = Vec::new();
    for (what, make, field, starts_export) in rows {
        let mut h = make();
        assert!(h.app.ui.toast().is_none(), "{what}: nothing said yet");
        enter_in(&mut h, field);
        let confirmed = if starts_export { h.app.ui.toast().is_some() } else { h.app.ui.dialog.is_none() };
        if !confirmed {
            wrong.push(format!("{what}: Return did not confirm"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn return_in_the_smart_collection_name_saves_the_collection() {
    let mut h = smart(json!([{"field": "rating", "op": "gte", "value": 3}]));
    enter_in(&mut h, "field:smartName");
    assert_eq!(smart_albums(&h), 1, "the Smart Collection was created");
}

/// Rules that don't check leave the button off, and Return does nothing: no collection, the
/// dialog open with its marked problems, the field still holding the keys.
#[test]
fn return_with_rules_that_dont_check_does_nothing() {
    let mut h = smart(json!([{"field": "album", "op": "isNot", "value": null}]));
    enter_in(&mut h, "field:smartName");
    assert!(matches!(h.app.ui.dialog, Some(Dialog::SmartRules { .. })), "the dialog stays open");
    assert_eq!(smart_albums(&h), 0, "nothing was created");
    assert!(h.view.ctx.egui_wants_keyboard_input(), "the field keeps the keys");
}

/// Return in the rule's value ends its edit and then saves, when the rules check.
#[test]
fn return_in_a_rule_value_ends_the_edit_and_saves() {
    let mut h = smart(json!([{"field": "title", "op": "contains", "value": ""}]));
    req(&mut h, "ui.clickWidget", json!({"id": "field:rules-0"}));
    req(&mut h, "ui.text", json!({"text": "sunset"}));
    req(&mut h, "ui.key", json!({"key": "Enter"}));
    h.settle(T);
    assert!(h.app.ui.dialog.is_none(), "the dialog closed");
    assert_eq!(smart_albums(&h), 1, "the collection was saved");
    let saved = h.app.session.catalog.albums().find(|a| a.name == "Keepers").and_then(|a| a.smart.as_ref().map(|s| format!("{s:?}")));
    assert!(saved.is_some_and(|s| s.contains("sunset")), "with the typed value");
}

/// The multi-line watermark text still takes a new line on Return.
#[test]
fn return_in_the_multiline_watermark_text_still_starts_a_line() {
    let mut h = dialog("dialog.watermark", json!({}));
    req(&mut h, "ui.clickWidget", json!({"id": "field:watermarkText"}));
    req(&mut h, "ui.text", json!({"text": "a"}));
    req(&mut h, "ui.key", json!({"key": "Enter"}));
    req(&mut h, "ui.text", json!({"text": "b"}));
    h.settle(T);
    let Some(Dialog::Watermark { wm, .. }) = &h.app.ui.dialog else { panic!("the Watermark dialog closed") };
    assert!(wm.text.contains("a\nb"), "the text is {:?}", wm.text);
}

/// Esc closes each of these dialogs as it did.
#[test]
fn esc_in_a_field_still_closes_each_dialog() {
    for (what, make, field) in [
        ("Smart Collection", (|| smart(json!([{"field": "rating", "op": "gte", "value": 3}]))) as fn() -> Headless, "field:smartName"),
        ("Edit Capture Time", capture_time, "field:captureTime"),
        ("New Preset", || dialog("dialog.createPreset", json!({})), "field:presetName"),
    ] {
        let mut h = make();
        req(&mut h, "ui.clickWidget", json!({"id": field}));
        req(&mut h, "ui.key", json!({"key": "Escape"}));
        h.settle(T);
        assert!(h.app.ui.dialog.is_none(), "{what}: Esc closed the dialog");
    }
}

/// The Export module (the settings column beside the preview) starts the export on Return in a
/// settings field, as its button does. A headless run has no writer, so it says so in the status
/// line, where without Return it stays quiet.
#[test]
fn return_in_a_field_of_the_export_module_starts_the_export() {
    let mut h = demo();
    req(&mut h, "engine.execute", json!({"command": "module.export", "params": {}}));
    h.settle(T);
    assert!(h.app.ui.status.is_empty(), "nothing said yet: {:?}", h.app.ui.status);
    enter_in(&mut h, "field:exportSubfolder");
    assert!(!h.app.ui.status.is_empty(), "Return started the export, which the headless run could not write");
}
