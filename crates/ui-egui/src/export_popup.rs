//! The Export popup: presets in groups on the left, the settings on the right, the bottom bar
//! always saying what the export will do. It opens over Library or Develop and never changes the
//! module; it exports the whole selection and leaves it as it is.
//!
//! - **Presets** stand in groups (your own, then the built-in ones), last export on top. A preset
//!   shows a dot once its settings differ from what was saved, and Update Preset saves them into it.
//!   Tick boxes beside presets run several at once ("Export 412 × 2").
//! - **Like you never left:** the loaded preset, the ticks and the settings come back as they were,
//!   also after Cancel or a restart ([`crate::state::ExportPopupMemory`]).
//! - What a preset keeps is the settings; the couple's names, the start number and (unless
//!   "Remember this folder in the preset" is ticked) the folder stay as typed.

use crate::widgets::FollowFocus as _;
use std::hash::Hash;

use crate::json_ext::JsonExt as _;
use egui::{Rect, Sense, vec2};
use serde_json::{Value, json};

use crate::LccApp;
use crate::look::{self, Is, Row};
use crate::panels::dialogs::ExportForm;
use crate::theme::Tokens;

/// The preset column, in points.
pub(crate) const SIDEBAR_W: f32 = 240.0;

/// What a row is dragged for.
#[derive(Clone, Debug, PartialEq)]
enum Drag {
    Preset(String),
    Group(String),
}

/// A name typed in the list (the app shows one dialog at a time, so a pop-up would close Export).
#[derive(Clone, Debug, PartialEq)]
enum Edit {
    RenamePreset(String),
    RenameGroup(String),
    NewGroup,
    NewPreset(String),
    /// A preset of this name exists already: Replace / Cancel is asked beside the list (the text is
    /// the name; the field is the group it goes into).
    ReplacePreset(String),
}

const EDIT: &str = "export-side-edit";
const DELETE: &str = "export-side-delete";
const UNDO: &str = "export-side-undo";

/// A saved preset's name, its group and whether it is the user's.
struct Entry {
    name: String,
    builtin: bool,
}

struct Group {
    /// The stored name (empty: My presets).
    name: String,
    label: String,
    builtin: bool,
    presets: Vec<Entry>,
}

fn groups(app: &LccApp) -> Vec<Group> {
    let all = app.session.all_export_presets();
    let v = lcc_engine::cmd::export_groups::groups_json(&app.session);
    let arr = v.as_array().cloned().unwrap_or_default();
    arr.into_iter()
        .map(|g| {
            let names: Vec<String> =
                g.field("presets").as_array().map(|a| a.iter().filter_map(|n| n.as_str().map(str::to_string)).collect()).unwrap_or_default();
            let presets = names
                .into_iter()
                .filter_map(|n| all.iter().find(|(p, _)| p.name == n).map(|(p, b)| Entry { name: p.name.clone(), builtin: *b }))
                .collect();
            Group {
                name: g.field("name").as_str().unwrap_or_default().to_string(),
                label: g.field("label").as_str().unwrap_or_default().to_string(),
                builtin: g.field("builtin").as_bool().unwrap_or(false),
                presets,
            }
        })
        .collect()
}

/// The settings of a preset as the popup compares them: what it keeps, in one shape.
fn comparable(saved: &Value, remember_folder: bool) -> Value {
    use lcc_engine::export::ExportOptions;
    let mut v = ExportOptions::from_json(&ExportOptions::known_keys_only(saved)).to_json();
    if let Some(o) = v.as_object_mut() {
        for k in ["texts", "customText", "startNumber", "background", "pluginDestination"] {
            o.remove(k);
        }
        if !remember_folder || saved.get("dir").is_none() {
            o.remove("dir");
        }
        // a preset without a destination leaves the one on screen alone
        if saved.get("destinationMode").is_none() {
            o.remove("destinationMode");
        }
    }
    v
}

/// The popup's settings as params, with the folder.
fn on_screen(f: &ExportForm<'_>) -> Value {
    let mut p = crate::panels::dialogs::export_dialog_params(f.opts, *f.full_size, f.resize, *f.limit_kb);
    *p.field_mut("dir") = json!(f.dir.trim());
    p
}

/// Whether the loaded preset's settings differ from what the popup shows.
fn changed(app: &LccApp, f: &ExportForm<'_>) -> bool {
    let m = &app.ui.settings.export_popup;
    if m.last || m.loaded.is_empty() {
        return false;
    }
    let Ok(saved) = app.session.export_params(&json!({"preset": m.loaded})) else { return false };
    let remember = m.remember_folder;
    let mut now = on_screen(f);
    if !(remember && f.opts.destination_mode == lcc_engine::export::DestinationMode::SpecificFolder)
        && let Some(o) = now.as_object_mut()
    {
        o.remove("dir");
    }
    // a preset without a destination leaves the one on screen alone
    if saved.get("destinationMode").is_none()
        && let Some(o) = now.as_object_mut()
    {
        o.remove("destinationMode");
    }
    comparable(&saved, remember) != comparable(&now, remember)
}

/// Test help: how the loaded preset and the screen differ.
#[cfg(test)]
pub(crate) fn why_changed(app: &mut LccApp) -> (Value, Value) {
    let Some(crate::state::Dialog::Export { opts, full_size, resize, limit_kb, dir, preset_name, .. }) = &mut app.ui.dialog.clone() else {
        return Default::default();
    };
    let f = ExportForm { opts, full_size, resize, preset_name, limit_kb, dir };
    let m = &app.ui.settings.export_popup;
    let saved = app.session.export_params(&json!({"preset": m.loaded})).unwrap_or_default();
    (comparable(&saved, m.remember_folder), comparable(&on_screen(&f), m.remember_folder))
}

/// Loads `params` into the popup. What a preset doesn't hold stays as typed: the couple's names,
/// the start number, the custom text and, without a folder in the preset, where the files go.
fn apply_params(params: &Value, f: &mut ExportForm<'_>) {
    use lcc_engine::export::ExportOptions;
    let mut o = ExportOptions::from_json(params);
    if params.get("destinationMode").is_none() {
        o.destination_mode = f.opts.destination_mode;
    }
    o.texts = f.opts.texts.clone();
    o.custom_text = f.opts.custom_text.clone();
    o.start_number = f.opts.start_number;
    if let Some(d) = params.get("dir").and_then(Value::as_str).filter(|d| !d.trim().is_empty()) {
        *f.dir = d.to_string();
    }
    *f.full_size = o.resize.is_none();
    *f.resize = o.resize.unwrap_or_default();
    *f.limit_kb = o.limit_kb.unwrap_or(0);
    *f.opts = o;
}

