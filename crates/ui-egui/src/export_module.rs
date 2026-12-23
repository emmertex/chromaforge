use egui::{Align2, Color32, Rect, Sense, Stroke, pos2, vec2};
use serde_json::json;

use crate::LccApp;
use crate::module::{Edge, Module, ModuleId, ModuleKey, PanelId};
use crate::state::Dialog;
use crate::theme::Tokens;
use crate::widgets::register;

pub struct ExportModule;

pub static EXPORT: ExportModule = ExportModule;

/// Room under the preview for the arrows and "2 of 4".
const NAV_H: f32 = 32.0;
/// How far from the middle the arrows sit.
const NAV_ARROW_X: f32 = 64.0;
const COLUMN_DEFAULT_W: f32 = 500.0;
const COLUMN_MIN_W: f32 = 320.0;

const COLUMN_MAX_SHARE: f32 = 0.7;
const FOOTER_H: f32 = 48.0;

#[derive(Clone)]
struct Form {
    opts: lcc_engine::export::ExportOptions,
    full_size: bool,
    resize: lcc_engine::export::Resize,
    preset_name: String,
    limit_kb: u32,
    dir: String,
}

fn form_id() -> egui::Id {
    egui::Id::new("export-module-form")
}

fn width_id() -> egui::Id {
    egui::Id::new("export-module-column-w")
}

fn fresh_form(app: &mut LccApp) -> Option<Form> {
    let before = app.ui.dialog.take();
    let opened = app.run("dialog.export", json!({})).ok().and(app.ui.dialog.take());
    app.ui.dialog = before;
    match opened {
        Some(Dialog::Export { opts, full_size, resize, preset_name, limit_kb, dir, .. }) => {
            Some(Form { opts, full_size, resize, preset_name, limit_kb, dir })
        }
        _ => None,
    }
}

pub(crate) fn targets(app: &mut LccApp) -> Vec<lcc_catalog::PhotoId> {
    if app.session.selection.ids.is_empty() {
        return app.session.active().into_iter().collect();
    }
    let sel: std::collections::HashSet<_> = app.session.selection.ids.iter().copied().collect();
    let mut v: Vec<_> = app.session.visible().iter().copied().filter(|id| sel.contains(id)).collect();
    let shown: std::collections::HashSet<_> = v.iter().copied().collect();
    v.extend(app.session.selection.ids.iter().filter(|id| !shown.contains(id)));
    v
}

