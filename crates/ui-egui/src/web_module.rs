use crate::json_ext::JsonExt as _;
use crate::popup_typeahead::PopupItems;
use egui::{Align2, Color32, Rect, Sense, Stroke, pos2, vec2};
use lcc_webgallery::Server;
use lcc_webgallery::{GallerySettings, MetadataMode, Template};
use serde_json::{Value, json};

use crate::LccApp;
use crate::command_error::CommandError;
use crate::module::{Edge, Module, ModuleId, ModuleKey, PanelId};
use crate::text_field::TextField;
use crate::theme::Tokens;
use crate::widgets::register;

#[derive(Clone, Default)]
pub struct WebUi {
    pub settings: GallerySettings,
    pub gallery_name: String,
    pub server: Server,
    pub password: String,
    pub status: String,
    pub galleries: Vec<String>,
    pub servers: Vec<Server>,

    pub host_key_seen: String,
    pub loaded: bool,

    pub share_account: String,
    pub share_album: String,
    pub share_days: u32,
    pub share_password: String,
    pub share_no_download: bool,
    pub share_hide_metadata: bool,

    pub share_url: String,
}

fn state_id() -> egui::Id {
    egui::Id::new("lcc-web-module")
}

thread_local! {

    static PENDING: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };

    static RELOAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };

    static SHOWN: std::cell::RefCell<Option<GallerySettings>> = const { std::cell::RefCell::new(None) };

    static QUEUED: std::cell::RefCell<Option<GallerySettings>> = const { std::cell::RefCell::new(None) };
}

pub fn shown_settings() -> GallerySettings {
    SHOWN.with(|s| s.borrow().clone()).unwrap_or_default()
}

pub fn queue_settings(s: GallerySettings) {
    SHOWN.with(|x| *x.borrow_mut() = Some(s.clone()));
    QUEUED.with(|q| *q.borrow_mut() = Some(s));
}

pub fn open_creation(app: &mut LccApp, id: u64) -> Result<Value, String> {
    let c = lcc_engine::creations::creations_of(&app.session, Some(lcc_layout::CreationKind::Web))
        .into_iter()
        .find(|c| c.id.0 == id)
        .ok_or("not a saved web gallery")?;
    PENDING.with(|p| p.set(Some(id)));
    Ok(json!({"opened": c.name, "id": id, "photos": c.photos.len()}))
}

fn take_pending(app: &mut LccApp, st: &mut WebUi) {
    let Some(id) = PENDING.with(std::cell::Cell::take) else { return };
    if let Some(c) = lcc_engine::creations::creations_of(&app.session, Some(lcc_layout::CreationKind::Web)).into_iter().find(|c| c.id.0 == id) {
        st.settings = GallerySettings::saved(&c.settings);
        st.gallery_name = c.name;
        st.loaded = false;
    }
}

pub fn state(ctx: &egui::Context) -> WebUi {
    ctx.data(|d| d.get_temp::<WebUi>(state_id())).unwrap_or_default()
}

fn store(ctx: &egui::Context, s: WebUi) {
    ctx.data_mut(|d| d.insert_temp(state_id(), s));
}

pub struct WebModule;

pub static WEB: WebModule = WebModule;

const PREVIEW_MAX: usize = 60;