/// Loads the export preset `name` into the popup and makes it the loaded one.
pub(crate) fn load_preset(app: &mut LccApp, name: &str, f: &mut ExportForm<'_>) {
    let Ok(params) = app.session.export_params(&json!({"preset": name})) else { return };
    apply_params(&params, f);
    let m = &mut app.ui.settings.export_popup;
    m.loaded = name.to_string();
    m.last = false;
    m.remember_folder = params.get("dir").and_then(Value::as_str).is_some_and(|d| !d.trim().is_empty());
}

/// Loads what was exported last.
fn load_last(app: &mut LccApp, f: &mut ExportForm<'_>) {
    let Some(prev) = app.session.last_export.clone() else { return };
    apply_params(&lcc_engine::export::ExportOptions::known_keys_only(&prev), f);
    let m = &mut app.ui.settings.export_popup;
    m.loaded.clear();
    m.last = true;
}

/// The dialog as it opens: the settings as they were left (also after Cancel or a restart), else
/// the last export's.
pub(crate) fn open_dialog(app: &mut LccApp) -> crate::state::Dialog {
    use lcc_engine::export::{DestinationMode, ExportOptions};
    let prev = app.ui.settings.export_popup.draft.clone().or_else(|| app.session.last_export.clone()).unwrap_or_default();
    let u = |k: &str, d: u64| prev.get(k).and_then(Value::as_u64).unwrap_or(d);
    let dir = prev
        .get("dir")
        .and_then(Value::as_str)
        .filter(|d| !d.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| crate::computer::export_dir(app));
    // stored settings: a depth the format lacks (saved before #1952) opens at the format's own
    let mut opts = ExportOptions::from_json(&ExportOptions::known_keys_only(&prev));
    // never exported: no folder picked for the person, it is asked for when the export starts
    // (Lightroom Classic's "Choose folder later"); not on the web, which has no folders
    if prev.get("destinationMode").is_none() && prev.get("dir").is_none() && !cfg!(target_arch = "wasm32") {
        opts.destination_mode = DestinationMode::ChooseLater;
    }
    // no previous export: 2048 px long edge; a previous full-size export: full size
    let full_size = opts.resize.is_none() && ExportOptions::has_size_param(&prev);
    let resize = opts.resize.unwrap_or_default();
    // the naming box comes back as it was last used
    if let Some(m) = crate::naming_box::remembered(app, "export") {
        if !m.template.is_empty() {
            opts.naming = m.template;
        }
        opts.texts = m.texts;
        opts.start_number = m.start;
    }
    // a preset deleted since is not loaded any more
    let m = &mut app.ui.settings.export_popup;
    let known = app.session.all_export_presets().iter().any(|(p, _)| p.name == m.loaded);
    if !known {
        m.loaded.clear();
    }
    m.ticked.retain(|t| app.session.all_export_presets().iter().any(|(p, _)| p.name == *t));
    let ids = crate::export_module::targets(app).into_iter().map(|id| id.0).collect();
    crate::state::Dialog::Export { opts, full_size, resize, preset_name: String::new(), limit_kb: u("limitKb", 0) as u32, dir, ids }
}

/// Keeps the settings on screen so the popup opens the same way next time.
fn keep_draft(app: &mut LccApp, f: &ExportForm<'_>) {
    let now = on_screen(f);
    let m = &mut app.ui.settings.export_popup;
    if m.draft.as_ref() != Some(&now) {
        m.draft = Some(now);
    }
}

/// A row of the list: whole-width hit area, painted with the look's row.
fn side_row(ui: &mut egui::Ui, id: impl Hash + std::fmt::Debug, row: &Row<'_>, selected: bool, drag: bool) -> (Rect, egui::Response) {
    let style = look::style_of(ui);
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(w, style.grid.list_row), Sense::hover());
    let hit = rect.shrink2(vec2(style.grid.step + style.grid.line, 0.0));
    let resp = ui.interact(hit, ui.id().with(id), if drag { Sense::click_and_drag() } else { Sense::click() });
    look::Draw::of(ui).row(rect, row, look::parts::state_of(&resp, Is { selected, enabled: true }));
    (rect, resp)
}

/// Where the tick square of a row at `depth` sits.
fn tick_rect(ui: &egui::Ui, rect: Rect, depth: u8) -> Rect {
    let g = &look::style_of(ui).grid;
    let x = rect.left() + g.margin + f32::from(depth) * g.gutter + g.tick + g.step;
    Rect::from_min_size(egui::pos2(x - g.step, rect.top()), vec2(g.tick + 2.0 * g.step, rect.height()))
}

/// A name being typed in place of a row.
fn edit_row(ui: &mut egui::Ui, id: &str, text: &mut String, hint: &str) -> Option<bool> {
    let r = crate::text_field::TextField::singleline(id, text).hint(hint).width(f32::INFINITY).select_on_focus(true).show(ui);
    if !r.editing && r.ending.is_none() && ui.memory(|m| m.focused().is_none()) {
        r.response.request_focus();
    }
    match r.ending {
        Some(crate::text_field::Ending::Return) => Some(true),
        Some(_) => Some(false),
        None => None,
    }
}

