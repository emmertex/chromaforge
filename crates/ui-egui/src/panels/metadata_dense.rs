//! The Metadata panel of Library's right column in the new look: a card with the View and Preset choices, and a card
//! with every field on the form's columns (labels right aligned in one wide column, fields starting on one line).
//! The rows, the presets, the saving and the ids are the classic panel's; only the drawing is new.

use std::sync::Arc;

use egui::{Align, Rect, Sense, Ui, pos2, vec2};
use lcc_catalog::{Photo, PhotoId};
use serde_json::json;

use super::{PRESETS, Row, common, mixed_text, rows, shown_ids};
use crate::LccApp;
use crate::icons::Icon;
use crate::look::{self, Draw, Is, Mark, PLAIN, parts};
use crate::panels::lib_form as form;
use crate::widgets::register;

/// The panel for the active photo `id`; the fields show (and edit) every selected photo.
pub(super) fn show(app: &mut LccApp, ui: &mut Ui, id: PhotoId) {
    let s = look::style_of(ui);
    let g = s.grid;
    let targets = shown_ids(app.session.selected(), id, app.ui.settings.metadata_target_only);
    let photos: Vec<Arc<Photo>> = {
        let mut v: Vec<Arc<Photo>> = targets.iter().filter_map(|i| app.session.catalog.photo(*i).cloned()).collect();
        if v.is_empty()
            && let Some(p) = app.session.catalog.photo(id)
        {
            v.push(p.clone());
        }
        v
    };
    let Some(active) = photos.iter().find(|p| p.id == id).or(photos.first()).cloned() else { return };
    let ids: Vec<u64> = photos.iter().map(|p| p.id.0).collect();

    // a raw shown from its embedded preview says so first, with its Reload key
    if let Some(why) = &active.preview_only {
        form::card(ui, None, |ui| {
            ui.scope(|ui| {
                ui.add_space(g.step);
                let f = form::Form::of(ui);
                egui::Frame::NONE.inner_margin(egui::Margin::symmetric(f.cols.margin as i8, 0)).show(ui, |ui| {
                    if crate::widgets::preview_only_notice(ui, "info", why) {
                        crate::panels::edit::reload_preview_only(app, ui.ctx(), active.id);
                    }
                });
                ui.add_space(g.step);
            });
        });
    }

    form::card(ui, None, |ui| toolbar(app, ui, &ids));

    let name = (photos.len() > 1).then(|| crate::i18n::tr_format!("{n} selected photos", n = photos.len()));
    let preset = app.ui.lib.metadata_preset.clone();
    form::card(ui, name.as_deref(), |ui| {
        for row in rows(&preset) {
            match row {
                Row::Text(key, label, lines) => text_field(app, ui, &photos, &ids, label, key, lines),
                Row::Info(key, label) => {
                    read(ui, label, common(&photos, key).as_deref(), None);
                }
                // a value most cameras don't record: no row unless a selected photo has it
                Row::Recorded(key, label) => {
                    let value = common(&photos, key);
                    if value.as_deref() != Some("") {
                        read(ui, label, value.as_deref(), None);
                    }
                }
                Row::Section(title) => {
                    form::row(ui, "", g.control_h, |ui, rect| {
                        let d = Draw::of(ui);
                        d.text(rect, Align::Min, rect.center().y, d.strong(), crate::i18n::tr(title));
                    });
                }
                Row::CopyrightStatus => copyright_status(app, ui, &photos),
                Row::FileName => file_name(app, ui, &photos),
                Row::Folder => folder(app, ui, &photos),
                Row::Captured => captured(app, ui, &photos),
                Row::Gps => gps(app, ui, &photos, &ids),
                Row::Rating => rating(app, ui, &photos),
                Row::Label => label(app, ui, &photos),
                Row::Focus => {
                    if let Some(text) = super::focus_text(active.meta.focus.as_ref()) {
                        let r = read(ui, "Focus", Some(&text), None);
                        register(ui.ctx(), "info:focus", r);
                    }
                }
                Row::Extras => labelled_old(ui, |ui| super::extras(app, ui, &active)),
            }
        }
        if crate::video_ui::is_video(&active) {
            form::row(ui, "", g.control_h, |ui, rect| {
                let d = Draw::of(ui);
                d.text(rect, Align::Min, rect.center().y, d.strong(), crate::i18n::tr("Video"));
            });
            for (key, label) in super::VIDEO_ROWS {
                read(ui, label, common(&photos, key).as_deref(), None);
            }
        }
        // G19: custom fields of metadata-provider plug-ins, on every photo shown
        #[cfg(not(target_arch = "wasm32"))]
        labelled_old(ui, |ui| super::super::plugins::metadata_section(app, ui, active.id.0, &photos, &ids));
    });
}

