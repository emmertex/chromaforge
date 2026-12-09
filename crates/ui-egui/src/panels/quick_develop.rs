//! The Library module's Quick Develop panel (Classic): changes for every selected photo at once.
//! The arrows add a step to each photo's own value (`develop.quickAdjust`); the menus and Auto
//! Tone set one choice on each (`develop.quickSet`); each click is one undo step.

use crate::json_ext::JsonExt as _;
use serde_json::json;

use crate::LccApp;
use crate::theme::Tokens;
use crate::widgets::register;

/// Crop ratios offered (value for `crop.aspect`, label).
const RATIOS: &[(&str, &str)] = &[
    ("original", "Original"),
    ("free", "Free"),
    ("1x1", "1 × 1"),
    ("4x5", "4 × 5 / 8 × 10"),
    ("8.5x11", "8.5 × 11"),
    ("5x7", "5 × 7"),
    ("2x3", "2 × 3 / 4 × 6"),
    ("4x3", "4 × 3"),
    ("16x9", "16 × 9"),
    ("16x10", "16 × 10"),
];

/// White balance choices (`develop.wb` modes).
const WB: &[(&str, &str)] = &[
    ("asShot", "As Shot"),
    ("auto", "Auto"),
    ("daylight", "Daylight"),
    ("cloudy", "Cloudy"),
    ("shade", "Shade"),
    ("tungsten", "Tungsten"),
    ("fluorescent", "Fluorescent"),
    ("flash", "Flash"),
];

/// The step rows: (label, control, small step, big step).
pub(crate) const WB_ROWS: &[(&str, &str, f64, f64)] = &[("Temperature", "wb.temp", 100.0, 500.0), ("Tint", "wb.tint", 2.0, 10.0)];
pub(crate) const TONE_ROWS: &[(&str, &str, f64, f64)] = &[
    ("Exposure", "light.exposure", 1.0 / 3.0, 1.0),
    ("Contrast", "light.contrast", 5.0, 20.0),
    ("Highlights", "light.highlights", 5.0, 20.0),
    ("Shadows", "light.shadows", 5.0, 20.0),
    ("Whites", "light.whites", 5.0, 20.0),
    ("Blacks", "light.blacks", 5.0, 20.0),
];
pub(crate) const PRESENCE_ROWS: &[(&str, &str, f64, f64)] = &[("Clarity", "effects.clarity", 5.0, 20.0), ("Vibrance", "color.vibrance", 5.0, 20.0)];

pub fn show(app: &mut LccApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let n = app.session.selected().len();
    if n == 0 {
        ui.label(egui::RichText::new(crate::i18n::tr("No photo selected")).color(t.text_dim));
        return;
    }
    ui.label(egui::RichText::new(crate::i18n::tr_format!("{n} selected", n = n)).size(11.5).color(t.text_dim));
    // Saved Preset
    // Only the rows in view are built: a collection imported whole is thousands of presets.
    let session = &app.session;
    if let Some(p) = choice_row(ui, "qd-preset", "Saved Preset", "Choose…", |ui| {
        crate::panels::presets::picker_rows(ui, "qd-preset", session, None).map(|id| json!({"preset": id}))
    }) {
        quick_set(app, ui, p);
    }
    // Crop Ratio
    if let Some(p) = choice_row(ui, "qd-crop", "Crop Ratio", "Choose…", |ui| {
        let mut pick = None;
        for (v, label) in RATIOS {
            if ui.button(crate::i18n::tr(label)).clicked() {
                pick = Some(json!({"aspect": v}));
            }
        }
        pick
    }) {
        quick_set(app, ui, p);
    }
    // Treatment
    if let Some(p) = choice_row(ui, "qd-treatment", "Treatment", "Choose…", |ui| {
        let mut pick = None;
        if ui.button(crate::i18n::tr("Color")).clicked() {
            pick = Some(json!({"treatment": "color"}));
        }
        if ui.button(crate::i18n::tr("Black & White")).clicked() {
            pick = Some(json!({"treatment": "bw"}));
        }
        pick
    }) {
        quick_set(app, ui, p);
    }
    ui.add_space(6.0);
    sub_header(ui, "White Balance");
    if let Some(p) = choice_row(ui, "qd-wb", "White Balance", "Choose…", |ui| {
        let mut pick = None;
        for (v, label) in WB {
            if ui.button(crate::i18n::tr(label)).clicked() {
                pick = Some(json!({"wb": v}));
            }
        }
        pick
    }) {
        quick_set(app, ui, p);
    }
    steps(app, ui, WB_ROWS);
    ui.add_space(6.0);
    sub_header(ui, "Tone Control");
    let r = ui.add(egui::Button::new(crate::i18n::tr("Auto Tone")).min_size(egui::vec2(ui.available_width() - 1.0, 22.0)));
    register(ui.ctx(), "button:qd-autoTone", r.rect);
    if r.clicked() {
        quick_set(app, ui, json!({"autoTone": true}));
    }
    steps(app, ui, TONE_ROWS);
    steps(app, ui, PRESENCE_ROWS);
    ui.add_space(6.0);
    let r = ui.add(egui::Button::new(crate::i18n::tr("Reset All")).min_size(egui::vec2(ui.available_width() - 1.0, 22.0)));
    register(ui.ctx(), "button:qd-reset", r.rect);
    if r.on_hover_text(crate::i18n::tr("Reset the selected photos' edits")).clicked()
        && let Err(e) = app.run("develop.reset", json!({}))
    {
        app.toast_error(ui.ctx(), e);
    }
}

