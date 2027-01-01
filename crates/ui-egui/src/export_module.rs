use crate::widgets::FollowFocus as _;
use egui::{Align2, Color32, Rect, Sense, Stroke, pos2, vec2};
use lcc_engine::export::{DngCompression, ExportFormat, ExportOptions, Resize};
use serde_json::json;

use crate::LccApp;
use crate::export_detail;
use crate::export_fit::{self, Kind};
use crate::export_hdr::{self, Offer, Screen};
use crate::export_picture::{self, FileInfo, Wish};
use crate::export_zoom::View;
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

const LABEL: &str = "label:exportSize";
const NOTE: &str = "label:exportNote";
const WINDOW: &str = "window:export";
const DEVELOPED: &str = "The preview shows the photo as developed.";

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

/// The stored settings the Export dialog and the Export tab open with: in the Compact layout as they were left in its
/// popup, else the last export's. `None`: nothing was exported yet.
pub(crate) fn stored(app: &LccApp) -> Option<&serde_json::Value> {
    let draft = app.ui.settings.export_popup.draft.as_ref().filter(|_| app.compact());
    draft.or(app.session.last_export.as_ref())
}

/// The options, whether at full size, and the size `stored` settings open with.
pub(crate) fn opening(stored: &serde_json::Value) -> (ExportOptions, bool, Resize) {
    // stored settings: a depth the format lacks (saved before #1952) opens at the format's own
    let opts = ExportOptions::from_json(&ExportOptions::known_keys_only(stored));
    // no previous export: 2048 px long edge; a previous full-size export: full size
    let full_size = opts.resize.is_none() && ExportOptions::has_size_param(stored);
    let resize = opts.resize.unwrap_or_default();
    (opts, full_size, resize)
}

