use crate::popup_typeahead::PopupItems;
use egui::{Align2, Color32, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use serde_json::json;

use crate::LccApp;
use crate::render::Slot;
use crate::state::{ViewMode, ZOOM_LEVELS, Zoom};
use crate::theme::Tokens;
use crate::widgets::register;

pub(crate) fn note_visible(ctx: &egui::Context, r: Rect) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::new("navigator-visible"), r));
}

fn visible(ctx: &egui::Context) -> Option<Rect> {
    ctx.data(|d| d.get_temp::<Rect>(egui::Id::new("navigator-visible")))
}

fn custom_level(ctx: &egui::Context) -> &'static str {
    let i = ctx.data(|d| d.get_temp::<usize>(egui::Id::new("navigator-custom"))).unwrap_or(5);
    ZOOM_LEVELS.get(i).map(|l| l.0).unwrap_or("3:1")
}

pub(crate) fn level_label(name: &str) -> String {
    ZOOM_LEVELS.iter().find(|l| l.0 == name).map_or_else(|| name.to_string(), |l| format!("{:.0}%", l.1))
}

fn current(zoom: Zoom) -> Option<&'static str> {
    match zoom {
        Zoom::Fit => Some("fit"),
        Zoom::Fill => Some("fill"),
        Zoom::Percent(p) => ZOOM_LEVELS.iter().find(|l| (l.1 - p).abs() < 0.01).map(|l| l.0),
    }
}

pub(crate) fn pan_to(app: &mut LccApp, u: f32, v: f32) {
    let (u, v) = (if u.is_finite() { u.clamp(0.0, 1.0) } else { 0.5 }, if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.5 });
    if app.ui.view != ViewMode::Detail {
        let _ = app.run("view.loupe", json!({}));
    }
    if matches!(app.ui.zoom, Zoom::Fit) {
        let _ = app.run("view.zoomLevel", json!({"level": "1:1"}));
    }
    app.ui.pan = (u, v);
}

fn triangle(p: &egui::Painter, c: egui::Pos2, open: bool, col: Color32) {
    let pts = if open {
        vec![c + vec2(-3.5, -2.0), c + vec2(3.5, -2.0), c + vec2(0.0, 2.5)]
    } else {
        vec![c + vec2(-2.0, -3.5), c + vec2(2.5, 0.0), c + vec2(-2.0, 3.5)]
    };
    p.add(egui::Shape::convex_polygon(pts, col, Stroke::NONE));
}