impl Module for ExportModule {
    fn id(&self) -> ModuleId {
        ModuleId::Export
    }
    fn left_panels(&self) -> &'static [PanelId] {
        &[]
    }
    fn right_panels(&self) -> &'static [PanelId] {
        &[]
    }
    fn single_panel(&self) -> bool {
        true
    }
    fn toolbar(&self, _ui: &mut egui::Ui, _app: &mut LccApp) {}
    fn center(&self, ui: &mut egui::Ui, app: &mut LccApp) {
        if crate::modern::on(app) {
            let back = app.ui.previous_module.filter(|m| *m != ModuleId::Export).unwrap_or(ModuleId::Library);
            let _ = app.run(back.command(), json!({}));
            if let Err(e) = app.run("dialog.export", json!({})) {
                app.ui.status = e;
            }
            return;
        }
        let t = Tokens::get(ui.ctx());
        let mut area = ui.available_rect_before_wrap();
        if crate::module::edge_visible(app, Edge::Bottom) {
            let film = Rect::from_min_max(pos2(area.left(), area.bottom() - app.ui.film_height()), area.max);
            area.max.y = film.top();
            crate::panels::detail::filmstrip(app, ui, film);
        }
        app.canvas_rect = Some(area);
        register(ui.ctx(), "view:module:export", area);

        let Some(mut form) = ui.data(|d| d.get_temp::<Form>(form_id())).or_else(|| fresh_form(app)) else {
            ui.painter().text(area.center(), Align2::CENTER_CENTER, crate::i18n::tr("Export is not available"), t.font(14.0), t.text_dim);
            return;
        };
        // a folder chosen while the column was kept (its Choose…, answered off the UI thread, or
        // Settings ▸ Folders ▸ Export): the Folder row shows it and the export uses it (#1881)
        if let Some(d) = app.ui.export_module_folder.take() {
            form.dir = d;
        }
        if let Some(image) = app.ui.export_module_watermark.take()
            && let Some(wm) = form.opts.watermark.as_mut()
        {
            wm.image = image;
        }

        if !crate::module::edge_visible(app, Edge::Right) {
            let ids = targets(app);
            preview(ui, app, &ids, area);
            ui.allocate_rect(area, Sense::hover());
            ui.data_mut(|d| d.insert_temp(form_id(), form));
            return;
        }
        let max_w = (area.width() * COLUMN_MAX_SHARE).max(COLUMN_MIN_W.min(area.width()));
        let mut col_w = ui.data_mut(|d| d.get_persisted::<f32>(width_id())).unwrap_or(COLUMN_DEFAULT_W);
        col_w = col_w.clamp(COLUMN_MIN_W.min(max_w), max_w);
        let handle = Rect::from_min_max(pos2(area.right() - col_w - 3.0, area.top()), pos2(area.right() - col_w + 3.0, area.bottom()));
        let drag = ui.interact(handle, egui::Id::new("export-module-resize"), Sense::drag());
        register(ui.ctx(), "handle:export:column", handle);
        if drag.hovered() || drag.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
        if drag.dragged() {
            col_w = (col_w - drag.drag_delta().x).clamp(COLUMN_MIN_W.min(max_w), max_w);
        }
        ui.data_mut(|d| d.insert_persisted(width_id(), col_w));

        let preview_rect = Rect::from_min_max(area.min, pos2(area.right() - col_w, area.bottom()));
        let col_rect = Rect::from_min_max(pos2(preview_rect.right(), area.top()), area.max);
        let ids = targets(app);
        preview(ui, app, &ids, preview_rect);

        ui.painter().rect_filled(col_rect, 0.0, t.chrome);
        let line = if drag.hovered() || drag.dragged() { t.accent } else { t.divider };
        ui.painter().vline(col_rect.left(), col_rect.y_range(), Stroke::new(1.0, line));
        register(ui.ctx(), "panel:export:settings", col_rect);
        let body = Rect::from_min_max(col_rect.min, pos2(col_rect.right(), col_rect.bottom() - FOOTER_H));
        let foot = Rect::from_min_max(pos2(col_rect.left(), body.bottom()), col_rect.max);
        let mut col = ui.new_child(egui::UiBuilder::new().max_rect(body.shrink2(vec2(10.0, 8.0))).id_salt("export-module-settings"));
        egui::ScrollArea::both().id_salt("export-module-scroll").auto_shrink([false, false]).show(&mut col, |ui| {
            let label_w = (ui.available_width() * 0.4).clamp(110.0, 180.0);
            crate::dialog_frame::form(ui, label_w, |ui| {
                let f = crate::panels::dialogs::ExportForm {
                    opts: &mut form.opts,
                    full_size: &mut form.full_size,
                    resize: &mut form.resize,
                    preset_name: &mut form.preset_name,
                    limit_kb: &mut form.limit_kb,
                    dir: &mut form.dir,
                };
                crate::panels::dialogs::export_settings(app, ui, f, true, crate::panels::export_metadata::Place::Module);
            });
        });

        ui.painter().hline(foot.x_range(), foot.top(), Stroke::new(1.0, t.divider));
        let n = ids.len();
        let mut foot_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(foot.shrink2(vec2(10.0, 8.0)))
                .layout(egui::Layout::right_to_left(egui::Align::Center))
                .id_salt("export-module-foot"),
        );
        let busy = app.export.is_some();
        let label = crate::i18n::tr_format!("Export {n} Photo{}", if n == 1 { "" } else { "s" }, n = n);
        let b = foot_ui.add_enabled(n > 0 && !busy, egui::Button::new(label).min_size(vec2(140.0, 28.0)));
        register(ui.ctx(), "button:export:start", b.rect);
        if busy {
            foot_ui.label(egui::RichText::new(crate::i18n::tr("Exporting…")).color(t.text_dim));
        }

        if b.clicked() || (n > 0 && !busy && crate::panels::dialogs::field_returned(ui.ctx())) {
            let ids = targets(app);
            match crate::panels::dialogs::start_export(
                app,
                &ids,
                &form.opts,
                form.full_size,
                &form.resize,
                form.limit_kb,
                &form.dir,
                &form.preset_name,
            ) {
                Ok(_) => form.preset_name.clear(),
                Err(e) => app.ui.status = e,
            }
        }
        ui.allocate_rect(area, Sense::hover());
        ui.data_mut(|d| d.insert_temp(form_id(), form));
    }
    fn keymap(&self) -> &'static [ModuleKey] {
        &[crate::help_overlay::KEY]
    }
    fn command_prefixes(&self) -> &'static [&'static str] {
        &["export."]
    }
    fn own_sides(&self) -> bool {
        true
    }
}