/// Something the new look does not draw yet, kept inside the card with the card's side margins.
fn labelled_old(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let margin = form::Form::of(ui).cols.margin;
    egui::Frame::NONE.inner_margin(egui::Margin::symmetric(margin as i8, 0)).show(ui, |ui| {
        ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
        add(ui);
    });
}

/// View, and the metadata preset with Copy and Paste.
fn toolbar(app: &mut LccApp, ui: &mut Ui, ids: &[u64]) {
    let g = look::style_of(ui).grid;
    form::row(ui, "View", g.control_h, |ui, rect| {
        let current = PRESETS.iter().find(|(k, _)| *k == app.ui.lib.metadata_preset).map_or("Default", |(_, l)| *l);
        let r = parts::dropdown(ui, rect, "metadata-panel-preset", crate::i18n::tr(current), PLAIN);
        register(ui.ctx(), "metadata:panelPreset", r.rect);
        egui::Popup::menu(&r).show(|ui| {
            for (k, l) in PRESETS {
                if ui.selectable_label(k == app.ui.lib.metadata_preset, crate::i18n::tr(l)).clicked() {
                    let _ = app.run("metadata.panelPreset", json!({"preset": k}));
                    ui.close();
                }
            }
        });
    });
    // a narrow column gives Copy and Paste a row of their own
    let narrow = form::Form::of(ui).cols.control_w < 240.0;
    let copy_paste = |app: &mut LccApp, ui: &mut Ui, rect: Rect| {
        let w = (rect.width() / 2.0).floor();
        let copy = Rect::from_min_size(rect.min, vec2(w - g.step / 2.0, rect.height()));
        let paste = Rect::from_min_max(pos2(rect.left() + w + g.step / 2.0, rect.top()), rect.max);
        let can_paste = app.session.meta_clipboard.is_some();
        if parts::key(ui, copy, "metadataCopy", Mark::Text(crate::i18n::tr("Copy")), PLAIN)
            .on_hover_text(crate::i18n::tr("Copy the active photo's metadata"))
            .clicked()
        {
            let _ = app.run("photo.copyMetadata", json!({}));
        }
        register(ui.ctx(), "button:metadataCopy", copy);
        if parts::key(ui, paste, "metadataPaste", Mark::Text(crate::i18n::tr("Paste")), Is::when(can_paste))
            .on_hover_text(crate::i18n::tr("Paste the copied metadata onto the selected photos"))
            .clicked()
        {
            let _ = app.run("photo.pasteMetadata", json!({"ids": ids}));
        }
        register(ui.ctx(), "button:metadataPaste", paste);
    };
    form::row(ui, "Preset", g.control_h, |ui, rect| {
        let keys = if narrow { 0.0 } else { (rect.width() / 2.0).floor() };
        let pick = Rect::from_min_size(rect.min, vec2(rect.width() - keys - if narrow { 0.0 } else { g.step }, rect.height()));
        let r = parts::dropdown(ui, pick, "metadata-preset", crate::i18n::tr("Apply…"), PLAIN);
        register(ui.ctx(), "metadata:preset", r.rect);
        egui::Popup::menu(&r).show(|ui| super::preset_menu(app, ui, ids));
        if !narrow {
            copy_paste(app, ui, Rect::from_min_max(pos2(rect.right() - keys, rect.top()), rect.max));
        }
    });
    if narrow {
        form::row(ui, "", g.control_h, |ui, rect| copy_paste(app, ui, rect));
    }
}