/// The preset column.
pub(crate) fn sidebar(app: &mut LccApp, ui: &mut egui::Ui, f: &mut ExportForm<'_>, max_h: f32) {
    let t = Tokens::get(ui.ctx());
    let ctx = ui.ctx().clone();
    let mut list = groups(app);
    // ticks and the loaded preset never name one that is gone
    {
        let m = &mut app.ui.settings.export_popup;
        m.ticked.retain(|n| list.iter().any(|g| g.presets.iter().any(|p| p.name == *n)));
    }
    let edit_id = egui::Id::new(EDIT);
    let mut edit: Option<(Edit, String)> = ui.data(|d| d.get_temp(edit_id));
    // My presets is listed once it holds a preset: the first one's name is typed in it
    if matches!(&edit, Some((Edit::NewPreset(into) | Edit::ReplacePreset(into), _)) if into.is_empty())
        && !list.iter().any(|g| !g.builtin && g.name.is_empty())
    {
        list.insert(
            0,
            Group { name: String::new(), label: lcc_engine::cmd::export_groups::MY_PRESETS.to_string(), builtin: false, presets: Vec::new() },
        );
    }
    let delete_id = egui::Id::new(DELETE);
    let mut delete: Option<(bool, String)> = ui.data(|d| d.get_temp(delete_id));
    let mut action: Option<Action> = None;
    let is_changed = changed(app, f);
    let dragging = egui::DragAndDrop::payload::<Drag>(&ctx);

    egui::Frame::NONE.fill(t.inset).stroke(egui::Stroke::new(1.0, t.divider)).corner_radius(4.0).show(ui, |ui| {
        ui.set_width(SIDEBAR_W);
        ui.spacing_mut().item_spacing.y = 0.0;
        egui::ScrollArea::vertical().id_salt("export-sidebar").max_height((max_h - 56.0).max(80.0)).auto_shrink([false, true]).show_following(
            ui,
            |ui| {
                ui.set_width(SIDEBAR_W - 4.0);
                side_row(ui, "heading", &Row { name: crate::i18n::tr("Presets"), strong: true, ..Row::default() }, false, false);
                // Last export
                let have_last = app.session.last_export.is_some();
                let last_on = app.ui.settings.export_popup.last;
                let (_, r) = side_row(ui, "last", &Row { name: crate::i18n::tr("Last export"), quiet: !have_last, ..Row::default() }, last_on, false);
                crate::widgets::register(ui.ctx(), "button:exportLast", r.rect);
                if r.clicked() && have_last {
                    action = Some(Action::LoadLast);
                }
                let user_groups: Vec<&Group> = list.iter().filter(|g| !g.builtin).collect();
                for (gi, g) in list.iter().enumerate() {
                    let key = format!("exportgroup:{}", g.name);
                    let has_current = g.presets.iter().any(|p| p.name == app.ui.settings.export_popup.loaded);
                    let open = app.ui.group_is_open(&key, has_current);
                    let label = if g.name.is_empty() { crate::i18n::tr("My presets").to_string() } else { crate::i18n::tr(&g.label).to_string() };
                    // a group being renamed
                    if let Some((Edit::RenameGroup(old), text)) = edit.as_mut()
                        && *old == g.name
                    {
                        match edit_row(ui, "field:exportGroupRename", text, crate::i18n::tr("Group name")) {
                            Some(true) => action = Some(Action::RenameGroup(old.clone(), text.trim().to_string())),
                            Some(false) => action = Some(Action::CancelEdit),
                            None => {}
                        }
                        continue;
                    }
                    let (rect, r) = side_row(
                        ui,
                        ("group", &g.name),
                        &Row { name: &label, fold: Some(open), ..Row::default() },
                        false,
                        !g.builtin && !g.name.is_empty(),
                    );
                    crate::widgets::register(ui.ctx(), format!("button:exportGroup-{gi}"), r.rect);
                    if r.clicked() {
                        app.ui.group_open.insert(key.clone(), !open);
                    }
                    if !g.builtin && !g.name.is_empty() && r.drag_started() {
                        egui::DragAndDrop::set_payload(ui.ctx(), Drag::Group(g.name.clone()));
                    }
                    drop_target(ui, &r, rect, dragging.as_deref(), DropOn::Group { name: &g.name, builtin: g.builtin }, &user_groups, &mut action);
                    group_menu(&r, g, &mut action);
                    // a group to be deleted asks once
                    if delete.as_ref().is_some_and(|(is_g, n)| *is_g && *n == g.name) {
                        ask_delete(ui, &t, &mut delete, &mut action, true, &g.name);
                    }
                    if !open {
                        continue;
                    }
                    for (pi, p) in g.presets.iter().enumerate() {
                        if let Some((Edit::RenamePreset(old), text)) = edit.as_mut()
                            && *old == p.name
                        {
                            match edit_row(ui, "field:exportPresetRename", text, crate::i18n::tr("Preset name")) {
                                Some(true) => action = Some(Action::RenamePreset(old.clone(), text.trim().to_string())),
                                Some(false) => action = Some(Action::CancelEdit),
                                None => {}
                            }
                            continue;
                        }
                        let loaded = !app.ui.settings.export_popup.last && app.ui.settings.export_popup.loaded == p.name;
                        let ticked = app.ui.settings.export_popup.ticked.contains(&p.name);
                        let name = crate::i18n::builtin_label(&p.name, p.builtin).to_string();
                        let dot = if loaded && is_changed { "●" } else { "" };
                        let row = Row { depth: 1, tick: Some(ticked.then_some(crate::icons::Icon::Check)), name: &name, end: dot, ..Row::default() };
                        let (rect, r) = side_row(ui, ("preset", &p.name), &row, loaded, !p.builtin);
                        crate::widgets::register(
                            ui.ctx(),
                            format!("button:exportPreset-{}-{gi}-{pi}", if p.builtin { "builtin" } else { "user" }),
                            r.rect,
                        );
                        if r.clicked() {
                            let on_tick = r.interact_pointer_pos().is_some_and(|pos| tick_rect(ui, rect, 1).contains(pos));
                            action = Some(if on_tick { Action::Tick(p.name.clone()) } else { Action::Load(p.name.clone()) });
                        }
                        if !p.builtin && r.drag_started() {
                            egui::DragAndDrop::set_payload(ui.ctx(), Drag::Preset(p.name.clone()));
                        }
                        drop_target(
                            ui,
                            &r,
                            rect,
                            dragging.as_deref(),
                            DropOn::Preset {
                                name: &p.name,
                                builtin: p.builtin,
                                group: &g.name,
                                next: g.presets.get(pi + 1).map(|n| n.name.as_str()),
                            },
                            &user_groups,
                            &mut action,
                        );
                        preset_menu(app, &r, p, &g.name, &list, &mut action);
                        if delete.as_ref().is_some_and(|(is_g, n)| !*is_g && *n == p.name) {
                            ask_delete(ui, &t, &mut delete, &mut action, false, &p.name);
                        }
                    }
                    // a preset of that name is there: replace it or not
                    if let Some((Edit::ReplacePreset(into), name)) = edit.as_ref()
                        && *into == g.name
                        && !g.builtin
                    {
                        ask_replace(ui, &t, &mut action, into, name);
                    }
                    // a new preset typed under this group
                    if let Some((Edit::NewPreset(into), text)) = edit.as_mut()
                        && *into == g.name
                        && !g.builtin
                    {
                        match edit_row(ui, "field:exportPresetNew", text, crate::i18n::tr("Preset name")) {
                            Some(true) => action = Some(Action::NewPreset(into.clone(), text.trim().to_string())),
                            Some(false) => action = Some(Action::CancelEdit),
                            None => {}
                        }
                    }
                }
                if let Some((Edit::NewGroup, text)) = edit.as_mut() {
                    match edit_row(ui, "field:exportGroupNew", text, crate::i18n::tr("Group name")) {
                        Some(true) => action = Some(Action::NewGroup(text.trim().to_string())),
                        Some(false) => action = Some(Action::CancelEdit),
                        None => {}
                    }
                }
                // empty space: save, new group, files
                let rest = ui.available_height().max(24.0);
                let r = ui.allocate_response(vec2(ui.available_width(), rest), Sense::click());
                r.context_menu(|ui| {
                    if ui.button(crate::i18n::tr("Save as new preset")).clicked() {
                        action = Some(Action::StartEdit(Edit::NewPreset(String::new())));
                        ui.close();
                    }
                    if ui.button(crate::i18n::tr("New group")).clicked() {
                        action = Some(Action::StartEdit(Edit::NewGroup));
                        ui.close();
                    }
                    ui.separator();
                    if ui.button(crate::i18n::tr("Import presets")).clicked() {
                        action = Some(Action::Import);
                        ui.close();
                    }
                    if ui.button(crate::i18n::tr("Save my presets to a file")).clicked() {
                        action = Some(Action::SaveFile);
                        ui.close();
                    }
                });
            },
        );
        // New Preset, New Group
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let w = (SIDEBAR_W - 6.0) / 2.0 - 4.0;
            if crate::widgets::text_button_wide(ui, "exportNewPreset", crate::i18n::tr("New Preset"), false, w).clicked() {
                action = Some(Action::StartEdit(Edit::NewPreset(String::new())));
            }
            if crate::widgets::text_button_wide(ui, "exportNewGroup", crate::i18n::tr("New Group"), false, w).clicked() {
                action = Some(Action::StartEdit(Edit::NewGroup));
            }
        });
        ui.add_space(4.0);
    });
    // a drag released over nothing ends
    if ctx.input(|i| i.pointer.any_released()) {
        egui::DragAndDrop::clear_payload(&ctx);
    }
    if let Some(a) = action {
        run(app, &ctx, f, a, &mut edit, &mut delete);
    }
    ui.data_mut(|d| {
        match edit {
            Some(v) => {
                d.insert_temp(edit_id, v);
            }
            None => d.remove::<(Edit, String)>(edit_id),
        };
        match delete {
            Some(v) => {
                d.insert_temp(delete_id, v);
            }
            None => d.remove::<(bool, String)>(delete_id),
        };
    });
}

