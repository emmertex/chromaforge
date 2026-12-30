use crate::json_ext::JsonExt as _;
use egui::{Align2, Sense, pos2, vec2};
use serde_json::json;

use crate::LccApp;
use crate::theme::Tokens;
use crate::widgets::register;

pub fn footer(app: &mut LccApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let target = app.session.target_album.and_then(|a| app.session.catalog.album(a)).map(|a| a.name.clone());
    let name = target.clone().unwrap_or_else(|| crate::i18n::tr("Quick Collection").to_string());
    let dense = crate::look::dense(ui);
    ui.add_space(dense.map_or(4.0, |s| s.grid.step));
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), dense.map_or(22.0, |s| s.grid.list_row)), Sense::hover());
    register(ui.ctx(), "collectionsTarget", r);
    let edge = ui.clip_rect().right().min(r.right());
    let text = crate::i18n::tr_format!("Target: {name}", name = name);
    if let Some(s) = dense {
        // on the kit's columns, in the second ink; a long name is cut before the clear key
        let g = &s.grid;
        let d = crate::look::Draw::of(ui);
        let room = egui::Rect::from_min_max(pos2(r.left() + g.margin + g.tick + g.step, r.top()), pos2(edge - g.margin - g.list_row, r.bottom()));
        d.text(room, egui::Align::Min, r.center().y, d.dim(), &text);
    } else {
        ui.painter().text(pos2(r.left() + 18.0, r.center().y), Align2::LEFT_CENTER, text, t.font(11.5), t.text_dim);
    }
    resp.on_hover_text(crate::i18n::tr("B adds the selected photos to the target collection (set it from a collection's menu)"));
    if target.is_some() {
        let x = egui::Rect::from_center_size(pos2(edge - 20.0, r.center().y), vec2(18.0, 18.0));
        register(ui.ctx(), "collectionsTargetClear", x);
        let xr = ui.interact(x, egui::Id::new("collections-target-clear"), Sense::click());
        ui.painter().text(x.center(), Align2::CENTER_CENTER, "×", t.font(13.0), if xr.hovered() { t.text } else { t.text_dim });
        if xr.on_hover_text(crate::i18n::tr("Use the Quick Collection as the target again")).clicked() {
            let _ = app.run("album.setTarget", json!({"id": null}));
        }
    }
}

pub fn import_item(app: &mut LccApp, ui: &mut egui::Ui, parent: Option<u64>) {
    if app.services.pick_list_file.is_some() {
        let row = ui.button(crate::i18n::tr("Import Collection Definition…"));
        crate::widgets::register(ui.ctx(), "button:importCollection", row.rect);
        if row.clicked() {
            choose_definition_to_import(app, ui.ctx(), parent);
            ui.close();
        }
    }
}

pub fn export_item(app: &mut LccApp, ui: &mut egui::Ui, id: u64, name: &str) {
    if app.services.save_list_file.is_some() && ui.button(crate::i18n::tr("Export Collection Definition…")).clicked() {
        choose_definition_file(app, ui.ctx(), id, name);
        ui.close();
    }
}

/// Import Collection Definition…: the file comes back as `album.importDefinition` (into `parent`).
pub(crate) fn choose_definition_to_import(app: &mut LccApp, ctx: &egui::Context, parent: Option<u64>) {
    let req = crate::pick::PickRequest::file(
        crate::i18n::tr("Import Collection Definition…"),
        crate::i18n::tr("Collection definitions and keyword lists"),
        &["json", "txt"],
    );
    let answer: crate::pick::Answer = |app, ctx, id, p| match app.run(id, p) {
        Ok(r) => {
            let (n, m) = (r.field("photos").as_u64().unwrap_or(0), r.field("unmatched").as_u64().unwrap_or(0));
            app.toast(ctx, crate::i18n::tr_format!("Collection imported: {n} photos found, {m} not in this catalog", n = n, m = m));
        }
        Err(e) => app.toast_error(ctx, e),
    };
    let now = |s: &mut crate::Services| s.pick_list_file.as_mut().map(|f| f());
    crate::pick::choose(app, ctx, "album.importDefinition", &json!({"parent": parent, "show": true}), "path", req, now, Some(answer));
}

/// Export Collection Definition…: the file comes back as `album.exportDefinition` of collection `id`.
pub(crate) fn choose_definition_file(app: &mut LccApp, ctx: &egui::Context, id: u64, name: &str) {
    let suggested = format!("{}.json", name.replace(['/', '\\', ':'], "-"));
    let req = crate::pick::PickRequest::save(crate::i18n::tr("Export Collection Definition…"), "json", &["json"], suggested.clone());
    let now = move |s: &mut crate::Services| s.save_list_file.as_mut().map(|f| f(&suggested).into_iter().collect());
    crate::pick::choose(app, ctx, "album.exportDefinition", &json!({"id": id}), "path", req, now, None);
}
