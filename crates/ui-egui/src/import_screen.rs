use crate::popup_typeahead::PopupItems;
use crate::widgets::FollowFocus as _;
use egui::{Align2, Color32, Id, Rect, Sense, Stroke, Vec2, pos2, vec2};
use serde_json::json;

use crate::LccApp;
use crate::icons::{Icon, paint};
use crate::import::{DEFAULT_FOLDER_TEMPLATE, ImportDialog};
use crate::state::Dialog;
use crate::theme::Tokens;
use crate::widgets::register;
use lcc_engine::rename::TemplateKind;

const HEADER_H: f32 = 56.0;
const RAIL_WIDE: f32 = 200.0;
const RAIL_NARROW: f32 = 60.0;
const OPTIONS_W: f32 = 340.0;

const GRID_MIN: f32 = 280.0;

const ROOMY: f32 = 640.0;
const CELL: f32 = 116.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Filter {
    #[default]
    All,
    New,
    Duplicates,
}

fn filter_id() -> Id {
    Id::new("import-screen-filter")
}

fn is_dup(d: &ImportDialog, i: usize) -> bool {
    d.candidates.get(i).is_some_and(|c| c.duplicate.is_some()) || d.is_trashed(i) || (d.copy && d.is_browsed(i))
}

fn count(app: &LccApp, d: &ImportDialog) -> usize {
    #[cfg(not(target_arch = "wasm32"))]
    if d.immich {
        return crate::panels::connections::selected_count(app);
    }
    let _ = app;
    d.selected_paths().len()
}

/// Registers the rect registered this frame as `from` under `to` too (a segment under the id
/// its button had in the dialog).
pub(crate) fn alias(ctx: &egui::Context, from: &str, to: &str) {
    let r = ctx
        .data(|d| d.get_temp::<crate::widgets::Registry>(Id::new("lc-registry")))
        .and_then(|r| r.0.iter().rev().find(|(w, _)| w == from).map(|(_, r)| *r));
    if let Some(r) = r {
        register(ctx, to, r);
    }
}

pub(crate) fn show(app: &mut LccApp, ctx: &egui::Context) {
    let Some(Dialog::Import { opts }) = app.ui.dialog.clone() else { return };
    let mut d = *opts;
    // (a window opened empty, File ▸ Import…, gets the remembered number before its files arrive)
    if d.rename_start == 0 {
        d.rename_start = app.ui.settings.import_tab.opts.rename_start.max(1);
    }
    let screen = ctx.content_rect();
    let mut cancel = false;
    let mut go = false;
    if crate::dialog_frame::esc_closes_in(false, app.text_focus, ctx, egui::Id::new("app-import-dialog")) {
        cancel = true;
    }
    let t = Tokens::get(ctx);

    let shown = egui::Area::new(Id::new("app-import-dialog")).movable(false).order(egui::Order::Middle).fixed_pos(screen.min).show(ctx, |ui| {
        let (bg, _) = ui.allocate_exact_size(screen.size(), Sense::hover());
        ui.painter().rect_filled(bg, 0.0, t.chrome);

        let header = Rect::from_min_size(bg.min, vec2(bg.width(), HEADER_H));

        let traffic = crate::panels::topbar::window_buttons_width(app);
        let b = Rect::from_min_size(pos2(header.left() + 10.0 + traffic, header.center().y - 18.0), Vec2::splat(36.0));
        let resp = ui.interact(b, ui.id().with("import-back"), Sense::click());
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, crate::i18n::tr("Back")));
        register(ui.ctx(), "import:back", b);
        ui.painter().circle_filled(b.center(), 18.0, if resp.hovered() { t.pressed } else { t.button });
        paint(ui.painter(), Rect::from_center_size(b.center(), Vec2::splat(18.0)), Icon::ChevronLeft, t.text);
        if resp.clicked() {
            cancel = true;
        }
        ui.painter().text(pos2(b.right() + 12.0, header.center().y), Align2::LEFT_CENTER, crate::i18n::tr("Import"), t.semibold(17.0), t.text);

        let from =
            if d.immich { crate::i18n::tr("Immich").to_string() } else { crate::import::source_summary_with_subfolders(&d.sources, d.subfolders) };
        if header.width() > 520.0 && !from.is_empty() {
            let g = ui.painter().layout(from, t.font(12.0), t.text_label, header.width() * 0.4);
            let x = header.right() - 16.0 - g.size().x;
            ui.painter().galley(pos2(x, header.center().y - g.size().y / 2.0), g, t.text_label);
            ui.painter().text(pos2(x - 8.0, header.center().y), Align2::RIGHT_CENTER, crate::i18n::tr("Source"), t.font(12.0), t.text_dim);
            // the summary names the folder, not where it is: the paths are in a tooltip
            if !d.immich && !d.sources.is_empty() {
                let tip = Rect::from_min_max(pos2(x - 60.0, header.top()), pos2(header.right() - 16.0, header.bottom()));
                ui.interact(tip, ui.id().with("import-source-paths"), Sense::hover()).on_hover_text(d.sources.join("\n"));
            }
        }

        if !d.sources.is_empty() {
            register(ui.ctx(), "label:importSource", Rect::from_min_max(pos2(header.center().x, header.top()), header.max));
        }
        ui.painter().hline(bg.x_range(), header.bottom(), Stroke::new(1.0, t.divider));
        let body = Rect::from_min_max(pos2(bg.left(), header.bottom() + 1.0), bg.max);
        let roomy = body.width() >= ROOMY;
        let rail = Rect::from_min_size(body.min, vec2(if roomy { RAIL_WIDE } else { RAIL_NARROW }, body.height()));
        sources(app, ui, rail, &mut d, roomy);
        ui.painter().vline(rail.right(), body.y_range(), Stroke::new(1.0, t.divider));
        let rest = Rect::from_min_max(pos2(rail.right() + 1.0, body.top()), body.max);
        let empty = !d.immich && d.candidates.is_empty();
        if rest.width() >= OPTIONS_W + GRID_MIN && !empty {
            let opts = Rect::from_min_max(pos2(rest.right() - OPTIONS_W, rest.top()), rest.max);
            ui.painter().vline(opts.left(), rest.y_range(), Stroke::new(1.0, t.divider));
            let mid = Rect::from_min_max(rest.min, pos2(opts.left() - 1.0, rest.bottom()));
            let mut c = ui.new_child(egui::UiBuilder::new().max_rect(mid.shrink(12.0)));
            photos(app, &mut c, &mut d, None);
            let mut c = ui.new_child(egui::UiBuilder::new().max_rect(opts.shrink2(vec2(12.0, 12.0))));
            go |= options_column(app, &mut c, &mut d, true);
        } else {
            let mut c = ui.new_child(egui::UiBuilder::new().max_rect(rest.shrink(12.0)));
            egui::ScrollArea::vertical().id_salt("import-screen-narrow").auto_shrink([false, false]).show_following(&mut c, |ui| {
                photos(app, ui, &mut d, Some((rest.height() * 0.45).max(CELL + 40.0)));
                if !empty {
                    ui.add_space(8.0);
                    go |= options_column(app, ui, &mut d, false);
                }
            });
        }
    });
    ctx.memory_mut(|m| m.set_modal_layer(shown.response.layer_id));
    if cancel {
        app.ui.dialog = None;
        return;
    }

    let still = matches!(app.ui.dialog, Some(Dialog::Import { .. }));
    if still {
        app.ui.dialog = Some(Dialog::Import { opts: Box::new(d.clone()) });
    }
    if go && still {
        match crate::import::start(app, &d) {
            Ok(_) => app.ui.dialog = None,

            Err(e) => app.toast_error(ctx, e),
        }
    }
}