pub fn show(app: &mut LccApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let w = ui.available_width();
    let (hr, _) = ui.allocate_exact_size(vec2(w, 26.0), Sense::hover());
    let title = Rect::from_min_max(hr.min, pos2(hr.left() + 110.0, hr.bottom()));
    register(ui.ctx(), "sidebarSection:navigator", title);
    let title_resp = ui.interact(title, egui::Id::new("navigator-title"), Sense::click());
    let open = super::classic::is_open(app, crate::module::PanelId::Navigator);
    crate::access::choice(&title_resp, "Navigator", open);
    if title_resp.clicked() {
        super::classic::toggle(app, crate::module::PanelId::Navigator);
    }
    let open = super::classic::is_open(app, crate::module::PanelId::Navigator);
    triangle(ui.painter(), pos2(hr.left() + 22.0, hr.center().y), open, t.text_dim);
    ui.painter().text(pos2(hr.left() + 30.0, hr.center().y), Align2::LEFT_CENTER, crate::i18n::tr("Navigator"), t.semibold(12.0), t.text);
    let custom = custom_level(ui.ctx());
    let cur = if app.ui.view == ViewMode::Detail { current(app.ui.zoom) } else { None };
    let mut x = hr.right() - 10.0;
    let custom_label = level_label(custom);
    for (key, label) in [("custom", custom_label.as_str()), ("1:1", "100%"), ("fill", "Fill"), ("fit", "Fit")] {
        let level = if key == "custom" { custom } else { key };
        let text = crate::i18n::tr(label).to_string();
        let galley = ui.painter().layout_no_wrap(text.clone(), t.font(11.0), t.text);
        let arrow = if key == "custom" { 12.0 } else { 0.0 };
        let bw = galley.size().x + 8.0 + arrow;
        let r = Rect::from_min_max(pos2(x - bw, hr.top() + 3.0), pos2(x, hr.bottom() - 3.0));
        x -= bw + 4.0;
        register(ui.ctx(), format!("navigator:{key}"), r);
        let (label_r, arrow_r) = if key == "custom" { (r.with_max_x(r.right() - arrow), Some(r.with_min_x(r.right() - arrow))) } else { (r, None) };
        let resp = ui.interact(label_r, egui::Id::new(("navigator-preset", key)), Sense::click());
        let on = cur == Some(level);
        crate::access::choice(&resp, label, on);
        let arrow_resp = arrow_r.map(|ar| {
            register(ui.ctx(), "navigator:customMenu", ar);
            let r = ui.interact(ar, egui::Id::new("navigator-custom-menu"), Sense::click());
            crate::access::button(&r, crate::i18n::tr("Click Zoom Ratio"));
            r
        });
        let hovered = resp.hovered() || arrow_resp.as_ref().is_some_and(egui::Response::hovered);
        let col = if on || hovered { t.text } else { t.text_dim };
        ui.painter().text(pos2(r.left() + 4.0, r.center().y), Align2::LEFT_CENTER, text, t.font(11.0), col);
        if on {
            ui.painter().line_segment([pos2(r.left() + 3.0, r.bottom()), pos2(r.right() - 3.0, r.bottom())], Stroke::new(1.0, t.text));
        }
        if let Some(ar) = &arrow_resp {
            triangle(ui.painter(), pos2(r.right() - 6.0, r.center().y), true, col);
            egui::Popup::menu(ar).show(|ui| {
                for (i, (name, _)) in ZOOM_LEVELS.iter().enumerate() {
                    if ui.pick_label(*name == custom, level_label(name)).clicked() {
                        ui.ctx().data_mut(|d| d.insert_temp(egui::Id::new("navigator-custom"), i));
                        if app.ui.view != ViewMode::Detail {
                            let _ = app.run("view.loupe", json!({}));
                        }
                        let _ = app.run("view.zoomLevel", json!({"level": name}));
                    }
                }
            });
        }
        if resp.clicked() {
            if app.ui.view != ViewMode::Detail {
                let _ = app.run("view.loupe", json!({}));
            }
            let _ = app.run("view.zoomLevel", json!({"level": level}));
        }
    }
    if !open {
        return;
    }
    let (well, _) = ui.allocate_exact_size(vec2(w, (w * 0.66).min(220.0)), Sense::hover());
    let p = ui.painter_at(well);
    p.rect_filled(well, 0.0, t.inset);
    let Some(id) = app.session.selection.active else {
        p.text(well.center(), Align2::CENTER_CENTER, crate::i18n::tr("No photo selected"), t.font(11.0), t.text_dim);
        return;
    };
    let inner = well.shrink(10.0);
    if app.renderer.thumb(id).is_none() {
        super::grid::request_thumb(app, id, 256, 8);
    }
    let aspect = match app.renderer.thumb(id).map(|t| t.tex.size()) {
        Some([tw, th]) if tw > 0 && th > 0 => tw as f32 / th as f32,
        _ => app.session.catalog.photo(id).map(|ph| ph.width.max(1) as f32 / ph.height.max(1) as f32).unwrap_or(1.5),
    };
    let aspect = if aspect.is_finite() && aspect > 0.0 { aspect } else { 1.5 };
    let (iw, ih) = if inner.width() / inner.height().max(1.0) > aspect {
        (inner.height() * aspect, inner.height())
    } else {
        (inner.width(), inner.width() / aspect)
    };
    let img = Rect::from_center_size(inner.center(), vec2(iw, ih));
    let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    if wb_preview(app, ui, id, img) {
        let tex = app.renderer.textures.get(&Slot::NavHover).filter(|t| t.photo == id).map(|t| t.id());
        if let Some(tex) = tex {
            p.image(tex, img, uv, Color32::WHITE);
            register(ui.ctx(), "navigator:wbPreview", img);
        }
    } else {
        match app.renderer.thumb(id) {
            Some(tex) => p.image(tex.id(), img, uv, Color32::WHITE),
            None => p.rect_filled(img, 0.0, Color32::from_gray(40)),
        };
    }
    register(ui.ctx(), "navigator:image", img);
    if app.ui.view == ViewMode::Detail
        && let Some(v) = visible(ui.ctx()).filter(|v| v.width() < 0.999 || v.height() < 0.999)
    {
        let to = |q: egui::Pos2| pos2(img.left() + q.x * img.width(), img.top() + q.y * img.height());
        let r = Rect::from_min_max(to(v.min), to(v.max));
        p.rect_stroke(r, 0.0, Stroke::new(1.5, Color32::WHITE), StrokeKind::Inside);
        p.rect_stroke(r.expand(1.5), 0.0, Stroke::new(1.0, Color32::from_black_alpha(160)), StrokeKind::Outside);
    }
    let resp = ui.interact(img, egui::Id::new("navigator-panel-image"), Sense::click_and_drag());
    crate::access::button(&resp, "Navigator preview: click or drag to move the view");
    if (resp.clicked() || resp.dragged())
        && let Some(q) = resp.interact_pointer_pos()
    {
        pan_to(app, (q.x - img.left()) / img.width().max(1.0), (q.y - img.top()) / img.height().max(1.0));
    }
}

/// While the White Balance Selector hovers a readable spot of the photo, the Navigator shows the photo with the
/// white balance a click there would set, as Lightroom Classic does ([`LccApp::wb_hover`], set by the loupe). It
/// asks for that render ([`Slot::NavHover`]: in the background, the newest request replacing a waiting one; the
/// same white again is the same job, so a pointer at rest asks nothing) and says whether the render is there to
/// draw. Until the first one arrives, and off the photo, the thumbnail shows.
fn wb_preview(app: &mut LccApp, ui: &egui::Ui, id: lcc_catalog::PhotoId, img: Rect) -> bool {
    if app.ui.tool != "wbPicker" || app.ui.view != ViewMode::Detail {
        app.wb_hover = None;
        return false;
    }
    let Some((temp, tint)) = app.wb_hover.filter(|h| h.photo == id).and_then(|h| h.white) else {
        return false;
    };
    let settings = lcc_engine::cmd::with_picked_wb(&app.session, id, temp, tint);
    let ppp = ui.ctx().pixels_per_point();
    let (w, h) = (((img.width() * ppp).ceil() as usize).max(8), ((img.height() * ppp).ceil() as usize).max(8));
    if let Some(job) = app.session.preview_job(id, w, h, true, &settings) {
        app.renderer.request(Slot::NavHover, job, 100);
    }
    app.renderer.textures.get(&Slot::NavHover).is_some_and(|t| t.photo == id)
}