/// What a click or a menu asked for, done after the list is drawn.
enum Action {
    Load(String),
    LoadLast,
    Tick(String),
    StartEdit(Edit),
    CancelEdit,
    RenamePreset(String, String),
    RenameGroup(String, String),
    NewGroup(String),
    NewPreset(String, String),
    ReplacePreset(String, String),
    UpdateWith(String),
    Undo(String),
    Copy(String),
    Move(String, String),
    AskDelete(bool, String),
    Delete(bool, String),
    KeepIt,
    Import,
    SaveFile,
    DropPreset { name: String, group: Option<String>, before: Option<String> },
    DropGroup { name: String, before: Option<String> },
}

fn ask_delete(ui: &mut egui::Ui, t: &Tokens, delete: &mut Option<(bool, String)>, action: &mut Option<Action>, group: bool, name: &str) {
    let _ = delete;
    ui.horizontal(|ui| {
        ui.add_space(14.0);
        let q = if group { crate::i18n::tr_format!("Delete group “{}”?", name) } else { crate::i18n::tr_format!("Delete “{}”?", name) };
        ui.label(egui::RichText::new(q).color(t.caution));
    });
    ui.horizontal(|ui| {
        ui.add_space(14.0);
        if crate::widgets::text_button(ui, "exportDeleteYes", crate::i18n::tr("Delete"), false).clicked() {
            *action = Some(Action::Delete(group, name.to_string()));
        }
        if crate::widgets::text_button(ui, "exportDeleteNo", crate::i18n::tr("Keep"), false).clicked() {
            *action = Some(Action::KeepIt);
        }
    });
}

/// "Replace “name”?" with its two buttons, under the row where the name was typed.
fn ask_replace(ui: &mut egui::Ui, t: &Tokens, action: &mut Option<Action>, group: &str, name: &str) {
    ui.horizontal(|ui| {
        ui.add_space(14.0);
        ui.label(egui::RichText::new(crate::i18n::tr_format!("Replace “{}”?", name)).color(t.caution));
    });
    ui.horizontal(|ui| {
        ui.add_space(14.0);
        if crate::widgets::text_button(ui, "exportReplaceYes", crate::i18n::tr("Replace"), false).clicked() {
            *action = Some(Action::ReplacePreset(group.to_string(), name.to_string()));
        }
        if crate::widgets::text_button(ui, "exportReplaceNo", crate::i18n::tr("Cancel"), false).clicked() {
            *action = Some(Action::CancelEdit);
        }
    });
}