impl Module for WebModule {
    fn id(&self) -> ModuleId {
        ModuleId::Web
    }
    fn left_panels(&self) -> &'static [PanelId] {
        &[]
    }
    fn right_panels(&self) -> &'static [PanelId] {
        crate::module::WEB_RIGHT
    }
    // `center` places the one column beside the preview, as it always did
    fn own_sides(&self) -> bool {
        true
    }
    fn single_panel(&self) -> bool {
        true
    }
    fn toolbar(&self, _ui: &mut egui::Ui, _app: &mut LccApp) {}
    fn center(&self, ui: &mut egui::Ui, app: &mut LccApp) {
        let t = Tokens::get(ui.ctx());
        let mut area = ui.available_rect_before_wrap();
        if crate::module::edge_visible(app, Edge::Bottom) {
            let film = Rect::from_min_max(pos2(area.left(), area.bottom() - app.ui.film_height()), area.max);
            area.max.y = film.top();
            crate::panels::detail::filmstrip(app, ui, film);
        }
        app.canvas_rect = Some(area);
        register(ui.ctx(), "view:module:web", area);
        let mut st = state(ui.ctx());
        take_pending(app, &mut st);
        if let Some(s) = QUEUED.with(|q| q.borrow_mut().take()) {
            st.settings = s;
        }
        if RELOAD.with(std::cell::Cell::take) {
            st.loaded = false;

            ui.ctx().forget_all_images();
        }
        SHOWN.with(|s| *s.borrow_mut() = Some(st.settings.clone()));
        if !st.loaded {
            refresh_lists(app, &mut st);
            st.loaded = true;
        }
        if !crate::module::edge_visible(app, Edge::Right) {
            preview(ui, app, &st.settings, area);
            ui.allocate_rect(area, Sense::hover());
            store(ui.ctx(), st);
            return;
        }
        let mut preview_rect = area;
        let (col_rect, col_max) = crate::panels::side_rect(&mut preview_rect, false, app.ui.right_width, crate::state::RIGHT_WIDTH, None);
        ui.painter().rect_filled(col_rect, 0.0, t.chrome);
        ui.painter().vline(col_rect.left(), col_rect.y_range(), egui::Stroke::new(1.0, t.divider));
        preview(ui, app, &st.settings, preview_rect);
        let mut col = ui.new_child(egui::UiBuilder::new().max_rect(col_rect).id_salt("web-settings"));
        status_line(&mut col, &st);
        crate::panels::classic::stack(
            app,
            &mut col,
            crate::module::WEB_RIGHT,
            "web-settings-scroll",
            |_, _| true,
            |app, ui, p| {
                settings_panel(ui, app, &mut st, p);
            },
        );
        if let Some(d) = crate::panels::side_handle(ui, col_rect, false, "web:settings", crate::state::RIGHT_WIDTH, col_max, false) {
            app.ui.set_side_width(false, d);
        }
        ui.allocate_rect(area, Sense::hover());
        store(ui.ctx(), st);
    }
    fn keymap(&self) -> &'static [ModuleKey] {
        WEB_KEYS
    }
    fn command_prefixes(&self) -> &'static [&'static str] {
        &["web.", "webui."]
    }
}

const WEB_KEYS: &[ModuleKey] = &[("Cmd+R", "webui.reload", "{}"), ("Cmd+Alt+P", "webui.previewInBrowser", "{}"), crate::help_overlay::KEY];

fn c32(hex: &str) -> Color32 {
    let [r, g, b] = lcc_webgallery::settings::color_rgb(hex);
    Color32::from_rgb(r, g, b)
}

