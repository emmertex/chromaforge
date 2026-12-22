//! The bottom toolbar in the new look (Compact - Dense): the kit's layout of joined keys, drawn with `look`.
//! The commands, widget ids and rules are the ones of `bottombar.rs`; Classic and Modern keep drawing that one.

use egui::{Rect, Sense, Ui, pos2, vec2};
use lcc_catalog::{ColorLabel, Flag};
use serde_json::json;

use super::bottombar::{VIEW_MODES, click_zoom_menu, library_grid, sort_key_label, sort_menu};
use crate::LccApp;
use crate::icons::Icon;
use crate::look::parts::state_of;
use crate::look::style::Style;
use crate::look::{Draw, Is, Mark, State};
use crate::panels::footer_table::{self, Switch, applies};
use crate::state::Zoom;
use crate::widgets::register;

/// Whether the toolbar shows its Auto Sync switch. In Develop the panel with the sliders carries its own,
/// so the toolbar's goes only where that switch was drawn in this pass (the rule of the Classic bar, from one source: with
/// Develop open and no photo there is no panel switch, so this one stays).
pub(crate) fn auto_sync_in_bar(app: &LccApp, ctx: &egui::Context) -> bool {
    applies(app, Switch::AutoSync) && !app.importing() && !super::right::sync_switch_on_screen(ctx)
}

/// One key of a group: its registered id, what it shows, its tooltip.
struct Item<'a> {
    id: String,
    mark: Mark<'a>,
    tip: &'a str,
    on: bool,
}

/// Joined keys in `rect`; returns the index clicked. Each registers `id`, and the chosen ones are drawn last.
fn group(ui: &mut Ui, d: &Draw<'_>, rect: Rect, items: &[Item<'_>], enabled: bool) -> Option<usize> {
    let joints = d.joined(rect, &[items.len()]);
    let mut clicked = None;
    let mut states = Vec::new();
    for (i, it) in items.iter().enumerate() {
        let Some(j) = joints.get(i) else { continue };
        register(ui.ctx(), it.id.clone(), j.content);
        let tip = crate::i18n::tr(it.tip);
        let resp = ui.interact(j.content, egui::Id::new(("bar-key", &it.id)), if enabled { Sense::click() } else { Sense::hover() });
        resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, enabled, it.on, tip));
        let state = state_of(&resp, Is { selected: it.on, enabled });
        if resp.clicked() {
            clicked = Some(i);
        }
        if !tip.is_empty() {
            resp.on_hover_text(tip);
        }
        states.push((i, it.on, state));
    }
    for (i, _, st) in states.iter().filter(|s| !s.1).chain(states.iter().filter(|s| s.1)) {
        if let (Some(j), Some(it)) = (joints.get(*i), items.get(*i)) {
            d.joint(j, it.mark, *st);
        }
    }
    clicked
}

/// A key of its own.
fn key(ui: &mut Ui, d: &Draw<'_>, rect: Rect, id: &str, mark: Mark<'_>, tip: &str, on: bool, enabled: bool) -> egui::Response {
    register(ui.ctx(), id.to_owned(), rect);
    let tip = crate::i18n::tr(tip);
    let resp = ui.interact(rect, egui::Id::new(("bar-key", id)), if enabled { Sense::click() } else { Sense::hover() });
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, enabled, on, tip));
    d.key(rect, mark, state_of(&resp, Is { selected: on, enabled }));
    if tip.is_empty() { resp } else { resp.on_hover_text(tip) }
}