fn group_menu(r: &egui::Response, g: &Group, action: &mut Option<Action>) {
    r.context_menu(|ui| {
        if g.builtin {
            if ui.button(crate::i18n::tr("New group")).clicked() {
                *action = Some(Action::StartEdit(Edit::NewGroup));
                ui.close();
            }
            return;
        }
        if ui.button(crate::i18n::tr("Save new preset here")).clicked() {
            *action = Some(Action::StartEdit(Edit::NewPreset(g.name.clone())));
            ui.close();
        }
        if !g.name.is_empty() && ui.button(crate::i18n::tr("Rename")).clicked() {
            *action = Some(Action::StartEdit(Edit::RenameGroup(g.name.clone())));
            ui.close();
        }
        if ui.button(crate::i18n::tr("New group")).clicked() {
            *action = Some(Action::StartEdit(Edit::NewGroup));
            ui.close();
        }
        if !g.name.is_empty() && ui.button(crate::i18n::tr("Delete group")).clicked() {
            *action = Some(Action::AskDelete(true, g.name.clone()));
            ui.close();
        }
        if ui.button(crate::i18n::tr("Save group to a file")).clicked() {
            *action = Some(Action::SaveFile);
            ui.close();
        }
    });
}

fn preset_menu(app: &LccApp, r: &egui::Response, p: &Entry, group: &str, list: &[Group], action: &mut Option<Action>) {
    let can_undo = app.session.export_presets.iter().any(|_| true)
        && r.ctx.data(|d| d.get_temp::<(String, Value)>(egui::Id::new(UNDO))).is_some_and(|(n, _)| n == p.name);
    r.context_menu(|ui| {
        if p.builtin {
            if ui.button(crate::i18n::tr("Save a copy to my presets")).clicked() {
                *action = Some(Action::Copy(p.name.clone()));
                ui.close();
            }
            if ui.button(crate::i18n::tr("New group")).clicked() {
                *action = Some(Action::StartEdit(Edit::NewGroup));
                ui.close();
            }
            return;
        }
        if ui.button(crate::i18n::tr("Update with current settings")).clicked() {
            *action = Some(Action::UpdateWith(p.name.clone()));
            ui.close();
        }
        if ui.add_enabled(can_undo, egui::Button::new(crate::i18n::tr("Undo update"))).clicked() {
            *action = Some(Action::Undo(p.name.clone()));
            ui.close();
        }
        if ui.button(crate::i18n::tr("Rename")).clicked() {
            *action = Some(Action::StartEdit(Edit::RenamePreset(p.name.clone())));
            ui.close();
        }
        ui.menu_button(crate::i18n::tr("Move to group"), |ui| {
            if !group.is_empty() && ui.button(crate::i18n::tr("My presets")).clicked() {
                *action = Some(Action::Move(p.name.clone(), String::new()));
                ui.close();
            }
            for g in list.iter().filter(|g| !g.builtin && !g.name.is_empty() && g.name != group) {
                if ui.button(&g.label).clicked() {
                    *action = Some(Action::Move(p.name.clone(), g.name.clone()));
                    ui.close();
                }
            }
        });
        if ui.button(crate::i18n::tr("New group")).clicked() {
            *action = Some(Action::StartEdit(Edit::NewGroup));
            ui.close();
        }
        ui.separator();
        if ui.button(crate::i18n::tr("Delete")).clicked() {
            *action = Some(Action::AskDelete(false, p.name.clone()));
            ui.close();
        }
    });
}

