//! The zoom control, in the Navigator's header and on the footer toolbar: one control in two places,
//! as Lightroom Classic has it in its Navigator. Three parts: a Fit/Fill popup, a 100 % button and a
//! popup of levels that remembers the one chosen. A click on the photo (and Z / Space) toggles between
//! the Fit/Fill choice and the percentage choice (`UiState::click_zoom_next`); every choice runs
//! `view.zoomLevel`, so both places always show the same state. A context-click on any part chooses
//! whether levels read as percentages or ratios (`view.zoomLabels`).

use egui::{Align2, Rect, Sense, Stroke, pos2, vec2};
use serde_json::json;

use crate::LccApp;
use crate::popup_typeahead::PopupItems;
use crate::state::{HUNDRED_LEVEL, ViewMode, ZOOM_LEVELS, Zoom, ZoomLabels, level_name, zoom_text};
use crate::theme::Tokens;
use crate::widgets::register;

const ARROW: f32 = 12.0;
const PAD: f32 = 8.0;
const GAP: f32 = 4.0;

/// Choose `level` (`fit`, `fill` or a level name) as the control's dropdowns and buttons do. From a
/// grid it opens the photo first; the Compare view stays.
pub(crate) fn choose(app: &mut LccApp, level: &str) {
    if !matches!(app.ui.view, ViewMode::Detail | ViewMode::Compare) {
        let from_library_grid = app.ui.view.is_grid() && app.ui.module == crate::module::ModuleId::Library;
        let _ = app.run("view.loupe", json!({}));
        // a loupe opened from the grid by a choice here goes back to it on a second click on Fit (Lightroom)
        app.ui.z_opened = from_library_grid && app.ui.view == ViewMode::Detail;
    }
    let _ = app.run("view.zoomLevel", json!({"level": level}));
}

/// The popup of levels: Lightroom's list, with its rules before 100 % and before 200 %.
fn level_menu(app: &mut LccApp, ui: &mut egui::Ui) {
    let labels = app.ui.zoom_labels();
    for (name, pct) in ZOOM_LEVELS {
        if name == HUNDRED_LEVEL || name == "2:1" {
            ui.separator();
        }
        let selected = (pct - app.ui.click_zoom).abs() < 0.01;
        if ui.pick_label(selected, level_name(name, labels)).clicked() {
            choose(app, name);
        }
    }
}

fn fit_fill_menu(app: &mut LccApp, ui: &mut egui::Ui) {
    for (name, label, fill) in [("fit", "Fit", false), ("fill", "Fill", true)] {
        if ui.pick_label(app.ui.zoom_fill == fill, crate::i18n::tr(label)).clicked() {
            choose(app, name);
        }
    }
}

/// The control in a menu, for a window too narrow to draw it: Fit, Fill, then the levels.
pub(crate) fn overflow_menu(app: &mut LccApp, ui: &mut egui::Ui) {
    fit_fill_menu(app, ui);
    level_menu(app, ui);
    ui.separator();
    labels_menu(app, ui);
}

/// What a context-click on the control offers: levels as percentages or as ratios.
fn labels_menu(app: &mut LccApp, ui: &mut egui::Ui) {
    ui.label(egui::RichText::new(crate::i18n::tr("Zoom levels")).weak());
    for (format, label) in [(ZoomLabels::Percent, "Percentages"), (ZoomLabels::Ratio, "Ratios")] {
        if ui.pick_label(app.ui.zoom_labels() == format, crate::i18n::tr(label)).clicked() {
            let _ = app.run("view.zoomLabels", json!({"format": format.id()}));
        }
    }
}

struct Part {
    key: &'static str,
    text: String,
    /// The level the label chooses: `fit` / `fill` or a level name.
    level: String,
    /// Has a popup (its arrow).
    arrow: bool,
    on: bool,
}

