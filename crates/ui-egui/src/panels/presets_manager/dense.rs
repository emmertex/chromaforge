//! The Presets Manager in the new look: the groups in a list at the left, the presets of the chosen
//! group at the right. A preset has its star, its name, an At Import tick, and its keys (Rename, Group,
//! Hide, Delete) when the pointer is over it; Rename edits the name in the row and Delete asks in the
//! row. A group can be dragged above or below another to reorder; it never goes inside one. Presets
//! dragged onto a group move into it. The same commands and widget ids as the list of the Classic
//! layout, where the groups fold and the presets hang under them.

use crate::widgets::FollowFocus as _;
use egui::{Align, Rect, RichText, Sense, Ui, UiBuilder, pos2, vec2};
use serde_json::{Value, json};

use super::{KEY, Row, State, members, ordered_groups, place_group, rows, state_id, toolbar_files, toolbar_groups};
use crate::LccApp;
use crate::i18n::{tr, tr_format};
use crate::icons::{Icon, paint};
use crate::look::{self, Draw, Is, Style};
use crate::panels::manager_table::{self as table, Dragged, GroupAction, GroupHead};
use crate::theme::Tokens;
use crate::widgets::register;

/// Where the At Import column sits across the presets' pane (a share of its width).
const AT_IMPORT_AT: f32 = 0.52;
/// The width of one key of a row.
const KEY_W: f32 = 20.0;

/// A plain icon in a row (no key face): lit while the pointer is over it. Addressable as `icon:{id}`.
pub(crate) fn plain_icon(ui: &mut Ui, rect: Rect, id: &str, icon: Icon, lit: bool, enabled: bool, tip: &str) -> egui::Response {
    let resp = ui.interact(rect, ui.id().with(id), if enabled { Sense::click() } else { Sense::hover() });
    register(ui.ctx(), format!("icon:{id}"), rect);
    let s = look::style_of(ui);
    let color = if !enabled {
        s.ink_off
    } else if resp.hovered() || lit {
        s.ink
    } else {
        s.icon
    };
    paint(ui.painter(), Rect::from_center_size(rect.center(), vec2(s.grid.icon, s.grid.icon)), icon, color);
    resp.on_hover_text(tr(tip))
}