enum DropOn<'a> {
    Group { name: &'a str, builtin: bool },
    Preset { name: &'a str, builtin: bool, group: &'a str, next: Option<&'a str> },
}

/// A row as a drop place: the blue line shows where the dragged row lands; a group lands between
/// groups, never inside one.
fn drop_target(
    ui: &egui::Ui,
    r: &egui::Response,
    rect: Rect,
    dragging: Option<&Drag>,
    on: DropOn<'_>,
    user_groups: &[&Group],
    action: &mut Option<Action>,
) {
    let Some(drag) = dragging else { return };
    if !r.contains_pointer() {
        return;
    }
    let upper = ui.input(|i| i.pointer.hover_pos()).is_none_or(|p| p.y < rect.center().y);
    let accent = Tokens::get(ui.ctx()).accent;
    let line = |y: f32| ui.painter().hline(rect.x_range(), y, egui::Stroke::new(2.0, accent));
    let released = ui.input(|i| i.pointer.any_released());
    match (drag, on) {
        (Drag::Preset(p), DropOn::Group { name, builtin: false }) => {
            ui.painter().rect_stroke(rect, 0.0, egui::Stroke::new(1.0, accent), egui::StrokeKind::Inside);
            if released {
                *action = Some(Action::DropPreset { name: p.clone(), group: Some(name.to_string()), before: None });
            }
        }
        (Drag::Preset(p), DropOn::Preset { name, builtin: false, group, next }) if p != name => {
            line(if upper { rect.top() } else { rect.bottom() });
            if released {
                let before = if upper { Some(name.to_string()) } else { next.map(str::to_string) };
                *action = Some(Action::DropPreset { name: p.clone(), group: Some(group.to_string()), before });
            }
        }
        (Drag::Group(g), DropOn::Group { name, builtin }) if g != name => {
            // before this group, or after it (before the next of your own); a built-in group
            // is last, so a drop there puts the group after your own
            let at = user_groups.iter().position(|x| x.name == name);
            let before = match (builtin, upper, at) {
                (false, true, _) => Some(name.to_string()),
                (false, false, Some(i)) => user_groups.get(i + 1).map(|x| x.name.clone()).filter(|n| !n.is_empty()),
                _ => None,
            };
            line(if upper && !builtin { rect.top() } else { rect.bottom() });
            if released {
                *action = Some(Action::DropGroup { name: g.clone(), before });
            }
        }
        _ => {}
    }
}

/// The preset's settings as saved: the popup's own, without what a preset never keeps.
pub(crate) fn preset_params(app: &LccApp, f: &ExportForm<'_>) -> Value {
    let keep_dir = app.ui.settings.export_popup.remember_folder;
    let mut p = crate::panels::dialogs::export_dialog_params(f.opts, *f.full_size, f.resize, *f.limit_kb);
    if keep_dir && f.opts.destination_mode == lcc_engine::export::DestinationMode::SpecificFolder && !f.dir.trim().is_empty() {
        *p.field_mut("dir") = json!(f.dir.trim());
    }
    p
}

fn run(
    app: &mut LccApp,
    ctx: &egui::Context,
    f: &mut ExportForm<'_>,
    a: Action,
    edit: &mut Option<(Edit, String)>,
    delete: &mut Option<(bool, String)>,
) {
    fn go(app: &mut LccApp, ctx: &egui::Context, id: &str, params: Value) -> bool {
        let r = app.run(id, params);
        say(app, ctx, r)
    }
    fn say(app: &mut LccApp, ctx: &egui::Context, r: Result<Value, String>) -> bool {
        match r {
            Ok(_) => true,
            Err(e) => {
                app.toast_error(ctx, e);
                false
            }
        }
    }
    match a {
        Action::Load(name) => load_preset(app, &name, f),
        Action::LoadLast => load_last(app, f),
        Action::Tick(name) => {
            let t = &mut app.ui.settings.export_popup.ticked;
            match t.iter().position(|n| *n == name) {
                Some(i) => {
                    t.remove(i);
                }
                None => t.push(name),
            }
        }
        Action::StartEdit(e) => {
            // the name is typed in its group's list: a folded group opens for it
            if let Edit::NewPreset(into) = &e {
                app.ui.group_open.insert(format!("exportgroup:{into}"), true);
            }
            let text = match &e {
                Edit::RenamePreset(n) | Edit::RenameGroup(n) => n.clone(),
                _ => String::new(),
            };
            *edit = Some((e, text));
        }
        Action::CancelEdit => *edit = None,
        Action::RenamePreset(old, new) => {
            if !new.is_empty() && go(app, ctx, "export.renamePreset", json!({"name": old, "newName": new})) {
                let m = &mut app.ui.settings.export_popup;
                if m.loaded == old {
                    m.loaded = new.clone();
                }
                for t in m.ticked.iter_mut().filter(|t| **t == old) {
                    *t = new.clone();
                }
            }
            *edit = None;
        }
        Action::RenameGroup(old, new) => {
            if !new.is_empty() {
                go(app, ctx, "export.renameGroup", json!({"name": old, "newName": new}));
            }
            *edit = None;
        }
        Action::NewGroup(name) => {
            if !name.is_empty() {
                go(app, ctx, "export.addGroup", json!({"name": name}));
            }
            *edit = None;
        }
        Action::NewPreset(group, name) => {
            // a preset of the user's has that name already: ask before replacing it
            if !name.is_empty() && app.session.export_presets.iter().any(|p| p.name.eq_ignore_ascii_case(&name)) {
                *edit = Some((Edit::ReplacePreset(group), name));
                return;
            }
            // (a refused name, such as a built-in preset's, leaves the field open for another)
            if name.is_empty() || save_new(app, ctx, f, group, name) {
                *edit = None;
            }
        }
        Action::ReplacePreset(group, name) => {
            // (the saved spelling, so the preset keeps its name)
            let saved = app.session.export_presets.iter().find(|p| p.name.eq_ignore_ascii_case(&name)).map(|p| p.name.clone());
            save_new(app, ctx, f, group, saved.unwrap_or(name));
            *edit = None;
        }
        Action::UpdateWith(name) => update_preset(app, ctx, f, &name),
        Action::Undo(name) => {
            let id = egui::Id::new(UNDO);
            if let Some((n, params)) = ctx.data(|d| d.get_temp::<(String, Value)>(id))
                && n == name
                && go(app, ctx, "export.savePreset", json!({"name": name, "params": params}))
            {
                ctx.data_mut(|d| d.remove::<(String, Value)>(id));
            }
        }
        Action::Copy(name) => {
            let Ok(params) = app.session.export_params(&json!({"preset": name})) else { return };
            let mut copy = format!("{name} copy");
            let taken = |c: &str| app.session.all_export_presets().iter().any(|(p, _)| p.name.eq_ignore_ascii_case(c));
            let mut i = 2;
            while taken(&copy) && i < 100 {
                copy = format!("{name} copy {i}");
                i += 1;
            }
            if go(app, ctx, "export.savePreset", json!({"name": copy, "params": params})) {
                app.toast(ctx, crate::i18n::tr_format!("Saved export preset “{}”", copy));
            }
        }
        Action::Move(name, group) => {
            go(app, ctx, "export.movePreset", json!({"name": name, "group": group}));
        }
        Action::AskDelete(group, name) => *delete = Some((group, name)),
        Action::KeepIt => *delete = None,
        Action::Delete(group, name) => {
            *delete = None;
            let r = if group { app.run("export.deleteGroup", json!({"name": name})) } else { app.run("export.deletePreset", json!({"name": name})) };
            if say(app, ctx, r) && !group {
                let m = &mut app.ui.settings.export_popup;
                if m.loaded == name {
                    m.loaded.clear();
                }
                m.ticked.retain(|t| *t != name);
            }
        }
        Action::Import => {
            if let Ok(v) = app.run("file.importPresets", json!({}))
                && let Some(first) = v
                    .field("exportPresets")
                    .as_array()
                    .and_then(|a| a.iter().find(|r| r.field("skipped") != true))
                    .and_then(|r| r.field("name").as_str())
            {
                let first = first.to_string();
                load_preset(app, &first, f);
            }
        }
        Action::SaveFile => {
            go(app, ctx, "file.exportExportPresets", json!({}));
        }
        Action::DropPreset { name, group, before } => {
            let mut p = json!({"name": name});
            if let Some(g) = group {
                *p.field_mut("group") = json!(g);
            }
            if let Some(b) = before {
                *p.field_mut("before") = json!(b);
            }
            go(app, ctx, "export.movePreset", p);
        }
        Action::DropGroup { name, before } => {
            let mut p = json!({"name": name});
            if let Some(b) = before {
                *p.field_mut("before") = json!(b);
            }
            go(app, ctx, "export.moveGroup", p);
        }
    }
}

/// Saves the popup's settings as the preset `name` in `group` and makes it the loaded one; true when it was saved.
fn save_new(app: &mut LccApp, ctx: &egui::Context, f: &ExportForm<'_>, group: String, name: String) -> bool {
    let params = preset_params(app, f);
    match app.run("export.savePreset", json!({"name": name, "params": params, "group": group})) {
        Ok(_) => {
            let m = &mut app.ui.settings.export_popup;
            m.loaded = name;
            m.last = false;
            true
        }
        Err(e) => {
            app.toast_error(ctx, e);
            false
        }
    }
}

/// Saves the popup's settings into the user preset `name`, keeping what it was for Undo update.
pub(crate) fn update_preset(app: &mut LccApp, ctx: &egui::Context, f: &ExportForm<'_>, name: &str) {
    let before = app.session.export_presets.iter().find(|p| p.name == name).map(|p| p.params.clone());
    let params = preset_params(app, f);
    match app.run("export.savePreset", json!({"name": name, "params": params})) {
        Ok(_) => {
            if let Some(b) = before {
                ctx.data_mut(|d| d.insert_temp(egui::Id::new(UNDO), (name.to_string(), b)));
            }
            let m = &mut app.ui.settings.export_popup;
            m.loaded = name.to_string();
            m.last = false;
        }
        Err(e) => app.toast_error(ctx, e),
    }
}

/// The right side's header: the loaded preset, a dot and "Changed", and the button that saves the
/// change into it (a built-in one can't be overwritten, so it reads Save as New Preset).
fn header(app: &mut LccApp, ui: &mut egui::Ui, f: &mut ExportForm<'_>) {
    let t = Tokens::get(ui.ctx());
    let m = app.ui.settings.export_popup.clone();
    let title = if m.last {
        crate::i18n::tr("Last export").to_string()
    } else if m.loaded.is_empty() {
        crate::i18n::tr("Settings").to_string()
    } else {
        crate::i18n::builtin_label(&m.loaded, app.session.all_export_presets().iter().any(|(p, b)| *b && p.name == m.loaded)).to_string()
    };
    let is_changed = changed(app, f);
    let builtin = app.session.all_export_presets().iter().any(|(p, b)| *b && p.name == m.loaded);
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(title).font(t.semibold(14.0)).color(t.text));
        if is_changed {
            ui.label(egui::RichText::new("●").color(t.text));
            ui.label(egui::RichText::new(crate::i18n::tr("Changed")).color(t.text_dim));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let label = if builtin { crate::i18n::tr("Save as New Preset") } else { crate::i18n::tr("Update Preset") };
                let r = crate::widgets::text_button(ui, "exportUpdatePreset", label, false);
                if r.clicked() {
                    if builtin {
                        ui.data_mut(|d| d.insert_temp(egui::Id::new(EDIT), (Edit::NewPreset(String::new()), String::new())));
                    } else {
                        let ctx = ui.ctx().clone();
                        update_preset(app, &ctx, f, &m.loaded);
                    }
                }
            });
        }
    });
}

