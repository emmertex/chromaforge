use std::collections::HashMap;

use egui::{Align2, Color32, Rect, Sense, pos2, vec2};
use lcc_catalog::{Photo, PhotoId, SidecarStat, XmpStatus};
use serde_json::json;

use crate::LccApp;
use crate::icons::{Icon, paint};
use crate::libtools::CellStyle;
use crate::theme::Tokens;
use crate::widgets::register;

const EXPANDED_HEADER: f32 = 40.0;

pub fn image_rect(app: &LccApp, r: Rect) -> Rect {
    let top = if app.ui.lib.cell_style == CellStyle::Expanded { EXPANDED_HEADER } else { 24.0 };
    let min = r.min + vec2(10.0, top);
    let max = r.max - vec2(10.0, 10.0);
    Rect::from_min_max(min, pos2(max.x.max(min.x), max.y.max(min.y)))
}

pub fn expanded_header(app: &LccApp, ui: &egui::Ui, p: &Photo, r: Rect, index: usize) {
    let t = Tokens::get(ui.ctx());
    let painter = ui.painter().with_clip_rect(r);
    let mut x = r.left() + 8.0;
    if app.ui.lib.cell_index {
        let g = painter.text(pos2(x, r.top() + 12.0), Align2::LEFT_CENTER, (index + 1).to_string(), t.semibold(11.0), t.text_label);
        register(ui.ctx(), format!("cellIndex:{}", p.id.0), g);
        x = g.right() + 8.0;
    }
    painter.text(pos2(x, r.top() + 12.0), Align2::LEFT_CENTER, &p.file_name, t.font(10.5), t.text);
    let m = &p.meta;
    let mut line = format!("{} × {}", p.width, p.height);
    for part in [
        (!m.shutter.is_empty()).then(|| m.shutter.clone()),
        m.aperture.map(|a| format!("f/{a:.1}").replace(".0", "")),
        m.iso.map(|i| format!("ISO {i}")),
    ]
    .into_iter()
    .flatten()
    {
        line.push_str("  ");
        line.push_str(&part);
    }
    painter.text(pos2(r.left() + 8.0, r.top() + 28.0), Align2::LEFT_CENTER, line, t.font(10.0), t.text_dim);
}

