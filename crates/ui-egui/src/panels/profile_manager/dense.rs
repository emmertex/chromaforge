//! The Profile Manager in the new look, built like the Presets Manager: the groups at the left, the
//! profiles of the chosen group at the right. A profile has its star at the start of the row, its name
//! and details; Rename, Group, Hide and Delete show on hover, without key frames. Rename edits in the
//! row and Delete asks in the row. Same commands and ids as the list of the Classic layout.

use crate::widgets::FollowFocus as _;
use egui::{Align, Rect, RichText, Sense, Ui, UiBuilder, pos2, vec2};
use serde_json::{Value, json};

use super::{Group, Item, KEY, Kind, delete_action, fold_key, groups};
use crate::LccApp;
use crate::i18n::{tr, tr_format};
use crate::icons::{Icon, paint};
use crate::look::{self, Draw, Is, Style};
use crate::panels::manager_table::{self as table, Dragged};
use crate::panels::presets_manager::dense::{confirm_row, plain_icon};
use crate::theme::Tokens;
use crate::widgets::register;

const KEY_W: f32 = 20.0;
const CHOSEN: &str = "profileManagerChosen";

pub(super) fn body(app: &mut LccApp, ui: &mut Ui, query: &mut String, confirm: &mut Option<String>, rename: &mut Option<(String, String)>) {
    let t = Tokens::get(ui.ctx());
    let s = look::style_of(ui);
    let mut actions: Vec<(&'static str, Value)> = Vec::new();
    let built = groups(ui, app);
    let n: usize = built.groups.iter().map(|g| g.items.len()).sum();
    let h: usize = built.groups.iter().map(|g| g.items.iter().filter(|i| i.hidden).count()).sum();
    ui.horizontal(|ui| {
        crate::text_field::TextField::singleline("field:profileManagerSearch", query)
            .hint(tr("Search by name, group or camera"))
            .width(220.0_f32.min(ui.available_width()).max(60.0))
            .show(ui);
        ui.add(
            egui::Label::new(RichText::new(tr_format!("{n} profiles, {h} hidden", n = n, h = h)).font(t.font(s.text.body)).color(s.ink_dim))
                .truncate(),
        );
    });
    // the help, one line (all of it on hover)
    let help = tr(
        "Hidden profiles leave the profile menu, the browser and the camera profile choices. Delete removes your own profile files; built-in profiles can be hidden, not deleted. Photos using a deleted LUT keep their settings and render without it; photos using a deleted camera profile go back to their camera's default (one undo step).",
    );
    ui.add(egui::Label::new(RichText::new(help).font(t.font(s.text.body)).color(s.ink_dim)).truncate()).on_hover_text(help);
    let needle = query.trim().to_lowercase();
    let confirm_group = confirm.as_deref().and_then(|c| c.strip_prefix("group:")).map(str::to_string);
    // the groups shown, and the chosen one
    let shown: Vec<usize> = built
        .groups
        .iter()
        .enumerate()
        .filter(|(_, g)| {
            needle.is_empty()
                || g.shown.to_lowercase().contains(&needle)
                || g.items.iter().any(|i| i.shown.to_lowercase().contains(&needle) || i.name.to_lowercase().contains(&needle))
        })
        .map(|(gi, _)| gi)
        .collect();
    let chosen_id = egui::Id::new(CHOSEN);
    let mut chosen: Option<String> = ui.ctx().data(|d| d.get_temp(chosen_id));
    if chosen.as_deref().is_none_or(|c| !shown.iter().any(|gi| built.groups.get(*gi).is_some_and(|g| g.key == c))) {
        chosen = shown.first().and_then(|gi| built.groups.get(*gi)).map(|g| g.key.clone());
    }
    let chosen_key = chosen.clone().unwrap_or_default();
    let look_groups: Vec<String> = built.groups.iter().filter(|g| !g.camera).map(|g| g.name.clone()).collect();
    // the room
    let footer = ui.ctx().data(|d| d.get_temp::<f32>(egui::Id::new(super::WINDOW).with("dialog-footer"))).unwrap_or(48.0).clamp(0.0, 200.0);
    let spacing = ui.spacing().item_spacing.y;
    let keys_h = s.grid.footer_key + 2.0 * spacing;
    let room = ui.max_rect().bottom() - ui.cursor().top() - footer - keys_h - 2.0 * spacing;
    crate::dialog_frame::note_body_room(ui.ctx(), egui::Id::new(super::WINDOW), room, crate::panels::presets_manager::LIST_MIN_H);
    let height = room.max(crate::panels::presets_manager::LIST_MIN_H);
    let (area, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let gap = 8.0;
    let key_w = {
        let d = Draw::of(ui);
        ["Import Profiles…", "Import Folder…", "Restore Built-in Looks (99)"].iter().map(|n| d.key_w(tr(n))).fold(0.0_f32, f32::max).ceil()
    };
    let left_w = (area.width() * 0.3).clamp(190.0, 300.0).min(area.width() * 0.5);
    let left_rect = Rect::from_min_size(area.min, vec2(left_w, area.height()));
    let right_rect = Rect::from_min_max(pos2(left_rect.right() + gap, area.top()), area.max);
    let d = Draw::of(ui);
    d.tray(left_rect);
    d.tray(right_rect);
    let head_h = s.grid.list_row + 2.0;
    for (r, title) in [
        (left_rect, tr("Groups").to_string()),
        (right_rect, built.groups.iter().find(|g| g.key == chosen_key).map(|g| g.shown.clone()).unwrap_or_default()),
    ] {
        let room = Rect::from_min_max(pos2(r.left() + 24.0, r.top() + 2.0), pos2(r.right() - 8.0, r.top() + head_h));
        d.text(room, Align::Min, room.center().y, d.strong(), &title);
    }
    let row_h = s.grid.list_row;
    // the groups
    let left_list = Rect::from_min_max(pos2(left_rect.left() + 2.0, left_rect.top() + head_h), left_rect.max - vec2(2.0, 2.0));
    let confirm_h = table::confirm_h(ui.ctx());
    let heights: Vec<f32> = shown
        .iter()
        .flat_map(|gi| {
            let ask = confirm_group.as_deref() == built.groups.get(*gi).map(|g| g.key.as_str());
            std::iter::once(row_h).chain(ask.then_some(confirm_h))
        })
        .collect();
    let mut picked: Option<String> = None;
    ui.scope_builder(UiBuilder::new().max_rect(left_list).id_salt("profileManagerLeft"), |ui| {
        let flat: Vec<(usize, bool)> = shown
            .iter()
            .flat_map(|gi| {
                let ask = confirm_group.as_deref() == built.groups.get(*gi).map(|g| g.key.as_str());
                std::iter::once((*gi, false)).chain(ask.then_some((*gi, true)))
            })
            .collect();
        table::virtual_list(ui, "profileManagerGroups", &heights, left_list.height(), |ui, i| {
            let Some(&(gi, ask)) = flat.get(i) else { return };
            let Some(g) = built.groups.get(gi) else { return };
            if ask {
                if let Some(yes) = super::confirm_group_delete(ui, &t, g) {
                    if yes {
                        actions.extend(g.items.iter().filter(|i| !i.builtin).map(delete_action));
                    }
                    *confirm = None;
                }
                return;
            }
            group_row(ui, s, &t, g, g.key == chosen_key, confirm, rename, &mut actions, &mut picked, app);
        });
    });
    if let Some(k) = picked {
        chosen = Some(k);
    }
    ui.ctx().data_mut(|d| {
        if let Some(k) = &chosen {
            d.insert_temp(chosen_id, k.clone());
        } else {
            d.remove::<String>(chosen_id);
        }
    });
    // the profiles of the chosen group
    let right_list = Rect::from_min_max(pos2(right_rect.left() + 2.0, right_rect.top() + head_h), right_rect.max - vec2(2.0, 2.0));
    let group = built.groups.iter().find(|g| g.key == chosen_key);
    let items: Vec<(usize, &Item)> = group
        .map(|g| {
            g.items
                .iter()
                .enumerate()
                .filter(|(_, i)| {
                    needle.is_empty()
                        || i.shown.to_lowercase().contains(&needle)
                        || i.name.to_lowercase().contains(&needle)
                        || g.shown.to_lowercase().contains(&needle)
                })
                .collect()
        })
        .unwrap_or_default();
    let heights = vec![row_h; items.len()];
    ui.scope_builder(UiBuilder::new().max_rect(right_list).id_salt("profileManagerRight"), |ui| {
        table::virtual_list(ui, "profileManagerList", &heights, right_list.height(), |ui, i| {
            let (Some((n, item)), Some(g)) = (items.get(i), group) else { return };
            item_row(ui, s, &t, g, item, *n, &look_groups, confirm, rename, &mut actions);
        });
    });
    // the keys under their side: Restore under the groups, the imports under the profiles
    let t2 = t;
    ui.horizontal(|ui| {
        ui.spacing_mut().interact_size = vec2(key_w, s.grid.footer_key);
        ui.spacing_mut().button_padding.x = 4.0;
        ui.allocate_ui_with_layout(vec2(left_w, s.grid.footer_key), egui::Layout::left_to_right(Align::Center), |ui| {
            if built.removed > 0 {
                let b = ui.button(tr_format!("Restore Built-in Looks ({n})", n = built.removed));
                register(ui.ctx(), "button:profileManagerRestore", b.rect);
                if b.clicked() {
                    actions.push(("profile.restoreBuiltins", json!({})));
                }
            }
        });
        ui.add_space(gap - ui.spacing().item_spacing.x);
        ui.allocate_ui_with_layout(vec2(ui.available_width(), s.grid.footer_key), egui::Layout::left_to_right(Align::Center), |ui| {
            let b = ui
                .button(tr("Import Profiles…"))
                .on_hover_text(tr("DNG camera profiles (.dcp), 3D LUTs (.cube) and XMP looks: files, folders or .zip packs"));
            register(ui.ctx(), "button:profileManagerImport", b.rect);
            if b.clicked() {
                actions.push(("file.importPresets", json!({})));
            }
            let b = ui.add_enabled(app.services.pick_folder.is_some(), egui::Button::new(tr("Import Folder…")));
            register(ui.ctx(), "button:profileManagerImportFolder", b.rect);
            if b.clicked() {
                super::super::presets_manager::choose_preset_folder(app, ui.ctx());
            }
        });
    });
    let _ = &t2;
    ui.ctx().data_mut(|d| d.insert_temp(egui::Id::new("profileManagerDrawn"), (0usize, items.len())));
    let found = &built;
    table::drag_tick(ui.ctx(), &t, KEY, |dr| match dr {
        Dragged::Items(ids) if ids.len() == 1 => ids
            .first()
            .and_then(|id| found.groups.iter().flat_map(|g| g.items.iter()).find(|i| &i.id == id))
            .map(|i| i.shown.clone())
            .unwrap_or_default(),
        Dragged::Items(ids) => tr_format!("{n} profiles", n = ids.len()),
        Dragged::Group(g) => g.clone(),
    });
    for (cmd, p) in actions {
        if matches!(cmd, "profile.deleteImported" | "profile.deleteCamera") {
            *confirm = None;
        }
        match app.run(cmd, p) {
            Ok(r) if cmd == "profile.deleteCamera" && r.get("wasCameraDefault") == Some(&Value::Bool(true)) => {
                app.toast(ui.ctx(), tr("Deleted. It was its camera's default: that camera's raws now start from its built-in colour."));
            }
            Ok(_) => {}
            Err(e) => {
                app.toast_error(ui.ctx(), e);
                break;
            }
        }
    }
}

/// A group's row: folder, name, count; Rename, Hide and Delete on hover. A click chooses it; profiles
/// dropped on it move into it.
#[allow(clippy::too_many_arguments)]
fn group_row(
    ui: &mut Ui,
    s: &Style,
    t: &Tokens,
    g: &Group,
    chosen: bool,
    confirm: &mut Option<String>,
    rename: &mut Option<(String, String)>,
    actions: &mut Vec<(&'static str, Value)>,
    picked: &mut Option<String>,
    app: &mut LccApp,
) {
    let _ = app;
    let (rect, resp, id) = table::row(ui, s.grid.list_row, (KEY, "group", &g.key));
    register(ui.ctx(), format!("{KEY}Group:{}", g.key), rect);
    let hovered = resp.contains_pointer();
    if chosen {
        ui.painter().rect_filled(rect, 2.0, s.row[2]);
    } else if hovered {
        ui.painter().rect_filled(rect, 2.0, s.row[0]);
    }
    if !g.camera
        && let Some((Dragged::Items(ids), true)) = table::drop_target(ui, t, KEY, rect)
    {
        actions.extend(
            ids.into_iter()
                .filter(|i| !i.starts_with("dcp:") && !i.starts_with("cal:"))
                .map(|i| ("profile.setGroup", json!({"id": i, "group": g.name}))),
        );
    }
    let all_hidden = !g.items.is_empty() && g.items.iter().all(|i| i.hidden);
    let cy = rect.center().y;
    paint(
        ui.painter(),
        Rect::from_center_size(pos2(rect.left() + 12.0, cy), vec2(s.grid.icon, s.grid.icon)),
        Icon::Folder,
        if all_hidden { s.ink_off } else { s.icon },
    );
    let show_keys = hovered || chosen;
    let keys_w = if show_keys { 3.0 * KEY_W } else { 0.0 };
    let keys_left = rect.right() - keys_w - 4.0;
    let count = crate::panels::grid::group_digits(g.items.len());
    let cg = ui.painter().layout_no_wrap(count, t.font(s.text.body), s.ink_dim);
    let name_rect =
        Rect::from_min_max(pos2(rect.left() + 24.0, rect.top()), pos2((keys_left - cg.size().x - 8.0).max(rect.left() + 40.0), rect.bottom()));
    let renaming = rename.as_ref().is_some_and(|(k, _)| k == &format!("group:{}", g.key));
    if renaming {
        let mut done = None;
        if let Some((_, text)) = rename.as_mut() {
            ui.scope_builder(UiBuilder::new().id_salt((id, "name")).max_rect(name_rect).layout(egui::Layout::left_to_right(Align::Center)), |ui| {
                let r = crate::text_field::TextField::singleline(&format!("field:{KEY}GroupRename:{}", g.key), text)
                    .width(name_rect.width().clamp(40.0, 300.0))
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
        if let Some(n) = done {
            *rename = None;
            if let Some(n) = n.filter(|x| !x.is_empty() && *x != g.name) {
                actions.push(("profile.groupRename", json!({"group": g.name, "name": n})));
            }
        }
    } else {
        table::text_in(ui, name_rect, &g.shown, t.font(s.text.body), if all_hidden { s.ink_off } else { s.ink });
        register(ui.ctx(), format!("{KEY}GroupHead:{}", g.key), name_rect);
        ui.painter().galley(pos2(keys_left - cg.size().x - 4.0 + if show_keys { 0.0 } else { keys_w }, cy - cg.size().y / 2.0), cg, s.ink_dim);
    }
    if show_keys {
        let k = |i: usize| Rect::from_min_size(pos2(keys_left + i as f32 * KEY_W, rect.top()), vec2(KEY_W, rect.height()));
        if plain_icon(ui, k(0), &format!("{KEY}GroupRename:{}", g.key), Icon::Pencil, false, !g.camera, "Rename Group").clicked() {
            *rename = Some((format!("group:{}", g.key), g.name.clone()));
        }
        let (icon, tip) =
            if all_hidden { (Icon::EyeOff, "Show the group in the profile menus") } else { (Icon::Eye, "Hide the group from the profile menus") };
        if plain_icon(ui, k(1), &format!("{KEY}GroupHide:{}", g.key), icon, all_hidden, !g.items.is_empty(), tip).clicked() {
            if g.camera {
                actions.extend(g.items.iter().map(|i| ("profile.hide", json!({"id": i.id, "hidden": !all_hidden}))));
            } else {
                actions.push(("profile.groupHide", json!({"group": g.name, "hidden": !all_hidden})));
            }
        }
        let deletable = g.items.iter().any(|i| !i.builtin);
        if plain_icon(
            ui,
            k(2),
            &format!("{KEY}GroupDelete:{}", g.key),
            Icon::Trash,
            false,
            deletable,
            if deletable { "Delete Group" } else { "Groups with built-in profiles can be hidden." },
        )
        .clicked()
        {
            *confirm = Some(format!("group:{}", g.key));
        }
    }
    if resp.clicked() && !renaming {
        *picked = Some(g.key.clone());
    }
    let _ = fold_key;
}

/// A profile's row: star, name, details; keys on hover.
#[allow(clippy::too_many_arguments)]
fn item_row(
    ui: &mut Ui,
    s: &Style,
    t: &Tokens,
    g: &Group,
    p: &Item,
    n: usize,
    look_groups: &[String],
    confirm: &mut Option<String>,
    rename: &mut Option<(String, String)>,
    actions: &mut Vec<(&'static str, Value)>,
) {
    let id = p.id.clone();
    let row_key = format!("profile:{id}");
    if confirm.as_deref() == Some(row_key.as_str()) {
        let question = if p.used > 0 {
            tr_format!("Delete “{name}” and its file? {n} photos use it; they fall back safely.", name = p.shown, n = p.used)
        } else {
            tr_format!("Delete “{name}” and its file?", name = p.shown)
        };
        match confirm_row(ui, s, t, &format!("profileManager:{id}"), &question) {
            Some(true) => actions.push(delete_action(p)),
            Some(false) => *confirm = None,
            None => {}
        }
        return;
    }
    let h = s.grid.list_row;
    let (rect, resp, rid) = table::row(ui, h, ("profile", &id));
    let hovered = resp.contains_pointer();
    if hovered {
        ui.painter().rect_filled(rect, 2.0, s.row[0]);
    } else if n % 2 == 1 {
        ui.painter().rect_filled(rect, 0.0, s.row[0].gamma_multiply(0.4));
    }
    let renamable = p.kind != Kind::Camera;
    let renaming = rename.as_ref().is_some_and(|(k, _)| *k == row_key);
    if renamable && resp.double_clicked() && !renaming {
        *rename = Some((row_key.clone(), p.name.clone()));
    }
    if renamable && resp.drag_started() && !renaming {
        table::drag_start(ui.ctx(), KEY, Dragged::Items(vec![id.clone()]));
    }
    let cy = rect.center().y;
    if p.kind != Kind::Camera {
        let star = Rect::from_center_size(pos2(rect.left() + 12.0, cy), vec2(KEY_W, h));
        if plain_icon(
            ui,
            star,
            &format!("profileManagerStar:{id}"),
            if p.favorite { Icon::StarFilled } else { Icon::Star },
            p.favorite,
            true,
            "Favorite",
        )
        .clicked()
        {
            actions.push(("profile.favorite", json!({"id": id, "favorite": !p.favorite})));
        }
    }
    let show_keys = hovered;
    let keys_w = if show_keys { 4.0 * KEY_W } else { 0.0 };
    let keys_left = rect.right() - keys_w - 4.0;
    // details (dim) before the keys
    let mut info: Vec<String> = vec![match (p.kind, p.builtin) {
        (Kind::Camera, false) => tr("Camera profile (.dcp)").to_string(),
        (Kind::Camera, true) => tr("Built-in camera profile").to_string(),
        (Kind::Lut, _) => tr("LUT profile").to_string(),
        (Kind::Look, _) => tr("Built-in look").to_string(),
    }];
    if !p.defaults.is_empty() {
        let bodies: Vec<String> = p.defaults.iter().map(|b| b.split_once('|').map_or(b.as_str(), |(_, s)| s).to_string()).collect();
        info.push(tr_format!("default for {bodies}", bodies = bodies.join(", ")));
    }
    if p.used > 0 {
        info.push(tr_format!("{n} photos", n = crate::panels::grid::group_digits(p.used as usize)));
    }
    if p.hidden {
        info.push(tr("Hidden").to_string());
    }
    let info_w = (rect.width() * 0.4).floor();
    let info_rect = Rect::from_min_max(pos2((keys_left - info_w).max(rect.left() + 80.0), rect.top()), pos2(keys_left - 4.0, rect.bottom()));
    let name_rect = Rect::from_min_max(pos2(rect.left() + 24.0, rect.top()), pos2((info_rect.left() - 6.0).max(rect.left() + 60.0), rect.bottom()));
    if renaming {
        let mut done = None;
        if let Some((_, text)) = rename.as_mut() {
            ui.scope_builder(UiBuilder::new().id_salt((rid, "name")).max_rect(name_rect).layout(egui::Layout::left_to_right(Align::Center)), |ui| {
                let r = crate::text_field::TextField::singleline(&format!("field:profileManagerName:{id}"), text)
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
        if let Some(name) = done {
            *rename = None;
            if let Some(name) = name.filter(|x| !x.is_empty() && *x != p.name) {
                actions.push(("profile.rename", json!({"id": id, "name": name})));
            }
        }
    } else {
        table::text_in(ui, name_rect, &p.shown, t.font(s.text.body), if p.hidden { s.ink_off } else { s.ink });
        register(ui.ctx(), format!("profileManagerRow:{id}"), name_rect);
        table::info_in(ui, t, info_rect, &info.join(" · "));
    }
    let k = |i: usize| Rect::from_min_size(pos2(keys_left + i as f32 * KEY_W, rect.top()), vec2(KEY_W, h));
    if show_keys {
        let tip = if renamable { "Rename" } else { "A camera profile keeps the name its file gives it" };
        if plain_icon(ui, k(0), &format!("profileManagerRename:{id}"), Icon::Pencil, false, renamable, tip).clicked() {
            *rename = Some((row_key.clone(), p.name.clone()));
        }
        if p.kind != Kind::Camera {
            let r = ui.interact(k(1), ui.id().with(("group", &id)), Sense::click());
            register(ui.ctx(), format!("profileManagerGroupMenu:{id}"), k(1));
            paint(
                ui.painter(),
                Rect::from_center_size(k(1).center(), vec2(s.grid.icon, s.grid.icon)),
                Icon::Folder,
                if r.hovered() { s.ink } else { s.icon },
            );
            let r = r.on_hover_text(tr("Group"));
            egui::Popup::menu(&r).show(|ui| {
                ui.set_min_width(200.0);
                egui::ScrollArea::vertical().max_height(320.0).show_following(ui, |ui| {
                    for other in look_groups {
                        if ui.selectable_label(*other == g.name, other.as_str()).clicked() {
                            actions.push(("profile.setGroup", json!({"id": id, "group": other})));
                            ui.close();
                        }
                    }
                    ui.separator();
                    if ui.button(tr("Back to Its Own Group")).clicked() {
                        actions.push(("profile.setGroup", json!({"id": id, "group": ""})));
                        ui.close();
                    }
                });
            });
        }
        let (icon, tip) = if p.hidden { (Icon::EyeOff, "Show in the profile menus") } else { (Icon::Eye, "Hide from the profile menus") };
        if plain_icon(ui, k(2), &format!("profileManagerHide:{id}"), icon, p.hidden, true, tip).clicked() {
            actions.push(("profile.hide", json!({"id": id, "hidden": !p.hidden})));
        }
        let tip = if p.builtin { "Built-in profiles can be hidden, not deleted" } else { "Delete" };
        if plain_icon(ui, k(3), &format!("profileManagerDelete:{id}"), Icon::Trash, false, !p.builtin, tip).clicked() {
            *confirm = Some(row_key);
        }
    }
    let _ = (Is::when(true), &g.key);
}