/// A value the file says, with an optional small key at its right end (`key`: icon, name, widget id). Returns the
/// value's rectangle.
fn read(ui: &mut Ui, label: &str, value: Option<&str>, key: Option<(Icon, &str, &str)>) -> Rect {
    let g = look::style_of(ui).grid;
    form::row(ui, label, g.number_h, |ui, rect| {
        let s = look::style_of(ui);
        let d = Draw::of(ui);
        let (text, color) = match value {
            None => (mixed_text(), s.ink_dim),
            Some("") => ("", s.ink_dim),
            Some(v) => (v, s.ink),
        };
        let room = Rect::from_min_max(
            pos2(rect.left() + g.pad, rect.top()),
            pos2(rect.right() - if key.is_some() { g.number_h } else { 0.0 }, rect.bottom()),
        );
        d.text(room, Align::Min, rect.center().y, look::parts::Text { color, ..d.body() }, text);
        if let Some((icon, name, id)) = key {
            let at = Rect::from_min_max(pos2(rect.right() - g.number_h, rect.top()), rect.max);
            if parts::key(ui, at, ("info-key", id), Mark::Icon(icon, crate::i18n::tr(name)), PLAIN).clicked() {
                ui.data_mut(|d| d.insert_temp(egui::Id::new(("info-key-clicked", id)), true));
            }
            register(ui.ctx(), format!("button:{id}"), at);
        }
        rect
    })
}

/// Whether the key `id` of [`read`] was clicked this pass.
fn clicked(ui: &Ui, id: &str) -> bool {
    ui.data_mut(|d| d.remove_temp::<bool>(egui::Id::new(("info-key-clicked", id)))).unwrap_or(false)
}

/// A labelled text field (one line, or `lines`): the typed text lives in egui memory while focused and is saved
/// (`photo.setMeta` `key`, on every photo shown) when the field loses focus; a mixed field is empty with a hint.
fn text_field(app: &mut LccApp, ui: &mut Ui, photos: &[Arc<Photo>], ids: &[u64], label: &str, key: &str, lines: usize) {
    let g = look::style_of(ui).grid;
    let h = if lines > 1 { Draw::of(ui).prompt_h(lines as f32) } else { g.number_h };
    let shared = common(photos, key);
    let shown = shared.clone().unwrap_or_default();
    let id = egui::Id::new(("info-field", key));
    let mut text: String = ui.data(|d| d.get_temp(id)).unwrap_or_else(|| shown.clone());
    let widget = format!("field:{key}");
    let r = form::row(ui, label, h, |ui, rect| {
        let field = if lines > 1 {
            crate::text_field::TextField::multiline(&widget, &mut text)
        } else {
            crate::text_field::TextField::singleline(&widget, &mut text)
        };
        let field = if shared.is_none() { field.hint(mixed_text()) } else { field };
        form::text_in(ui, rect, field, &widget, lines)
    });
    crate::access::label(&r.response, label);
    // the photos an edit saves to are the ones shown when it began (issue #281)
    let targets_id = id.with("targets");
    let targets: Vec<u64> = ui.data(|d| d.get_temp(targets_id)).unwrap_or_else(|| ids.to_vec());
    if r.editing {
        ui.data_mut(|d| {
            d.insert_temp(id, text.clone());
            d.insert_temp(targets_id, targets.clone());
        });
    } else {
        ui.data_mut(|d| {
            d.remove::<String>(id);
            d.remove::<Vec<u64>>(targets_id);
        });
    }
    if r.committed() && text != shown && !(shared.is_none() && text.is_empty()) {
        let _ = app.run("photo.setMeta", json!({"ids": targets, key: text}));
    }
}

/// Copyright Status: Unknown / Copyrighted / Public Domain.
fn copyright_status(app: &mut LccApp, ui: &mut Ui, photos: &[Arc<Photo>]) {
    let g = look::style_of(ui).grid;
    let current = photos.first().map(|p| p.meta.copyright_status).unwrap_or_default();
    let mixed = common(photos, "copyrightStatus").is_none();
    let text = if mixed { mixed_text().to_string() } else { crate::i18n::tr(current.label()).to_string() };
    form::row(ui, "Copyright Status", g.number_h, |ui, rect| {
        let r = parts::dropdown(ui, rect, "info-copyright-status", &text, PLAIN);
        register(ui.ctx(), "field:copyrightStatus", r.rect);
        egui::Popup::menu(&r).show(|ui| {
            for st in lcc_catalog::CopyrightStatus::ALL {
                if ui.selectable_label(!mixed && st == current, crate::i18n::tr(st.label())).clicked() && (mixed || st != current) {
                    let _ = app.run("photo.setMeta", json!({"copyrightStatus": st.id()}));
                    ui.close();
                }
            }
        });
    });
}

fn file_name(app: &mut LccApp, ui: &mut Ui, photos: &[Arc<Photo>]) {
    let name = common(photos, "fileName");
    read(ui, "File Name", name.as_deref(), Some((Icon::Pencil, "Rename…", "infoRename")));
    if clicked(ui, "infoRename") {
        let _ = app.run("dialog.rename", json!({}));
    }
    if let [p] = photos
        && let Some(n) = &p.copy_name
    {
        read(ui, "Copy Name:", Some(n), None);
    }
}