/// The Image Sizing an export would use now (`None`: full size, or a format it does not apply to): the Export tab's
/// settings once it has been open, until then those it would open with. Only reads them. The Compact and Modern layouts
/// have no Export tab: their dialog always opens with the stored ones.
pub(crate) fn sizing(app: &mut LccApp, ctx: &egui::Context) -> Option<Resize> {
    let size = |opts: &ExportOptions, full_size: bool, resize: Resize| (!full_size && opts.format.is_rendered()).then_some(resize);
    if !crate::modern::on(app)
        && !app.compact()
        && let Some(f) = ctx.data(|d| d.get_temp::<Form>(form_id()))
    {
        return size(&f.opts, f.full_size, f.resize);
    }
    if let Some((of, size)) = &app.crop_size.opening
        && of.as_ref() == stored(app)
    {
        return *size;
    }
    let of = stored(app).cloned();
    let (opts, full_size, resize) = opening(&of.clone().unwrap_or_default());
    let size = size(&opts, full_size, resize);
    app.crop_size.opening = Some((of, size));
    size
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

/// As in an app whose Export tab has not been open.
#[cfg(test)]
pub(crate) fn forget_form(ctx: &egui::Context) {
    ctx.data_mut(|d| d.remove::<Form>(form_id()));
}

/// The open Export tab's Image Sizing as if set there.
#[cfg(test)]
pub(crate) fn set_form_size(ctx: &egui::Context, resize: Option<Resize>) {
    let mut form = ctx.data(|d| d.get_temp::<Form>(form_id())).expect("the Export tab was open");
    form.opts.format = ExportFormat::Jpeg;
    form.full_size = resize.is_none();
    form.resize = resize.unwrap_or_default();
    ctx.data_mut(|d| d.insert_temp(form_id(), form));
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
            preview(ui, app, &ids, &form, area);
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
        if let Some((step, _)) = crate::widgets::resize_keys(ui, &drag, egui::Key::ArrowLeft) {
            col_w = (col_w + step).clamp(COLUMN_MIN_W.min(max_w), max_w);
        }
        ui.data_mut(|d| d.insert_persisted(width_id(), col_w));

        let preview_rect = Rect::from_min_max(area.min, pos2(area.right() - col_w, area.bottom()));
        let col_rect = Rect::from_min_max(pos2(preview_rect.right(), area.top()), area.max);
        let ids = targets(app);
        preview(ui, app, &ids, &form, preview_rect);

        ui.painter().rect_filled(col_rect, 0.0, t.chrome);
        let line = if drag.hovered() || drag.dragged() { t.accent } else { t.divider };
        ui.painter().vline(col_rect.left(), col_rect.y_range(), Stroke::new(1.0, line));
        register(ui.ctx(), "panel:export:settings", col_rect);
        let body = Rect::from_min_max(col_rect.min, pos2(col_rect.right(), col_rect.bottom() - FOOTER_H));
        let foot = Rect::from_min_max(pos2(col_rect.left(), body.bottom()), col_rect.max);
        let mut col = ui.new_child(egui::UiBuilder::new().max_rect(body.shrink2(vec2(10.0, 8.0))).id_salt("export-module-settings"));
        egui::ScrollArea::both().id_salt("export-module-scroll").auto_shrink([false, false]).show_following(&mut col, |ui| {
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
        // (Cmd+0 fits the preview here, as it did in the loupe before the Classic set gave it to the histogram, which
        // this tab does not show)
        &[crate::help_overlay::KEY, ("Cmd+0", "view.zoomFit", "{}")]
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

/// One photo as it will be exported ([`draw_photo`]). With several, the
/// active one first and arrows to the others under it.
fn preview(ui: &mut egui::Ui, app: &mut LccApp, ids: &[lcc_catalog::PhotoId], form: &Form, rect: Rect) {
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
        app.export_picture.forget();
        app.export_zoom.forget();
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
        draw_photo(ui, &p, app, *id, form, area.shrink(6.0));
    }
}

/// Under the picture: its label and, where needed, a note.
const LABEL_H: f32 = 22.0;
const NOTE_H: f32 = 40.0;
const SWITCH_H: f32 = 30.0;

/// What the picture of photo `id` is to be in `room`, or why the export has none.
fn wish(app: &LccApp, id: lcc_catalog::PhotoId, form: &Form, room: Rect, ppp: f32) -> Option<Result<(Wish, Option<&'static str>), String>> {
    let p = app.session.catalog.photo(id)?;
    let mut opts = lcc_engine::export::ExportOptions { resize: (!form.full_size).then_some(form.resize), limit_kb: None, ..form.opts.clone() };
    let size: [usize; 2] = lcc_engine::export::written_size(p, &opts).into();
    let video = lcc_engine::export::is_video_clip(p);
    let (mut kind, mut note, mut picture) = (Kind::Picture, video.then_some(crate::export_preview::VIDEO), size);
    if !opts.format.is_rendered() {
        if opts.format == ExportFormat::Dng {
            if p.kind != lcc_catalog::MediaKind::Raw {
                return Some(Err(crate::i18n::tr("DNG export needs a raw photo").to_string()));
            }
            kind = if opts.dng_compression == DngCompression::Lossy { Kind::LossyDng } else { Kind::RawDng };
            note = Some(DEVELOPED);
        } else {
            kind = Kind::Original;
            note = Some(crate::export_preview::FILE_COPIED);
        }
        // the file is not the picture: the photo as developed, without what only a rendered file gets
        opts = lcc_engine::export::ExportOptions { format: ExportFormat::Jpeg, resize: None, hdr: false, ..Default::default() };
        picture = lcc_engine::export::output_size(p, &opts).into();
    }
    let placed = export_fit::place(picture, room, ppp);
    let edge = export_fit::render_edge(picture, placed.px);
    let file = FileInfo { kind, size, picture };
    Some(Ok((Wish { photo: id, opts, edge, px: placed.px, file, screen: None }, note)))
}

/// Clicks, drags, the wheel and pinches on the picture in `room`: the loupe's gestures.
fn zoom_gestures(ui: &egui::Ui, app: &mut LccApp, room: Rect) {
    let resp = ui.interact(room, egui::Id::new("export-preview-view"), Sense::click_and_drag());
    register(ui.ctx(), "view:export:zoom", room);
    let zoom = &mut app.export_zoom;
    let Some(at) = zoom.placed() else { return };
    if resp.clicked()
        && let Some(pos) = resp.interact_pointer_pos().filter(|p| at.rect.intersect(room).contains(*p))
    {
        zoom.toggle(pos);
        ui.ctx().request_repaint();
    }
    if zoom.zoomed() && (resp.hovered() || resp.dragged()) {
        ui.ctx().set_cursor_icon(if resp.dragged() { egui::CursorIcon::Grabbing } else { egui::CursorIcon::Grab });
    }
    if resp.dragged() {
        zoom.pan(resp.drag_delta());
        return;
    }
    if !resp.hovered() {
        return;
    }
    let (mut factor, mut delta, anchor) =
        ui.input(|i| (i.zoom_delta(), i.translation_delta(), i.multi_touch().map(|t| t.center_pos).or(i.pointer.hover_pos())));
    let notches = ui.input(|i| crate::panels::detail::wheel_notches(&i.events));
    let points = ui.input(|i| crate::panels::detail::trackpad_scroll_delta(&i.events));
    if delta == egui::Vec2::ZERO {
        delta = points;
    }
    // a wheel notch zooms through egui's smoothed scroll until that comes to rest, as in the loupe
    let glide = egui::Id::new("export-wheel-zoom");
    if notches != 0.0 {
        ui.data_mut(|d| d.insert_temp(glide, true));
    }
    if ui.data(|d| d.get_temp::<bool>(glide)).unwrap_or(false) {
        let smooth = ui.input(|i| i.smooth_scroll_delta.y);
        if smooth == 0.0 {
            ui.data_mut(|d| d.remove_temp::<bool>(glide));
        } else {
            factor *= (ui.ctx().options(|o| o.input_options.scroll_zoom_speed) * smooth).exp();
            delta = egui::Vec2::ZERO;
        }
    }
    if factor == 1.0 && delta == egui::Vec2::ZERO {
        return;
    }
    if let Some(anchor) = anchor.filter(|p| room.contains(*p)) {
        zoom.zoom_by(factor, anchor);
        zoom.pan(delta);
        ui.input_mut(|i| i.smooth_scroll_delta = egui::Vec2::ZERO);
        ui.ctx().request_repaint();
    }
}

/// The photo as the export writes it, never enlarged until zoomed, with the file's size beside it. Until it is
/// rendered, a new photo shows its thumbnail and the same photo keeps the picture it had.
fn draw_photo(ui: &mut egui::Ui, p: &egui::Painter, app: &mut LccApp, id: lcc_catalog::PhotoId, form: &Form, r: Rect) {
    let t = Tokens::get(ui.ctx());
    let ctx = ui.ctx().clone();
    let ppp = ctx.pixels_per_point();
    let offer = export_hdr::offer(app, id, &form.opts);
    let approximate = offer != Offer::Nothing && export_hdr::hdr_only(app, id, &form.opts);
    let mut under_it = if form.opts.format.is_rendered() && !app.session.catalog.photo(id).is_some_and(|p| lcc_engine::export::is_video_clip(p)) {
        LABEL_H
    } else {
        LABEL_H + NOTE_H
    };
    // (the same room whichever is shown, so that switching moves nothing)
    under_it += match offer {
        Offer::Nothing => 0.0,
        Offer::Switch => SWITCH_H,
        Offer::Why(_) => NOTE_H,
    } + if approximate { NOTE_H } else { 0.0 };
    let room = Rect::from_min_max(r.min, pos2(r.right(), (r.bottom() - under_it).max(r.top() + 1.0)));
    let say = |text: String, color: Color32, top: f32, widget: &str| {
        let galley = p.layout(text, t.font(12.5), color, r.width().max(60.0));
        let at = Rect::from_min_size(pos2(r.center().x - galley.size().x / 2.0, top), galley.size());
        p.galley(at.min, galley, color);
        register(&ctx, widget.to_string(), at);
    };
    let (wish, note) = match wish(app, id, form, room, ppp) {
        None => return,
        Some(Err(why)) => {
            app.export_picture.forget();
            app.export_zoom.forget();
            say(why, t.text_dim, room.center().y, NOTE);
            return;
        }
        Some(Ok((w, note))) => (Wish { screen: Screen::of(app, offer), ..w }, note),
    };
    let file = wish.file;
    // only a picture that is the file has pixels to zoom into
    let zoomable = file.kind == Kind::Picture;
    if zoomable {
        app.export_zoom.see(id, View { area: room, ppp, file: file.size });
        zoom_gestures(ui, app, room);
    } else {
        app.export_zoom.forget();
    }
    let paused = matches!(app.ui.dialog, Some(Dialog::Export { .. })) || app.session.activity.list().iter().any(|a| a.batch && a.kind == "export");
    let (opts, screen) = (wish.opts.clone(), wish.screen);
    let (of, ready) = export_picture::update(app, &ctx, wish, paused);
    if let Some(made) = app.export_picture.detail.tend(&ctx, of) {
        let (shows, lit_for) = export_hdr::light(app, export_hdr::ZOOM_SLOT, made, ctx.input(|i| i.time));
        if let Some(w) = &mut app.export_picture.detail.window {
            w.light(shows, lit_for);
        }
    }
    let zoomed = app.export_zoom.placed().filter(|_| app.export_zoom.zoomed());
    // what a zoomed view is cut from, if it is there, and why it may not come
    let (mut source, mut wanting) = (None, false);
    // the long edge of a smaller render HDR comes from, when the file's size is too much for it
    let mut hdr_from = None;
    let mut failed_full = None;
    if let Some(at) = zoomed {
        let want = export_detail::Wish { photo: id, opts, of, file: file.size, real: app.export_picture.real(file.size), screen };
        export_detail::update(app, &ctx, &want, at, room, ready, paused);
        // (a picture rendered at the file.s size needs no full render, only its own newer one)
        wanting = want.real.is_none();
        let got = app.export_picture.detail.source(&want);
        source = got.as_ref().map(|s| s.pic.sdr.width.max(s.pic.sdr.height));
        hdr_from = got.and_then(|s| s.pic.hdr).map(|h| h.base.width.max(h.base.height));
        failed_full = app.export_picture.detail.error(of).map(crate::command_error::in_language);
    } else {
        app.export_picture.detail.rest();
        app.export_picture.detail.busy = false;
    }

    let failed = app.export_picture.error().map(str::to_string);
    // HDR first; the choice lasts until the app closes
    let lit = offer == Offer::Switch && !app.export_tab_sdr;
    let shown = app
        .export_picture
        .shown
        .as_ref()
        .filter(|s| s.photo == id && failed.is_none())
        .map(|s| (s.hdr.filter(|_| lit).unwrap_or(s.tex.id()), s.file, s.of));
    // the label and the picture always describe the same file
    let (tex, file, shown_of) = match shown {
        Some((tex, file, of)) => (Some(tex), file, Some(of)),
        None => {
            // the grid's picture stands in until the render is there
            crate::panels::grid::request_thumb(app, id, (room.width().max(room.height()).max(120.0) * ppp) as usize, 8);
            (app.renderer.thumb(id).map(|t| t.id()).filter(|_| failed.is_none()), file, None)
        }
    };
    // HDR is chosen, and what is on screen has none because its upload failed
    let what = export_hdr::what(app, of, screen);
    let [fit_tries, zoom_tries] = app.export_picture.tries;
    // (zoomed, the sharp part lies over the fitted picture: it is what is on screen)
    let lost = lit
        && match app.export_picture.detail.window.as_ref().filter(|_| zoomed.is_some()) {
            Some(w) => w.hdr.is_none() && zoom_tries.failed(what),
            None => app.export_picture.shown.as_ref().is_some_and(|s| s.hdr.is_none()) && fit_tries.failed(what),
        };
    let at = zoomed.unwrap_or_else(|| export_fit::place(file.picture, room, ppp));
    let full = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    let inside = p.with_clip_rect(room.intersect(p.clip_rect()));
    match (tex, &failed) {
        (Some(tex), _) => {
            inside.image(tex, at.rect, full, Color32::WHITE);
            register(&ctx, format!("image:export:{}", id.0), at.rect);
        }
        (None, None) => {
            inside.rect_filled(at.rect, 0.0, Color32::from_gray(60));
        }
        (None, Some(e)) => say(crate::command_error::in_language(e), t.text_dim, room.center().y, NOTE),
    }
    // the sharp part over it: of these settings, or of the ones still shown until the new picture is there
    if zoomed.is_some()
        && let Some(w) = app.export_picture.detail.window.as_ref().filter(|w| source.is_some() || Some(w.of) == shown_of)
    {
        let part = Rect::from_min_size(at.rect.min + w.covers.min.to_vec2() * at.rect.size(), w.covers.size() * at.rect.size());
        inside.image(w.hdr.filter(|_| lit).unwrap_or(w.tex.id()), part, full, Color32::WHITE);
        register(&ctx, WINDOW, part);
    }
    let mut under = if failed.is_some() { room.bottom() } else { at.rect.bottom().min(room.bottom()) } + 4.0;
    if failed.is_none() {
        let mut line = export_fit::label(file.kind, file.size, at.scale);
        let more = if lost {
            Some(crate::i18n::tr("HDR could not be shown").to_string())
        } else if shown_of.is_none() || app.export_picture.waiting() {
            Some(crate::i18n::tr("Loading preview…").to_string())
        } else if let Some(e) = failed_full {
            Some(e)
        } else {
            let long = file.size[0].max(file.size[1]);
            match (zoomed, source) {
                // no threads, no full render: the zoom enlarges the first version
                (Some(_), None) if wanting && app.export_picture.inline() => Some(crate::i18n::tr("Not the full size").to_string()),
                (Some(_), None) if wanting => Some(crate::i18n::tr("Loading preview…").to_string()),
                (Some(_), Some(edge)) if edge.saturating_add(1) < long => {
                    Some(crate::i18n::tr_format!("Not the full size: a {n} px version is shown", n = edge))
                }
                _ => None,
            }
        };
        let more = more.or_else(|| {
            let long = file.size[0].max(file.size[1]);
            hdr_from
                .filter(|edge| lit && zoomed.is_some() && edge.saturating_add(1) < long)
                .map(|edge| crate::i18n::tr_format!("HDR shows a {n} px version", n = edge))
        });
        if let Some(more) = more {
            line = format!("{line} · {more}");
        }
        say(line, t.text, under, LABEL);
        under += LABEL_H;
    }
    match offer {
        Offer::Nothing => {}
        Offer::Why(why) => {
            say(crate::i18n::tr(why).to_string(), t.text_dim, under, "label:export:hdr");
            under += NOTE_H;
        }
        Offer::Switch => {
            let labels = ["SDR", "HDR"];
            let width = crate::widgets::segments_width(ui, &labels);
            let at = Rect::from_min_size(pos2(r.center().x - width / 2.0, under), vec2(width, SWITCH_H));
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(at).id_salt("export-tab-hdr"));
            if let Some(i) = crate::widgets::segments(&mut child, "exportTabHdr", &labels, Some(usize::from(!app.export_tab_sdr))) {
                if let Err(e) = app.run("export.previewMode", json!({"target": "tab", "hdr": i == 1})) {
                    log::warn!("export preview: {e}");
                }
                ctx.request_repaint();
            }
            under += SWITCH_H;
        }
    }
    if approximate && (!lit || lost) {
        say(crate::i18n::tr(export_hdr::APPROXIMATE).to_string(), t.text_dim, under, "label:export:approximate");
        under += NOTE_H;
    }
    if let Some(note) = note {
        say(crate::i18n::tr(note).to_string(), t.text_dim, under, NOTE);
    }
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

    /// The Export module on the demo library at `ppp`, its form changed by `set`.
    fn module_at(ppp: f32, set: impl FnOnce(&mut Form)) -> Headless {
        let mut app = LccApp::new(lcc_engine::Session::with_demo(), Default::default());
        app.ui.modern.enabled = false;
        let mut h = Headless::new(app, [1400.0, 900.0], ppp);
        h.app.run("module.export", json!({})).unwrap();
        h.settle(SETTLE);
        h.step();
        change(&mut h, set);
        h.settle(SETTLE);
        h.settle(SETTLE);
        h
    }

    fn change(h: &mut Headless, set: impl FnOnce(&mut Form)) {
        let mut form = h.view.ctx.data(|d| d.get_temp::<Form>(form_id())).expect("the module's settings are up");
        set(&mut form);
        h.view.ctx.data_mut(|d| d.insert_temp(form_id(), form));
    }

    fn long_edge(px: u32) -> impl FnOnce(&mut Form) {
        move |f| {
            f.opts.format = ExportFormat::Jpeg;
            f.full_size = false;
            f.resize = lcc_engine::export::Resize::long_edge(px);
        }
    }

    /// The picture's size in screen pixels, its texture's and the line beside it.
    fn seen(h: &Headless) -> ([f32; 2], [usize; 2], String) {
        let id = h.app.session.active().unwrap();
        let (_, at) = h.app.widgets.iter().find(|(w, _)| w.as_str() == format!("image:export:{}", id.0)).expect("a picture");
        let ppp = h.view.ctx.pixels_per_point();
        let tex = h.app.export_picture.shown.as_ref().expect("rendered").tex.size();
        let line = h.painted_text().into_iter().find(|t| t.contains(" px")).expect("the size line");
        ([at.width() * ppp, at.height() * ppp], tex, line)
    }

    #[test]
    fn a_small_export_is_never_enlarged_at_any_windows_scaling() {
        for ppp in [1.0, 1.25, 1.5] {
            let h = module_at(ppp, long_edge(204));
            let (screen, tex, line) = seen(&h);
            assert_eq!(tex[0].max(tex[1]), 204, "{ppp}: {tex:?}");
            assert!((screen[0] - tex[0] as f32).abs() < 0.01 && (screen[1] - tex[1] as f32).abs() < 0.01, "{ppp}: {screen:?} {tex:?}");
            assert_eq!(line, format!("{} × {} px · 100 %", tex[0], tex[1]), "{ppp}");
        }
    }

    #[test]
    fn a_large_export_is_scaled_down_and_the_line_keeps_the_files_size() {
        let h = module_at(1.25, long_edge(2048));
        let (screen, tex, line) = seen(&h);
        assert!(tex[0].max(tex[1]) < 2048, "scaled to the screen: {tex:?}");
        assert!((screen[0] - tex[0] as f32).abs() < 0.01, "one texel on one screen pixel: {screen:?} {tex:?}");
        assert!(line.starts_with("2048 × "), "{line}");
        assert!(line.ends_with(" %") && !line.contains("· 100 %"), "{line}");
    }

    /// A slider being dragged asks for a new size every frame: nothing is rendered until it rests, and the picture
    /// shown stays.
    #[test]
    fn a_changing_size_renders_once_and_keeps_the_old_picture_meanwhile() {
        let mut h = module_at(1.0, long_edge(204));
        let renders = h.app.export_picture.renders;
        for px in [210, 220, 230, 240, 250] {
            change(&mut h, long_edge(px));
            h.step();
            assert_eq!(seen(&h).1.into_iter().max(), Some(204), "the old picture");
        }
        h.settle(SETTLE);
        h.step();
        assert_eq!(seen(&h).1.into_iter().max(), Some(250));
        assert_eq!(h.app.export_picture.renders, renders + 1);
    }

    #[test]
    fn an_original_says_it_is_the_unchanged_file_with_its_own_size() {
        let h = module_at(1.0, |f| f.opts.format = ExportFormat::Original);
        let p = h.app.session.catalog.photo(h.app.session.active().unwrap()).unwrap();
        let line = format!("Original file, unchanged · {} × {} px", p.width, p.height);
        assert!(h.painted_text().contains(&line), "{line} in {:?}", h.painted_text());
        assert!(h.painted_text().iter().any(|t| t.contains("exported unchanged")));
    }

    #[test]
    fn leaving_the_tab_drops_the_picture() {
        let mut h = module_at(1.0, long_edge(204));
        assert!(h.app.export_picture.shown.is_some());
        h.app.run("module.library", json!({})).unwrap();
        h.step();
        assert!(h.app.export_picture.shown.is_none() && !h.app.export_picture.busy);
    }

    fn request(h: &mut Headless, method: &str, params: serde_json::Value) {
        let r = h.request(method, params, Duration::from_secs(10));
        assert_eq!(r["ok"], true, "{method}: {r}");
        h.settle(SETTLE);
        h.step();
    }

    fn widget(h: &Headless, name: &str) -> Option<Rect> {
        h.app.widgets.iter().find(|(w, _)| w.as_str() == name).map(|(_, r)| *r)
    }

    fn scale(h: &Headless) -> f32 {
        h.app.export_zoom.placed().expect("a picture").scale
    }

    /// `Z`, `Space` and the zoom keys zoom the tab's picture, not the loupe, and leave the tab only alone while typing.
    #[test]
    fn the_zoom_keys_stay_in_the_tab_and_rest_while_typing() {
        let mut h = module_at(1.0, long_edge(2048));
        let loupe = h.app.ui.zoom;
        let home = scale(&h);
        for (key, cmd) in [("Z", false), ("Space", false), ("Equals", true)] {
            request(&mut h, "ui.key", json!({"key": key, "cmd": cmd}));
            assert!(scale(&h) > home, "{key} zooms");
            request(&mut h, "ui.key", json!({"key": "0", "cmd": true}));
            assert_eq!(scale(&h), home, "Cmd+0 is home");
        }
        request(&mut h, "ui.key", json!({"key": "0", "cmd": true, "alt": true}));
        assert_eq!(scale(&h), 1.0, "Cmd+Alt+0 is 1:1");
        request(&mut h, "ui.key", json!({"key": "Minus", "cmd": true}));
        assert!(scale(&h) < 1.0, "Cmd+- steps out");
        request(&mut h, "ui.key", json!({"key": "0", "cmd": true}));
        assert_eq!(h.app.ui.module, ModuleId::Export);
        assert_eq!(h.app.ui.zoom, loupe, "the loupe's zoom is left alone");
        request(&mut h, "ui.clickWidget", json!({"id": "field:exportSubfolder"}));
        for (key, cmd) in [("Z", false), ("Space", false), ("Equals", true)] {
            request(&mut h, "ui.key", json!({"key": key, "cmd": cmd}));
            assert_eq!(scale(&h), home, "{key} while typing");
        }
    }

    #[test]
    fn a_click_shows_a_small_export_larger_and_another_brings_it_back() {
        let mut h = module_at(1.25, long_edge(204));
        let id = h.app.session.active().unwrap();
        let picture = format!("image:export:{}", id.0);
        request(&mut h, "ui.clickWidget", json!({"id": picture}));
        let k = scale(&h);
        assert!(k >= 2.0 && k.fract() == 0.0, "a whole multiple: {k}");
        let part = widget(&h, WINDOW).expect("its pixels");
        assert!((part.width() * 1.25 - 204.0 * k).abs() < 1.0, "{part:?} at {k}");
        assert!(h.painted_text().iter().any(|t| t.ends_with(&format!("· {:.0} %", k * 100.0))));
        assert_eq!(h.app.export_picture.detail.renders, 0, "the picture is the file: no other render");
        request(&mut h, "ui.clickWidget", json!({"id": "view:export:zoom"}));
        assert_eq!(scale(&h), 1.0);
        assert!(widget(&h, WINDOW).is_none());
    }

    #[test]
    fn zoom_stays_when_the_sharpening_changes_and_goes_home_with_another_size() {
        let mut h = module_at(1.0, long_edge(2048));
        request(&mut h, "ui.key", json!({"key": "Z"}));
        change(&mut h, |f| f.opts.sharpen = lcc_engine::export::SharpenFor::Screen);
        h.settle(SETTLE);
        h.step();
        assert_eq!(scale(&h), 1.0, "kept");
        change(&mut h, long_edge(1600));
        h.settle(SETTLE);
        h.step();
        assert!(!h.app.export_zoom.zoomed(), "another size");
    }

    fn full_size(f: &mut Form) {
        f.opts.format = ExportFormat::Jpeg;
        f.full_size = true;
    }

    /// A file larger than its picture is rendered whole when first zoomed in on, once, and what is uploaded is
    /// only about what shows.
    #[test]
    fn the_full_size_is_rendered_only_when_zoomed_and_only_the_part_on_screen_goes_up() {
        // (just past what is rendered at its real size, so that the render costs little)
        let mut h = module_at(1.0, long_edge(2600));
        let file = 2600;
        assert_eq!(h.app.export_picture.detail.renders, 0);
        assert!(seen(&h).1[0] < file, "the first version fits the view");
        request(&mut h, "ui.key", json!({"key": "Z"}));
        assert_eq!(scale(&h), 1.0);
        assert_eq!(h.app.export_picture.detail.renders, 1);
        let tex = h.app.export_picture.detail.window.as_ref().expect("the part on screen").tex.size();
        let area = widget(&h, "view:export:zoom").unwrap();
        assert!(tex[0] as f32 <= area.width() + 520.0 && tex[1] as f32 <= area.height() + 520.0, "{tex:?} for {area:?}");
        assert!(!h.painted_text().iter().any(|t| t.contains("Loading") || t.contains("full size")), "nothing left to say");
        request(&mut h, "ui.key", json!({"key": "Z"}));
        assert!(widget(&h, WINDOW).is_none(), "the first version again");
        request(&mut h, "ui.key", json!({"key": "Z"}));
        assert_eq!(h.app.export_picture.detail.renders, 1, "kept");
        h.app.run("module.library", json!({})).unwrap();
        h.step();
        let detail = &h.app.export_picture.detail;
        assert!(detail.window.is_none() && detail.full_edge().is_none() && !h.app.export_zoom.zoomed());
    }

    /// Zoomed out again, another photo still stops and frees the full version.
    #[test]
    fn another_photo_frees_the_full_version_also_from_home() {
        let mut h = module_at(1.0, long_edge(2600));
        request(&mut h, "ui.key", json!({"key": "Z"}));
        request(&mut h, "ui.key", json!({"key": "Z"}));
        assert!(h.app.export_picture.detail.full_edge().is_some(), "kept");
        let other = h.app.session.visible_cloned()[1];
        request(&mut h, "engine.execute", json!({"command": "library.select", "params": {"ids": [other.0]}}));
        assert!(h.app.export_picture.detail.full_edge().is_none() && !h.app.export_zoom.zoomed());
    }

    #[test]
    fn a_file_too_large_for_the_memory_limit_is_zoomed_into_a_smaller_version_and_says_so() {
        let mut h = module_at(1.0, full_size);
        h.app.export_picture.detail.limit = Some(1);
        request(&mut h, "ui.key", json!({"key": "Z"}));
        assert_eq!(h.app.export_picture.detail.full_edge(), Some(4096));
        let p = h.app.session.catalog.photo(h.app.session.active().unwrap()).unwrap();
        let line = format!("{} × {} px · 100 % · Not the full size: a 4096 px version is shown", p.width, p.height);
        assert!(h.painted_text().contains(&line), "{line} in {:?}", h.painted_text());
    }

    /// The web build has no threads: the render runs on the UI thread, after a frame that says it is loading.
    #[test]
    fn without_threads_the_page_says_it_is_loading_and_then_has_its_picture() {
        let mut app = LccApp::new(lcc_engine::Session::with_demo(), Default::default());
        app.ui.modern.enabled = false;
        app.export_picture.run_inline = true;
        let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
        h.app.run("module.export", json!({})).unwrap();
        for _ in 0..120 {
            if h.app.export_picture.waiting() {
                break;
            }
            h.step();
        }
        assert!(h.app.export_picture.waiting() && h.app.export_picture.shown.is_none());
        assert!(h.painted_text().iter().any(|t| t.contains("Loading preview…")), "{:?}", h.painted_text());
        h.settle(SETTLE);
        h.step();
        assert!(!h.app.export_picture.waiting() && h.app.export_picture.shown.is_some());
        assert!(!h.painted_text().iter().any(|t| t.contains("Loading preview…")));
    }

    /// A render in progress is left alone by what does not change its picture; an edit of the photo renders again.
    #[test]
    fn only_what_changes_the_picture_cancels_or_repeats_its_render() {
        let mut h = module_at(1.0, long_edge(204));
        let gate = Arc::new(Mutex::new(()));
        h.app.export_picture.hold = Some(gate.clone());
        let held = gate.lock().unwrap();
        change(&mut h, long_edge(300));
        for _ in 0..120 {
            if h.app.export_picture.cancelled().is_some() {
                break;
            }
            h.step();
        }
        let renders = h.app.export_picture.renders;
        let (shown, other) = (h.app.session.active().unwrap(), h.app.session.visible_cloned()[1]);
        let revision = h.app.session.catalog.revision;
        h.app.run("photo.rate", json!({"rating": 3, "ids": [other.0]})).unwrap();
        h.app.run("photo.rate", json!({"rating": 4, "ids": [shown.0]})).unwrap();
        h.app.run("album.create", json!({"name": "while it renders"})).unwrap();
        assert!(h.app.session.catalog.touched_since(revision).is_none(), "a broad change");
        for _ in 0..30 {
            h.step();
        }
        assert_eq!(h.app.export_picture.cancelled(), Some(false), "still the same render");
        drop(held);
        h.settle(SETTLE);
        h.step();
        assert_eq!(seen(&h).1.into_iter().max(), Some(300));
        assert_eq!(h.app.export_picture.renders, renders);
        h.app.run("develop.set", json!({"control": "light.exposure", "value": 0.7})).unwrap();
        for _ in 0..30 {
            h.step();
        }
        h.settle(SETTLE);
        assert_eq!(h.app.export_picture.renders, renders + 1);
    }

    /// The same holds for the full-size render of a zoomed view.
    #[test]
    fn only_what_changes_the_picture_cancels_or_repeats_the_full_render() {
        let mut h = module_at(1.0, long_edge(2600));
        let gate = Arc::new(Mutex::new(()));
        h.app.export_picture.hold = Some(gate.clone());
        let held = gate.lock().unwrap();
        let r = h.request("ui.key", json!({"key": "Z"}), Duration::from_secs(10));
        assert_eq!(r["ok"], true, "{r}");
        for _ in 0..120 {
            if h.app.export_picture.detail.cancelled().is_some() {
                break;
            }
            h.step();
        }
        let (shown, other) = (h.app.session.active().unwrap(), h.app.session.visible_cloned()[1]);
        let revision = h.app.session.catalog.revision;
        h.app.run("photo.rate", json!({"rating": 3, "ids": [other.0]})).unwrap();
        h.app.run("photo.rate", json!({"rating": 4, "ids": [shown.0]})).unwrap();
        h.app.run("album.create", json!({"name": "while it renders"})).unwrap();
        assert!(h.app.session.catalog.touched_since(revision).is_none(), "a broad change");
        for _ in 0..30 {
            h.step();
        }
        assert_eq!(h.app.export_picture.detail.cancelled(), Some(false), "still the same render");
        drop(held);
        h.settle(SETTLE);
        h.step();
        assert_eq!(h.app.export_picture.detail.full_edge(), Some(2600));
        assert_eq!(h.app.export_picture.detail.renders, 1);
    }

    /// The web build renders no full-size version: the zoom enlarges the first one, and the line says so.
    #[test]
    fn without_threads_a_zoom_enlarges_the_first_version_and_says_so() {
        let mut h = module_at(1.0, long_edge(2600));
        h.app.export_picture.run_inline = true;
        request(&mut h, "ui.key", json!({"key": "Z"}));
        assert_eq!(scale(&h), 1.0);
        assert_eq!(h.app.export_picture.detail.renders, 0);
        assert!(h.app.export_picture.detail.full_edge().is_none());
        let text = h.painted_text();
        assert!(text.iter().any(|t| t.ends_with("· 100 % · Not the full size")), "{text:?}");
    }

    /// A picture that is the file is cut for the zoomed view without a thread too.
    #[test]
    fn without_threads_the_part_on_screen_still_goes_up() {
        let mut h = module_at(1.0, long_edge(204));
        h.app.export_picture.run_inline = true;
        request(&mut h, "ui.key", json!({"key": "Z"}));
        assert!(widget(&h, WINDOW).is_some());
    }

    /// The Library may still be in Survey, whose zoom has commands of its own: on the Export tab they are the
    /// preview's all the same.
    #[test]
    fn surveys_zoom_commands_are_the_previews_on_the_tab() {
        let mut h = module_at(1.0, long_edge(2048));
        h.app.run("view.survey", json!({})).unwrap();
        h.step();
        h.app.run("module.export", json!({})).unwrap();
        h.settle(SETTLE);
        h.step();
        assert_eq!(h.app.ui.view, crate::state::ViewMode::Survey, "still the view behind the tab");
        let home = scale(&h);
        for command in ["view.zoomToggle", "view.zoom100", "view.zoomIn"] {
            assert_eq!(h.app.run(command, json!({})).unwrap(), serde_json::Value::Null, "{command} is not Survey's");
            h.step();
            assert!(scale(&h) > home, "{command} zooms the preview");
            h.app.run("view.zoomFitAll", json!({})).unwrap();
            h.step();
            assert_eq!(scale(&h), home, "Fit All shows the whole picture");
        }
    }

    /// The window's HDR output, standing in: the screen's headroom as the test sets it, the slots uploaded, the slots
    /// whose upload fails, the slots freed, and whether it offers to take texels it then refuses.
    #[derive(Clone, Default)]
    struct Hdr(
        std::rc::Rc<std::cell::Cell<Option<f32>>>,
        std::rc::Rc<std::cell::RefCell<Vec<u8>>>,
        std::rc::Rc<std::cell::RefCell<Vec<u8>>>,
        std::rc::Rc<std::cell::RefCell<Vec<u8>>>,
        std::rc::Rc<std::cell::Cell<bool>>,
    );

    impl crate::HdrOutput for Hdr {
        fn headroom(&mut self) -> Option<f32> {
            self.0.get()
        }
        fn upload(&mut self, slot: u8, width: usize, height: usize, rgb: &[f32]) -> Result<egui::TextureId, String> {
            assert_eq!(rgb.len(), width * height * 3);
            self.1.borrow_mut().push(slot);
            if self.2.borrow().contains(&slot) {
                return Err("no texture".to_owned());
            }
            Ok(egui::TextureId::User(900 + u64::from(slot)))
        }
        fn release(&mut self, slot: u8) {
            self.3.borrow_mut().push(slot);
        }
        fn texel_headroom(&self) -> Option<f32> {
            self.4.get().then_some(4.0)
        }
    }

    /// `seconds` of the app's time pass, and what that starts finishes.
    fn pass(h: &mut Headless, seconds: f64) {
        let until = h.time() + seconds;
        while h.time() < until {
            h.step();
        }
        rest(h);
    }

    #[test]
    fn a_failed_hdr_upload_shows_sdr_with_a_line_and_is_tried_again_a_few_times() {
        let lost = |h: &Headless| h.painted_text().iter().any(|t| t.contains("HDR could not be shown"));
        for (slot, zoomed) in [(4u8, false), (5, true)] {
            let tex = egui::TextureId::User(900 + u64::from(slot));
            let (mut h, hdr) = hdr_module(hdr_file(2600));
            if zoomed {
                request(&mut h, "ui.key", json!({"key": "Z"}));
                rest(&mut h);
            }
            assert!(draws(&h, tex) && !lost(&h), "slot {slot}");
            let tries = |hdr: &Hdr| hdr.1.borrow().iter().filter(|s| **s == slot).count();
            let renders = |h: &Headless| (h.app.export_picture.renders, h.app.export_picture.detail.renders);

            // it fails (another headroom makes the texture again): the SDR picture, a line, the choice kept
            hdr.2.borrow_mut().push(slot);
            let before = tries(&hdr);
            hdr.0.set(Some(3.0));
            assert!(h.step_until(SETTLE, |_| tries(&hdr) > before), "slot {slot}: tried");
            // (the next try is put in the future, so that slow renders here cannot make one due)
            let n = usize::from(zoomed);
            h.app.export_picture.tries[n].at = h.time() + 1e6;
            rest(&mut h);
            assert_eq!(tries(&hdr), before + 1, "slot {slot}");
            assert!(!draws(&h, tex) && lost(&h) && !h.app.export_tab_sdr, "slot {slot}: {:?}", h.painted_text());
            assert!(hdr.3.borrow().contains(&slot), "slot {slot}: the texture is freed");
            for _ in 0..10 {
                h.step();
            }
            assert_eq!(tries(&hdr), before + 1, "slot {slot}: not at every frame");
            // a resized window makes the picture anew, and a drag another part: neither tries before its time
            h.size = egui::vec2(1300.0, 850.0);
            rest(&mut h);
            if zoomed {
                h.app.export_zoom.pan(egui::vec2(-700.0, 0.0));
                h.step();
                rest(&mut h);
            }
            assert_eq!(tries(&hdr), before + 1, "slot {slot}: not before its time");
            h.app.export_picture.tries[n].at = h.time();
            let rendered = renders(&h);

            // a second later it is tried again and works: HDR, no line, nothing rendered again
            hdr.2.borrow_mut().clear();
            pass(&mut h, 1.2);
            assert!(draws(&h, tex) && !lost(&h), "slot {slot}: {:?}", h.painted_text());
            assert_eq!((tries(&hdr), renders(&h)), (before + 2, rendered), "slot {slot}");

            // a lasting failure: the first try and three more, then no more
            hdr.2.borrow_mut().push(slot);
            let before = tries(&hdr);
            hdr.0.set(Some(2.0));
            rest(&mut h);
            for _ in 0..6 {
                pass(&mut h, 1.2);
            }
            assert_eq!(tries(&hdr), before + 4, "slot {slot}");
            assert!(!draws(&h, tex) && lost(&h), "slot {slot}");

            // HDR clicked again: tried again
            hdr.2.borrow_mut().clear();
            request(&mut h, "ui.clickWidget", json!({"id": "button:exportTabHdr-1"}));
            rest(&mut h);
            assert!(draws(&h, tex) && !lost(&h), "slot {slot}: {:?}", h.painted_text());
            assert_eq!(renders(&h), rendered, "slot {slot}");
        }
    }

    #[test]
    fn texels_the_output_refuses_go_up_as_floats() {
        let (mut h, hdr) = hdr_module(hdr_file(204));
        hdr.4.set(true);
        hdr.0.set(Some(3.0));
        rest(&mut h);
        assert!(draws(&h, egui::TextureId::User(904)), "HDR, not SDR without a word");
    }

    #[test]
    fn the_preview_mode_command_changes_only_its_target() {
        let (mut h, _) = hdr_module(hdr_file(204));
        // (the dialog's HDR, the tab's HDR)
        let state = |h: &Headless| (h.app.ui.export_preview_hdr, !h.app.export_tab_sdr);
        let run = |h: &mut Headless, p: serde_json::Value| h.app.run("export.previewMode", p);
        assert_eq!(state(&h), (false, true), "the dialog starts with SDR, the tab with HDR");
        for (params, after) in [
            (json!({"target": "tab", "hdr": false}), (false, false)),
            (json!({"target": "tab"}), (false, true)),
            (json!({}), (true, true)),
            (json!({"target": "dialog", "hdr": false}), (false, true)),
            (json!({"hdr": true}), (true, true)),
        ] {
            run(&mut h, params.clone()).unwrap();
            assert_eq!(state(&h), after, "{params}");
        }
        assert!(run(&mut h, json!({"target": "web"})).is_err());
        assert_eq!(state(&h), (true, true));
    }

    /// The Export module with an HDR screen, on a demo photo edited in HDR.
    fn hdr_module(set: impl FnOnce(&mut Form)) -> (Headless, Hdr) {
        let hdr = Hdr::default();
        hdr.0.set(Some(4.0));
        let services = crate::Services { hdr_output: Some(Box::new(hdr.clone())), ..Default::default() };
        let mut app = LccApp::new(lcc_engine::Session::with_demo(), services);
        app.ui.modern.enabled = false;
        app.session.execute("develop.hdr", &json!({"enabled": true})).unwrap();
        app.session.execute("develop.set", &json!({"control": "light.exposure", "value": 1.0})).unwrap();
        let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
        h.app.run("module.export", json!({})).unwrap();
        h.settle(SETTLE);
        h.step();
        change(&mut h, set);
        rest(&mut h);
        (h, hdr)
    }

    fn rest(h: &mut Headless) {
        for _ in 0..3 {
            h.settle(SETTLE);
            h.step();
        }
    }

    fn hdr_file(px: u32) -> impl FnOnce(&mut Form) {
        move |f| {
            long_edge(px)(f);
            f.opts.hdr = true;
        }
    }

    fn draws(h: &Headless, tex: egui::TextureId) -> bool {
        h.view.painted_shapes().iter().any(|s| matches!(s, egui::epaint::Shape::Mesh(m) if m.texture_id == tex))
    }

    #[test]
    fn an_hdr_file_shows_hdr_first_and_switching_keeps_the_zoom_without_a_render() {
        let (fit, zoomed) = (egui::TextureId::User(904), egui::TextureId::User(905));
        let (mut h, hdr) = hdr_module(hdr_file(2600));
        assert!(widget(&h, "button:exportTabHdr-1").is_some(), "the switch");
        assert!(draws(&h, fit), "HDR first");
        request(&mut h, "ui.key", json!({"key": "Z"}));
        rest(&mut h);
        assert!(draws(&h, zoomed), "the zoomed part in HDR");
        let before = (scale(&h), widget(&h, WINDOW), h.app.export_picture.renders, h.app.export_picture.detail.renders, hdr.1.borrow().len());
        request(&mut h, "ui.clickWidget", json!({"id": "button:exportTabHdr-0"}));
        assert!(!draws(&h, zoomed) && !draws(&h, fit), "the SDR picture");
        assert_eq!(before, (scale(&h), widget(&h, WINDOW), h.app.export_picture.renders, h.app.export_picture.detail.renders, hdr.1.borrow().len()));
        request(&mut h, "ui.clickWidget", json!({"id": "button:exportTabHdr-1"}));
        assert!(draws(&h, zoomed), "and back");
    }

    #[test]
    fn where_hdr_cant_be_shown_a_line_says_why_and_only_sdr_is_rendered() {
        let (mut h, hdr) = hdr_module(hdr_file(204));
        request(&mut h, "ui.clickWidget", json!({"id": "button:exportTabHdr-0"}));
        for (headroom, preview, why) in [(None, true, "isn't showing HDR"), (Some(4.0), false, "HDR Preview is off")] {
            hdr.0.set(headroom);
            h.app.ui.hdr_preview = preview;
            // other settings, so that the picture is rendered anew
            change(&mut h, hdr_file(if headroom.is_none() { 210 } else { 220 }));
            rest(&mut h);
            assert!(widget(&h, "button:exportTabHdr-0").is_none(), "no switch");
            assert!(h.painted_text().iter().any(|t| t.contains(why)), "{why}: {:?}", h.painted_text());
            let shown = h.app.export_picture.shown.as_ref().expect("the SDR picture");
            assert!(shown.hdr.is_none(), "{why}");
            let size = h.app.export_picture.shown.as_ref().map(|s| s.file.size).unwrap();
            assert!(h.app.export_picture.real(size).expect("rendered").pic.hdr.is_none(), "{why}: no HDR render");
        }
        h.app.ui.hdr_preview = true;
        rest(&mut h);
        assert!(widget(&h, "button:exportTabHdr-1").is_some() && h.app.export_tab_sdr, "back, and the choice is kept");
    }

    #[test]
    fn where_hdr_does_not_fit_at_full_size_sdr_stays_the_files_size() {
        let (mut h, _) = hdr_module(hdr_file(4600));
        let form = h.view.ctx.data(|d| d.get_temp::<Form>(form_id())).unwrap();
        let p = h.app.session.catalog.photo(h.app.session.active().unwrap()).unwrap();
        let opts = lcc_engine::export::ExportOptions { resize: Some(form.resize), ..form.opts.clone() };
        // room for the SDR picture at full size, not for HDR beside it
        h.app.export_picture.detail.limit = Some(lcc_engine::export::full_preview_bytes(p, &opts, false) + 1_000_000);
        request(&mut h, "ui.key", json!({"key": "Z"}));
        rest(&mut h);
        assert_eq!(h.app.export_picture.detail.full_edge(), Some(4600), "SDR at the file's size");
        assert!(h.painted_text().iter().any(|t| t.contains("HDR shows a 4096 px version")), "{:?}", h.painted_text());
    }
}