/// The dialog's body in the new look.
pub(super) fn body(app: &mut LccApp, ui: &mut Ui, query: &mut String, confirm: &mut Option<String>, rename: &mut Option<(String, String)>) {
    let t = Tokens::get(ui.ctx());
    let s = look::style_of(ui);
    let mut st: State = ui.ctx().data(|m| m.get_temp(state_id())).unwrap_or_default();
    let mut actions: Vec<(&'static str, Value)> = Vec::new();
    let mut place: Option<(String, String, bool)> = None;
    // the search, and what the lists do
    ui.horizontal(|ui| {
        let room = ui.available_width();
        crate::text_field::TextField::singleline("field:presetsManagerSearch", query)
            .hint(tr("Search by name or group"))
            .width(220.0_f32.min(room).max(60.0))
            .show(ui);
        ui.add(
            egui::Label::new(
                RichText::new(tr("Drag groups and presets into your own order. At Import presets come first when you import."))
                    .font(t.font(s.text.body))
                    .color(s.ink_dim),
            )
            .truncate(),
        );
    });
    let needle = query.trim().to_lowercase();
    let confirm_group = confirm.as_deref().and_then(|c| c.strip_prefix("group:")).map(str::to_string);
    let list = rows(ui, app, &needle, confirm_group.as_deref(), true);
    let all_groups: Vec<String> = {
        let mut g: Vec<String> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for p in app.session.presets.iter() {
            if seen.insert(p.group.as_str()) {
                g.push(p.group.clone());
            }
        }
        for f in &app.session.preset_folders {
            if seen.insert(f.as_str()) {
                g.push(f.clone());
            }
        }
        g
    };
    // the group at the right: the chosen one while it is listed, else the first
    let listed: Vec<&str> = list.iter().filter_map(|r| if let Row::Group { name, .. } = r { Some(name.as_str()) } else { None }).collect();
    if st.group.as_deref().is_none_or(|g| !listed.contains(&g)) {
        st.group = listed.first().map(|g| g.to_string());
    }
    let chosen = st.group.clone().unwrap_or_default();
    let left: Vec<&Row> = list.iter().filter(|r| !matches!(r, Row::Preset { .. })).collect();
    let right: Vec<&Row> =
        list.iter().filter(|r| matches!(r, Row::Preset { ix, .. } if app.session.presets.get(*ix).is_some_and(|p| p.group == chosen))).collect();
    // the room: the rest of the window less the footer (measured last frame) and the keys under the lists
    let footer = ui.ctx().data(|d| d.get_temp::<f32>(egui::Id::new(super::WINDOW).with("dialog-footer"))).unwrap_or(48.0).clamp(0.0, 200.0);
    let spacing = ui.spacing().item_spacing.y;
    // (as measured last frame: they take more rows where the window has no room for all of them in one)
    let keys_id = egui::Id::new(super::WINDOW).with("keys-height");
    let keys_h = ui.ctx().data(|d| d.get_temp::<f32>(keys_id)).unwrap_or(s.grid.footer_key) + 2.0 * spacing;
    let room = ui.max_rect().bottom() - ui.cursor().top() - footer - keys_h - 2.0 * spacing;
    crate::dialog_frame::note_body_room(ui.ctx(), egui::Id::new(super::WINDOW), room, super::LIST_MIN_H);
    let height = room.max(super::LIST_MIN_H);
    let (area, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let gap = 8.0;
    // the keys under the lists are all of one size: as wide as the longest name
    let key_w = {
        let d = Draw::of(ui);
        ["New Group…", "Restore Built-ins", "Import…", "Import Folder…", "Export User Presets…", "Export for Lightroom…"]
            .iter()
            .map(|n| d.key_w(tr(n)))
            .fold(0.0_f32, f32::max)
            .ceil()
    };
    // (room for two keys beside each other first: long names at large text need more than the usual 330 points)
    let keys_w = 2.0 * key_w + ui.spacing().item_spacing.x + 4.0;
    let left_w = (area.width() * 0.3).min(330.0).max(keys_w).min(area.width() * 0.5);
    let left_rect = Rect::from_min_size(area.min, vec2(left_w, area.height()));
    let right_rect = Rect::from_min_max(pos2(left_rect.right() + gap, area.top()), area.max);
    let d = Draw::of(ui);
    d.tray(left_rect);
    d.tray(right_rect);
    let name_x = 24.0;
    let head_h = s.grid.list_row + 2.0;
    // the heads of the lists
    let heads = [(left_rect, tr("Groups").to_string()), (right_rect, crate::i18n::builtin_label(&chosen, false).to_string())];
    for (r, title) in &heads {
        let room = Rect::from_min_max(pos2(r.left() + name_x, r.top() + 2.0), pos2(r.right() - 8.0, r.top() + head_h));
        if d.text(room, Align::Min, room.center().y, d.strong(), title).elided {
            ui.interact(room, ui.id().with(("list-head", title)), Sense::hover()).on_hover_text(title);
        }
    }
    let at_x = right_rect.left() + right_rect.width() * AT_IMPORT_AT;
    {
        let room = Rect::from_center_size(pos2(at_x, right_rect.top() + 2.0 + (head_h - 2.0) / 2.0), vec2(70.0, head_h));
        if d.text(room, Align::Center, room.center().y, d.strong(), tr("At Import")).elided {
            ui.interact(room, ui.id().with("at-import-head"), Sense::hover()).on_hover_text(tr("At Import"));
        }
    }
    // the groups
    let row_h = s.grid.list_row;
    let confirm_h = table::confirm_h(ui.ctx());
    let left_list = Rect::from_min_max(pos2(left_rect.left() + 2.0, left_rect.top() + head_h), left_rect.max - vec2(2.0, 2.0));
    let heights: Vec<f32> = left.iter().map(|r| if matches!(r, Row::Confirm(_)) { confirm_h } else { row_h }).collect();
    let mut picked: Option<String> = None;
    ui.scope_builder(UiBuilder::new().max_rect(left_list).id_salt("presetsManagerLeft"), |ui| {
        table::virtual_list(ui, "presetsManagerGroups", &heights, left_list.height(), |ui, i| {
            let Some(row) = left.get(i) else { return };
            match row {
                Row::Group { name, count, open: _, builtin, all_hidden } => {
                    let head = GroupHead {
                        key: KEY,
                        name,
                        shown: crate::i18n::builtin_label(name, *builtin).to_string(),
                        count: *count,
                        open: true,
                        all_hidden: *all_hidden,
                        deletable: !*builtin,
                        renamable: true,
                        paths: true,
                    };
                    let mut renaming = rename.as_ref().and_then(|(k, text)| k.strip_prefix("group:").map(|g| (g.to_string(), text.clone())));
                    let was = renaming.clone();
                    let depth = name.matches('/').count();
                    let (act, clicked) = group_row(ui, s, &t, &head, depth, *name == chosen, &mut renaming);
                    if renaming != was {
                        *rename = renaming.map(|(g, text)| (format!("group:{g}"), text));
                    }
                    if clicked {
                        picked = Some(name.clone());
                    }
                    match act {
                        Some(GroupAction::Hide(h)) => actions.push(("preset.hideGroup", json!({"group": name, "hidden": h, "own": true}))),
                        Some(GroupAction::Rename(n)) => actions.push(("preset.renameGroup", json!({"group": name, "path": n}))),
                        Some(GroupAction::Delete) => {
                            *confirm = Some(format!("group:{name}"));
                            st.move_to = None;
                        }
                        Some(GroupAction::DropItems(ids)) => {
                            actions.extend(ids.into_iter().map(|id| ("preset.move", json!({"id": id, "group": name}))));
                        }
                        Some(GroupAction::PlaceGroup { group, after }) => place = Some((group, name.clone(), after)),
                        Some(GroupAction::Fold(_) | GroupAction::DropGroup(_)) | None => {}
                    }
                }
                Row::Confirm(g) => {
                    let ids: Vec<String> = members(app, g).map(|p| p.id.clone()).collect();
                    let others: Vec<String> = all_groups.iter().filter(|o| *o != g && !o.starts_with(&format!("{g}/"))).cloned().collect();
                    match super::confirm_group_delete(ui, &t, g, ids.len(), &others, &mut st.move_to) {
                        Some(Some(to)) => {
                            actions.extend(ids.iter().map(|id| ("preset.move", json!({"id": id, "group": to}))));
                            actions.push(("preset.deleteGroup", json!({"group": g})));
                            *confirm = None;
                        }
                        Some(None) => {
                            actions.push(("preset.deleteGroup", json!({"group": g})));
                            *confirm = None;
                        }
                        None => {}
                    }
                    if ui.ctx().data(|d| d.get_temp::<bool>(egui::Id::new("presetsManagerCancelGroup"))).unwrap_or(false) {
                        ui.ctx().data_mut(|d| d.remove::<bool>(egui::Id::new("presetsManagerCancelGroup")));
                        *confirm = None;
                    }
                }
                Row::Preset { .. } => {}
            }
        });
    });
    if let Some(g) = picked {
        st.group = Some(g);
        st.selected.clear();
    }
    // the presets of the chosen group
    let right_list = Rect::from_min_max(pos2(right_rect.left() + 2.0, right_rect.top() + head_h), right_rect.max - vec2(2.0, 2.0));
    let order: Vec<String> =
        right.iter().filter_map(|r| if let Row::Preset { ix, .. } = r { app.session.presets.get(*ix).map(|p| p.id.clone()) } else { None }).collect();
    let heights = vec![row_h; right.len()];
    ui.scope_builder(UiBuilder::new().max_rect(right_list).id_salt("presetsManagerRight"), |ui| {
        table::virtual_list(ui, "presetsManagerList", &heights, right_list.height(), |ui, i| {
            let Some(&&Row::Preset { ix, n: _, hidden, at_import }) = right.get(i) else { return };
            preset_row(app, ui, s, &t, &mut st, (ix, i, hidden, at_import), at_x, &order, &all_groups, confirm, rename, &mut actions);
        });
    });
    if right.is_empty() {
        let room = Rect::from_min_max(pos2(right_list.left() + name_x, right_list.top() + 4.0), right_list.right_bottom());
        let text = if needle.is_empty() { tr("Drag presets here from another group.") } else { tr("Presets matching your search appear here.") };
        let d = Draw::of(ui);
        d.text(room, Align::Min, room.top() + s.grid.list_row / 2.0, d.dim(), text);
    }
    // the keys under the lists: groups at the left, files at the right
    let t2 = t;
    let keys = vec2(key_w, s.grid.footer_key);
    let keys_top = ui.cursor().top();
    let files_w = 4.0 * key_w + 3.0 * ui.spacing().item_spacing.x;
    if left_w + gap + files_w > area.width() {
        // (no room for them all in a row: each as wide as its own words, in as many rows as it takes)
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().interact_size = vec2(0.0, keys.y);
            toolbar_groups(app, ui, &t2, confirm, rename, &mut actions);
            toolbar_files(app, ui, &mut actions);
        });
    } else {
        ui.horizontal(|ui| {
            ui.spacing_mut().interact_size = keys;
            ui.spacing_mut().button_padding.x = 4.0;
            let w = left_w;
            ui.allocate_ui_with_layout(vec2(w, s.grid.footer_key), egui::Layout::left_to_right(Align::Center), |ui| {
                toolbar_groups(app, ui, &t2, confirm, rename, &mut actions);
            });
            ui.add_space(gap - ui.spacing().item_spacing.x);
            ui.allocate_ui_with_layout(vec2(ui.available_width(), s.grid.footer_key), egui::Layout::left_to_right(Align::Center), |ui| {
                toolbar_files(app, ui, &mut actions);
            });
        });
    }
    let keys_h = (ui.min_rect().bottom() - keys_top).max(s.grid.footer_key);
    if ui.ctx().data(|d| d.get_temp::<f32>(keys_id)).is_none_or(|h| (h - keys_h).abs() > 0.5) {
        ui.ctx().data_mut(|d| d.insert_temp(keys_id, keys_h));
        ui.ctx().request_discard("the manager's keys measured");
    }
    let group_drag = matches!(table::dragged(ui.ctx(), KEY), Some(Dragged::Group(_)));
    ui.ctx().data_mut(|d| {
        if group_drag {
            d.insert_temp(egui::Id::new("managerDragMaxX"), left_rect.right());
        } else {
            d.remove::<f32>(egui::Id::new("managerDragMaxX"));
        }
    });
    ui.ctx().data_mut(|d| d.insert_temp(egui::Id::new("presetsManagerDrawn"), (0usize, right.len())));
    let presets = &app.session.presets;
    table::drag_tick(ui.ctx(), &t, KEY, |dr| match dr {
        Dragged::Items(ids) if ids.len() == 1 => ids
            .first()
            .and_then(|id| presets.iter().find(|p| &p.id == id))
            .map(|p| crate::i18n::builtin_label(&p.name, p.builtin).to_string())
            .unwrap_or_default(),
        Dragged::Items(ids) => tr_format!("{n} presets", n = ids.len()),
        Dragged::Group(g) => crate::i18n::builtin_label(crate::preset_order::leaf(g), false).to_string(),
    });
    ui.ctx().data_mut(|m| m.insert_temp(state_id(), st));
    if let Some((moved, onto, after)) = place {
        match place_group(app, &moved, &onto, after) {
            Ok(Some(msg)) => app.toast(ui.ctx(), msg),
            Ok(None) => {}
            Err(e) => app.toast_error(ui.ctx(), e),
        }
    }
    for (cmd, p) in actions {
        if matches!(cmd, "preset.delete" | "preset.restoreBuiltins") {
            *confirm = None;
        }
        match app.run(cmd, p) {
            Ok(r) if cmd == "preset.restoreBuiltins" => {
                let n = r.get("restored").and_then(Value::as_u64).unwrap_or(0);
                app.toast(ui.ctx(), tr_format!("Built-in presets restored ({n} changes undone)", n = n));
            }
            Ok(_) => {}
            Err(e) => {
                app.toast_error(ui.ctx(), e);
                break;
            }
        }
    }
}