/// The popup's body: the preset list and, beside it, the settings. In a window too narrow for
/// both the list becomes a Preset drop-down above the settings.
pub(crate) fn body(app: &mut LccApp, ui: &mut egui::Ui, f: ExportForm<'_>, id: egui::Id, max_h: f32) {
    let two_columns = ui.available_width() >= 640.0;
    let ExportForm { opts, full_size, resize, preset_name, limit_kb, dir } = f;
    let left_w = if two_columns { SIDEBAR_W + 4.0 } else { 0.0 };
    let cols = crate::dialog_frame::TwoColumns::begin(ui, id, left_w, 12.0, if two_columns { 320.0 } else { 0.0 }, max_h);
    if two_columns {
        ui.scope_builder(egui::UiBuilder::new().max_rect(cols.left).layout(egui::Layout::top_down(egui::Align::Min)), |ui| {
            let mut f = ExportForm {
                opts: &mut *opts,
                full_size: &mut *full_size,
                resize: &mut *resize,
                preset_name: &mut *preset_name,
                limit_kb: &mut *limit_kb,
                dir: &mut *dir,
            };
            sidebar(app, ui, &mut f, cols.left.height());
        });
    }
    cols.right(ui, |ui| {
        let mut f = ExportForm {
            opts: &mut *opts,
            full_size: &mut *full_size,
            resize: &mut *resize,
            preset_name: &mut *preset_name,
            limit_kb: &mut *limit_kb,
            dir: &mut *dir,
        };
        header(app, ui, &mut f);
        ui.add_space(4.0);
        crate::dialog_frame::form(ui, if two_columns { 150.0 } else { 178.0 }, |ui| {
            crate::panels::dialogs::export_settings(app, ui, f, !two_columns, crate::panels::export_metadata::Place::Dialog);
        });
    });
    // the naming box and the popup open the same way next time
    let persist = ui.memory(|m| m.focused().is_none());
    crate::naming_box::remember(app, "export", &opts.naming, opts.start_number, &opts.texts, "", persist);
    let f = ExportForm { opts, full_size, resize, preset_name, limit_kb, dir };
    keep_draft(app, &f);
}

/// Pressing Export or closing: what the naming box held is written to the library's preferences.
pub(crate) fn finish(app: &mut LccApp, f: &ExportForm<'_>) {
    crate::naming_box::remember(app, "export", &f.opts.naming, f.opts.start_number, &f.opts.texts, "", true);
    keep_draft(app, f);
}

/// The number of photos the export writes and how many exports one press starts.
pub(crate) fn counts(app: &mut LccApp) -> (usize, usize) {
    let photos = crate::export_module::targets(app).len();
    let m = &app.ui.settings.export_popup;
    (photos, m.ticked.len().max(1))
}

/// The confirm button's label: "Export 412", "Export 412 × 2", or "Add to queue" while one runs.
pub(crate) fn confirm_label(app: &mut LccApp) -> String {
    let (n, k) = counts(app);
    if app.export.is_some() || !app.export_queue.is_empty() {
        return crate::i18n::tr("Add to queue").to_string();
    }
    if k > 1 { format!("{} {n} × {k}", crate::i18n::tr("Export")) } else { format!("{} {n}", crate::i18n::tr("Export")) }
}

