use egui::{Align2, Color32, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use serde_json::json;

use crate::LccApp;
use crate::render::Slot;
use crate::state::{ViewMode, Zoom};
use crate::theme::Tokens;
use crate::widgets::register;

pub(crate) fn note_visible(ctx: &egui::Context, r: Rect) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::new("navigator-visible"), r));
}

fn visible(ctx: &egui::Context) -> Option<Rect> {
    ctx.data(|d| d.get_temp::<Rect>(egui::Id::new("navigator-visible")))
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
    // the zoom control sits at the header's right, after the title
    let size = 11.0;
    let cw = super::zoom_control::width(app, ui, size);
    let area = Rect::from_min_max(pos2((hr.right() - 10.0 - cw).max(title.right()), hr.top() + 3.0), pos2(hr.right() - 10.0, hr.bottom() - 3.0));
    super::zoom_control::show(app, ui, "navigator", area, size);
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