/// Which of several photos the preview shows. The arrows move it; the selection, and so what is
/// exported, stays as it is.
#[derive(Clone)]
struct Shown {
    /// The photos and the active one when this was chosen: another selection, order or active
    /// photo (a click in the filmstrip) starts over. Shared, so that a large selection is copied
    /// only when it changes, not every frame.
    ids: std::sync::Arc<[lcc_catalog::PhotoId]>,
    active: Option<lcc_catalog::PhotoId>,
    at: usize,
}

fn shown_id() -> egui::Id {
    egui::Id::new("export-module-shown")
}

/// One photo, whole, fitted to the area as it will be exported (crop and edits). With several, the
/// active one first and arrows to the others under it.
fn preview(ui: &mut egui::Ui, app: &mut LccApp, ids: &[lcc_catalog::PhotoId], rect: Rect) {
    let t = Tokens::get(ui.ctx());
    register(ui.ctx(), "view:export:preview", rect);
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 0.0, t.grid_bg);
    let pad = 16.0;
    let n = ids.len();
    let caption = match n {
        0 => crate::i18n::tr("No photo to export: select photos in the filmstrip").to_string(),
        n => crate::i18n::tr_format!("{n} photo{} to export", if n == 1 { "" } else { "s" }, n = n),
    };
    p.text(pos2(rect.left() + pad, rect.top() + pad), Align2::LEFT_TOP, caption, t.font(14.0), t.text_dim);
    if n == 0 {
        return;
    }
    let active = app.session.active();
    let shown = ui.data(|d| d.get_temp::<Shown>(shown_id())).filter(|s| *s.ids == *ids && s.active == active);
    let (shown_ids, mut at) = match shown {
        Some(s) => (s.ids, s.at),
        None => (ids.into(), active.and_then(|a| ids.iter().position(|id| *id == a)).unwrap_or(0)),
    };
    let nav_h = if n > 1 { NAV_H } else { 0.0 };
    let top = rect.top() + pad + 28.0;
    let area = Rect::from_min_max(pos2(rect.left() + pad, top), pos2(rect.right() - pad, (rect.bottom() - pad - nav_h).max(top + 20.0)));
    let area = area.with_max_x(area.right().max(area.left() + 20.0));
    if n > 1 {
        let middle = pos2(rect.center().x, rect.bottom() - pad / 2.0 - NAV_H / 2.0);
        let button = vec2(28.0, 24.0);
        let arrow = |ui: &mut egui::Ui, dx: f32, id: &str, icon, name: &str| {
            let r = Rect::from_center_size(middle + vec2(dx, 0.0), button);
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(r).id_salt(id));
            crate::widgets::icon_button(&mut child, id, icon, button, false, true, name).clicked()
        };
        if arrow(ui, -NAV_ARROW_X, "exportPrevious", crate::icons::Icon::ChevronLeft, "Previous Photo") {
            at = (at + n - 1) % n;
        }
        if arrow(ui, NAV_ARROW_X, "exportNext", crate::icons::Icon::ChevronRight, "Next Photo") {
            at = (at + 1) % n;
        }
        let of_n = crate::i18n::tr_format!("{i} of {n}", i = at + 1, n = n);
        p.text(middle, Align2::CENTER_CENTER, of_n, t.font(13.0), t.text);
    }
    at = at.min(n - 1);
    ui.data_mut(|d| d.insert_temp(shown_id(), Shown { ids: shown_ids, active, at }));
    if let Some(id) = ids.get(at) {
        p.rect_filled(area, 4.0, t.chrome);
        draw_photo(&p, app, *id, area.shrink(6.0));
    }
}