pub fn extras(app: &mut LccApp, ui: &egui::Ui, id: PhotoId, r: Rect, square: bool, index: usize, albums: Option<&HashMap<PhotoId, usize>>) {
    let t = Tokens::get(ui.ctx());
    let Some(p) = app.session.catalog.photo(id).cloned() else { return };
    let expanded = square && app.ui.lib.cell_style == CellStyle::Expanded;
    // the new look drew this photo's cell itself: its picture, and whether the virtual-copy tag is on it
    let drawn = super::grid_look::shown(ui.ctx(), id.0);
    if app.ui.lib.cell_index && !expanded {
        let at = if let Some((pic, _)) = drawn.filter(|_| square) {
            pos2(pic.right() - 8.0, pic.bottom() - 2.0)
        } else if square {
            pos2(r.right() - 8.0, r.bottom() - 2.0)
        } else {
            pos2(r.left() + 6.0, r.top() + 4.0)
        };
        let (align, color, size) = if square {
            (Align2::RIGHT_BOTTOM, Color32::from_white_alpha(28), 26.0)
        } else {
            (Align2::LEFT_TOP, Color32::from_white_alpha(200), 11.0)
        };
        let g = ui.painter().text(at, align, (index + 1).to_string(), t.semibold(size), color);
        register(ui.ctx(), format!("cellIndex:{}", id.0), g);
    }
    // on the photo itself, not the square around it (a portrait photo leaves bands at the sides)
    let img = if let Some((pic, _)) = drawn {
        pic
    } else if square {
        super::detail::fit_texture_rect(image_rect(app, r), shown_size(&p))
    } else {
        r
    };
    // the decorative badges follow the cell-badges setting (`albums` is what carries it); the
    // In library badge is functional — a browsed file the library has already — and always shows
    let cell_badges = albums.is_some();
    let mut badges: Vec<(&str, Icon, String, Color32)> = Vec::new();
    if let Some(badge) = p.cull_report.as_deref().and_then(|r| r.effective_badge())
        && let Some(report) = p.cull_report.as_deref()
    {
        let (icon, color) = match badge {
            lcc_catalog::CullBadge::Select => (Icon::Check, t.pick),
            lcc_catalog::CullBadge::Review => (Icon::Eye, t.caution),
            lcc_catalog::CullBadge::Reject => (Icon::Close, t.reject),
        };
        badges.push(("cull", icon, super::metadata::cull_tooltip(report), color));
    }
    if cell_badges {
        if let Some(at) = &p.exported {
            let tip = crate::i18n::tr_format!("Exported {date}", date = at.get(..10).unwrap_or(at));
            badges.push(("exported", Icon::Exported, tip, Color32::WHITE));
        }
        if cropped(&p.develop) {
            badges.push(("cropped", Icon::Crop, crate::i18n::tr("Cropped").to_string(), Color32::WHITE));
        }
        if p.develop.orientation != lcc_geom::Orientation::Normal {
            badges.push(("rotated", Icon::RotateRight, crate::i18n::tr("Rotated or flipped").to_string(), Color32::WHITE));
        }
        if p.meta.gps.is_some() {
            badges.push(("gps", Icon::MapPin, crate::i18n::tr("Has a GPS position (click to show it on the map)").to_string(), Color32::WHITE));
        }
        if !p.meta.keywords.is_empty() {
            let names: Vec<&str> = p.meta.keywords.iter().map(|k| k.rsplit('|').next().unwrap_or(k)).collect();
            badges.push(("keywords", Icon::Tag, format!("{}: {}", crate::i18n::tr("Keywords"), names.join(", ")), Color32::WHITE));
        }
        if app.session.catalog.is_vignetting_reference(id) {
            badges.push(("vignettingReference", Icon::Radial, crate::i18n::tr("Vignetting reference").to_string(), Color32::WHITE));
        }
        if p.companion_jpeg.is_some() {
            badges.push((
                "companion",
                Icon::Photos,
                crate::i18n::tr("Has a companion JPEG (click to open the Info panel)").to_string(),
                Color32::WHITE,
            ));
        }
    }
    if app.session.source == lcc_engine::LibrarySource::Folder && p.in_library() {
        badges.push(("inLibrary", Icon::Check, crate::i18n::tr("In catalog").to_string(), Color32::WHITE));
    }
    if let Some(n) = albums.and_then(|a| a.get(&id).copied()).filter(|n| *n > 0) {
        badges.push(("collections", Icon::Album, format!("{} {n}", crate::i18n::tr("Collections:")), Color32::WHITE));
    }
    if let Some(why) = xmp_badge(app, ui, &p) {
        badges.push(("metadataConflict", Icon::Info, crate::i18n::tr(why).to_string(), t.caution));
    }
    // published (a publish service sent a copy) and linked (Immich sync, other services) are told apart
    if let Some(tip) = published_tip(&app.session.catalog, id) {
        badges.push(("published", Icon::Share, tip, Color32::WHITE));
    }
    let remote: Vec<String> =
        app.session.catalog.remote_of(id).filter(|l| l.service != lcc_catalog::remote::PUBLISH_SERVICE).map(|l| l.service.clone()).collect();
    if !remote.is_empty() {
        let immich = remote.iter().any(|s| s.eq_ignore_ascii_case("immich"));
        let tip =
            if immich { crate::i18n::tr("Linked to Immich").to_string() } else { format!("{} {}", crate::i18n::tr("Linked to"), remote.join(", ")) };
        badges.push(("remote", Icon::Cloud, tip, Color32::WHITE));
    }
    if badges.is_empty() {
        return;
    }
    let size = 18.0;
    let copy_on_photo = drawn.is_none_or(|(_, on_photo)| on_photo);
    let top = img.top() + if p.virtual_copy_name().is_some() && copy_on_photo { 30.0 } else { 6.0 };
    let mut x = img.right() - 6.0;
    for (key, icon, tip, color) in badges {
        let br = Rect::from_min_size(pos2(x - size, top), vec2(size, size));
        if !img.contains_rect(br) {
            break;
        }
        ui.painter().rect_filled(br, 4.0, Color32::from_black_alpha(150));
        paint(ui.painter(), br.shrink(3.0), icon, color);
        register(ui.ctx(), format!("badge:{key}:{}", id.0), br);
        let resp = ui.interact(br, egui::Id::new(("cell-badge", key, id.0)), Sense::click());
        crate::access::named(&resp, egui::WidgetType::Button, &tip);
        let resp = resp.on_hover_text(tip);
        if resp.clicked() {
            let _ = app.run("library.select", json!({"ids": [id.0]}));
            let panel = match key {
                "cull" => Some("panel.info"),
                "keywords" => Some("panel.keywords"),
                "metadataConflict" => Some("panel.info"),
                "companion" => Some("panel.info"),
                "cropped" => Some("panel.crop"),
                _ => None,
            };
            if let Some(cmd) = panel {
                // a click on the badge asks to see the panel it opens
                let _ = app.run(cmd, json!({"show": true}));
            }
            if key == "gps" {
                let _ = app.run("module.map", json!({}));
                crate::map::reveal_selection(app, true);
            }
            // one place it's published: open it (the Immich page, the published file); several: the menu below
            #[cfg(not(target_arch = "wasm32"))]
            if key == "published"
                && let [only] = destinations(app, ui.ctx(), id).as_slice()
            {
                open_destination(app, only);
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        if key == "published" && published_count(&app.session.catalog, id) > 1 {
            egui::Popup::menu(&resp).show(|ui| {
                for (i, d) in destinations(app, ui.ctx(), id).iter().enumerate() {
                    let item = ui.add_enabled(d.url.is_some() || d.file.is_some(), egui::Button::new(destination_label(d)));
                    register(ui.ctx(), format!("published:{}:{i}", id.0), item.rect);
                    if item.clicked() {
                        open_destination(app, d);
                        ui.close();
                    }
                }
            });
        }
        x -= size + 4.0;
    }
}

/// How many publish links `id` has (a grid cell asks every frame: a count of the catalog's links).
#[cfg(not(target_arch = "wasm32"))]
fn published_count(cat: &lcc_catalog::Catalog, id: PhotoId) -> usize {
    cat.remote_of(id).filter(|l| l.service == lcc_catalog::remote::PUBLISH_SERVICE).count()
}

/// The published badge's tooltip, "Published to Immich: Óscar, Australia", from the catalog alone (asked every
/// frame): each link's account is `<service id>/<album id>`, named by the catalog's publish services and albums.
/// Services in the order they were made (`svc-1`, `svc-2`, …: the catalog doesn't hold the panel's order), each
/// one's collections by name, as the panel and the badge's menu list them.
fn published_tip(cat: &lcc_catalog::Catalog, id: PhotoId) -> Option<String> {
    let mut links: Vec<(u64, &str, String)> = cat
        .remote_of(id)
        .filter(|l| l.service == lcc_catalog::remote::PUBLISH_SERVICE)
        .map(|l| {
            let (svc, album) = l.account_id.split_once('/').unwrap_or((l.account_id.as_str(), ""));
            let made = svc.rsplit_once('-').and_then(|(_, n)| n.parse().ok()).unwrap_or(u64::MAX);
            let collection = album.parse().ok().and_then(|a| cat.album(lcc_catalog::AlbumId(a))).map(|a| a.name.clone()).unwrap_or_default();
            (made, svc, collection)
        })
        .collect();
    links.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)).then_with(|| lcc_catalog::names::name_order(&a.2, &b.2)));
    let mut by_service: Vec<(String, Vec<String>)> = Vec::new();
    for (_, svc, collection) in links {
        let service = cat.publish_service_name(svc).unwrap_or(svc).to_string();
        match by_service.iter_mut().find(|(s, _)| *s == service) {
            Some((_, c)) => c.push(collection),
            None => by_service.push((service, vec![collection])),
        }
    }
    if by_service.is_empty() {
        return None;
    }
    let places: Vec<String> = by_service
        .into_iter()
        .map(|(s, c)| {
            let c: Vec<String> = c.into_iter().filter(|c| !c.is_empty()).collect();
            if c.is_empty() { s } else { format!("{s}: {}", c.join(", ")) }
        })
        .collect();
    Some(crate::i18n::tr_format!("Published to {places}", places = places.join("; ")))
}