fn to_hex(c: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

fn preview(ui: &mut egui::Ui, app: &mut LccApp, s: &GallerySettings, rect: Rect) {
    let s = s.sanitized();
    let t = Tokens::get(ui.ctx());
    register(ui.ctx(), "view:web:preview", rect);
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 0.0, c32(&s.palette.background));
    let pad = 16.0;
    let mut y = rect.top() + pad;
    let text = c32(&s.palette.text);
    let detail = c32(&s.palette.detail_text);
    if !s.site.title.is_empty() {
        let g = p.layout_no_wrap(s.site.title.clone(), t.font(22.0), text);
        y += g.size().y;
        p.galley(pos2(rect.left() + pad, y - g.size().y), g, text);
    }
    if !s.site.collection_title.is_empty() {
        let g = p.layout_no_wrap(s.site.collection_title.clone(), t.font(14.0), detail);
        p.galley(pos2(rect.left() + pad, y + 4.0), g.clone(), detail);
        y += g.size().y + 4.0;
    }
    if !s.site.description.is_empty() {
        let g = p.layout(s.site.description.clone(), t.font(12.0), detail, (rect.width() - 2.0 * pad).max(10.0));
        p.galley(pos2(rect.left() + pad, y + 6.0), g.clone(), detail);
        y += g.size().y + 6.0;
    }
    y += 12.0;
    let ids: Vec<lcc_catalog::PhotoId> = {
        let sel = app.session.selection.ids.clone();
        if sel.len() > 1 { sel } else { app.session.visible().to_vec() }
    };
    let ids: Vec<_> = ids.into_iter().take(PREVIEW_MAX).collect();
    let inner_w = (rect.width() - 2.0 * pad).max(40.0);
    let gap = 8.0;
    let scale = 0.6;
    let border = if s.appearance.photo_borders { s.appearance.border_width as f32 * scale } else { 0.0 };
    let border_c = c32(&s.palette.border);
    let mut cells: Vec<Rect> = Vec::new();
    if s.template == Template::Track || s.template == Template::Single {
        let stage_h = (rect.bottom() - y - pad - 90.0).max(60.0);
        let stage = Rect::from_min_size(pos2(rect.left() + pad, y), vec2(inner_w, stage_h));
        cells.push(stage);
        if let Some(id) = ids.first() {
            draw_photo(&p, app, *id, stage, border, border_c);
        }
        if s.template == Template::Track {
            let cell = 70.0;
            let mut x = rect.left() + pad;
            for (i, id) in ids.iter().enumerate() {
                let r = Rect::from_min_size(pos2(x, stage.bottom() + 12.0), vec2(cell, cell));
                if r.left() > rect.right() {
                    break;
                }
                p.rect_filled(r, 0.0, c32(&s.palette.cell));
                cells.push(r);
                draw_photo(&p, app, *id, r.shrink(4.0), border, border_c);
                if s.appearance.cell_numbers {
                    p.text(r.left_top() + vec2(3.0, 2.0), Align2::LEFT_TOP, format!("{}", i + 1), t.font(9.0), detail);
                }
                x += cell + gap;
            }
        }
        if app.ui.web.show_guides {
            draw_guides(&p, rect, pad, &cells);
        }
        return;
    }
    let cols = match s.template {
        Template::Square => s.appearance.columns as usize,
        _ => ((inner_w + gap) / (s.appearance.thumb_size as f32 * 0.75 * scale + gap)).floor().max(1.0) as usize,
    }
    .max(1);
    let cell_w = (inner_w - gap * (cols as f32 - 1.0)) / cols as f32;
    let cap_h = if s.appearance.thumb_captions { 16.0 } else { 0.0 };
    let cell_h = (cell_w).min(s.appearance.thumb_size as f32 * scale + 16.0).max(20.0) + cap_h;
    for (i, id) in ids.iter().enumerate() {
        let (row, col) = (i / cols, i % cols);
        let r = Rect::from_min_size(pos2(rect.left() + pad + col as f32 * (cell_w + gap), y + row as f32 * (cell_h + gap)), vec2(cell_w, cell_h));
        if r.top() > rect.bottom() {
            break;
        }
        p.rect_filled(r, 0.0, c32(&s.palette.cell));
        cells.push(r);
        let img = Rect::from_min_max(r.min + vec2(6.0, 6.0), r.max - vec2(6.0, 6.0 + cap_h));
        if s.template == Template::Square {
            let side = img.width().min(img.height());
            draw_photo(&p, app, *id, Rect::from_center_size(img.center(), vec2(side, side)), border, border_c);
        } else {
            draw_photo(&p, app, *id, img, border, border_c);
        }
        if s.appearance.cell_numbers {
            p.text(r.left_top() + vec2(4.0, 2.0), Align2::LEFT_TOP, format!("{}", i + 1), t.font(9.0), detail);
        }
        if cap_h > 0.0 {
            let title = app.session.catalog.photo(*id).map(|ph| ph.meta.title.clone()).unwrap_or_default();
            p.text(pos2(r.center().x, r.bottom() - 4.0), Align2::CENTER_BOTTOM, title, t.font(10.0), text);
        }
    }
    if app.ui.web.show_guides {
        draw_guides(&p, rect, pad, &cells);
    }
}

fn draw_guides(p: &egui::Painter, page: Rect, margin: f32, cells: &[Rect]) {
    let margin_c = Color32::from_rgb(0x2e, 0xa0, 0xff);
    let cell_c = Color32::from_rgb(0xff, 0x4d, 0xc4);
    p.rect_stroke(page.shrink(margin), 0.0, Stroke::new(1.0, margin_c), egui::StrokeKind::Inside);
    for r in cells {
        p.rect_stroke(*r, 0.0, Stroke::new(1.0, cell_c), egui::StrokeKind::Inside);
    }
}