fn folder(app: &mut LccApp, ui: &mut Ui, photos: &[Arc<Photo>]) {
    let path = common(photos, "folder");
    let key = crate::menus::ui_enabled(app, "app.showInFinder").then_some((Icon::Folder, crate::menus::reveal_label(), "infoReveal"));
    read(ui, "Folder", path.as_deref(), key);
    if clicked(ui, "infoReveal") {
        let _ = app.run("app.showInFinder", json!({}));
    }
}

fn captured(app: &mut LccApp, ui: &mut Ui, photos: &[Arc<Photo>]) {
    let cap = match common(photos, "captured") {
        None => None,
        Some(c) if c.is_empty() => Some(String::new()),
        Some(c) => Some(crate::i18n::display_time(&c)),
    };
    read(ui, "Capture Time", cap.as_deref(), Some((Icon::Pencil, "Edit Capture Time…", "editCaptureTime")));
    if clicked(ui, "editCaptureTime") {
        let _ = app.run("dialog.captureTime", json!({}));
    }
}

/// GPS, typed as "lat, lon" (or degrees / minutes / seconds; empty clears it), with Show on Map and Fill Location
/// under it: they work on one photo that has a place.
fn gps(app: &mut LccApp, ui: &mut Ui, photos: &[Arc<Photo>], ids: &[u64]) {
    let g = look::style_of(ui).grid;
    let shared = common(photos, "gps");
    let gps = shared.clone().unwrap_or_default();
    let gid = egui::Id::new("info-gps");
    let mut text: String = ui.data(|d| d.get_temp(gid)).unwrap_or_else(|| gps.clone());
    let hint = if shared.is_none() { mixed_text() } else { crate::i18n::tr("latitude, longitude") };
    let r = form::row(ui, "GPS", g.number_h, |ui, rect| {
        let field = crate::text_field::TextField::singleline("field:gps", &mut text).hint(hint);
        form::text_in(ui, rect, field, "field:gps", 1)
    });
    crate::access::label(&r.response, "GPS");
    if r.editing {
        ui.data_mut(|d| d.insert_temp(gid, text.clone()));
    } else {
        ui.data_mut(|d| d.remove::<String>(gid));
    }
    if r.committed()
        && text.trim() != gps
        && !(shared.is_none() && text.trim().is_empty())
        && let Err(e) = app.run("photo.setMeta", json!({"ids": ids, "gps": text.trim()}))
    {
        app.toast_error(ui.ctx(), e);
    }
    let place = if let [p] = photos { p.meta.gps } else { None };
    let (map, fill) = form::row(ui, "", g.control_h, |ui, rect| {
        let half = ((rect.width() - g.step) / 2.0).floor();
        let a = Rect::from_min_size(rect.min, vec2(half, rect.height()));
        let b = Rect::from_min_size(pos2(rect.right() - half, rect.top()), vec2(half, rect.height()));
        let on = Is::when(place.is_some());
        let map = parts::key(ui, a, "showOnMap", Mark::Text(crate::i18n::tr("Show on Map")), on)
            .on_hover_text(crate::i18n::tr("Open the place in OpenStreetMap"))
            .clicked();
        register(ui.ctx(), "button:showOnMap", a);
        let fill = parts::key(ui, b, "fillLocation", Mark::Text(crate::i18n::tr("Fill Location")), on)
            .on_hover_text(format!(
                "{}\n{}",
                crate::i18n::tr("Fill empty City, State and Country from GPS (offline GeoNames place names)"),
                crate::i18n::tr("The place names list towns of 15,000 people or more: in a smaller one, City gets the nearest larger town.")
            ))
            .clicked();
        register(ui.ctx(), "button:fillLocation", b);
        (map, fill)
    });
    if let Some((la, lo)) = place {
        if map {
            let url = format!("https://www.openstreetmap.org/?mlat={la:.6}&mlon={lo:.6}#map=15/{la:.6}/{lo:.6}");
            if let Err(e) = crate::links::open(app, &url) {
                app.toast_error(ui.ctx(), e);
            }
        }
        if fill && let Err(e) = app.run("metadata.reverseGeocode", json!({})) {
            app.toast_error(ui.ctx(), e);
        }
    }
}