/// The parts, left to right, as the photo's zoom and the choices stand.
fn parts(app: &LccApp) -> [Part; 3] {
    let labels = app.ui.zoom_labels();
    let shown = (app.ui.view == ViewMode::Detail || app.ui.view == ViewMode::Compare).then_some(app.ui.zoom);
    let list = crate::state::ZOOM_LEVELS.iter().find(|l| l.0 == app.ui.zoom_list).copied().unwrap_or(("3:1", 300.0));
    let at = |p: f32| matches!(shown, Some(Zoom::Percent(z)) if (z - p).abs() < 0.01);
    let (fit_fill, fit_fill_on) = if app.ui.zoom_fill { ("fill", shown == Some(Zoom::Fill)) } else { ("fit", shown == Some(Zoom::Fit)) };
    [
        Part {
            key: "fitFill",
            text: crate::i18n::tr(if app.ui.zoom_fill { "Fill" } else { "Fit" }).to_string(),
            level: fit_fill.to_string(),
            arrow: true,
            on: fit_fill_on,
        },
        Part { key: "1:1", text: zoom_text(100.0, labels), level: HUNDRED_LEVEL.to_string(), arrow: false, on: at(100.0) },
        Part { key: "custom", text: zoom_text(list.1, labels), level: list.0.to_string(), arrow: true, on: at(list.1) && !at(100.0) },
    ]
}

fn part_width(ui: &egui::Ui, t: &Tokens, size: f32, p: &Part) -> f32 {
    ui.painter().layout_no_wrap(p.text.clone(), t.font(size), t.text).size().x + PAD + if p.arrow { ARROW } else { 0.0 }
}

/// The width the control needs at font `size`.
pub(crate) fn width(app: &LccApp, ui: &egui::Ui, size: f32) -> f32 {
    let t = Tokens::get(ui.ctx());
    let parts = parts(app);
    parts.iter().map(|p| part_width(ui, &t, size, p)).sum::<f32>() + GAP * (parts.len() - 1) as f32
}

/// Draw the control in `area`, right-aligned (`width` is what it needs), its widget names starting with
/// `site` (`navigator`, `zoom`).
pub(crate) fn show(app: &mut LccApp, ui: &mut egui::Ui, site: &str, area: Rect, size: f32) {
    let t = Tokens::get(ui.ctx());
    let mut x = area.right();
    for p in parts(app).iter().rev() {
        let bw = part_width(ui, &t, size, p);
        let r = Rect::from_min_max(pos2(x - bw, area.top()), pos2(x, area.bottom()));
        x -= bw + GAP;
        let (label_r, arrow_r) = if p.arrow { (r.with_max_x(r.right() - ARROW), Some(r.with_min_x(r.right() - ARROW))) } else { (r, None) };
        // (the label and the arrow are two widgets: registered apart so none overlaps another)
        register(ui.ctx(), format!("{site}:{}", p.key), label_r);
        let resp = ui.interact(label_r, egui::Id::new((site, "zoom-part", p.key)), Sense::click());
        crate::access::choice(&resp, &p.text, p.on);
        crate::widgets::context_menu(&resp, |ui| labels_menu(app, ui));
        let arrow_resp = arrow_r.map(|ar| {
            register(ui.ctx(), format!("{site}:{}Menu", p.key), ar);
            let r = ui.interact(ar, egui::Id::new((site, "zoom-menu", p.key)), Sense::click());
            crate::access::button(&r, if p.key == "fitFill" { "Fit or Fill" } else { "Zoom level" });
            crate::widgets::context_menu(&r, |ui| labels_menu(app, ui));
            r
        });
        let hovered = resp.hovered() || arrow_resp.as_ref().is_some_and(egui::Response::hovered);
        let col = if p.on || hovered { t.text } else { t.text_dim };
        ui.painter().text(pos2(r.left() + PAD / 2.0, r.center().y), Align2::LEFT_CENTER, &p.text, t.font(size), col);
        if p.on {
            ui.painter().line_segment([pos2(r.left() + 3.0, r.bottom() - 3.0), pos2(r.right() - 3.0, r.bottom() - 3.0)], Stroke::new(1.0, t.text));
        }
        if let Some(ar) = &arrow_resp {
            let c = pos2(r.right() - 6.0, r.center().y);
            let pts = vec![c + vec2(-3.5, -2.0), c + vec2(3.5, -2.0), c + vec2(0.0, 2.5)];
            ui.painter().add(egui::Shape::convex_polygon(pts, col, Stroke::NONE));
            let fit_fill = p.key == "fitFill";
            egui::Popup::menu(ar).show(|ui| if fit_fill { fit_fill_menu(app, ui) } else { level_menu(app, ui) });
        }
        if resp.clicked() {
            // a second click on Fit (or Fill) in the Library loupe, opened from a grid, goes back to the grid
            let back =
                p.key == "fitFill" && p.on && app.ui.z_opened && app.ui.view == ViewMode::Detail && app.ui.module == crate::module::ModuleId::Library;
            if back {
                crate::menus::loupe_to_grid(app);
            } else {
                choose(app, &p.level);
            }
        }
    }
}