fn draw_photo(p: &egui::Painter, app: &mut LccApp, id: lcc_catalog::PhotoId, r: Rect, border: f32, border_c: Color32) {
    crate::panels::grid::request_thumb(app, id, 256, 8);
    let Some(tex) = app.renderer.thumb(id) else {
        p.rect_filled(r, 0.0, Color32::from_gray(60));
        return;
    };
    let [w, h] = tex.size;
    let aspect = w.max(1) as f32 / h.max(1) as f32;
    let fit = if r.width() / r.height().max(1.0) > aspect { vec2(r.height() * aspect, r.height()) } else { vec2(r.width(), r.width() / aspect) };
    let dst = Rect::from_center_size(r.center(), fit);
    p.image(tex.id(), dst, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    if border > 0.0 {
        p.rect_stroke(dst, 0.0, Stroke::new(border, border_c), egui::StrokeKind::Outside);
    }
}

fn refresh_lists(app: &mut LccApp, st: &mut WebUi) {
    if let Ok(Value::Array(g)) = app.session.execute("web.galleries", &json!({})) {
        st.galleries = g.iter().filter_map(|x| x["name"].as_str().map(str::to_string)).collect();
    }
    if let Ok(v) = app.session.execute("web.servers", &json!({})) {
        st.servers = serde_json::from_value(v).unwrap_or_default();
    }
}

fn field(ui: &mut egui::Ui, id: &str, label: &str, text: &mut String) {
    ui.label(crate::i18n::tr(label));
    let r = TextField::singleline(&format!("field:web:{id}"), text).width(ui.available_width()).show(ui);
    crate::access::label(&r.response, label);
}

fn color_row(ui: &mut egui::Ui, label: &str, hex: &mut String) {
    ui.horizontal(|ui| {
        let mut c = lcc_webgallery::settings::color_rgb(hex);
        let r = crate::color_readout::on_picker(ui.color_edit_button_srgb(&mut c), c);
        crate::access::label(&r, label);
        if r.changed() {
            *hex = to_hex(c);
        }
        ui.label(crate::i18n::tr(label));
    });
}

/// One block of the settings column: what it holds is what the column always held.
fn settings_panel(ui: &mut egui::Ui, app: &mut LccApp, st: &mut WebUi, p: PanelId) {
    match p {
        PanelId::WebTemplates => {
            SHOWN.with(|x| *x.borrow_mut() = Some(st.settings.clone()));
            crate::web_templates::browser(ui, app);
        }
        PanelId::WebSite => {
            let s = &mut st.settings;
            field(ui, "title", "Site title", &mut s.site.title);
            field(ui, "collection", "Collection title", &mut s.site.collection_title);
            field(ui, "description", "Collection description", &mut s.site.description);
            field(ui, "contact", "Contact info", &mut s.site.contact);
            field(ui, "link", "Web or mail link", &mut s.site.link);
        }
        PanelId::WebPalette => {
            let s = &mut st.settings;
            color_row(ui, "Background", &mut s.palette.background);
            color_row(ui, "Text", &mut s.palette.text);
            color_row(ui, "Detail text", &mut s.palette.detail_text);
            color_row(ui, "Cells", &mut s.palette.cell);
            color_row(ui, "Rollover", &mut s.palette.cell_hover);
            color_row(ui, "Grid lines", &mut s.palette.border);
            color_row(ui, "Links", &mut s.palette.accent);
        }
        PanelId::WebAppearance => {
            let s = &mut st.settings;
            ui.add(egui::Slider::new(&mut s.appearance.columns, 2..=10).text(crate::i18n::tr("Columns")));
            ui.add(egui::Slider::new(&mut s.appearance.thumb_size, 80..=400).text(crate::i18n::tr("Thumbnail size")));
            ui.checkbox(&mut s.appearance.cell_numbers, crate::i18n::tr("Show cell numbers"));
            ui.checkbox(&mut s.appearance.photo_borders, crate::i18n::tr("Photo borders"));
            ui.add(egui::Slider::new(&mut s.appearance.border_width, 0..=20).text(crate::i18n::tr("Border width")));
            ui.add(egui::Slider::new(&mut s.appearance.image_page_size, 300..=4096).text(crate::i18n::tr("Image page size")));
            ui.checkbox(&mut s.appearance.thumb_captions, crate::i18n::tr("Captions under thumbnails"));
        }
        PanelId::WebImageInfo => {
            let s = &mut st.settings;
            field(ui, "imageTitle", "Title", &mut s.image_info.title);
            field(ui, "imageCaption", "Caption", &mut s.image_info.caption);
            let more: &[&str] = if s.text_codes.is_current() { lcc_webgallery::tokens::MORE } else { &[] };
            let codes = lcc_webgallery::tokens::KNOWN.iter().chain(more).map(|k| format!("{{{k}}}")).collect::<Vec<_>>().join(" ");
            ui.label(egui::RichText::new(codes).small().weak());
            crate::widgets::text_codes_checkbox(ui, "webTextCodes", &mut s.text_codes);
        }
        PanelId::WebOutput => {
            let s = &mut st.settings;
            ui.add(egui::Slider::new(&mut s.output.large_size, 300..=4096).text(crate::i18n::tr("Large image size")));
            ui.add(egui::Slider::new(&mut s.output.quality, 1..=100).text(crate::i18n::tr("Quality")));
            ui.horizontal(|ui| {
                ui.label(crate::i18n::tr("Metadata"));
                ui.pick_value(&mut s.output.metadata, MetadataMode::All, crate::i18n::tr("All"));
                ui.pick_value(&mut s.output.metadata, MetadataMode::CopyrightOnly, crate::i18n::tr("Copyright only"));
            });
            field(ui, "watermark", "Watermark text", &mut s.output.watermark);
            ui.checkbox(&mut s.output.sharpen, crate::i18n::tr("Sharpen for screen"));

            ui.add_space(8.0);
            if ui.button(crate::i18n::tr("Export…")).clicked() {
                export(app, st);
            }
        }
        PanelId::WebUpload => {
            let sv = &mut st.server;
            field(ui, "serverName", "Server name", &mut sv.name);
            field(ui, "host", "Host", &mut sv.host);
            let mut port = if sv.port == 0 { "22".to_string() } else { sv.port.to_string() };
            field(ui, "port", "Port", &mut port);
            sv.port = port.trim().parse().unwrap_or(22);
            field(ui, "user", "User", &mut sv.user);
            field(ui, "path", "Server path", &mut sv.path);
            field(ui, "keyFile", "Private key file (optional)", &mut sv.key_file);
            ui.label(crate::i18n::tr("Password or key passphrase"));
            let r = ui.add(egui::TextEdit::singleline(&mut st.password).password(true).desired_width(ui.available_width()));
            crate::access::label(&r, "Password or key passphrase");
            ui.horizontal(|ui| {
                if ui.button(crate::i18n::tr("Save Server")).clicked() {
                    let mut p = json!({"server": st.server});
                    if !st.password.is_empty() {
                        *p.field_mut("password") = json!(st.password);
                    }
                    st.status = match app.session.execute("web.saveServer", &p) {
                        Ok(_) => crate::i18n::tr("Server saved").to_string(),
                        Err(e) => e.to_string(),
                    };
                    refresh_lists(app, st);
                }
                if ui.button(crate::i18n::tr("Upload")).clicked() {
                    upload(app, st);
                }
            });
            host_key_row(ui, app, st);
            if !st.servers.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    for x in st.servers.clone() {
                        if ui.small_button(&x.name).clicked() {
                            st.server = x;
                        }
                    }
                });
            }
        }
        PanelId::WebGalleries => {
            field(ui, "galleryName", "Name", &mut st.gallery_name);
            if ui.button(crate::i18n::tr("Save Gallery")).clicked() {
                let r = app.session.execute("web.saveGallery", &json!({"name": st.gallery_name, "settings": st.settings}));
                st.status = match r {
                    Ok(_) => crate::i18n::tr("Gallery saved").to_string(),
                    Err(e) => e.to_string(),
                };
                refresh_lists(app, st);
            }
            for name in st.galleries.clone() {
                ui.horizontal(|ui| {
                    if ui.small_button(crate::i18n::tr("Load")).clicked()
                        && let Ok(Value::Array(all)) = app.session.execute("web.galleries", &json!({}))
                    {
                        let found = all.iter().find(|g| g["name"] == json!(name)).map(|g| g["settings"].clone());
                        if let Some(g) = found.and_then(|x| GallerySettings::from_json(&x).ok()) {
                            st.settings = g;
                            st.gallery_name = name.clone();
                        }
                    }
                    if ui.small_button(crate::i18n::tr("Delete")).clicked() {
                        let _ = app.session.execute("web.deleteGallery", &json!({"name": name}));
                        refresh_lists(app, st);
                    }
                    ui.label(&name);
                });
            }
        }
        PanelId::WebShare => share_section(ui, app, st),
        _ => {}
    }
}