/// A group's row in the list: folder, name, count; its keys (Rename, Hide, Delete) while the pointer is
/// over it or it is the chosen one. A click chooses it, a double-click on its name renames it, a drag
/// moves it: the blue line shows where it would go. `(what it asked for, clicked)`.
fn group_row(
    ui: &mut Ui,
    s: &Style,
    t: &Tokens,
    h: &GroupHead,
    depth: usize,
    chosen: bool,
    renaming: &mut Option<(String, String)>,
) -> (Option<GroupAction>, bool) {
    let mut out = None;
    let (rect, resp, id) = table::row(ui, s.grid.list_row, (h.key, "group", h.name));
    register(ui.ctx(), format!("{}Group:{}", h.key, h.name), rect);
    let hovered = resp.contains_pointer();
    if chosen {
        ui.painter().rect_filled(rect, 2.0, s.row[2]);
    } else if hovered {
        ui.painter().rect_filled(rect, 2.0, s.row[0]);
    }
    let renaming_this = renaming.as_ref().is_some_and(|(rg, _)| rg == h.name);
    if resp.drag_started() && renaming.is_none() {
        table::drag_start(ui.ctx(), h.key, Dragged::Group(h.name.to_string()));
    }
    if matches!(table::dragged(ui.ctx(), h.key), Some(Dragged::Group(_))) {
        if let Some((Dragged::Group(g), true, after)) = table::place_target(ui, t, h.key, rect)
            && g != h.name
        {
            out = Some(GroupAction::PlaceGroup { group: g, after });
        }
    } else if let Some((Dragged::Items(ids), true)) = table::drop_target(ui, t, h.key, rect) {
        out = Some(GroupAction::DropItems(ids));
    }
    let cy = rect.center().y;
    let x0 = rect.left() + 4.0 + depth as f32 * 10.0;
    paint(
        ui.painter(),
        Rect::from_center_size(pos2(x0 + 8.0, cy), vec2(s.grid.icon, s.grid.icon)),
        Icon::Folder,
        if h.all_hidden { s.ink_off } else { s.icon },
    );
    let keys_w = if hovered || chosen { 3.0 * KEY_W } else { KEY_W };
    let keys = Rect::from_min_max(pos2(rect.right() - keys_w - 4.0, rect.top()), pos2(rect.right() - 4.0, rect.bottom()));
    let count = crate::panels::grid::group_digits(h.count);
    let count_g = ui.painter().layout_no_wrap(count.clone(), t.font(s.text.body), s.ink_dim);
    let count_w = count_g.size().x;
    let name_rect = Rect::from_min_max(pos2(x0 + 24.0, rect.top()), pos2((keys.left() - count_w - 8.0).max(x0 + 30.0), rect.bottom()));
    let rename_text = h.name;
    if let Some((rg, text)) = renaming.as_mut().filter(|(rg, _)| rg == h.name) {
        let mut done: Option<Option<String>> = None;
        ui.scope_builder(UiBuilder::new().id_salt((id, "name")).max_rect(name_rect).layout(egui::Layout::left_to_right(Align::Center)), |ui| {
            let r = crate::text_field::TextField::singleline(&format!("field:{}GroupRename:{rg}", h.key), text)
                .width(name_rect.width().clamp(40.0, 520.0))
                .select_on_focus(true)
                .show(ui);
            if !r.editing && r.ending.is_none() {
                r.response.request_focus();
            }
            if r.committed() {
                done = Some(Some(text.trim().to_string()).filter(|n| !n.is_empty() && n != rename_text));
            } else if r.cancelled() {
                done = Some(None);
            }
        });
        if let Some(name) = done {
            *renaming = None;
            if let Some(n) = name {
                out = Some(GroupAction::Rename(n));
            }
        }
    } else {
        let color = if h.all_hidden { s.ink_off } else { s.ink };
        table::text_in(ui, name_rect, &h.shown, t.font(s.text.body), color);
        register(ui.ctx(), format!("{}GroupHead:{}", h.key, h.name), name_rect);
        ui.painter().galley(pos2(keys.left() - count_w - 4.0, cy - count_g.size().y / 2.0), count_g, s.ink_dim);
    }
    // a double-click on the name renames; a click chooses
    let clicked_name = resp.double_clicked() && name_rect.contains(resp.interact_pointer_pos().unwrap_or_default());
    if h.renamable && clicked_name && !renaming_this {
        *renaming = Some((h.name.to_string(), h.name.to_string()));
    }
    let mut keys_ui = |ui: &mut Ui| {
        let k = |i: usize| Rect::from_min_size(pos2(keys.left() + i as f32 * KEY_W, rect.top()), vec2(KEY_W, rect.height()));
        if hovered || chosen {
            if plain_icon(ui, k(0), &format!("{}GroupRename:{}", h.key, h.name), Icon::Pencil, false, h.renamable, "Rename Group").clicked() {
                *renaming = Some((h.name.to_string(), h.name.to_string()));
            }
            let (icon, tip) = if h.all_hidden {
                (Icon::EyeOff, lcc_brand::msgid("Show the group in the Presets panel"))
            } else {
                (Icon::Eye, lcc_brand::msgid("Hide the group from the Presets panel"))
            };
            if plain_icon(ui, k(1), &format!("{}GroupHide:{}", h.key, h.name), icon, h.all_hidden, h.count > 0, tip).clicked() {
                out = Some(GroupAction::Hide(!h.all_hidden));
            }
            let tip = if h.deletable { "Delete Group" } else { lcc_brand::msgid("Groups with built-in presets can be hidden, not deleted") };
            if plain_icon(ui, k(2), &format!("{}GroupDelete:{}", h.key, h.name), Icon::Trash, false, h.deletable, tip).clicked() {
                out = Some(GroupAction::Delete);
            }
        } else if h.all_hidden {
            // a hidden group shows its eye at rest
            let r = Rect::from_min_size(pos2(keys.left(), rect.top()), vec2(KEY_W, rect.height()));
            paint(ui.painter(), Rect::from_center_size(r.center(), vec2(s.grid.icon, s.grid.icon)), Icon::EyeOff, s.ink_off);
        }
    };
    keys_ui(ui);
    let clicked = resp.clicked() && !renaming_this && !clicked_name;
    (out, clicked)
}