/// Where `id` is published, for the badge's click and the Metadata panel: kept for two seconds per photo and
/// catalog revision (it reads `publish.json`, and the Metadata panel asks every frame).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn destinations(app: &mut LccApp, ctx: &egui::Context, id: PhotoId) -> Vec<lcc_engine::cmd::publish::Destination> {
    type Kept = (u64, u64, f64, Vec<lcc_engine::cmd::publish::Destination>);
    let key = egui::Id::new("published-destinations");
    let (rev, now) = (app.session.catalog.revision, ctx.input(|i| i.time));
    if let Some((p, r, t, v)) = ctx.data(|d| d.get_temp::<Kept>(key))
        && p == id.0
        && r == rev
        && now - t < 2.0
    {
        return v;
    }
    let v = lcc_engine::cmd::publish::destinations(&mut app.session, id);
    ctx.data_mut(|d| d.insert_temp(key, (id.0, rev, now, v.clone())));
    v
}

/// "Open in Immich: Óscar" / "Show in Finder: Portfolio" / "Hard Drive: Portfolio" (nothing to open).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn destination_label(d: &lcc_engine::cmd::publish::Destination) -> String {
    let (service, collection) = (d.service_name.as_str(), d.collection_name.as_str());
    if d.url.is_some() {
        crate::i18n::tr_format!("Open in {service}: {collection}", service = service, collection = collection)
    } else if d.file.is_some() {
        crate::i18n::tr_format!("{reveal}: {collection}", reveal = crate::i18n::tr(crate::menus::reveal_label()), collection = collection)
    } else {
        format!("{service}: {collection}")
    }
}