struct Source {
    key: String,
    name: String,
    icon: Icon,
    path: Option<String>,
}

#[cfg(test)]
pub(crate) const TEST_DEVICES: &str = "import-test-devices";

pub(crate) fn devices(ctx: &egui::Context) -> Vec<(String, String)> {
    #[cfg(test)]
    if let Some(v) = ctx.data(|d| d.get_temp::<Vec<(String, String)>>(egui::Id::new(TEST_DEVICES))) {
        return v;
    }
    let _ = ctx;
    #[cfg(not(target_arch = "wasm32"))]
    {
        lcc_engine::devices::devices_scanned().unwrap_or_default().into_iter().map(|d| (d.name, d.path)).collect()
    }
    #[cfg(target_arch = "wasm32")]
    Vec::new()
}

fn sources(app: &mut LccApp, ui: &mut egui::Ui, rail: Rect, d: &mut ImportDialog, roomy: bool) {
    let t = Tokens::get(ui.ctx());
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rail.shrink2(vec2(8.0, 10.0))));
    child.spacing_mut().item_spacing.y = 2.0;
    let mut items = vec![Source { key: "files".into(), name: crate::i18n::tr("Files & folders").to_string(), icon: Icon::Folder, path: None }];
    if cfg!(not(target_arch = "wasm32")) {
        items.push(Source { key: "immich".into(), name: crate::i18n::tr("Immich").to_string(), icon: Icon::Cloud, path: None });
    }
    for (i, (name, path)) in devices(ui.ctx()).into_iter().enumerate() {
        let name =
            if name.trim().is_empty() { crate::i18n::tr("Card").to_string() } else { format!("{} · {}", crate::i18n::tr("Card"), name.trim()) };
        items.push(Source { key: format!("card:{i}"), name, icon: Icon::Photos, path: Some(path) });
    }
    if let Some(folder) = app.session.import_defaults.auto_folder.clone().filter(|f| !f.trim().is_empty()) {
        items.push(Source { key: "watched".into(), name: crate::i18n::tr("Watched folder").to_string(), icon: Icon::Clock, path: Some(folder) });
    }

    let scanned = |p: &str| d.sources.len() == 1 && d.sources.first().is_some_and(|s| s == p);
    let lit = items.iter().find(|s| s.path.as_deref().is_some_and(scanned)).map(|s| s.key.clone());
    let mut pick: Option<Source> = None;
    for src in items {
        let on = match (&lit, src.key.as_str()) {
            (_, "immich") => d.immich,
            (Some(k), _) => !d.immich && *k == src.key,
            (None, "files") => !d.immich,
            _ => false,
        };
        let (r, resp) = child.allocate_exact_size(vec2(child.available_width(), 44.0), Sense::click());
        let name = src.name.clone();
        resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, on, name.clone()));
        register(child.ctx(), format!("import:source:{}", src.key), r);
        if src.path.is_none() {
            register(child.ctx(), format!("button:importSource:{}", src.key), r);
        }
        let resp = if roomy { resp } else { resp.on_hover_text(name.clone()) };
        let p = child.painter();
        if on {
            p.rect_filled(r, 12.0, Color32::from_white_alpha(30));
            p.rect_stroke(r, 12.0, Stroke::new(1.0, Color32::from_white_alpha(24)), egui::StrokeKind::Inside);
        } else if resp.hovered() {
            p.rect_filled(r, 12.0, Color32::from_white_alpha(14));
        }
        let c = if on { t.accent } else { t.text_label };
        let at = if roomy { pos2(r.left() + 22.0, r.center().y) } else { r.center() };
        paint(p, Rect::from_center_size(at, Vec2::splat(20.0)), src.icon, c);
        if roomy {
            let mut job = egui::text::LayoutJob::simple_singleline(name, t.font(14.0), if on { t.text } else { t.text_label });
            job.wrap = egui::text::TextWrapping {
                max_width: (r.width() - 52.0).max(10.0),
                max_rows: 1,
                break_anywhere: true,
                overflow_character: Some('…'),
            };
            let g = p.layout_job(job);
            p.galley(pos2(r.left() + 44.0, r.center().y - g.size().y / 2.0), g, t.text_label);
        }
        if resp.clicked() && !on {
            pick = Some(src);
        }
    }
    let Some(src) = pick else { return };
    match (src.key.as_str(), src.path) {
        ("immich", _) => {
            d.immich = true;
            #[cfg(not(target_arch = "wasm32"))]
            crate::panels::connections::open_source(app, None);
        }
        (_, Some(path)) => {
            d.immich = false;
            if let Err(e) = crate::import::open(app, vec![path]) {
                app.toast_error(ui.ctx(), e);
            }
        }
        _ => d.immich = false,
    }
}