fn status_line(ui: &mut egui::Ui, st: &WebUi) {
    if !st.status.is_empty() {
        egui::Frame::NONE.inner_margin(egui::Margin { left: 10, right: 10, top: 8, bottom: 4 }).show(ui, |ui| {
            ui.label(egui::RichText::new(&st.status).small());
        });
    }
}

pub fn run(app: &mut LccApp, id: &str, p: &Value) -> Option<Result<Value, String>> {
    match id {
        "webui.reload" => {
            RELOAD.with(|r| r.set(true));
            return Some(Ok(json!({"reload": true})));
        }
        "webui.previewInBrowser" => return Some(preview_in_browser(app, p)),
        _ => {}
    }
    let engine_id = match id {
        "webui.export" => "web.export",
        "webui.upload" => "web.upload",
        "webui.shareImmich" => "web.shareImmich",
        _ => return None,
    };
    Some(start(app, id, engine_id, p).map_err(|e| e.message))
}

/// The exports and uploads, which keep a memory refusal's figures (a person is shown them in a dialog: [`LccApp::run`]).
pub(crate) fn job_command(app: &mut LccApp, id: &str, p: &Value) -> Option<Result<Value, CommandError>> {
    let engine_id = match id {
        "webui.export" => "web.export",
        "webui.upload" => "web.upload",
        "webui.shareImmich" => "web.shareImmich",
        _ => return None,
    };
    Some(start(app, id, engine_id, p))
}