/// Open a published copy: its page in the browser, or its file in the system file manager.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn open_destination(app: &mut LccApp, d: &lcc_engine::cmd::publish::Destination) {
    let r = match (&d.url, &d.file) {
        // an Immich server at an http:// address opens too (only a connected account's)
        (Some(url), _) if app.services.open_url.is_some() => Some(crate::links::open_server_page(app, url).map(|_| ())),
        (None, Some(file)) => app.services.reveal.as_mut().map(|f| f(&file.to_string_lossy())),
        _ => None,
    };
    if let Some(Err(e)) = r {
        log::warn!("open the published copy: {e}");
    }
}

pub fn cropped(d: &lcc_develop::DevelopSettings) -> bool {
    let g = &d.crop.geometry;
    let r = &g.rect;
    let off = |a: f64, b: f64| (a - b).abs() > 1e-6;
    off(r.x0, 0.0) || off(r.y0, 0.0) || off(r.x1, 1.0) || off(r.y1, 1.0) || off(g.angle, 0.0)
}

fn shown_size(p: &Photo) -> [usize; 2] {
    let d = &p.develop;
    let (mut w, mut h) = (f64::from(p.width.max(1)), f64::from(p.height.max(1)));
    if d.orientation.swaps_axes() {
        std::mem::swap(&mut w, &mut h);
    }
    let r = &d.crop.geometry.rect;
    let (cw, ch) = ((r.x1 - r.x0).abs(), (r.y1 - r.y0).abs());
    if cw.is_finite() && ch.is_finite() && cw > 1e-3 && ch > 1e-3 {
        w *= cw;
        h *= ch;
    }
    [w.clamp(1.0, 1e6) as usize, h.clamp(1.0, 1e6) as usize]
}