/// A slider at the bar's right end: a track and a wheel, as wide as `rect`.
fn slider(ui: &mut Ui, s: &Style, rect: Rect, id: &str, name: &str, share: f32) -> Option<f32> {
    let resp = ui.interact(rect, egui::Id::new(("bar-slider", id)), Sense::click_and_drag());
    crate::widgets::announce(&resp, crate::i18n::tr(name));
    register(ui.ctx(), id.to_owned(), rect);
    let state = state_of(&resp, Is { selected: false, enabled: true });
    let track = Rect::from_center_size(rect.center(), vec2(rect.width() - s.wheel[0], s.grid.track_h));
    let painter = ui.painter().clone();
    crate::look::paint::track(&painter, s, track, &[s.icon, s.icon], None, share, true);
    crate::look::paint::thumb(
        &painter,
        s,
        track.left() + track.width() * share.clamp(0.0, 1.0),
        rect.center().y,
        crate::look::paint::Grip { state, moved: true },
    );
    let pos = resp.interact_pointer_pos().filter(|_| resp.dragged() || resp.clicked())?;
    (track.width() > 0.0).then(|| ((pos.x - track.left()) / track.width()).clamp(0.0, 1.0))
}

pub(crate) fn show(app: &mut LccApp, ui: &mut Ui, s: &'static Style) {
    let g = s.grid;
    egui::Panel::bottom("bottom_bar").exact_size(g.footer_h).frame(egui::Frame::NONE).show(ui, |ui| {
        let bar = ui.max_rect();
        let painter = ui.painter().clone();
        let d = Draw::new(&painter, s);
        d.bar(bar);
        let kh = g.footer_key;
        let cy = bar.center().y;
        let (left_x, right_x) = (bar.left() + g.margin, bar.right() - g.margin);
        let at = |x: f32, w: f32| Rect::from_min_size(pos2(x, cy - kh / 2.0), vec2(w, kh));

        // ---- the right end, from the edge in
        let mut right = right_x;
        let place = |w: f32, right: &mut f32| {
            *right -= w;
            at(*right, w)
        };
        if auto_sync_in_bar(app, ui.ctx()) && bar.width() >= 360.0 {
            let on = app.session.auto_sync;
            let name = crate::i18n::tr("Auto Sync");
            let w = d.wide(name) + g.step + g.switch_w;
            let r = place(w, &mut right);
            let resp = ui.interact(r, egui::Id::new("bar-auto-sync"), Sense::click());
            resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Checkbox, true, on, name));
            register(ui.ctx(), "toggle:autoSync".to_owned(), r);
            let state = state_of(&resp, Is { selected: false, enabled: true });
            let sw = Rect::from_center_size(pos2(r.right() - g.switch_w / 2.0, cy), vec2(g.switch_w, g.switch_h));
            d.switch(sw, on, state);
            d.text(Rect::from_min_max(r.min, pos2(sw.left() - g.step, r.bottom())), egui::Align::Min, cy, d.body(), name);
            let tip = if on { "Auto Sync is on: edits change every selected photo" } else { "Auto Sync is off: edits change the active photo only" };
            if resp.on_hover_text(crate::i18n::tr(tip)).clicked() {
                app.run_reported(ui.ctx(), "develop.autoSync", json!({"on": !on}));
            }
            right -= g.gutter;
        }
        let compact_zoom = bar.width() < 360.0 + 2.0 * g.margin;
        let mut left_limit = right;
        if applies(app, Switch::AutoAdvance) {
            let r = place(kh, &mut right);
            if key(
                ui,
                &d,
                r,
                "icon:autoAdvance",
                Mark::Icon(Icon::ChevronRight, "Auto Advance"),
                "Auto Advance after rating or flagging",
                app.ui.auto_advance,
                true,
            )
            .clicked()
            {
                app.run_reported(ui.ctx(), "view.autoAdvance", json!({}));
            }
            right -= g.step;
        }
        if applies(app, Switch::FilmSize) {
            let r = place(110.0, &mut right);
            let share = ((app.ui.film_height() - 100.0) / 140.0).clamp(0.0, 1.0);
            if let Some(f) = slider(ui, s, r, "slider:filmSize", "Filmstrip size", share) {
                app.ui.film_height = crate::state::FILM_HEIGHT.clamp(100.0 + f * 140.0);
            }
        } else if [Switch::BeforeAfter, Switch::FaceBoxes, Switch::Filmstrip, Switch::Zoom].into_iter().any(|s| applies(app, s)) {
            let mut items = Vec::new();
            if applies(app, Switch::Filmstrip) {
                items.push(Item {
                    id: "icon:filmstrip".into(),
                    mark: Mark::Icon(Icon::Filmstrip, "Filmstrip"),
                    tip: "Filmstrip (/)",
                    on: app.ui.filmstrip,
                });
            }
            if applies(app, Switch::FaceBoxes) {
                items.push(Item {
                    id: "icon:faceBoxes".into(),
                    mark: Mark::Icon(Icon::FaceBox, "Face boxes"),
                    tip: "Face boxes",
                    on: app.ui.face_boxes,
                });
            }
            if applies(app, Switch::BeforeAfter) {
                items.push(Item {
                    id: "icon:beforeAfter".into(),
                    mark: Mark::Icon(Icon::BeforeAfter, "Before and after"),
                    tip: "Before/After (Y)",
                    on: app.ui.before_after.is_layout(),
                });
            }
            if !items.is_empty() {
                let r = place(items.len() as f32 * kh, &mut right);
                if let Some(i) = group(ui, &d, r, &items, true) {
                    let cmd = match items.get(i).map(|it| it.id.as_str()) {
                        Some("icon:filmstrip") => "view.filmstrip",
                        Some("icon:faceBoxes") => "view.faceBoxes",
                        _ => "view.beforeAfter",
                    };
                    app.run_reported(ui.ctx(), cmd, json!({}));
                }
                right -= g.gutter;
            }
            let list = 2.0 * g.number_w;
            if applies(app, Switch::Zoom) {
                let r = place(list, &mut right);
                let text = match app.ui.zoom {
                    Zoom::Fit => "Fit".to_string(),
                    Zoom::Fill => "Fill".to_string(),
                    Zoom::Percent(p) => format!("{p:.0}%"),
                };
                let resp = ui.interact(r, egui::Id::new("bar-zoom"), Sense::click());
                register(ui.ctx(), "dropdown:zoom".to_owned(), r);
                resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::ComboBox, true, &text));
                d.dropdown(r, crate::i18n::tr(&text), state_of(&resp, Is { selected: false, enabled: true }));
                egui::Popup::menu(&resp).show(|ui| {
                    for (label, z) in [
                        ("Fit", Zoom::Fit),
                        ("Fill", Zoom::Fill),
                        ("50%", Zoom::Percent(50.0)),
                        ("100%", Zoom::Percent(100.0)),
                        ("200%", Zoom::Percent(200.0)),
                        ("400%", Zoom::Percent(400.0)),
                    ] {
                        if ui.selectable_label(app.ui.zoom == z, crate::i18n::tr(label)).clicked() {
                            app.ui.zoom = z;
                            app.ui.pan = (0.5, 0.5);
                        }
                    }
                });
                if !compact_zoom {
                    right -= g.step;
                    let r = place(list, &mut right);
                    let text = crate::i18n::tr_format!("Click {}:1", app.ui.click_zoom_whole / 100);
                    let resp = ui.interact(r, egui::Id::new("bar-click-zoom"), Sense::click());
                    register(ui.ctx(), "dropdown:clickZoom".to_owned(), r);
                    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::ComboBox, true, &text));
                    d.dropdown(r, &text, state_of(&resp, Is { selected: false, enabled: true }));
                    egui::Popup::menu(&resp).show(|ui| click_zoom_menu(app, ui));
                }
            }
        } else if applies(app, Switch::ThumbSize) {
            let r = place(110.0, &mut right);
            let (min, max) = (crate::state::THUMB_SIZE_MIN, crate::state::THUMB_SIZE_MAX);
            let share = if max > min { ((app.ui.thumb_size - min) / (max - min)).clamp(0.0, 1.0) } else { 0.0 };
            if let Some(f) = slider(ui, s, r, "slider:thumbSize", "Thumbnail size", share) {
                app.ui.thumb_size = min + f * (max - min);
            }
            if library_grid(app) && bar.width() >= 760.0 {
                right -= g.gutter;
                let items: Vec<Item<'_>> = [
                    ("slideshowPlay", Icon::Play, "Impromptu Slideshow"),
                    ("navNext", Icon::ChevronRight, "Next Photo"),
                    ("navPrevious", Icon::ChevronLeft, "Previous Photo"),
                    ("rotateRight", Icon::RotateRight, "Rotate Right"),
                    ("rotateLeft", Icon::RotateLeft, "Rotate Left"),
                ]
                .into_iter()
                .map(|(id, icon, tip)| Item { id: format!("icon:{id}"), mark: Mark::Icon(icon, tip), tip, on: false })
                .collect();
                let r = place(items.len() as f32 * kh, &mut right);
                if let Some(i) = group(ui, &d, r, &items, true) {
                    let cmd = ["view.slideshow", "library.next", "library.previous", "photo.rotateRight", "photo.rotateLeft"];
                    if let Some(c) = cmd.get(i) {
                        app.run_reported(ui.ctx(), c, json!({}));
                    }
                }
            }
        }
        // what the left end and the middle need before the overlay switches may take room
        let active = app.session.active().and_then(|id| app.session.catalog.photo(id).map(|p| (p.rating, p.flag, p.label)));
        let (rating, flag, label) = active.unwrap_or((0, Flag::None, None));
        let library = app.ui.module == crate::module::ModuleId::Library;
        let labels = library;
        let has_clip = app.session.clipboard.is_some();
        let copy_text = crate::i18n::tr(if has_clip { "Paste Edit Settings" } else { "Copy Edit Settings" });
        let stars_w = d.stars_w();
        let copy_w = d.key_w(copy_text);
        let tail = if labels {
            5.0 * kh
        } else if !library {
            copy_w + g.step + kh
        } else {
            0.0
        };
        let need = stars_w + g.gutter + 3.0 * kh + if tail > 0.0 { g.gutter + tail } else { 0.0 };
        // the overlay switches (Info Overlay, Show changes, Eye Focus Strip, Clipping, Focus Point), left of the others; the ones
        // the window has no room for are in a menu at their left end
        let overlays = footer_table::overlays(app);
        let shown = footer_table::keys_that_fit(
            right - left_x,
            (if library_grid(app) { 520.0 } else { 270.0 }) + g.gutter + need + g.gutter,
            kh,
            0.0,
            overlays.len(),
        );
        if let Some(shown) = shown {
            right -= g.gutter;
            let blink = footer_table::eye_blink(app, ui.ctx());
            let (now, rest) = overlays.split_at(shown);
            let tips: Vec<String> = now.iter().map(|d| d.tooltip(ui, app)).collect();
            let items: Vec<Item<'_>> = now
                .iter()
                .zip(&tips)
                .map(|(d, tip)| Item { id: format!("icon:{}", d.id), mark: Mark::Icon(d.icon, crate::i18n::tr(d.label)), tip, on: d.on })
                .collect();
            if !items.is_empty() {
                let r = place(items.len() as f32 * kh, &mut right);
                let clicked = group(ui, &d, r, &items, true);
                if let Some(i) = now.iter().position(|d| footer_table::blinks(d.id)) {
                    // the key's own part of the joined group (the keys are as wide as they are tall, side by side)
                    let key_rect = Rect::from_min_size(pos2(r.left() + i as f32 * kh, r.top()), vec2(kh, r.height()));
                    footer_table::paint_blink(ui.painter(), key_rect, blink, s.accent);
                }
                if let Some(d) = clicked.and_then(|i| now.get(i)) {
                    app.run_reported(ui.ctx(), d.command, json!({}));
                }
            }
            if !rest.is_empty() {
                let r = place(kh, &mut right);
                let resp = key(ui, &d, r, "icon:moreSwitches", Mark::Icon(Icon::More, "More"), "More", false, true);
                if rest.iter().any(|d| footer_table::blinks(d.id)) {
                    footer_table::paint_blink(ui.painter(), r, blink, s.accent);
                }
                let mut run = None;
                egui::Popup::menu(&resp).show(|ui| run = footer_table::more_menu(ui, rest));
                if let Some(command) = run {
                    app.run_reported(ui.ctx(), command, json!({}));
                }
            }
        }
        left_limit = left_limit.min(right) - g.gutter;

        // ---- the left end: the views, then sort
        let mut x = left_x;
        let room = left_limit - left_x;
        if room >= 270.0 {
            let items: Vec<Item<'_>> = VIEW_MODES
                .iter()
                .map(|(id, icon, mode, tip)| Item { id: format!("icon:{id}"), mark: Mark::Icon(*icon, tip), tip, on: app.ui.view == *mode })
                .collect();
            let r = at(x, items.len() as f32 * kh);
            if let Some(i) = group(ui, &d, r, &items, true)
                && let Some((id, ..)) = VIEW_MODES.get(i)
            {
                app.run_reported(ui.ctx(), &format!("view.{id}"), json!({}));
            }
            x = r.right() + g.gutter;
            let grid = library_grid(app);
            if grid {
                let r = at(x, kh);
                if key(ui, &d, r, "icon:painter", Mark::Icon(Icon::Brush, "Painter"), "Painter (⌥⌘K)", app.ui.lib.painter.is_some(), true).clicked()
                {
                    app.run_reported(ui.ctx(), "tool.painter", json!({}));
                }
                x = r.right() + g.step;
            }
            if grid && room >= 520.0 {
                let label = format!("{}: {}", crate::i18n::tr("Sort"), crate::i18n::tr(sort_key_label(app.session.sort.key)));
                let r = at(x, d.wide(&label) + 2.0 * g.pad + g.tick + 2.0 * g.step);
                let resp = ui.interact(r, egui::Id::new("bar-sort"), Sense::click());
                register(ui.ctx(), "dropdown:sortLabel".to_owned(), r);
                resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::ComboBox, true, &label));
                d.dropdown(r, &label, state_of(&resp, Is { selected: false, enabled: true }));
                egui::Popup::menu(&resp).show(|ui| sort_menu(app, ui));
                x = r.right() + g.gutter;
            } else {
                let r = at(x, kh);
                let resp = key(ui, &d, r, "icon:sort", Mark::Icon(Icon::Sort, "Sort"), "Sort", false, true);
                egui::Popup::menu(&resp).show(|ui| sort_menu(app, ui));
                x = r.right() + g.gutter;
            }
        } else {
            let current = VIEW_MODES.iter().find(|(_, _, mode, _)| *mode == app.ui.view).map_or(Icon::More, |(_, icon, _, _)| *icon);
            let r = at(x, kh + g.pad);
            let resp = key(ui, &d, r, "icon:viewOptions", Mark::Icon(current, "View"), "View", true, true);
            egui::Popup::menu(&resp).show(|ui| {
                for &(id, _, mode, label) in VIEW_MODES {
                    if ui.selectable_label(app.ui.view == mode, crate::i18n::tr(label)).clicked() {
                        app.run_reported(ui.ctx(), &format!("view.{id}"), json!({}));
                        ui.close();
                    }
                }
                ui.separator();
                crate::widgets::menu_button(ui, crate::i18n::tr("Sort"), |ui| sort_menu(app, ui));
            });
            x = r.right() + g.gutter;
        }

        // ---- the middle: the open photo's marks, as far as there is room
        let span = left_limit - x;
        if span < stars_w {
            return;
        }
        let (with_flags, with_tail) = (span >= stars_w + g.gutter + 3.0 * kh, span >= need);
        let mut cx = ((bar.center().x - need / 2.0 - 2.0 * g.gutter).floor()).clamp(x, (left_limit - need.min(span)).max(x));
        // stars
        let srect = at(cx, stars_w);
        let mut hover = 0usize;
        let mut set = None;
        for i in 0..5usize {
            let cell =
                Rect::from_min_size(pos2(srect.left() + g.pad - g.step / 2.0 + i as f32 * (g.icon + g.step), srect.top()), vec2(g.icon + g.step, kh));
            let n = i as u8 + 1;
            register(ui.ctx(), format!("star:bottom:{n}"), cell);
            let resp = ui.interact(cell, egui::Id::new(("bar-star", n)), Sense::click());
            crate::access::named(&resp, egui::WidgetType::RadioButton, &format!("{} {}", crate::i18n::tr("Rating"), n));
            if resp.hovered() {
                hover = usize::from(n);
            }
            if resp.clicked() {
                set = Some(if rating == n { 0 } else { n });
            }
        }
        d.stars(srect, usize::from(rating), hover, if hover > 0 { State::Hover } else { State::Normal });
        if let Some(r) = set {
            let mut params = json!({"rating": r});
            super::compare::target_active(app, &mut params);
            app.run_reported(ui.ctx(), "photo.rate", params);
        }
        cx = srect.right() + g.gutter;
        if with_flags {
            let items = [
                ("flag:unflag", Mark::Icon(Icon::Circle, "Unflagged"), "Unflagged", flag == Flag::None),
                ("flag:pick", Mark::Icon(if flag == Flag::Pick { Icon::FlagPickFilled } else { Icon::FlagPick }, "Pick"), "Pick", flag == Flag::Pick),
                ("flag:reject", Mark::Icon(Icon::FlagReject, "Reject"), "Reject", flag == Flag::Reject),
            ]
            .map(|(id, mark, tip, on)| Item { id: id.to_owned(), mark, tip, on });
            let r = at(cx, 3.0 * kh);
            if let Some(i) = group(ui, &d, r, &items, true) {
                let f = ["none", "pick", "reject"].get(i).copied().unwrap_or("none");
                let mut params = json!({"flag": f});
                super::compare::target_active(app, &mut params);
                app.run_reported(ui.ctx(), "photo.flag", params);
            }
            cx = r.right() + g.gutter;
        }
        if with_flags && with_tail && labels {
            let all = [
                (ColorLabel::Red, "red", "Red"),
                (ColorLabel::Yellow, "yellow", "Yellow"),
                (ColorLabel::Green, "green", "Green"),
                (ColorLabel::Blue, "blue", "Blue"),
                (ColorLabel::Purple, "purple", "Purple"),
            ];
            let items: Vec<Item<'_>> = all
                .iter()
                .enumerate()
                .map(|(i, (l, key, name))| Item {
                    id: format!("toolbarLabel:{key}"),
                    mark: Mark::Chip(s.labels.get(i).copied().unwrap_or(s.icon), name),
                    tip: name,
                    on: label == Some(*l),
                })
                .collect();
            let r = at(cx, 5.0 * kh);
            if let Some(i) = group(ui, &d, r, &items, true)
                && let Some((l, key, _)) = all.get(i)
            {
                let mut params = json!({"label": if label == Some(*l) { "none" } else { key }});
                super::compare::target_active(app, &mut params);
                app.run_reported(ui.ctx(), "photo.label", params);
            }
        } else if with_flags && with_tail && !library {
            let r = at(cx, copy_w);
            if key(ui, &d, r, "button:copySettings", Mark::Text(copy_text), copy_text, false, active.is_some()).clicked() {
                super::bottombar::copy_or_paste_settings(app, ui.ctx(), has_clip);
            }
            let r = at(r.right() + g.step, kh);
            if key(ui, &d, r, "icon:copyGear", Mark::Icon(Icon::Gear, "Copy Settings…"), "Copy Settings…", false, true).clicked() {
                app.run_reported(ui.ctx(), "dialog.copySettings", json!({}));
            }
        }
    });
}