fn photos(app: &mut LccApp, ui: &mut egui::Ui, d: &mut ImportDialog, max_h: Option<f32>) {
    let t = Tokens::get(ui.ctx());
    #[cfg(not(target_arch = "wasm32"))]
    if d.immich {
        crate::panels::connections::import_source(app, ui);
        return;
    }
    if d.candidates.is_empty() {
        ui.add_space(24.0);
        ui.vertical_centered(|ui| {
            let msg = if d.has_folder_source() {
                crate::i18n::tr("No supported photos found in this folder.")
            } else {
                crate::i18n::tr("No files chosen yet.")
            };
            ui.label(egui::RichText::new(msg).color(t.text_dim));
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let fb = crate::widgets::text_button(ui, "importChooseFolder", crate::i18n::tr("Choose Folder…"), false);
                register(ui.ctx(), "import:chooseFolder", fb.rect);
                register(ui.ctx(), "button:importChooseFolder", fb.rect);
                if fb.clicked() {
                    let _ = app.run("file.addFolder", json!({}));
                }
                let pb = crate::widgets::text_button(ui, "importChooseFiles", crate::i18n::tr("Choose Files…"), false);
                register(ui.ctx(), "import:chooseFiles", pb.rect);
                register(ui.ctx(), "button:importChooseFiles", pb.rect);
                if pb.clicked() {
                    let _ = app.run("file.addPhotos", json!({}));
                }
            });
            ui.add_space(8.0);
            let mut sub = d.subfolders;
            let c = ui.checkbox(&mut sub, crate::i18n::tr("Include subfolders"));
            register(ui.ctx(), "check:includeSubfolders", c.rect);
            register(ui.ctx(), "check:importSubfolders", c.rect);
            if c.changed() {
                d.subfolders = sub;
                if d.has_folder_source() {
                    let _ = crate::import::rescan_with_subfolders(app, d, sub);
                }
            }
        });
        return;
    }
    let n = d.candidates.len();
    let dups = (0..n).filter(|i| is_dup(d, *i)).count();
    let mut filter: Filter = ui.ctx().data(|m| m.get_temp(filter_id())).unwrap_or_default();
    ui.horizontal_wrapped(|ui| {
        let labels = [
            crate::i18n::tr_format!("All {n}", n = n),
            crate::i18n::tr_format!("New {n}", n = n - dups),
            crate::i18n::tr_format!("Duplicates {n}", n = dups),
        ];
        let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        let chosen = match filter {
            Filter::All => 0,
            Filter::New => 1,
            Filter::Duplicates => 2,
        };
        if let Some(i) = crate::widgets::segments(ui, "importFilter", &refs, Some(chosen)) {
            filter = [Filter::All, Filter::New, Filter::Duplicates].get(i).copied().unwrap_or_default();
            ui.ctx().data_mut(|m| m.insert_temp(filter_id(), filter));
        }
        for (i, key) in ["all", "new", "dups"].iter().enumerate() {
            alias(ui.ctx(), &format!("button:importFilter-{i}"), &format!("import:filter:{key}"));
        }
        ui.add_space(8.0);
        let sel = d.selected_paths().len();
        ui.label(egui::RichText::new(crate::i18n::tr_format!("{sel} selected", sel = sel)).color(t.text_dim));
        if crate::widgets::text_button(ui, "importAll", crate::i18n::tr("Check All"), false).clicked() {
            d.check_all();
        }
        if crate::widgets::text_button(ui, "importNone", crate::i18n::tr("Uncheck All"), false).clicked() {
            d.uncheck_all();
        }
        if d.has_folder_source() {
            ui.add_space(8.0);
            let mut sub = d.subfolders;
            let c = ui.checkbox(&mut sub, crate::i18n::tr("Include subfolders"));
            register(ui.ctx(), "check:includeSubfolders", c.rect);
            register(ui.ctx(), "check:importSubfolders", c.rect);
            if c.changed() {
                d.subfolders = sub;
                let _ = crate::import::rescan_with_subfolders(app, d, sub);
            }
        }
        ui.add_space(8.0);
        let fb = crate::widgets::text_button(ui, "importChooseFolder", crate::i18n::tr("Choose Folder…"), false);
        register(ui.ctx(), "import:chooseFolder", fb.rect);
        register(ui.ctx(), "button:importChooseFolder", fb.rect);
        if fb.clicked() {
            let _ = app.run("file.addFolder", json!({}));
        }
        let pb = crate::widgets::text_button(ui, "importChooseFiles", crate::i18n::tr("Choose Files…"), false);
        register(ui.ctx(), "import:chooseFiles", pb.rect);
        register(ui.ctx(), "button:importChooseFiles", pb.rect);
        if pb.clicked() {
            let _ = app.run("file.addPhotos", json!({}));
        }
    });

    if let Some(note) = crate::import::scan_note(d) {
        let r = ui.label(egui::RichText::new(note).color(t.caution).small());
        crate::widgets::register(ui.ctx(), "label:importScanNote", r.rect);
    }
    if let Some(line) = check_line(app) {
        let r = ui.label(egui::RichText::new(line).color(t.text_dim).small());
        register(ui.ctx(), "label:importCheck", r.rect);
    }
    let types = d.file_types();
    if types.len() > 1 {
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new(crate::i18n::tr("File types:")).color(t.text_dim));
            for (ty, count) in &types {
                let on = d.type_checked(ty);
                if crate::widgets::text_button(ui, &format!("importType:{ty}"), &format!("{ty} · {count}"), on).clicked() {
                    d.check_type(ty, !on);
                }
            }
        });
    }
    ui.add_space(4.0);
    let shown: Vec<usize> = (0..n)
        .filter(|i| match filter {
            Filter::All => true,
            Filter::New => !is_dup(d, *i),
            Filter::Duplicates => is_dup(d, *i),
        })
        .collect();
    let avail = ui.available_width();
    let cols = ((avail + 6.0) / (CELL + 6.0)).floor().max(1.0) as usize;
    let rows = shown.len().div_ceil(cols);
    let row_h = CELL + 26.0;
    let height = max_h.unwrap_or(ui.available_height()).max(row_h);
    egui::ScrollArea::vertical().id_salt("import-screen-grid").max_height(height).auto_shrink([false, false]).show_viewport_following(
        ui,
        |ui, viewport| {
            let (area, _) = ui.allocate_exact_size(vec2(avail, rows as f32 * row_h), Sense::hover());
            register(ui.ctx(), "import:grid", area.intersect(ui.clip_rect()));
            let mut visible = std::collections::BTreeSet::new();
            for (k, i) in shown.iter().enumerate() {
                let (c, r) = (k % cols, k / cols);
                let local = Rect::from_min_size(pos2(c as f32 * (CELL + 6.0), r as f32 * row_h), vec2(CELL, CELL + 20.0));
                if !local.intersects(viewport.expand(CELL)) {
                    continue;
                }
                visible.insert(*i as u32);
                crate::import::candidate_cell(app, ui, d, *i, local.translate(area.min.to_vec2()));
            }
            // thumbnails scrolled past aren't made, and the background reads wait for those on screen
            app.renderer.keep_imports(&visible);
            let waiting = visible.iter().any(|i| app.renderer.is_pending(crate::render::Slot::Import(*i)));
            crate::import_check::hold(app, waiting);
        },
    );
}