fn quick_set(app: &mut LccApp, ui: &egui::Ui, p: serde_json::Value) {
    let preset = p.get("preset").and_then(serde_json::Value::as_str).map(|id| {
        app.session
            .presets
            .iter()
            .find(|pr| pr.id == id)
            .map_or_else(|| id.to_string(), |pr| crate::i18n::builtin_label(&pr.name, pr.builtin).to_string())
    });
    match app.run("develop.quickSet", p) {
        Ok(r) => {
            if let Some(e) = r.field("errors").as_array().and_then(|a| a.first()).and_then(|e| e.as_str()) {
                app.toast_error(ui.ctx(), e.to_string());
            }
            // a preset applied without the masks this build can't compute is said so, as the Presets panel does
            if let Some(m) = skipped_message(preset.as_deref().unwrap_or_default(), &r) {
                app.toast(ui.ctx(), m);
            }
        }
        Err(e) => app.toast_error(ui.ctx(), e),
    }
}

/// The notice for a preset applied minus some masks: `quickSet`'s `skipped` names them. `None` when it
/// left nothing out (or the reply has no such list). Reads as the Presets panel's own toast does.
fn skipped_message(name: &str, reply: &serde_json::Value) -> Option<String> {
    let skipped: Vec<&str> = reply.get("skipped").and_then(serde_json::Value::as_array)?.iter().filter_map(serde_json::Value::as_str).collect();
    (!skipped.is_empty()).then(|| {
        crate::i18n::tr_format!("Preset: {name}. Skipped AI masks this build can't compute: {masks}", name = name, masks = skipped.join(", "))
    })
}

fn sub_header(ui: &mut egui::Ui, title: &str) {
    let t = Tokens::get(ui.ctx());
    ui.label(egui::RichText::new(crate::i18n::tr(title)).size(11.5).strong().color(t.text_label));
}

/// A label and a menu button; the menu returns the `develop.quickSet` params of the choice.
fn choice_row(
    ui: &mut egui::Ui,
    id: &str,
    label: &str,
    button: &str,
    menu: impl FnOnce(&mut egui::Ui) -> Option<serde_json::Value>,
) -> Option<serde_json::Value> {
    let t = Tokens::get(ui.ctx());
    let mut out = None;
    ui.horizontal(|ui| {
        ui.add_sized([84.0, 20.0], egui::Label::new(egui::RichText::new(crate::i18n::tr(label)).size(11.5).color(t.text_dim)).truncate());
        let r = ui.add(
            egui::Button::new(egui::RichText::new(crate::i18n::tr(button)).size(11.5))
                .min_size(egui::vec2((ui.available_width() - 1.0).max(40.0), 20.0)),
        );
        register(ui.ctx(), format!("button:{id}"), r.rect);
        // (clicks inside keep it open: the preset picker's groups fold and its stars toggle; a
        // choice closes it)
        egui::Popup::menu(&r).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
            if let Some(v) = menu(ui) {
                out = Some(v);
                ui.close();
            }
        });
    });
    out
}

/// Rows of ◀◀ ◀ ▶ ▶▶ step buttons (`button:qd-<control>-<i>`, i = 0..3 from the left).
fn steps(app: &mut LccApp, ui: &mut egui::Ui, rows: &[(&str, &str, f64, f64)]) {
    let t = Tokens::get(ui.ctx());
    for (label, ctl, small, big) in rows {
        ui.horizontal(|ui| {
            ui.add_sized([84.0, 20.0], egui::Label::new(egui::RichText::new(crate::i18n::tr(label)).size(11.5).color(t.text_dim)).truncate());
            let gap = ui.spacing().item_spacing.x;
            let bw = ((ui.available_width() - 3.0 * gap - 1.0) / 4.0).clamp(14.0, 40.0);
            for (i, (txt, d)) in [("◀◀", -big), ("◀", -small), ("▶", *small), ("▶▶", *big)].into_iter().enumerate() {
                let r = ui.add(egui::Button::new(egui::RichText::new(txt).size(10.0)).min_size(egui::vec2(bw, 20.0)));
                register(ui.ctx(), format!("button:qd-{ctl}-{i}"), r.rect);
                if r.on_hover_text(crate::i18n::tr_format!("{label} {d:+} on every selected photo", d = round(d), label = crate::i18n::tr(label)))
                    .clicked()
                    && let Err(e) = app.run("develop.quickAdjust", json!({"control": ctl, "delta": d}))
                {
                    app.toast_error(ui.ctx(), e);
                }
            }
        });
    }
}

fn round(d: f64) -> f64 {
    (d * 100.0).round() / 100.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A preset applied minus some masks says which (as the Presets panel does); one that left nothing
    /// out, or a reply with no list at all, says nothing.
    #[test]
    fn a_preset_applied_without_some_masks_names_them() {
        let said = skipped_message("Portrait", &json!({"changed": 2, "failed": 0, "skipped": ["Subject", "Sky"]})).unwrap_or_default();
        assert!(said.contains("Portrait") && said.contains("Subject, Sky"), "{said}");
        assert_eq!(skipped_message("Portrait", &json!({"changed": 2, "skipped": []})), None);
        assert_eq!(skipped_message("Portrait", &json!({"changed": 2})), None);
        assert_eq!(skipped_message("Portrait", &json!({"skipped": "Sky"})), None, "not a list: nothing to name");
        assert_eq!(skipped_message("Portrait", &json!(null)), None);
    }
}