fn preview_in_browser(app: &mut LccApp, p: &Value) -> Result<Value, String> {
    let dir = crate::links::web_preview_dir();

    let _ = std::fs::remove_dir_all(&dir);
    let mut q = p.clone();
    if !q.is_object() {
        q = json!({});
    }
    if q.get("settings").is_none()
        && let Some(s) = SHOWN.with(|s| s.borrow().clone())
    {
        *q.field_mut("settings") = json!(s);
    }
    *q.field_mut("dir") = json!(dir.display().to_string());
    *q.field_mut("openInBrowser") = json!(true);
    start(app, "webui.export", "web.export", &q).map_err(|e| e.message)
}

#[cfg(target_arch = "wasm32")]
fn start(_app: &mut LccApp, _id: &str, engine_id: &str, _p: &Value) -> Result<Value, CommandError> {
    Err(format!("{engine_id}: not available in the browser").into())
}

#[cfg(not(target_arch = "wasm32"))]
fn start(app: &mut LccApp, id: &str, engine_id: &'static str, p: &Value) -> Result<Value, CommandError> {
    if id == "webui.export" && p.get("dir").and_then(Value::as_str).is_none_or(|d| d.trim().is_empty()) {
        let req = crate::pick::PickRequest::folder(crate::i18n::tr("Export Web Gallery"));
        return match crate::pick::ask(app, id, p, "dir", req, |s| s.pick_folder.as_mut().and_then(|f| f()).map(|x| vec![x])) {
            crate::pick::Picked::Now(v) => match v.into_iter().next() {
                Some(d) => start(app, id, engine_id, &crate::pick::with_answer(p, "dir", crate::pick::PickKind::Folder, &[d])),
                None => Ok(Value::Null),
            },
            crate::pick::Picked::Later => Ok(json!({"pending": "folder dialog"})),
            crate::pick::Picked::Unavailable => Err(crate::i18n::tr("No folder dialog here: use web.export {dir}").to_string().into()),
        };
    }
    let mut job = lcc_engine::cmd::web::prepare(&mut app.session, engine_id, p).map_err(CommandError::from)?;
    // the privacy choices as the library has them as the run starts (FX-243)
    job.refresh_privacy(&app.session);
    let open_index = (p.get("openInBrowser").and_then(Value::as_bool) == Some(true))
        .then(|| p.get("dir").and_then(Value::as_str).map(|d| std::path::Path::new(d).join("index.html")))
        .flatten();
    let steps = job.steps();
    let label = match engine_id {
        "web.upload" => lcc_brand::msgid("Uploading web gallery"),
        "web.shareImmich" => lcc_brand::msgid("Sharing via Immich"),
        _ => lcc_brand::msgid("Exporting web gallery"),
    };
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop = cancel.clone();
    crate::tasks::spawn_tracked(
        app,
        label,
        "export",
        cancel,
        // the row's ✕ and Quit stop it between images, before anything is written or sent; the
        // writing, upload or share that follows the last image can't stop, and the row says so
        move |handle| {
            job.run(&mut |done, total| {
                if done.saturating_add(1) >= total {
                    handle.set_cancellable(false);
                }
                !stop.load(std::sync::atomic::Ordering::Relaxed)
            })
        },
        move |app, ctx, r: Result<Value, String>| {
            let mut st = state(ctx);
            if let Ok(v) = &r
                && let Some(url) = v.get("url").and_then(Value::as_str)
            {
                st.share_url = url.to_string();
            }
            st.status = result_text(r.clone());
            let ok = r.is_ok();
            match r {
                Ok(_) => app.toast(ctx, st.status.clone()),
                Err(e) => app.toast_error(ctx, e),
            }

            if let Some(index) = open_index.as_ref().filter(|_| ok) {
                let path = index.display().to_string().replace('\\', "/");
                let url = if path.starts_with('/') { format!("file://{path}") } else { format!("file:///{path}") };
                if let Some(Err(e)) = app.services.open_url.as_mut().map(|open| open(&url)) {
                    app.toast_error(ctx, e);
                }
            }
            store(ctx, st);
        },
    )?;
    Ok(json!({"background": true, "steps": steps}))
}