/// What the background check of the files is doing, for the line above the grid.
fn check_line(app: &LccApp) -> Option<String> {
    let p = crate::import_check::progress(app)?;
    if let Some(n) = p.not_checked {
        return Some(crate::i18n::tr_format!("The source is no longer available. Not checked: {n} files.", n = n));
    }
    if p.finished {
        None
    } else if p.heads_done < p.heads_total {
        Some(crate::i18n::tr_format!("Reading photo information: {done} of {total}", done = p.heads_done, total = p.heads_total))
    } else {
        (p.full_total > 0).then(|| crate::i18n::tr_format!("Checking for duplicates: {done} of {total}", done = p.full_done, total = p.full_total))
    }
}

fn options_column(app: &mut LccApp, ui: &mut egui::Ui, d: &mut ImportDialog, beside: bool) -> bool {
    let n = count(app, d);

    let column_w = ui.available_width();
    let mut go = false;
    let button_h = 48.0;
    let body = |app: &mut LccApp, ui: &mut egui::Ui, d: &mut ImportDialog| {
        let was = crate::dialog_frame::set_finger_sized(ui.ctx(), true);

        let w = ui.available_width();
        egui::Frame::NONE.inner_margin(egui::Margin::symmetric(10, 0)).show(ui, |ui| {
            ui.set_max_width(w - 20.0);
            crate::dialog_frame::stacked_form(ui, 92.0, |ui| options(app, ui, d));
        });
        crate::dialog_frame::set_finger_sized(ui.ctx(), was);
    };
    // while the files are checked: what the import does with the duplicates it finds itself
    let skips = !d.immich && !d.import_duplicates && crate::import_check::progress(app).is_some_and(|p| !p.finished);
    if beside {
        let room = ui.available_height() - button_h - 12.0 - if skips { 34.0 } else { 0.0 };
        egui::ScrollArea::vertical().id_salt("import-screen-options").max_height(room.max(80.0)).auto_shrink([false, false]).show_following(
            ui,
            |ui| {
                body(app, ui, d);
            },
        );
    } else if !d.immich {
        body(app, ui, d);
    }
    ui.add_space(8.0);
    if skips {
        let t = Tokens::get(ui.ctx());
        let text = egui::RichText::new(crate::i18n::tr("Duplicates found during import are skipped.")).color(t.text_dim).small();
        let r = ui.add(egui::Label::new(text).wrap());
        register(ui.ctx(), "label:importSkips", r.rect);
    }
    let verb = if d.copy && d.move_files && !d.immich { "Move" } else { "Import" };
    let label = crate::i18n::tr_format!("{verb} {n} Photo{}", if n == 1 { "" } else { "s" }, verb = crate::i18n::tr(verb), n = n);
    let (r, _) = ui.allocate_exact_size(vec2(column_w, button_h), Sense::hover());
    if crate::button::Button::new(&label).primary().large().enabled(n > 0).widget("import:go").show_at(ui, r).clicked() {
        go = true;
    }

    register(ui.ctx(), "button:dialogOk", r);
    go
}

fn camera_roll_watch(app: &mut LccApp, ui: &mut egui::Ui, t: &Tokens) {
    let mut on = app.ui.camera_roll_watch;
    let c = ui.checkbox(&mut on, crate::i18n::tr("Keep adding new photos from the camera roll"));
    register(ui.ctx(), "check:importWatchCameraRoll", c.rect);
    if c.changed() {
        crate::camera_roll::set_watch(app, on);
    }

    #[cfg(not(target_arch = "wasm32"))]
    let syncing = crate::panels::peer_sync::catalog_syncs(app);
    #[cfg(target_arch = "wasm32")]
    let syncing = false;
    let line = match (on, syncing) {
        (true, true) => {
            "Photos you take later are added on their own. While this catalog syncs, every camera roll photo is in the collection “Camera Roll - this device's name”; Collection below adds only these photos to another one."
        }
        (true, false) => "Photos you take later are added on their own, to All Photographs. Collection below adds only these photos to a collection.",
        (false, _) => "Only these photos are added. Turn this on, or Settings ▸ Folders ▸ Watch for new photos, to add new ones as you take them.",
    };
    let r = ui.label(egui::RichText::new(crate::i18n::tr(line)).color(t.text_dim).small());
    register(ui.ctx(), "label:importWatchCameraRollHelp", r.rect);
}

fn options(app: &mut LccApp, ui: &mut egui::Ui, d: &mut ImportDialog) {
    options_for(app, ui, d, false);
}

/// A line of small text under a row: in the control column in the new look's form, else a label.
pub(crate) fn note(ui: &mut egui::Ui, text: egui::RichText) -> egui::Response {
    if !crate::dialog_frame::lib_form(ui) {
        return ui.label(text);
    }
    crate::panels::lib_form::flow(ui, "", |ui| ui.add(egui::Label::new(text).wrap()))
}

/// True when `labels` read whole as equal keys across the form's control column.
fn keys_fit(ui: &egui::Ui, labels: &[&str]) -> bool {
    let f = crate::panels::lib_form::Form::of(ui);
    let d = crate::look::Draw::of(ui);
    let key = f.cols.control_w / labels.len().max(1) as f32;
    labels.iter().all(|l| d.wide(crate::i18n::tr(l)) + 2.0 * f.s.grid.pad <= key)
}