pub fn view_options(app: &mut LccApp, ui: &mut egui::Ui) {
    ui.set_min_width(320.0);
    let lib = &app.ui.lib;
    let (mut expanded, mut index, mut badges) = (lib.cell_style == CellStyle::Expanded, lib.cell_index, lib.cell_badges);
    let mut names = app.ui.show_filenames;
    if crate::dialog_frame::in_form(ui) && crate::look::dense(ui).is_some() {
        // the new look: a card, and the two cell styles as joined keys
        crate::dialog_frame::group_begin(ui, Some("Grid View Style"));
        let style = crate::look::style_of(ui);
        let g = style.grid;
        let names = [crate::i18n::tr("Compact Cells").to_string(), crate::i18n::tr("Expanded Cells").to_string()];
        let font = egui::FontId::proportional(style.text.body);
        let wide = |n: &String| ui.painter().layout_no_wrap(n.clone(), font.clone(), style.ink).size().x.ceil() + 2.0 * (g.pad + g.line);
        let each = names.iter().map(wide).fold(g.number_w, f32::max).min(ui.available_width() / 2.0);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(each * 2.0, g.control_h), egui::Sense::hover());
        for (i, id) in ["radio:viewOptions.compact", "radio:viewOptions.expanded"].into_iter().enumerate() {
            register(ui.ctx(), id, egui::Rect::from_min_size(rect.min + egui::vec2(each * i as f32, 0.0), egui::vec2(each, rect.height())));
        }
        let marks = [crate::look::parts::Mark::Text(&names[0]), crate::look::parts::Mark::Text(&names[1])];
        if let Some(i) = crate::look::parts::segments(ui, rect, "viewOptionsCells", &marks, Some(usize::from(expanded)), true) {
            expanded = i == 1;
        }
    } else {
        ui.label(egui::RichText::new(crate::i18n::tr("Grid View Style")).strong());
        ui.horizontal(|ui| {
            let r = ui.radio_value(&mut expanded, false, crate::i18n::tr("Compact Cells"));
            register(ui.ctx(), "radio:viewOptions.compact", r.rect);
            let r = ui.radio_value(&mut expanded, true, crate::i18n::tr("Expanded Cells"));
            register(ui.ctx(), "radio:viewOptions.expanded", r.rect);
        });
    }
    ui.add_space(6.0);
    let r = ui.checkbox(&mut index, crate::i18n::tr("Show Index Numbers"));
    register(ui.ctx(), "check:viewOptions.index", r.rect);
    let r = ui.checkbox(&mut badges, crate::i18n::tr("Show Thumbnail Badges"));
    register(ui.ctx(), "check:viewOptions.badges", r.rect);
    ui.label(
        egui::RichText::new(crate::i18n::tr("Keywords, collections, crop, rotation, metadata status, remote link"))
            .size(11.0)
            .color(Tokens::get(ui.ctx()).text_dim),
    );
    let r = ui.checkbox(&mut names, crate::i18n::tr("Show File Names"));
    register(ui.ctx(), "check:viewOptions.names", r.rect);
    let lib = &app.ui.lib;
    if expanded != (lib.cell_style == CellStyle::Expanded) || index != lib.cell_index || badges != lib.cell_badges {
        let style = if expanded { "expanded" } else { "compact" };
        let _ = app.run("view.gridCellStyle", json!({"style": style, "index": index, "badges": badges}));
    }
    app.ui.show_filenames = names;
}