fn host_key_row(ui: &mut egui::Ui, app: &mut LccApp, st: &mut WebUi) {
    let pinned = st.server.known_fingerprint.trim().to_string();
    if pinned.is_empty() {
        ui.label(egui::RichText::new(crate::i18n::tr("Host key: not confirmed yet (uploads are refused until it is)")).small());
    } else {
        ui.label(egui::RichText::new(format!("{} {pinned}", crate::i18n::tr("Host key:"))).small());
    }
    if ui.small_button(crate::i18n::tr("Check Host Key")).clicked() {
        match app.session.execute("web.hostKey", &json!({"server": st.server})) {
            Ok(v) => st.host_key_seen = v.field("fingerprint").as_str().unwrap_or_default().to_string(),
            Err(e) => st.status = e.to_string(),
        }
    }
    if !st.host_key_seen.is_empty() && st.host_key_seen != pinned {
        ui.label(crate::i18n::tr("Trust this server only if this SHA-256 fingerprint matches the one its administrator gives you:"));
        ui.label(egui::RichText::new(&st.host_key_seen).monospace());
        if ui.button(crate::i18n::tr("Trust This Host Key")).clicked() {
            let fp = std::mem::take(&mut st.host_key_seen);
            st.server.known_fingerprint = fp.clone();
            if st.servers.iter().any(|x| x.name == st.server.name) {
                st.status = match app.session.execute("web.trustServer", &json!({"name": st.server.name, "fingerprint": fp})) {
                    Ok(_) => crate::i18n::tr("Host key trusted").to_string(),
                    Err(e) => e.to_string(),
                };
                refresh_lists(app, st);
            }
        }
    }
}

fn export(app: &mut LccApp, st: &mut WebUi) {
    st.status = background_text(app.run("webui.export", json!({"settings": st.settings})));
}

fn upload(app: &mut LccApp, st: &mut WebUi) {
    let mut p = json!({"server": st.server, "settings": st.settings});
    if !st.server.name.is_empty() && st.servers.iter().any(|x| x.name == st.server.name) && st.password.is_empty() {
        *p.field_mut("server") = json!(st.server.name);
    }
    if !st.password.is_empty() {
        *p.field_mut("password") = json!(st.password);
    }
    st.status = background_text(app.run("webui.upload", p));
}

fn share(app: &mut LccApp, st: &mut WebUi) {
    let mut p = json!({"settings": st.settings, "allowDownload": !st.share_no_download, "showMetadata": !st.share_hide_metadata});
    for (k, v) in [("account", &st.share_account), ("album", &st.share_album), ("password", &st.share_password)] {
        if !v.trim().is_empty() {
            *p.field_mut(k) = json!(v.trim());
        }
    }
    if st.share_days > 0 {
        *p.field_mut("expiresDays") = json!(st.share_days);
    }
    st.share_url.clear();
    st.status = background_text(app.run("webui.shareImmich", p));
}

fn background_text(r: Result<Value, String>) -> String {
    match r {
        Ok(v) if v.get("background").is_some() => crate::i18n::tr("Working… (see Activity)").to_string(),
        Ok(v) if v.get("pending").is_some() => crate::i18n::tr("Choose a folder…").to_string(),
        r => result_text(r),
    }
}

pub(crate) fn result_text(r: Result<Value, String>) -> String {
    match r {
        Ok(v) => {
            let text = match (v.get("url"), v.get("files"), v.get("photos")) {
                (Some(Value::String(u)), _, _) => crate::i18n::tr_format!("{n} photos shared: {u}", n = v.field("uploaded"), u = u),
                (_, Some(f), Some(p)) => crate::i18n::tr_format!("{p} photos, {f} files", p = p, f = f),
                _ => v.to_string(),
            };
            // what an image's render left out without failing
            text + &crate::export_task::warnings_note(&lcc_engine::export_warnings::warnings_of(&v))
        }
        Err(e) => crate::command_error::in_language(&e),
    }
}