/// A form row of segmented keys (`id`, ids `button:{id}-{i}`) that reads whole: when the labels do not fit as equal
/// keys across the control column, the first keys keep the row and the rest stand under them in a row of their own
/// (`more_id`; its keys answer to `button:{id}-{i}` too). Returns the key picked.
pub(crate) fn segs_rows(
    ui: &mut egui::Ui,
    label: &str,
    id: &'static str,
    more_id: &'static str,
    labels: &[&str],
    chosen: Option<usize>,
) -> Option<usize> {
    use crate::dialog_frame::form_row;
    if !crate::dialog_frame::lib_form(ui) || labels.len() < 2 || keys_fit(ui, labels) {
        return form_row(ui, label, |ui| segs(ui, id, labels, chosen));
    }
    let split = labels.len().div_ceil(2);
    let (first, rest) = labels.split_at(split);
    let mut pick = form_row(ui, label, |ui| {
        let rect = ui.max_rect();
        segs_in(ui, rect, id, first, chosen.filter(|c| *c < split))
    });
    let more = form_row(ui, "", |ui| {
        let rect = ui.max_rect();
        let r = segs_in(ui, rect, more_id, rest, chosen.and_then(|c| c.checked_sub(split)));
        for i in 0..rest.len() {
            alias(ui.ctx(), &format!("button:{more_id}-{i}"), &format!("button:{id}-{}", split + i));
        }
        r
    });
    if let Some(i) = more {
        pick = Some(split + i);
    }
    pick
}

/// A segmented choice: across the control column in the new look's form, else [`crate::widgets::segments`].
pub(crate) fn segs(ui: &mut egui::Ui, id: &'static str, labels: &[&str], chosen: Option<usize>) -> Option<usize> {
    if !crate::dialog_frame::lib_form(ui) {
        return crate::widgets::segments(ui, id, labels, chosen);
    }
    let rect = ui.max_rect();
    segs_in(ui, rect, id, labels, chosen)
}

/// [`segs`] in `rect`, the new look's joined keys.
pub(crate) fn segs_in(ui: &mut egui::Ui, rect: Rect, id: &'static str, labels: &[&str], chosen: Option<usize>) -> Option<usize> {
    use crate::look::{Draw, Mark, parts};
    let marks: Vec<Mark> = labels.iter().map(|l| Mark::Text(crate::i18n::tr(l))).collect();
    for (i, j) in Draw::of(ui).joined(rect, &[labels.len()]).iter().enumerate() {
        register(ui.ctx(), format!("button:{id}-{i}"), j.content);
    }
    parts::segments(ui, rect, id, &marks, chosen, ui.is_enabled())
}

/// A drop-down across the control column showing `shown`, its menu `items` (selectable rows) in a popup; the
/// new look's form only. Registers `combo:{id}`.
pub(crate) fn menu_button(ui: &mut egui::Ui, id: &'static str, shown: &str, items: impl FnOnce(&mut egui::Ui)) {
    use crate::look::{PLAIN, parts};
    let rect = ui.max_rect();
    let r = parts::dropdown(ui, rect, id, shown, PLAIN);
    register(ui.ctx(), format!("combo:{id}"), rect);
    let width = rect.width();
    egui::Popup::menu(&r).close_behavior(egui::PopupCloseBehavior::CloseOnClick).show(|ui| {
        ui.set_min_width(width);
        items(ui);
    });
}

/// A key `width` wide at the right end of `rect` (`button:{id}`); true when clicked. Returns what is left of `rect`.
pub(crate) fn key_at_end(ui: &mut egui::Ui, rect: Rect, id: &'static str, label: &str, width: f32, enabled: bool) -> (bool, Rect) {
    use crate::look::{Is, Mark, parts};
    let step = crate::look::style_of(ui).grid.step;
    let key = Rect::from_min_size(pos2(rect.right() - width, rect.top()), vec2(width, rect.height()));
    let r = parts::key(ui, key, id, Mark::Text(crate::i18n::tr(label)), Is::when(enabled));
    register(ui.ctx(), format!("button:{id}"), key);
    let rest = Rect::from_min_max(rect.min, pos2((key.left() - step).max(rect.left()), rect.bottom()));
    (r.clicked(), rest)
}

/// The edit id of the text field `widget` (the new look's form), else `plain`.
fn template_id(plain: Id, widget: &str, ui: &egui::Ui) -> Id {
    if crate::dialog_frame::lib_form(ui) { crate::text_field::id(widget) } else { plain }
}

/// A template field and its Tags key; true while the tag help is open.
fn template_field(ui: &mut egui::Ui, text: &mut String, widget: &'static str, hint: &str, edit_id: Id, key: &'static str) -> bool {
    if crate::dialog_frame::lib_form(ui) {
        let rect = ui.max_rect();
        let open_id = Id::new((key, "tags-open"));
        let mut open = ui.ctx().data(|d| d.get_temp::<bool>(open_id)).unwrap_or(false);
        let w = crate::look::style_of(ui).grid.number_w * 2.0;
        let (clicked, field) = key_at_end(ui, rect, if key == "importRename" { "importRenameTags" } else { "importFoldersTags" }, "Tags", w, true);
        if clicked {
            open = !open;
            ui.ctx().data_mut(|d| d.insert_temp(open_id, open));
        }
        let tf = crate::text_field::TextField::singleline(widget, text).hint(hint);
        crate::panels::lib_form::text_in(ui, field, tf, widget, 1);
        return open;
    }
    ui.horizontal(|ui| {
        let w = (ui.available_width() - 40.0).max(80.0);
        let r = ui.add(egui::TextEdit::singleline(text).id(edit_id).hint_text(hint).desired_width(w));
        register(ui.ctx(), widget, r.rect);
        crate::import::tag_toggle(ui, key)
    })
    .inner
}

/// What of Into shows in `ui`'s row: `Whole` (the path and both keys), `Path` (the path alone) or `Keys` (Library and
/// Choose… alone, for a column too narrow to hold all three).
#[derive(Clone, Copy, PartialEq)]
enum IntoPart {
    Whole,
    Path,
    Keys,
}

