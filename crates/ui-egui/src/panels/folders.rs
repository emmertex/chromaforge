use egui::{Align2, Rect, Sense, pos2, vec2};
use serde_json::json;

use crate::LccApp;
use crate::icons::Icon;
use crate::theme::Tokens;
use crate::widgets::{icon_button, register};

pub fn header_buttons(app: &mut LccApp, ui: &mut egui::Ui, header: Rect, viewport: Rect) {
    let can_create = app.services.pick_folder.is_some();
    let can_add = can_create || app.services.picker.is_some();
    let visible = header.left() + viewport.max.x;
    let right = visible.min(header.right()) + 11.0 - super::classic::head::BUTTON;
    let classic = Rect::from_min_max(pos2(right - 30.0, header.top()), pos2(right, header.bottom()));
    let (area, side) = super::classic::key_area(ui, header, visible, 1, classic);
    let mut hdr = super::classic::key_layout(ui, area);
    let plus = icon_button(&mut hdr, "folderAdd", Icon::Plus, side.map_or(vec2(22.0, 22.0), |s| vec2(s, s)), false, true, "Add Folder");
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
    let dense = crate::look::dense(ui);
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), dense.map_or(26.0, |s| s.grid.list_row)), Sense::click());
    register(ui.ctx(), format!("volume:{path}"), r);
    let free_share = space.map(|(f, total)| if total == 0 { 1.0 } else { f as f64 / total as f64 });
    let light = match (online, free_share) {
        (false, _) => egui::Color32::from_gray(110),
        (true, Some(s)) if s < 0.02 => egui::Color32::from_rgb(220, 70, 60),
        (true, Some(s)) if s < 0.10 => egui::Color32::from_rgb(230, 190, 60),
        _ => egui::Color32::from_rgb(90, 190, 100),
    };
    if let Some(s) = dense {
        return dense_volume_bar(ui, s, n, resp, r, open, online, space, light);
    }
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

/// [`volume_bar`] in the new look: the kit's drive row on its columns, the name in bold (in the second ink and
/// with "Offline" at the right when the disk is not there), the status light before it.
#[allow(clippy::too_many_arguments)]
fn dense_volume_bar(
    ui: &mut egui::Ui,
    s: &'static crate::look::Style,
    n: &lcc_catalog::FolderNode,
    resp: egui::Response,
    r: Rect,
    open: bool,
    online: bool,
    space: Option<(u64, u64)>,
    light: egui::Color32,
) -> egui::Response {
    use crate::look::{Draw, State, parts::Text};
    let g = &s.grid;
    let d = Draw::of(ui);
    let state = crate::look::parts::state_of(&resp, crate::look::PLAIN);
    let [hover, pressed, _] = s.row;
    match state {
        State::Hover => d.block(Rect::from_min_max(pos2(r.left() + g.step + g.line, r.top()), pos2(r.right() - g.step - g.line, r.bottom())), hover),
        State::Pressed => {
            d.block(Rect::from_min_max(pos2(r.left() + g.step + g.line, r.top()), pos2(r.right() - g.step - g.line, r.bottom())), pressed)
        }
        _ => {}
    }
    let y = r.center().y;
    d.icon(
        pos2(r.left() + g.margin + g.tick / 2.0, y),
        g.tick,
        if open { Icon::ChevronDown } else { Icon::ChevronRight },
        if resp.hovered() { s.ink } else { s.icon },
    );
    let light_x = r.left() + g.margin + g.tick + g.step + 3.0;
    ui.painter().circle_filled(pos2(light_x, y), 3.0, light);
    let label = if n.path == "/" || n.name.is_empty() { crate::i18n::tr("This Computer").to_string() } else { n.name.clone() };
    let edge = ui.clip_rect().right().min(r.right());
    let right_text = match space {
        Some((free, total)) => format!("{} / {}", human_bytes(free), human_bytes(total)),
        None if !online => crate::i18n::tr("Offline").to_string(),
        None => String::new(),
    };
    let mut name_right = edge - g.margin;
    if !right_text.is_empty() {
        let room = Rect::from_min_max(pos2(r.left(), r.top()), pos2(edge - g.margin, r.bottom()));
        let placed = d.text(room, egui::Align::Max, y, d.dim(), &right_text);
        name_right = placed.rect.left() - g.pad;
    }
    let ink = if online { s.ink } else { s.ink_off };
    let from = light_x + 3.0 + g.step * 2.0;
    let room = Rect::from_min_max(pos2(from, r.top()), pos2(name_right.max(from), r.bottom()));
    let placed = d.text(room, egui::Align::Min, y, Text { color: ink, strong: true, ..d.body() }, &label);
    let spoken = if open { crate::i18n::tr("Collapse") } else { crate::i18n::tr("Expand") };
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::CollapsingHeader, true, open, format!("{label}, {spoken}")));
    let tip = crate::i18n::tr_format!("{path} · {count} photos", path = n.path, count = n.count);
    let _ = placed;
    resp.on_hover_text(tip)
}