fn share_section(ui: &mut egui::Ui, app: &mut LccApp, st: &mut WebUi) {
    field(ui, "shareAccount", "Account (blank: the connected one)", &mut st.share_account);
    field(ui, "shareAlbum", "Album name (blank: the collection title)", &mut st.share_album);
    ui.spacing_mut().slider_width = 90.0;
    ui.add(egui::Slider::new(&mut st.share_days, 0..=365).text(crate::i18n::tr("Expiry (days, 0 = never)")));
    ui.label(crate::i18n::tr("Link password (optional)"));
    let r = ui.add(egui::TextEdit::singleline(&mut st.share_password).password(true).desired_width(ui.available_width()));
    crate::access::label(&r, "Link password (optional)");
    let mut dl = !st.share_no_download;
    ui.checkbox(&mut dl, crate::i18n::tr("Allow download"));
    st.share_no_download = !dl;
    let mut meta = !st.share_hide_metadata;
    ui.checkbox(&mut meta, crate::i18n::tr("Show metadata"));
    st.share_hide_metadata = !meta;
    let b = ui.button(crate::i18n::tr("Share via Immich"));
    register(ui.ctx(), "web:shareImmich", b.rect);
    if b.clicked() {
        share(app, st);
    }
    if !st.share_url.is_empty() {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(&st.share_url).small());
            if ui.small_button(crate::i18n::tr("Copy URL")).clicked() {
                ui.ctx().copy_text(st.share_url.clone());
            }
        });
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use serde_json::json;

    /// What the gallery's renders left out is on the notice after an export, upload or share.
    #[test]
    fn a_result_with_warnings_says_so() {
        let clean = super::result_text(Ok(json!({"files": 3, "photos": 1})));
        let warned = super::result_text(Ok(json!({"files": 3, "photos": 1, "warnings": ["a.jpg: left out", "b.jpg: left out"]})));
        assert_eq!(warned, format!("{clean} · 2 warnings: a.jpg: left out"));
        let shared = super::result_text(Ok(json!({"url": "https://h/s", "uploaded": 1, "warnings": ["a.jpg: left out"]})));
        assert!(shared.ends_with(" · 1 warning: a.jpg: left out"), "{shared}");
    }

    /// The panel's status line shows an error in the person's language, as the notice does.
    #[test]
    fn an_error_on_the_status_line_is_translated() {
        let english = "Choose a folder…";
        crate::i18n::set_language(crate::i18n::Locale::De);
        let (shown, german) = (super::result_text(Err(english.into())), crate::i18n::tr(english).to_string());
        crate::i18n::set_language(crate::i18n::Locale::En);
        assert_ne!(german, english);
        assert_eq!(shown, german);
        assert_eq!(super::result_text(Err(english.into())), english);
    }

    use crate::LccApp;
    use crate::headless::Headless;

    #[test]
    fn web_export_runs_in_the_background() {
        let dir = lcc_testkit::TempDir::new("lcc-webui-export");
        let _ = std::fs::remove_dir_all(&dir);
        let app = LccApp::new(lcc_engine::Session::with_demo(), crate::Services::default());
        let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
        let id = h.app.session.visible_cloned()[0].0;
        let r = h.app.run("webui.export", json!({"dir": dir.display().to_string(), "ids": [id]})).unwrap();
        assert_eq!(r["background"], true);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !h.app.tasks.is_empty() && std::time::Instant::now() < deadline {
            h.step();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(h.app.tasks.is_empty(), "export did not finish");
        assert!(dir.join("index.html").is_file());
        assert!(super::state(&h.view.ctx).status.contains("1 photos"), "{}", super::state(&h.view.ctx).status);

        let opened = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let o = opened.clone();

        h.app.services.open_url = Some(Box::new(move |u: &str| {
            crate::links::check_browser_url(u)?;
            o.lock().unwrap().push(u.to_string());
            Ok(())
        }));
        let r = h.app.run("webui.previewInBrowser", json!({"ids": [id]})).unwrap();
        assert_eq!(r["background"], true);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !h.app.tasks.is_empty() && std::time::Instant::now() < deadline {
            h.step();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let urls = opened.lock().unwrap().clone();
        assert_eq!(urls.len(), 1, "{urls:?}");
        assert!(urls[0].starts_with("file://") && urls[0].ends_with("index.html"));

        let local = urls[0].trim_start_matches("file://");
        let local = if cfg!(windows) { local.trim_start_matches('/') } else { local };
        assert!(std::path::Path::new(local).is_file(), "{local}");
        let _ = std::fs::remove_dir_all(std::path::Path::new(local).parent().unwrap());
        assert_eq!(h.app.run("webui.reload", json!({})).unwrap()["reload"], true);

        assert!(h.app.run("webui.shareImmich", json!({"ids": [id]})).is_err(), "no Immich account");
        let _ = std::fs::remove_dir_all(dir);
    }
}