/// Into, in the new look's form: where the copies go, Choose… and Library at the right end. A long path keeps its drive
/// and its end; the whole path is the hover text.
fn into_dense(app: &mut LccApp, ui: &mut egui::Ui, d: &mut ImportDialog, part: IntoPart, tab: bool) {
    use crate::look::{PLAIN, parts};
    let mut rect = ui.max_rect();
    let w = crate::look::style_of(ui).grid.number_w * 2.0;
    if part != IntoPart::Path {
        if app.services.pick_folder.is_some() {
            let (clicked, rest) = key_at_end(ui, rect, "importDest", "Choose…", w, true);
            rect = rest;
            if clicked {
                crate::import::choose_destination(app, ui.ctx(), tab);
            }
        }
        if !d.destination.is_empty() {
            let (clicked, rest) = key_at_end(ui, rect, "importDestLibrary", "Library", w, true);
            rect = rest;
            if clicked {
                d.destination.clear();
            }
        }
    }
    if part == IntoPart::Keys {
        return;
    }
    let full = if d.destination.trim().is_empty() { crate::i18n::tr("Catalog Originals").to_string() } else { d.destination.clone() };
    let dr = crate::look::Draw::of(ui);
    let shown = crate::panels::lib_form::cut_path(&full, rect.width() - 2.0 * crate::look::style_of(ui).grid.pad, |t| dr.wide(t));
    let r = parts::field(ui, rect, "importInto", &shown, false, PLAIN);
    if shown != full {
        r.on_hover_text(full);
    }
}

/// A line of small dim text in the control column, one line: a path in it is cut in the middle (the whole line is the
/// hover text). Registered as `id`; the new look's form only.
fn path_line(ui: &mut egui::Ui, id: &'static str, text: &str, color: egui::Color32) {
    let g = crate::look::style_of(ui).grid;
    let dim = crate::look::Draw::of(ui).dim();
    let font = egui::FontId::proportional(dim.size);
    let rect = crate::panels::lib_form::row(ui, "", g.number_h, |ui, rect| {
        let painter = ui.painter().clone();
        let shown = crate::panels::lib_form::cut_path(text, rect.width(), |t| painter.layout_no_wrap(t.to_string(), font.clone(), color).size().x);
        let r = ui.interact(rect, ui.id().with(id), egui::Sense::hover());
        painter.text(rect.left_center(), egui::Align2::LEFT_CENTER, &shown, font.clone(), color);
        if shown != text {
            r.on_hover_text(text);
        }
        rect
    });
    register(ui.ctx(), id, rect);
}

/// `d` with the first browsed photo of the Import tab as its one file, for the example line; `None` outside the tab.
fn tab_example_dialog(app: &mut LccApp, d: &ImportDialog) -> Option<ImportDialog> {
    if !crate::import_tab::showing(app) {
        return None;
    }
    let (_, selected, all) = app.session.import_targets();
    let id = selected.first().or(all.first()).copied()?;
    let p = app.session.catalog.photo(id)?;
    let lcc_catalog::Source::File { path } = &p.source else { return None };
    let candidate = lcc_engine::import::ImportCandidate {
        path: path.clone(),
        name: p.file_name.clone(),
        format: p.format.clone(),
        captured: p.captured.clone(),
        ..Default::default()
    };
    let mut probe = d.clone();
    probe.candidates = vec![candidate];
    probe.checked = vec![true];
    Some(probe)
}