/// The rating's stars (the shared widget, in the control column).
fn rating(app: &mut LccApp, ui: &mut Ui, photos: &[Arc<Photo>]) {
    let g = look::style_of(ui).grid;
    let shared = common(photos, "rating");
    let current = shared.as_deref().and_then(|r| r.parse::<u8>().ok()).unwrap_or(0);
    let mixed = shared.is_none();
    let new = form::row(ui, "Rating", g.control_h, |ui, rect| {
        // the filter bar's stars: a sunken field holding five (a click on the rating's own star clears it)
        let d = Draw::of(ui);
        let field = Rect::from_min_size(rect.min, vec2(d.stars_w(), rect.height()));
        let state = if ui.rect_contains_pointer(field) { look::State::Hover } else { look::State::Normal };
        let mut out = None;
        let mut under = 0;
        let step = g.icon + g.step;
        let cells: Vec<Rect> = (0..5)
            .map(|i| Rect::from_min_size(pos2(field.left() + g.pad + i as f32 * step - g.step / 2.0, field.top()), vec2(step, field.height())))
            .collect();
        for (i, cell) in cells.iter().enumerate() {
            let resp = ui.interact(*cell, ui.id().with(("info-star", i)), Sense::click());
            register(ui.ctx(), format!("star:info:{}", i + 1), *cell);
            crate::access::named(&resp, egui::WidgetType::RadioButton, &format!("{} {}", crate::i18n::tr("Rating"), i + 1));
            if resp.hovered() {
                under = i + 1;
            }
            if resp.clicked() {
                out = Some(if current as usize == i + 1 { 0 } else { (i + 1) as u8 });
            }
        }
        d.stars(field, current as usize, under, state);
        if mixed {
            let room = Rect::from_min_max(pos2(field.right() + g.gutter, rect.top()), rect.max);
            let s = look::style_of(ui);
            d.text(room, Align::Min, rect.center().y, look::parts::Text { color: s.ink_dim, ..d.body() }, mixed_text());
        }
        out
    });
    if let Some(r) = new {
        // in Compare / Survey only the active photo, as the rating keys and the bottom pill do
        let mut params = json!({"rating": r});
        crate::panels::compare::target_active(app, &mut params);
        let _ = app.run("photo.rate", params);
    }
}

/// The colour label: one key per label (hover shows its name); clicking the current one clears it.
fn label(app: &mut LccApp, ui: &mut Ui, photos: &[Arc<Photo>]) {
    let s = look::style_of(ui);
    let g = s.grid;
    let shared = common(photos, "label");
    let current = shared.as_deref().and_then(lcc_catalog::ColorLabel::parse);
    let mixed = shared.is_none();
    let picked = form::row(ui, "Label", g.control_h, |ui, rect| {
        let d = Draw::of(ui);
        let all = lcc_catalog::ColorLabel::ALL;
        let strip = Rect::from_min_size(rect.min, vec2(g.control_h * all.len() as f32, rect.height()));
        let joints = d.joined(strip, &[all.len()]);
        let mut picked = None;
        for (l, j) in all.into_iter().zip(joints.iter()) {
            let key = format!("{l:?}").to_lowercase();
            let name = crate::i18n::color_label(&app.session.catalog, l);
            let on = current == Some(l);
            let resp = ui.interact(j.content, ui.id().with(("info-label", &key)), Sense::click());
            register(ui.ctx(), format!("label:{key}"), j.content);
            crate::access::named(&resp, egui::WidgetType::RadioButton, &name);
            d.joint(j, Mark::Chip(crate::panels::grid::label_color(l), &name), parts::state_of(&resp, Is { selected: on, enabled: true }));
            if resp.on_hover_text(&name).clicked() {
                picked = Some(if on { "none".to_string() } else { key });
            }
        }
        let note = match (current, mixed) {
            (Some(l), _) => Some(app.session.catalog.label_name(l).to_string()),
            (None, true) => Some(mixed_text().to_string()),
            _ => None,
        };
        if let Some(note) = note {
            let room = Rect::from_min_max(pos2(strip.right() + g.pad, rect.top()), rect.max);
            d.text(room, Align::Min, rect.center().y, look::parts::Text { color: s.ink_dim, ..d.body() }, &note);
        }
        picked
    });
    if let Some(label) = picked {
        let mut params = json!({"label": label});
        crate::panels::compare::target_active(app, &mut params);
        let _ = app.run("photo.label", params);
    }
}