const STAT_TTL: f64 = 5.0;

fn xmp_badge(app: &mut LccApp, ui: &egui::Ui, p: &Photo) -> Option<&'static str> {
    p.xmp?;
    let lcc_catalog::Source::File { path } = &p.source else { return None };
    let now = ui.input(|i| i.time);
    let stats = &mut app.ui.lib.sidecar_stats;
    #[cfg(not(target_arch = "wasm32"))]
    for (id, s) in stat_worker::take() {
        if stats.len() > 4096 {
            stats.clear();
        }
        stats.insert(id, (now, s));
    }
    let cached = stats.get(&p.id).copied();
    if cached.is_none_or(|(at, _)| now - at >= STAT_TTL) {
        let naming = app.session.sidecar_naming(p.id);
        #[cfg(not(target_arch = "wasm32"))]
        stat_worker::ask(p.id, path, naming, ui.ctx());
        #[cfg(target_arch = "wasm32")]
        app.ui.lib.sidecar_stats.insert(p.id, (now, stat_of(path, naming)));
    }
    let (_, stat) = cached?;
    let status = p.xmp_status(stat);
    if status == XmpStatus::ChangedOnDisk && app.session.xmp.auto_read && app.ui.lib.auto_read_tried.get(&p.id) != Some(&stat) {
        if app.ui.lib.auto_read_tried.len() > 4096 {
            app.ui.lib.auto_read_tried.clear();
        }
        app.ui.lib.auto_read_tried.insert(p.id, stat);
        app.ui.lib.auto_read.push(p.id);
        ui.ctx().request_repaint();
    }
    match status {
        XmpStatus::ChangedInCatalog => Some("Metadata changed in the catalog: not yet saved to the file"),
        XmpStatus::ChangedOnDisk => Some("Metadata file changed on disk: read it from the file"),
        XmpStatus::Conflict => Some("Metadata conflict: changed both in the catalog and on disk"),
        XmpStatus::InSync | XmpStatus::Unknown => None,
    }
}

pub fn auto_read(app: &mut LccApp) {
    if app.ui.lib.auto_read.is_empty() {
        return;
    }
    let ids: Vec<u64> = std::mem::take(&mut app.ui.lib.auto_read).into_iter().map(|id| id.0).collect();
    if !app.session.xmp.auto_read {
        return;
    }
    match app.run("photo.autoReadMetadata", serde_json::json!({"ids": ids})) {
        Ok(r) => {
            if let Some(f) = r.get("failed").and_then(serde_json::Value::as_array).filter(|f| !f.is_empty()) {
                log::warn!("reading changed metadata files: {}", serde_json::Value::Array(f.clone()));
            }
        }
        Err(e) => log::warn!("reading changed metadata files: {e}"),
    }
}

fn stat_of(path: &str, naming: lcc_engine::sidecar::SidecarNaming) -> Option<SidecarStat> {
    lcc_engine::sidecar::find_sidecar(path, naming).and_then(|f| SidecarStat::at(&f))
}

#[cfg(not(target_arch = "wasm32"))]
mod stat_worker {
    use std::collections::HashSet;
    use std::sync::{Mutex, OnceLock, PoisonError, mpsc};

    use lcc_catalog::{PhotoId, SidecarStat};
    use lcc_engine::sidecar::SidecarNaming;

    type Job = (PhotoId, String, SidecarNaming);

    #[derive(Default)]
    struct Worker {
        jobs: Mutex<Option<mpsc::Sender<Job>>>,
        pending: Mutex<HashSet<PhotoId>>,
        done: Mutex<Vec<(PhotoId, Option<SidecarStat>)>>,
        ctx: Mutex<Option<egui::Context>>,
    }

