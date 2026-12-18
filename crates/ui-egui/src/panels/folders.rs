use egui::{Align2, Rect, Sense, pos2, vec2};
use serde_json::json;

use crate::LccApp;
use crate::icons::Icon;
use crate::theme::Tokens;
use crate::widgets::{icon_button, register};

pub fn header_buttons(app: &mut LccApp, ui: &mut egui::Ui, header: Rect, viewport: Rect) {
    let can_create = app.services.pick_folder.is_some();
    let can_add = can_create || app.services.picker.is_some();
    let right = (header.left() + viewport.max.x).min(header.right()) - 26.0;
    let mut hdr = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(Rect::from_min_max(pos2(right - 30.0, header.top()), pos2(right, header.bottom())))
            .layout(egui::Layout::right_to_left(egui::Align::Center)),
    );
    let plus = icon_button(&mut hdr, "folderAdd", Icon::Plus, vec2(22.0, 22.0), false, true, "Add Folder");
    egui::Popup::menu(&plus).show(|ui| {
        if can_add {
            add_folder_items(app, ui, can_create);
            ui.separator();
        }
        subfolder_photos_item(app, ui);
    });
}

pub fn subfolder_photos_item(app: &mut LccApp, ui: &mut egui::Ui) {
    let mut on = app.session.folder_subfolders;
    let r = ui.checkbox(&mut on, crate::i18n::tr("Show Photos in Subfolders"));
    register(ui.ctx(), "folderShowSubfolderPhotos", r.rect);
    if r.clicked() {
        if let Err(e) = app.run("library.showSubfolderPhotos", json!({"on": on})) {
            app.toast_error(ui.ctx(), e);
        }
        ui.close();
    }
}

fn add_folder_items(app: &mut LccApp, ui: &mut egui::Ui, can_create: bool) {
    {
        let enabled = crate::menus::ui_enabled(app, "file.addFolder");
        let add = ui
            .add_enabled(enabled, egui::Button::new(crate::i18n::tr("Add Folder…")))
            .on_hover_text(crate::i18n::tr("Add the photos of a folder to the catalog where they are"));
        register(ui.ctx(), "button:folderAddFolder", add.rect);
        if add.clicked() {
            if let Err(e) = app.run("file.addFolder", json!({})) {
                app.toast_error(ui.ctx(), e);
            }
            ui.close();
        }
        if can_create && ui.button(crate::i18n::tr("Create Folder…")).clicked() {
            choose_parent(app, ui.ctx());
            ui.close();
        }
    }
}

pub(crate) fn create_prompt(app: &mut LccApp, parent: &str) {
    app.ui.dialog = Some(crate::state::Dialog::TextPrompt {
        title: crate::i18n::tr_format!("Create Folder in “{name}”", name = lcc_catalog::folders::folder_label(parent)),
        hint: "Folder name (created on disk)".into(),
        value: String::new(),
        command: "folder.create".into(),
        params: json!({"parent": parent}),
        key: "name".into(),
    });
}

fn human_bytes(b: u64) -> String {
    let gb = b as f64 / 1e9;
    if gb >= 1000.0 {
        format!("{:.1} TB", gb / 1000.0)
    } else if gb >= 10.0 {
        format!("{gb:.0} GB")
    } else {
        format!("{gb:.1} GB")
    }
}

pub fn volume_bar(ui: &mut egui::Ui, n: &lcc_catalog::FolderNode, open: bool) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    let (path, name, count) = (&n.path, &n.name, n.count);
    let space = super::left::fs_cached(ui, "disk-space", path, 30.0, lcc_engine::cmd::folders::disk_space).flatten();
    let online = super::left::fs_cached(ui, "is-dir", path, 5.0, |p| std::path::Path::new(p).is_dir()) == Some(true);
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::click());
    register(ui.ctx(), format!("volume:{path}"), r);
    let free_share = space.map(|(f, total)| if total == 0 { 1.0 } else { f as f64 / total as f64 });
    let light = match (online, free_share) {
        (false, _) => egui::Color32::from_gray(110),
        (true, Some(s)) if s < 0.02 => egui::Color32::from_rgb(220, 70, 60),
        (true, Some(s)) if s < 0.10 => egui::Color32::from_rgb(230, 190, 60),
        _ => egui::Color32::from_rgb(90, 190, 100),
    };
    if resp.hovered() {
        ui.painter().rect_filled(r, 0.0, t.text.gamma_multiply(0.06));
    }
    let c = pos2(r.left() + 12.0, r.center().y);
    let col = if resp.hovered() { t.text } else { t.text_dim };
    let tri = if open {
        vec![c + vec2(-4.0, -2.0), c + vec2(4.0, -2.0), c + vec2(0.0, 3.0)]
    } else {
        vec![c + vec2(-2.0, -4.0), c + vec2(3.0, 0.0), c + vec2(-2.0, 4.0)]
    };
    ui.painter().add(egui::Shape::convex_polygon(tri, col, egui::Stroke::NONE));
    ui.painter().circle_filled(pos2(r.left() + 26.0, r.center().y), 4.0, light);
    let label = if path == "/" || name.is_empty() { crate::i18n::tr("This Computer").to_string() } else { name.clone() };
    ui.painter().text(pos2(r.left() + 38.0, r.center().y), Align2::LEFT_CENTER, &label, t.semibold(12.5), t.text_label);
    let right = match space {
        Some((free, total)) => format!("{} / {}", human_bytes(free), human_bytes(total)),
        None if !online => crate::i18n::tr("Offline").to_string(),
        None => String::new(),
    };
    let edge = ui.clip_rect().right().min(r.right());
    ui.painter().text(pos2(edge - 14.0, r.center().y), Align2::RIGHT_CENTER, right, t.font(11.5), t.text_dim);
    let spoken = if open { crate::i18n::tr("Collapse") } else { crate::i18n::tr("Expand") };
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::CollapsingHeader, true, open, format!("{label}, {spoken}")));
    resp.on_hover_text(crate::i18n::tr_format!("{path} · {count} photos", path = path, count = count))
}

/// Create Folder…: the folder to create it in comes back as `dialog.createFolder`, which asks for the name.
pub(crate) fn choose_parent(app: &mut LccApp, ctx: &egui::Context) {
    let req = crate::pick::PickRequest::folder(crate::i18n::tr("Create Folder…"));
    crate::pick::choose(app, ctx, "dialog.createFolder", &json!({}), "parent", req, crate::pick::folder_now, None);
}