/// Two lines for the bottom bar: what will be written and where, and the graphics cards.
pub(crate) fn summary(app: &mut LccApp, f: &ExportForm<'_>) -> [String; 2] {
    use lcc_engine::export::{DestinationMode as D, ExportFormat as F};
    let (n, k) = counts(app);
    let files = n * k;
    let kind = match f.opts.format {
        F::Jpeg => "JPEG",
        F::Png => "PNG",
        F::Tiff => "TIFF",
        F::Psd => "PSD",
        F::Webp => "WebP",
        F::Avif => "AVIF",
        F::Jxl => "JPEG XL",
        F::Exr => "EXR",
        F::Dng | F::RenderedDng => "DNG",
        F::Original => crate::i18n::tr("original"),
    };
    let sub = f.opts.subfolder.trim();
    let place = match f.opts.destination_mode {
        D::SpecificFolder if f.dir.trim().is_empty() => crate::i18n::tr("a folder you choose").to_string(),
        D::SpecificFolder if sub.is_empty() => short_path(f.dir.trim()),
        D::SpecificFolder => short_path(&format!("{}/{sub}", f.dir.trim_end_matches(['/', '\\']))),
        D::ChooseLater => crate::i18n::tr("a folder you choose").to_string(),
        D::SameAsOriginal if sub.is_empty() => crate::i18n::tr("the folder of each original").to_string(),
        D::SameAsOriginal => crate::i18n::tr_format!("“{}” next to the originals", sub),
    };
    let first = crate::i18n::tr_format!("{files} × {kind} into {place}", files = files, kind = kind, place = place);
    // the card list exists on native builds only; the web build has the one browser GPU
    #[cfg(not(target_arch = "wasm32"))]
    let two = crate::computer::cards(app).iter().filter(|e| e.usable).count() >= 2;
    #[cfg(target_arch = "wasm32")]
    let two = false;
    let st = &app.ui.settings;
    let cards = if two && !st.export_cpu_only && st.export_cards == lcc_engine::export::ExportCards::Both {
        crate::i18n::tr("Using both graphics cards").to_string()
    } else {
        String::new()
    };
    [first, cards]
}

/// `W:\Weddings\2026\Smith-Jones\Final` as `W:\…\Smith-Jones\Final`.
fn short_path(p: &str) -> String {
    let parts: Vec<&str> = p.split(['/', '\\']).filter(|s| !s.is_empty()).collect();
    if parts.len() <= 4 {
        return p.to_string();
    }
    let sep = if p.contains('\\') { '\\' } else { '/' };
    let head = parts.first().copied().unwrap_or_default();
    let tail = parts.get(parts.len().saturating_sub(2)..).unwrap_or_default().join(&sep.to_string());
    format!("{head}{sep}…{sep}{tail}")
}

/// Starts the export: what is on screen, or each ticked preset. Another export already running: the
/// runs wait in the queue. The photos are fixed now, so the selection can change meanwhile.
pub(crate) fn start(app: &mut LccApp, f: &ExportForm<'_>) -> Result<Value, String> {
    let ids: Vec<u64> = crate::export_module::targets(app).iter().map(|i| i.0).collect();
    if ids.is_empty() {
        return Err("no photo selected".into());
    }
    // a name typed in the preset name field of the full-window screen is saved by Export too
    if !f.preset_name.trim().is_empty() {
        let name = f.preset_name.trim().to_string();
        let saved = app.run("export.savePreset", json!({"name": name, "params": preset_params(app, f)}));
        if let Some(ctx) = app.tasks.repaint.clone() {
            match saved {
                Ok(_) => app.toast(&ctx, crate::i18n::tr_format!("Saved export preset “{}”", name)),
                Err(e) => app.toast_error(&ctx, e),
            }
        }
    }
    let m = app.ui.settings.export_popup.clone();
    let mut runs: Vec<Value> = Vec::new();
    let here = |ids: &[u64]| {
        let mut p = crate::panels::dialogs::export_dialog_params(f.opts, *f.full_size, f.resize, *f.limit_kb);
        if f.opts.destination_mode != lcc_engine::export::DestinationMode::ChooseLater {
            *p.field_mut("dir") = json!(f.dir);
        }
        *p.field_mut("ids") = json!(ids);
        p
    };
    let ticked: Vec<String> = m.ticked.iter().filter(|n| app.session.all_export_presets().iter().any(|(p, _)| p.name == **n)).cloned().collect();
    if ticked.is_empty() || (ticked.len() == 1 && ticked.first() == Some(&m.loaded) && !m.last) {
        runs.push(here(&ids));
    } else {
        for name in &ticked {
            if *name == m.loaded && !m.last {
                runs.push(here(&ids));
                continue;
            }
            // a saved preset runs as saved; the couple's names, the start number and, when the
            // preset names no folder, where the files go come from the popup
            let Ok(saved) = app.session.export_params(&json!({"preset": name})) else { continue };
            let mut p = json!({"preset": name, "ids": ids});
            let template = saved.get("naming").and_then(Value::as_str).unwrap_or(&f.opts.naming).to_string();
            let labels = lcc_engine::rename::text_labels(&template);
            let texts: serde_json::Map<String, Value> =
                f.opts.texts.iter().filter(|(k, _)| labels.contains(k)).map(|(k, v)| (k.clone(), json!(v))).collect();
            if !texts.is_empty() {
                *p.field_mut("texts") = Value::Object(texts);
            }
            *p.field_mut("startNumber") = json!(f.opts.start_number);
            if template.contains("{custom}") {
                *p.field_mut("customText") = json!(f.opts.custom_text);
            }
            // a preset with its own folder and no destination means that folder (the engine's
            // default); one that names neither follows the popup: where it says the files go (next to
            // the originals, a folder, or asked for)
            if saved.get("destinationMode").is_none() {
                if saved.get("dir").and_then(Value::as_str).is_some_and(|d| !d.is_empty()) {
                    *p.field_mut("destinationMode") = json!("specificFolder");
                } else {
                    let here = crate::panels::dialogs::export_dialog_params(f.opts, *f.full_size, f.resize, *f.limit_kb);
                    if let Some(mode) = here.get("destinationMode") {
                        *p.field_mut("destinationMode") = mode.clone();
                    }
                    if f.opts.destination_mode == lcc_engine::export::DestinationMode::SpecificFolder {
                        *p.field_mut("dir") = json!(f.dir);
                    }
                }
            }
            runs.push(p);
        }
    }
    if runs.is_empty() {
        runs.push(here(&ids));
    }
    for r in &mut runs {
        r["background"] = json!(true);
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(d) = crate::panels::plugins::chosen_destination() {
        for r in &mut runs {
            r["pluginDestination"] = d.clone();
        }
    }
    // the export task queues a run itself while another is going, in this order
    let n = runs.len();
    let mut last = Err("nothing to export".to_string());
    for p in runs {
        last = app.run("app.export", p);
        if last.is_err() {
            break;
        }
    }
    last.map(|v| if n > 1 { json!({"queued": n}) } else { v })
}