fn draw_photo(p: &egui::Painter, app: &mut LccApp, id: lcc_catalog::PhotoId, r: Rect) {
    let ppp = p.ctx().pixels_per_point();
    // the grid's picture stands in until the render is there
    crate::panels::grid::request_thumb(app, id, (r.width().max(r.height()).max(120.0) * ppp) as usize, 8);
    let w = (r.width() * ppp).max(8.0) as usize;
    let h = (r.height() * ppp).max(8.0) as usize;
    if let Some(job) = app.session.loupe_job(id, w, h, true).map(|job| job.with_display_fit(w, h)) {
        app.renderer.request(crate::render::Slot::Main, job, 60);
    }
    let shown: Option<(egui::TextureId, [usize; 2])> = app
        .renderer
        .textures
        .get(&crate::render::Slot::Main)
        .filter(|t| t.photo == id && t.quick.is_none())
        .map(|t| (t.id(), t.size))
        .or_else(|| app.renderer.thumb(id).map(|t| (t.id(), t.size)));
    let Some((tex, [w, h])) = shown else {
        p.rect_filled(r, 0.0, Color32::from_gray(60));
        return;
    };
    let aspect = w.max(1) as f32 / h.max(1) as f32;
    let fit = if r.width() / r.height().max(1.0) > aspect { vec2(r.height() * aspect, r.height()) } else { vec2(r.width(), r.width() / aspect) };
    let at = Rect::from_center_size(r.center(), fit);
    register(p.ctx(), format!("image:export:{}", id.0), at);
    p.image(tex, at, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::headless::Headless;
    use std::sync::mpsc::{Sender, channel};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    const SETTLE: Duration = Duration::from_secs(20);
    type Asked = Arc<Mutex<Vec<Sender<crate::pick::PickResult>>>>;

    /// The Export module on the desktop, last exported to `/old`, with a host folder chooser
    /// that answers off the UI thread (as the macOS app's does).
    fn module_with_picker() -> (Headless, Asked) {
        let mut app = LccApp::new(lcc_engine::Session::with_demo(), Default::default());
        app.ui.modern.enabled = false;
        app.session.last_export = Some(json!({"dir": "/old", "destinationMode": "specificFolder"}));
        let asked: Asked = Default::default();
        let a = asked.clone();
        app.services.picker = Some(Box::new(move |_| {
            let (tx, rx) = channel();
            a.lock().unwrap().push(tx);
            Ok(rx)
        }));
        let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
        h.app.run("module.export", json!({})).unwrap();
        h.settle(SETTLE);
        (h, asked)
    }

    fn shown_folder(h: &Headless) -> String {
        h.view.ctx.data(|d| d.get_temp::<Form>(form_id())).expect("the module's settings are up").dir
    }

    #[test]
    fn choose_fills_the_folder_row_when_the_chooser_answers_later() {
        let (mut h, asked) = module_with_picker();
        assert_eq!(shown_folder(&h), "/old");
        let r = h.request("ui.clickWidget", json!({"id": "button:exportChooseFolder"}), Duration::from_secs(10));
        assert_eq!(r["ok"], true, "{r}");
        asked.lock().unwrap().first().expect("the host's chooser was asked").send(Ok(vec!["/pics/out".into()])).unwrap();
        h.settle(SETTLE);
        assert_eq!(shown_folder(&h), "/pics/out", "the Folder row shows the chosen folder (#1881)");
    }

    #[test]
    fn a_cancelled_chooser_keeps_the_folder() {
        let (mut h, asked) = module_with_picker();
        let r = h.request("ui.clickWidget", json!({"id": "button:exportChooseFolder"}), Duration::from_secs(10));
        assert_eq!(r["ok"], true, "{r}");
        asked.lock().unwrap().first().expect("asked").send(Ok(vec![])).unwrap();
        h.settle(SETTLE);
        assert_eq!(shown_folder(&h), "/old");
    }

    #[test]
    fn the_watermark_graphic_choose_fills_the_columns_image() {
        let (mut h, asked) = module_with_picker();
        let mut form = h.view.ctx.data(|d| d.get_temp::<Form>(form_id())).expect("the module's settings are up");
        form.opts.watermark = Some(Default::default());
        h.view.ctx.data_mut(|d| d.insert_temp(form_id(), form));
        crate::panels::dialogs::choose_watermark_image(&mut h.app, &h.view.ctx);
        asked.lock().unwrap().first().expect("the host's chooser was asked").send(Ok(vec!["/logo.png".into()])).unwrap();
        h.settle(SETTLE);
        let form = h.view.ctx.data(|d| d.get_temp::<Form>(form_id())).expect("the module's settings are up");
        assert_eq!(form.opts.watermark.map(|w| w.image), Some("/logo.png".to_string()), "the Graphic row shows the chosen image");
        assert!(h.app.ui.take_toast().is_none(), "no error");
    }

    #[test]
    fn the_settings_export_folder_moves_the_folder_row() {
        let (mut h, _) = module_with_picker();
        h.app.run("app.exportFolder", json!({"dir": "/pics/default"})).unwrap();
        h.settle(SETTLE);
        assert_eq!(shown_folder(&h), "/pics/default");
    }
}