    fn worker() -> &'static Worker {
        static W: OnceLock<Worker> = OnceLock::new();
        W.get_or_init(Worker::default)
    }

    pub fn ask(id: PhotoId, path: &str, naming: SidecarNaming, ctx: &egui::Context) {
        let w = worker();
        if !w.pending.lock().unwrap_or_else(PoisonError::into_inner).insert(id) {
            return;
        }
        w.ctx.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert_with(|| ctx.clone());
        let mut jobs = w.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        if jobs.is_none() {
            *jobs = start();
        }
        if jobs.as_ref().is_none_or(|tx| tx.send((id, path.to_string(), naming)).is_err()) {
            *jobs = None;
            w.pending.lock().unwrap_or_else(PoisonError::into_inner).remove(&id);
        }
    }

    pub fn take() -> Vec<(PhotoId, Option<SidecarStat>)> {
        std::mem::take(&mut *worker().done.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn start() -> Option<mpsc::Sender<Job>> {
        let (tx, rx) = mpsc::channel::<Job>();
        let spawned = std::thread::Builder::new().name("lcc-sidecar-stat".into()).spawn(move || {
            for (id, path, naming) in rx {
                let s = super::stat_of(&path, naming);
                let w = worker();
                w.done.lock().unwrap_or_else(PoisonError::into_inner).push((id, s));
                w.pending.lock().unwrap_or_else(PoisonError::into_inner).remove(&id);
                if let Some(ctx) = w.ctx.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
                    ctx.request_repaint();
                }
            }
        });
        match spawned {
            Ok(_) => Some(tx),
            Err(e) => {
                log::warn!("could not start the sidecar lookups: {e}");
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The badge compares the grid's look at a sidecar with the stamp the engine wrote (`SidecarStat::at`): they must be
    /// the same value for the same file, including a modification time with a fraction of a second.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn the_grids_look_at_a_sidecar_is_the_one_the_engine_stamps() {
        use std::time::{Duration, UNIX_EPOCH};
        let d = lcc_testkit::TempDir::new("cells-stat-parity");
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let original = d.join("DSC_0002.NEF");
        std::fs::write(&original, b"raw").unwrap();
        let sidecar = d.join("DSC_0002.xmp");
        std::fs::write(&sidecar, b"<x:xmpmeta/>").unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(&sidecar).unwrap();
        file.set_modified(UNIX_EPOCH + Duration::from_secs_f64(1_700_000_000.75)).unwrap();
        drop(file);
        let engine = SidecarStat::at(&sidecar);
        assert_eq!(engine, Some(SidecarStat { mtime: 1_700_000_000, size: 12, nanos: 750_000_000 }));
        assert_eq!(stat_of(&original.to_string_lossy(), lcc_engine::sidecar::SidecarNaming::Stem), engine);
        // no sidecar: no look, on both sides
        std::fs::remove_file(&sidecar).unwrap();
        assert_eq!(stat_of(&original.to_string_lossy(), lcc_engine::sidecar::SidecarNaming::Stem), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn sidecar_looks_come_back_from_the_worker() {
        let d = lcc_testkit::TempDir::new("cells-stat");
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let original = d.join("DSC_0001.NEF");
        std::fs::write(&original, b"raw").unwrap();
        std::fs::write(d.join("DSC_0001.xmp"), b"<x:xmpmeta/>").unwrap();
        let ctx = egui::Context::default();
        let id = PhotoId(424242);
        stat_worker::ask(id, &original.to_string_lossy(), lcc_engine::sidecar::SidecarNaming::Stem, &ctx);
        let t = std::time::Instant::now();
        let mut got = None;
        while got.is_none() && t.elapsed() < std::time::Duration::from_secs(10) {
            got = stat_worker::take().into_iter().find(|(i, _)| *i == id);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let (_, stat) = got.expect("the look came back");
        assert_eq!(stat.map(|s| s.size), Some(12));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A published photo's badge says where it's published and opens it: its one place straight away, a menu when
    /// it's in several. A published photo isn't shown as linked (the cloud is for sync links).
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn the_published_badge_says_where_and_opens_the_published_copy() {
        let dir = lcc_testkit::TempDir::new("lcc-ui-published-badge");
        let src = dir.join("src");
        std::fs::create_dir_all(&src).unwrap();
        let mut paths = Vec::new();
        for i in 0..2u8 {
            let img = lcc_raster::Rgba8 { width: 8, height: 8, data: vec![[90, 120 + i * 40, 150, 255]; 64] };
            let png = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap();
            let p = src.join(format!("p{i}.png"));
            std::fs::write(&p, png).unwrap();
            paths.push(p.to_string_lossy().to_string());
        }
        let mut session = lcc_engine::Session::new().with_fs();
        session.open_library(dir.join("lib"), false).unwrap();
        let revealed = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen = revealed.clone();
        let services = crate::Services {
            png: None,
            reveal: Some(Box::new(move |p: &str| {
                seen.lock().unwrap().push(p.to_string());
                Ok(())
            })),
            ..Default::default()
        };
        let app = LccApp::new(session, services);
        let mut h = crate::headless::Headless::new(app, [1400.0, 1000.0], 1.0);
        let ids: Vec<u64> =
            h.app.run("library.import", json!({"paths": paths})).unwrap()["imported"].as_array().unwrap().iter().filter_map(|v| v.as_u64()).collect();
        let out = dir.join("out");
        h.app
            .run(
                "publish.createService",
                json!({"name": "Disk", "dir": out.to_string_lossy(), "export": {"format": "jpeg", "longEdge": 20, "naming": "{name}"}}),
            )
            .unwrap();
        h.app.run("library.select", json!({"ids": ids})).unwrap();
        let web = h.app.run("publish.createCollection", json!({"service": "Disk", "name": "Web", "addSelected": true})).unwrap()["collection"]
            .as_u64()
            .unwrap();
        h.app.run("library.select", json!({"ids": [ids[0]]})).unwrap();
        h.app.run("publish.createCollection", json!({"service": "Disk", "name": "Best", "addSelected": true})).unwrap();
        h.app.run("publish.run", json!({"service": "Disk"})).unwrap();

        assert_eq!(published_tip(&h.app.session.catalog, PhotoId(ids[0])).as_deref(), Some("Published to Disk: Best, Web"));
        assert_eq!(published_tip(&h.app.session.catalog, PhotoId(ids[1])).as_deref(), Some("Published to Disk: Web"));

        let t = std::time::Duration::from_secs(20);
        h.settle(std::time::Duration::from_secs(120));
        h.request("engine.execute", json!({"command": "module.library", "params": {}}), t);
        h.request("ui.set", json!({"view": "photoGrid"}), t);
        h.app.run("library.source", json!({"kind": "album", "id": web})).unwrap();
        for _ in 0..4 {
            h.step();
        }
        let has = |h: &crate::headless::Headless, w: &str| h.app.widgets.iter().any(|(id, _)| id == w);
        assert!(has(&h, &format!("badge:published:{}", ids[0])) && !has(&h, &format!("badge:remote:{}", ids[0])), "published, not linked");

        // one place: straight there
        h.request("ui.clickWidget", json!({"id": format!("badge:published:{}", ids[1])}), t);
        h.step();
        assert_eq!(revealed.lock().unwrap().clone(), vec![out.join("Web").join("p1.jpg").to_string_lossy().to_string()]);
        // two places: the menu, then the one picked
        h.request("ui.clickWidget", json!({"id": format!("badge:published:{}", ids[0])}), t);
        for _ in 0..3 {
            h.step();
        }
        h.request("ui.clickWidget", json!({"id": format!("published:{}:1", ids[0])}), t);
        h.step();
        assert_eq!(
            revealed.lock().unwrap().last().cloned(),
            Some(out.join("Web").join("p0.jpg").to_string_lossy().to_string()),
            "Best, Web: the second is Web"
        );
    }
}