/// The How card's rows: Transfer and, for a copy, where to, the folders, the new names and Raws as DNG.
pub(crate) fn how_rows(app: &mut LccApp, ui: &mut egui::Ui, d: &mut ImportDialog, tab: bool) {
    let t = Tokens::get(ui.ctx());
    use crate::dialog_frame::form_row;
    let can_copy = !d.camera_roll && (app.session.library.as_ref().is_some_and(|l| l.on_disk) || app.services.pick_folder.is_some());
    let chosen = match (d.copy, d.move_files, can_copy) {
        (_, _, false) => 0,
        (true, false, _) => 0,
        (true, true, _) => 1,
        (false, _, _) => 2,
    };
    let labels: Vec<&str> = if can_copy { vec!["Copy", "Move", "Add in place"] } else { vec!["Add in place"] };
    let pick = segs_rows(ui, "Transfer", "importHow", "importHowMore", &labels, Some(chosen));
    // the dialog's buttons' ids
    for (i, id) in if can_copy { ["importCopy", "importMove", "importAdd"].as_slice() } else { ["importAdd"].as_slice() }.iter().enumerate() {
        alias(ui.ctx(), &format!("button:importHow-{i}"), &format!("button:{id}"));
    }
    match (pick, can_copy) {
        (Some(0), true) => {
            d.copy = true;
            d.move_files = false;
        }
        (Some(1), true) => {
            d.copy = true;
            d.move_files = true;
        }
        (Some(_), _) => {
            d.copy = false;
            d.move_files = false;
        }
        _ => {}
    }
    let r = note(
        ui,
        egui::RichText::new(crate::i18n::tr(match (d.copy, d.move_files) {
            (true, false) => lcc_brand::msgid("The files are copied; the originals are left as they are."),
            (true, true) => lcc_brand::msgid("Each original is removed from the source only after its copy is verified."),
            _ => lcc_brand::msgid("The catalog uses the files where they are; nothing is copied or moved."),
        }))
        .color(if d.copy && d.move_files { t.caution } else { t.text_dim })
        .small(),
    );
    register(ui.ctx(), "label:importModeHelp", r.rect);
    if d.camera_roll && !tab {
        camera_roll_watch(app, ui, &t);
    }
    if d.copy {
        // (the path gets a row to itself when Library and Choose… would leave it too little)
        let split = crate::dialog_frame::lib_form(ui) && {
            let f = crate::panels::lib_form::Form::of(ui);
            let keys = 2.0 * (2.0 * f.s.grid.number_w) + 2.0 * f.s.grid.step;
            f.cols.control_w - keys < 8.0 * f.s.grid.number_w
        };
        if split {
            form_row(ui, "Into", |ui| into_dense(app, ui, d, IntoPart::Path, tab));
            form_row(ui, "", |ui| into_dense(app, ui, d, IntoPart::Keys, tab));
        } else {
            form_row(ui, "Into", |ui| {
                if crate::dialog_frame::lib_form(ui) {
                    into_dense(app, ui, d, IntoPart::Whole, tab);
                    return;
                }
                ui.horizontal_wrapped(|ui| {
                    let shown =
                        if d.destination.trim().is_empty() { crate::i18n::tr("Catalog Originals").to_string() } else { d.destination.clone() };
                    ui.label(egui::RichText::new(shown).color(t.text_label));
                    if app.services.pick_folder.is_some()
                        && crate::widgets::text_button(ui, "importDest", crate::i18n::tr("Choose…"), false).clicked()
                    {
                        crate::import::choose_destination(app, ui.ctx(), tab);
                    }
                    if !d.destination.is_empty() && crate::widgets::text_button(ui, "importDest", crate::i18n::tr("Library"), false).clicked() {
                        d.destination.clear();
                    }
                });
            });
        }
        // Lightroom Classic's Into Subfolder: one folder inside Into, the Folders below inside it
        let r = crate::dialog_frame::checkbox(ui, &mut d.into_subfolder, crate::i18n::tr("Into Subfolder"));
        register(ui.ctx(), "check:importSubfolder", r.rect);
        if d.into_subfolder {
            form_row(ui, "Subfolder", |ui| {
                if crate::dialog_frame::lib_form(ui) {
                    let rect = ui.max_rect();
                    let tf =
                        crate::text_field::TextField::singleline("field:importSubfolder", &mut d.subfolder).hint(crate::i18n::tr("Subfolder name"));
                    crate::panels::lib_form::text_in(ui, rect, tf, "field:importSubfolder", 1);
                    return;
                }
                let r =
                    ui.add(egui::TextEdit::singleline(&mut d.subfolder).hint_text(crate::i18n::tr("Subfolder name")).desired_width(f32::INFINITY));
                register(ui.ctx(), "field:importSubfolder", r.rect);
            });
            if let Some(e) = lcc_engine::import::subfolder_error(&d.subfolder) {
                note(ui, egui::RichText::new(crate::command_error::in_language(&e)).color(t.caution));
            }
        }
        form_row(ui, "Folders", |ui| {
            let opts = [("date", "By day"), ("month", "By month"), ("flat", "One folder"), ("custom", "Custom…")];
            let key = if d.organize.is_empty() { "date".to_string() } else { d.organize.clone() };
            let cur = opts.iter().find(|o| o.0 == key).map_or(opts[0].1, |o| o.1);
            let mut choose = |ui: &mut egui::Ui| {
                for (k, label) in opts {
                    let r = ui.pick_label(key == k, crate::i18n::tr(label));
                    register(ui.ctx(), format!("button:importOrganize-{k}"), r.rect);
                    if r.clicked() {
                        d.organize = k.to_string();
                        if k == "custom" && d.folder_template.trim().is_empty() {
                            d.folder_template = DEFAULT_FOLDER_TEMPLATE.into();
                        }
                    }
                }
            };
            if crate::dialog_frame::lib_form(ui) {
                menu_button(ui, "importOrganize", crate::i18n::tr(cur), choose);
                return;
            }
            let combo = crate::widgets::combo_box("import-organize").selected_text(crate::i18n::tr(cur)).show_ui(ui, |ui| choose(ui));
            register(ui.ctx(), "combo:importOrganize", combo.response.rect);
        });
        if d.organize == "custom" {
            let folders_id = Id::new("import-folder-template");
            let open = form_row(ui, "Template", |ui| {
                template_field(ui, &mut d.folder_template, "field:importFolderTemplate", DEFAULT_FOLDER_TEMPLATE, folders_id, "importFolders")
            });
            if open {
                crate::import::tag_help(
                    ui,
                    "importFolders",
                    &mut d.folder_template,
                    template_id(folders_id, "field:importFolderTemplate", ui),
                    TemplateKind::Rename,
                );
            }
            match lcc_engine::rename::folder_template_error(&d.folder_template) {
                Some(e) => {
                    note(ui, egui::RichText::new(crate::command_error::in_language(&e)).color(t.caution));
                }
                None => crate::import::unknown_tags_warning(ui, &d.folder_template, TemplateKind::Rename),
            }
        }
        let rename_id = Id::new("import-rename");
        let open = form_row(ui, "Rename", |ui| {
            template_field(ui, &mut d.rename, "field:importRename", crate::i18n::tr("keep names"), rename_id, "importRename")
        });
        if open {
            crate::import::tag_help(ui, "importRename", &mut d.rename, template_id(rename_id, "field:importRename", ui), TemplateKind::Rename);
        }
        crate::import::unknown_tags_warning(ui, &d.rename, TemplateKind::Rename);
        // where {seq} starts, only while the template writes it (a hidden number is kept); the last
        // import that wrote numbers leaves the next one here
        if lcc_engine::rename::uses_seq(&d.rename) {
            form_row(ui, "Start at", |ui| {
                let r = ui.add(egui::DragValue::new(&mut d.rename_start).range(1..=crate::import::RENAME_START_MAX));
                register(ui.ctx(), "field:importRenameStart", r.rect);
            });
        }
        // (the Import tab has no scanned files: its example is the first browsed photo it would take)
        let probe = if d.candidates.is_empty() { tab_example_dialog(app, d) } else { None };
        if let Some(example) = crate::import::example_destination(app, probe.as_ref().unwrap_or(d)) {
            let line = crate::i18n::tr_format!("Example: {example}", example = example);
            if crate::dialog_frame::lib_form(ui) {
                path_line(ui, "label:importExample", &line, t.text_dim);
            } else {
                let r = note(ui, egui::RichText::new(line).color(t.text_dim).small());
                register(ui.ctx(), "label:importExample", r.rect);
            }
        }
        if !d.move_files {
            let r = crate::dialog_frame::checkbox(ui, &mut d.dng, crate::i18n::tr("Raws as DNG"));
            register(ui.ctx(), "check:importDng", r.rect);
        }
    }

    if !d.companions_touched {
        d.companions = app.session.raw_jpeg_companions();
        d.companions_touched = true;
    }
    let comp = crate::dialog_frame::checkbox(ui, &mut d.companions, crate::i18n::tr("Treat JPEGs next to raw files as companions"));
    register(ui.ctx(), "check:importCompanions", comp.rect);
    if comp.changed() {
        for (i, c) in d.candidates.iter().enumerate() {
            if c.error.is_none() && c.duplicate.is_none() && c.companion_of.is_some() {
                let importable = d.importable(i) && d.touched.get(&i) != Some(&false);
                if let Some(on) = d.checked.get_mut(i) {
                    *on = !d.companions && importable;
                }
            }
        }
    }
}