/// A preset's row: star, name, the At Import tick, and its keys on hover. `(its place in the presets, its
/// place in the list, hidden, at import)`.
#[allow(clippy::too_many_arguments)]
fn preset_row(
    app: &LccApp,
    ui: &mut Ui,
    s: &Style,
    t: &Tokens,
    st: &mut State,
    (ix, n, hidden, at_import): (usize, usize, bool, bool),
    at_x: f32,
    order: &[String],
    groups: &[String],
    confirm: &mut Option<String>,
    rename: &mut Option<(String, String)>,
    actions: &mut Vec<(&'static str, Value)>,
) {
    let Some(p) = app.session.presets.get(ix) else { return };
    let (id, builtin) = (p.id.clone(), p.builtin);
    let name = crate::i18n::builtin_label(&p.name, builtin).to_string();
    let row_key = format!("preset:{id}");
    let h = s.grid.list_row;
    // asking before a delete takes the row
    if confirm.as_deref() == Some(row_key.as_str()) {
        match confirm_row(ui, s, t, &format!("presetsManager:{id}"), &tr_format!("Delete “{name}”?", name = name)) {
            Some(true) => actions.push(("preset.delete", json!({"id": id}))),
            Some(false) => *confirm = None,
            None => {}
        }
        return;
    }
    let (rect, resp, rid) = table::row(ui, h, ("preset", &id));
    let hovered = resp.contains_pointer();
    let selected = st.selected.contains(&id);
    if selected {
        ui.painter().rect_filled(rect, 2.0, s.row[2]);
    } else if hovered {
        ui.painter().rect_filled(rect, 2.0, s.row[0]);
    } else if n % 2 == 1 {
        ui.painter().rect_filled(rect, 0.0, s.row[0].gamma_multiply(0.4));
    }
    let renaming = rename.as_ref().is_some_and(|(k, _)| *k == row_key);
    if resp.double_clicked() && !renaming {
        *rename = Some((row_key.clone(), name.clone()));
    } else if resp.clicked() {
        let m = ui.input(|i| i.modifiers);
        table::select_click(&mut st.selected, &mut st.anchor, &id, order, m);
    }
    if resp.drag_started() && !renaming {
        let ids = if selected { st.selected.clone() } else { vec![id.clone()] };
        table::drag_start(ui.ctx(), KEY, Dragged::Items(ids));
    }
    let cy = rect.center().y;
    // the star
    let star = Rect::from_center_size(pos2(rect.left() + 12.0, cy), vec2(KEY_W, h));
    if plain_icon(ui, star, &format!("presetsManagerStar:{id}"), if p.favorite { Icon::StarFilled } else { Icon::Star }, p.favorite, true, "Favorite")
        .clicked()
    {
        actions.push(("preset.favorite", json!({"id": id, "favorite": !p.favorite})));
    }
    // the keys, on hover; a hidden preset shows its crossed eye at rest
    let show_keys = hovered || selected;
    let keys_w = if show_keys { 4.0 * KEY_W } else { KEY_W };
    let keys = Rect::from_min_max(pos2(rect.right() - keys_w - 4.0, rect.top()), pos2(rect.right() - 4.0, rect.bottom()));
    let name_rect = Rect::from_min_max(pos2(rect.left() + 24.0, rect.top()), pos2((at_x - 40.0).max(rect.left() + 60.0), rect.bottom()));
    if renaming {
        let mut done = None;
        if let Some((_, text)) = rename.as_mut() {
            ui.scope_builder(UiBuilder::new().id_salt((rid, "name")).max_rect(name_rect).layout(egui::Layout::left_to_right(Align::Center)), |ui| {
                let r = crate::text_field::TextField::singleline(&format!("field:presetsManagerName:{id}"), text)
                    .width(name_rect.width().clamp(40.0, 380.0))
                    .select_on_focus(true)
                    .show(ui);
                if !r.editing && r.ending.is_none() {
                    r.response.request_focus();
                }
                if r.committed() {
                    done = Some(Some(text.trim().to_string()));
                } else if r.cancelled() {
                    done = Some(None);
                }
            });
        }
        if let Some(nm) = done {
            *rename = None;
            if let Some(nm) = nm.filter(|nm| !nm.is_empty() && *nm != name) {
                actions.push(("preset.rename", json!({"id": id, "name": nm})));
            }
        }
    } else {
        table::text_in(ui, name_rect, &name, t.font(s.text.body), if hidden { s.ink_off } else { s.ink });
        register(ui.ctx(), format!("presetsManagerRow:{id}"), name_rect);
    }
    // At Import: a tick box
    let square = Rect::from_center_size(pos2(at_x, cy), vec2(s.grid.tick, s.grid.tick));
    let hit = Rect::from_center_size(square.center(), vec2(KEY_W, h));
    let tip = if at_import { lcc_brand::msgid("Take out of At Import") } else { lcc_brand::msgid("At Import: shown first when importing") };
    let r = ui.interact(hit, ui.id().with(("atImport", &id)), Sense::click());
    register(ui.ctx(), format!("icon:presetsManagerAtImport:{id}"), hit);
    let state = look::parts::state_of(&r, Is { selected: at_import, enabled: true });
    Draw::of(ui).tick_box(square, at_import.then_some(Icon::Check), state);
    if r.on_hover_text(tr(tip)).clicked() {
        actions.push(("preset.forImport", json!({"id": id, "on": !at_import})));
    }
    // what the badge column said before: built-in
    if builtin && !show_keys {
        let g = ui.painter().layout_no_wrap(tr("Built-in").to_string(), t.font(s.text.body), s.ink_off);
        let x = (keys.left() - g.size().x - 6.0).max(at_x + 20.0);
        ui.painter().galley(pos2(x, cy - g.size().y / 2.0), g, s.ink_off);
    }
    let k = |i: usize| Rect::from_min_size(pos2(keys.left() + i as f32 * KEY_W, rect.top()), vec2(KEY_W, h));
    if show_keys {
        if plain_icon(ui, k(0), &format!("presetsManagerRename:{id}"), Icon::Pencil, false, true, "Rename").clicked() {
            *rename = Some((row_key.clone(), name.clone()));
        }
        // the Group menu: the folder key opens the list of groups
        let g = ui.interact(k(1), ui.id().with(("group", &id)), Sense::click());
        register(ui.ctx(), format!("presetsManagerGroupMenu:{id}"), k(1));
        paint(
            ui.painter(),
            Rect::from_center_size(k(1).center(), vec2(s.grid.icon, s.grid.icon)),
            Icon::Folder,
            if g.hovered() { s.ink } else { s.icon },
        );
        let g = g.on_hover_text(tr("Group"));
        egui::Popup::menu(&g).show(|ui| {
            ui.set_min_width(200.0);
            egui::ScrollArea::vertical().max_height(320.0).show_following(ui, |ui| {
                for gr in groups {
                    if ui.selectable_label(*gr == p.group, gr.as_str()).clicked() {
                        actions.push(("preset.move", json!({"id": id, "group": gr})));
                        ui.close();
                    }
                }
            });
        });
        let (icon, tip) = if hidden { (Icon::EyeOff, "Show in the Presets panel") } else { (Icon::Eye, "Hide from the Presets panel") };
        if plain_icon(ui, k(2), &format!("presetsManagerHide:{id}"), icon, hidden, true, tip).clicked() {
            actions.push(("preset.hide", json!({"id": id, "hidden": !hidden})));
        }
        let tip = if builtin { "Built-in presets can be hidden, not deleted" } else { "Delete" };
        if plain_icon(ui, k(3), &format!("presetsManagerDelete:{id}"), Icon::Trash, false, !builtin, tip).clicked() {
            *confirm = Some(row_key);
        }
    } else if hidden {
        paint(ui.painter(), Rect::from_center_size(k(0).center(), vec2(s.grid.icon, s.grid.icon)), Icon::EyeOff, s.ink_off);
    }
}

/// Asking before a preset is deleted, in its row: the question, then Delete and Cancel. `Some(true)`:
/// delete; `Some(false)`: cancelled.
pub(crate) fn confirm_row(ui: &mut Ui, s: &Style, t: &Tokens, key: &str, question: &str) -> Option<bool> {
    let (rect, _, _) = table::row(ui, s.grid.list_row, (key, "confirm"));
    let mut out = None;
    let w = 56.0;
    let gap = 4.0;
    let cancel = Rect::from_min_size(pos2(rect.right() - 4.0 - w, rect.top() - 1.0), vec2(w, s.grid.list_row + 2.0));
    let delete = cancel.translate(vec2(-(w + gap), 0.0));
    let text = Rect::from_min_max(pos2(rect.left() + 24.0, rect.top()), pos2(delete.left() - 8.0, rect.bottom()));
    table::text_in(ui, text, question, t.font(s.text.body), s.ink);
    let r = look::parts::key(ui, cancel, (key, "cancel"), look::Mark::Text(tr("Cancel")), look::PLAIN);
    register(ui.ctx(), format!("button:{key}DeleteCancel"), cancel);
    if r.clicked() {
        out = Some(false);
    }
    let r = look::parts::key(ui, delete, (key, "delete"), look::Mark::Text(tr("Delete")), look::PLAIN);
    register(ui.ctx(), format!("button:{key}DeleteConfirm"), delete);
    if r.clicked() {
        out = Some(true);
    }
    out
}

/// The names in `ordered_groups` order (a helper for the tests of this look).
#[allow(dead_code)]
pub(super) fn group_names(app: &LccApp) -> Vec<String> {
    ordered_groups(app)
}