/// [`options`]; `tab`: the Import tab's settings, which have no scanned files (no duplicates or
/// Recently Deleted rows) and no recipe (a browsed photo keeps its own adjustments).
pub(crate) fn options_for(app: &mut LccApp, ui: &mut egui::Ui, d: &mut ImportDialog, tab: bool) {
    use crate::dialog_frame::{form_row, group_begin, help};
    group_begin(ui, Some("How"));
    how_rows(app, ui, d, tab);
    if tab {
        apply_rows(app, ui, d, tab);
        return;
    }
    let mut skip = !d.import_duplicates;
    let r = crate::dialog_frame::checkbox(ui, &mut skip, crate::i18n::tr("Don't Import Suspected Duplicates"));
    register(ui.ctx(), "check:importSkipDuplicates", r.rect);
    if r.changed() {
        d.set_skip_duplicates(skip);
    }
    if d.trashed.iter().any(|t| *t) {
        form_row(ui, "Deleted", |ui| {
            let opts: [(&str, &str); 3] = [("restore", "Restore"), ("fresh", "As new"), ("", "Leave")];
            let chosen = opts.iter().position(|(v, _)| *v == d.on_deleted);
            let labels: Vec<&str> = opts.iter().map(|(_, l)| *l).collect();
            if let Some(i) = crate::widgets::segments(ui, "importOnDeleted", &labels, chosen)
                && let Some((v, _)) = opts.get(i)
            {
                d.set_on_deleted(v);
            }
        });
        help(ui, "Some are in Recently Deleted: Restore keeps their edits; As new deletes the old record first.");
    }
    apply_rows(app, ui, d, tab);
}

fn apply_rows(app: &mut LccApp, ui: &mut egui::Ui, d: &mut ImportDialog, tab: bool) {
    crate::dialog_frame::group_begin(ui, Some("Apply"));
    apply_card_rows(app, ui, d, tab);
}

/// [`apply_rows`] without its heading: the rows alone, for the new look's card.
pub(crate) fn apply_card_rows(app: &mut LccApp, ui: &mut egui::Ui, d: &mut ImportDialog, tab: bool) {
    use crate::dialog_frame::form_row;
    let dense = crate::dialog_frame::lib_form(ui);
    crate::import::preset_stack_section(app, ui, d, true);
    crate::import::camera_profile_section(app, ui, d, true);
    // (always there: New Preset… makes one when there are none)
    if dense {
        crate::import::metadata_preset_dense(app, ui, d);
    } else {
        form_row(ui, "Metadata", |ui| crate::import::metadata_preset_picker(app, ui, d));
    }
    form_row(ui, "Keywords", |ui| {
        if dense {
            let rect = ui.max_rect();
            let tf = crate::text_field::TextField::singleline("field:importKeywords", &mut d.keywords).hint(crate::i18n::tr("comma, separated"));
            crate::panels::lib_form::text_in(ui, rect, tf, "field:importKeywords", 1);
            return;
        }
        let r = ui.add(egui::TextEdit::singleline(&mut d.keywords).hint_text(crate::i18n::tr("comma, separated")).desired_width(f32::INFINITY));
        register(ui.ctx(), "field:importKeywords", r.rect);
    });
    if d.options_skip_browsed() {
        let t = Tokens::get(ui.ctx());
        note(
            ui,
            egui::RichText::new(crate::i18n::tr("Keywords and presets apply to new files only, not to photos already in Local"))
                .color(t.text_dim)
                .small(),
        );
    }
    if !tab {
        crate::import::recipe_section(app, ui, d);
    }
    let mut albums = crate::album_picker::entries_from(&app.session.catalog, |_| None);
    albums.retain(|a| a.folder || !a.smart);
    d.album = d.album.filter(|id| albums.iter().any(|a| a.id == *id && !a.folder));
    let mut ask_name = false;
    form_row(ui, "Collection", |ui| {
        ui.vertical(|ui| {
            let mut chosen = d.album;
            let mut extra = None;
            let empty = crate::i18n::tr(if d.new_album.is_empty() { "None" } else { "New collection" });
            let response = crate::album_picker::AlbumPicker::new("import-album", &mut chosen, &albums)
                .width(ui.available_width())
                .empty_text(empty)
                .show_with_choices(ui, |ui| {
                    let none = ui.pick_label(d.album.is_none() && d.new_album.is_empty(), crate::i18n::tr("None"));
                    register(ui.ctx(), "importAlbum:none", none.rect);
                    if none.clicked() {
                        extra = Some(false);
                    }
                    let new = ui.pick_label(d.album.is_none() && !d.new_album.is_empty(), crate::i18n::tr("New collection…"));
                    register(ui.ctx(), "importAlbum:new", new.rect);
                    if new.clicked() {
                        extra = Some(true);
                    }
                    ui.separator();
                    extra.is_some()
                });
            if response.changed() {
                d.album = chosen;
                d.new_album.clear();
            }
            if let Some(new) = extra {
                d.album = None;
                if !new {
                    d.new_album.clear();
                } else if d.new_album.is_empty() {
                    d.new_album = crate::i18n::tr("Imported Photos").into();
                }
            }
            if dense {
                ask_name = extra == Some(true);
            } else if d.album.is_none() && !d.new_album.is_empty() {
                let r = ui.add(egui::TextEdit::singleline(&mut d.new_album).desired_width(f32::INFINITY));
                register(ui.ctx(), "field:importAlbumName", r.rect);
                if extra == Some(true) {
                    r.scroll_to_me(None);
                }
            }
        });
    });
    if dense && d.album.is_none() && !d.new_album.is_empty() {
        form_row(ui, "", |ui| {
            let rect = ui.max_rect();
            let tf = crate::text_field::TextField::singleline("field:importAlbumName", &mut d.new_album);
            crate::panels::lib_form::text_in(ui, rect, tf, "field:importAlbumName", 1);
        });
        let _ = ask_name;
    }
}
