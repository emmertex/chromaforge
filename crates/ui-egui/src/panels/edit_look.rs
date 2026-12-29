//! The Develop panel's rows drawn with the new look (Compact - Dense): the Auto / B&W / HDR keys, the Profile
//! row and the white balance card. A child module of `edit`, so it uses that file's helpers. Each row is laid out
//! with egui (one full-width allocation per row), then painted on the kit's columns.

use egui::{Rect, Sense, Ui, pos2, vec2};
use lcc_catalog::PhotoId;
use lcc_develop::{DevelopSettings, WbMode};
use serde_json::json;

use super::{LccApp, hdr_button_tip, tool_profile_menu};
use crate::icons::Icon;
use crate::look::{self, Cols, Is, Mark, OFF, PLAIN, Style, parts};
use crate::popup_typeahead::PopupItems;
use crate::widgets::register;

/// One full-width row of `h` points and the columns of its width.
pub(crate) fn row(ui: &mut Ui, h: f32) -> (Rect, Cols, &'static Style) {
    let s = look::style_of(ui);
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::hover());
    (row, s.cols(row.width()), s)
}

/// A part of the control column on a row that starts at `top`.
pub(crate) fn control(row: Rect, cols: &Cols, top: f32, from: f32, w: f32, h: f32) -> Rect {
    Rect::from_min_size(pos2(row.left() + cols.control_x + from, top), vec2(w.max(1.0), h))
}

/// A key addressable as `button:{id}`.
fn key(ui: &Ui, rect: Rect, id: &str, label: &str, is: Is) -> egui::Response {
    register(ui.ctx(), format!("button:{id}"), rect);
    parts::key(ui, rect, id, Mark::Text(label), is)
}

/// Auto, B&W and HDR: three wide keys across the control column.
pub(crate) fn treatment_row(app: &mut LccApp, ui: &mut Ui, id: PhotoId, d: &DevelopSettings, browse: bool) {
    let (row, cols, s) = row(ui, s_h(ui, |g| g.control_h + g.pad));
    let g = &s.grid;
    // (a panel with no Profile of its own puts the profile browser first)
    let lead = if browse { g.control_h + g.step } else { 0.0 };
    if browse {
        let rect = control(row, &cols, row.top(), 0.0, g.control_h, g.control_h);
        register(ui.ctx(), "icon:profileBrowser", rect);
        if parts::key(ui, rect, "profileBrowser", Mark::Icon(Icon::ProfileGrid, crate::i18n::tr("Browse Profiles")), PLAIN).clicked() {
            app.run_reported(ui.ctx(), "panel.profiles", json!({}));
        }
    }
    let w = (cols.control_w - lead - 2.0 * g.step) / 3.0;
    let cell = |i: usize| control(row, &cols, row.top(), lead + (w + g.step) * i as f32, w, g.control_h);
    let applied = app.session.auto_is_current(id);
    if key(ui, cell(0), "auto", crate::i18n::tr("Auto"), Is { selected: false, enabled: !applied && ui.is_enabled() }).clicked() {
        app.run_reported(ui.ctx(), "develop.auto", json!({}));
        app.toast(ui.ctx(), crate::i18n::tr("Auto settings applied"));
    }
    let bw = crate::is_bw(d);
    let r = key(ui, cell(1), "treatment-bw", crate::i18n::tr("B&W"), Is { selected: bw, enabled: ui.is_enabled() })
        .on_hover_text(crate::i18n::tr("Black & White"));
    if r.clicked() {
        app.run_reported(ui.ctx(), "develop.treatment", json!({"bw": !bw}));
    }
    let r = key(ui, cell(2), "hdr", crate::i18n::tr("HDR"), Is { selected: d.hdr.enabled, enabled: ui.is_enabled() })
        .on_hover_text(hdr_button_tip(app.hdr_display_sdr));
    if r.clicked() {
        app.run_reported(ui.ctx(), "develop.hdr", json!({"enabled": !d.hdr.enabled}));
    }
}

pub(crate) fn s_h(ui: &Ui, f: impl Fn(&look::style::Grid) -> f32) -> f32 {
    f(&look::style_of(ui).grid)
}

/// The Tools row: its name in the label column, the tool profile's drop-down over half the control column, and
/// the key for the tool profiles' settings at the column's end.
pub(crate) fn tool_row(app: &mut LccApp, ui: &mut Ui) {
    let name = app.ui.settings.tool_profiles.active().label();
    let (row, cols, s) = row(ui, s_h(ui, |g| g.control_h + g.pad - g.step));
    let g = &s.grid;
    let mid = row.top() + g.control_h / 2.0;
    let draw = look::Draw::of(ui);
    draw.label(&cols, row.left(), mid, crate::i18n::tr("Tools"), s.ink);
    let half = (cols.control_w / 2.0).floor();
    let dd = control(row, &cols, row.top(), 0.0, half, g.control_h);
    let r =
        parts::dropdown(ui, dd, "toolProfile", &name, PLAIN).on_hover_text(crate::i18n::tr("Tool profile: which groups and sliders the panel shows"));
    register(ui.ctx(), "dropdown:toolProfile", dd);
    egui::Popup::menu(&r).show(|ui| tool_profile_menu(app, ui));
    let gear = control(row, &cols, row.top(), cols.control_w - g.control_h, g.control_h, g.control_h);
    register(ui.ctx(), "icon:toolProfileSettings", gear);
    let r = parts::key(ui, gear, "toolProfileSettings", Mark::Icon(Icon::Gear, crate::i18n::tr("Edit Tool Profiles…")), PLAIN);
    if r.clicked() {
        app.run_reported(ui.ctx(), "app.settings", json!({"tab": "develop"}));
    }
}

/// The Camera Profile row of a raw: its name in the label column, the profiles in a drop-down, and the key that
/// makes a profile from a colour chart at the column's end.
pub(crate) fn camera_profile_row(app: &mut LccApp, ui: &mut Ui, id: PhotoId, d: &DevelopSettings) {
    let Some(photo) = app.session.catalog.photo(id) else { return };
    if !photo.develops_raw() {
        return;
    }
    let camera = photo.meta.camera.clone();
    let rendered = app.session.media.profile_facts(id).rendered_rgb;
    let current = d.profile.camera.clone();
    let options = super::shown_camera_profile_options(&app.session.profile_hidden, &camera, &current);
    let shown = options.iter().find(|(o, _)| *o == current).map(|(_, n)| n.clone()).unwrap_or_else(|| current.clone());
    let (row, cols, s) = row(ui, s_h(ui, |g| g.control_h + g.pad - g.step));
    let g = &s.grid;
    let top = row.top();
    let draw = look::Draw::of(ui);
    // "Profile" fits the label column; the whole name is on hover, here and on the drop-down
    let title = crate::i18n::tr("Camera Profile");
    draw.label(&cols, row.left(), top + g.control_h / 2.0, crate::i18n::tr("Profile"), s.ink);
    let label = Rect::from_min_size(pos2(row.left() + cols.margin, top), vec2(cols.label_w, g.control_h));
    ui.interact(label, ui.id().with("cameraProfileTip"), Sense::hover()).on_hover_text(title);
    let dd = control(row, &cols, top, 0.0, cols.control_w - g.control_h - g.step, g.control_h);
    register(ui.ctx(), "dropdown:basicCameraProfile", dd);
    if rendered {
        parts::dropdown(ui, dd, "basicCameraProfile", crate::i18n::tr("Not used: this DNG holds rendered RGB"), OFF);
    } else {
        let r = parts::dropdown_bare(ui, dd, "basicCameraProfile", &shown, PLAIN).0.on_hover_text(format!("{title}\n{shown}"));
        let mut choice = None;
        egui::Popup::menu(&r).show(|ui| {
            for (o, n) in &options {
                let r = ui.pick_label(*o == current, n);
                register(ui.ctx(), format!("basicCameraProfile:{o}"), r.rect);
                if r.clicked() {
                    choice = Some(o.clone());
                }
            }
        });
        if let Some(choice) = choice.filter(|c| *c != current) {
            app.run_reported(ui.ctx(), crate::panels::profiles::camera_profile_command(&choice), json!({"id": choice}));
        }
    }
    let plus = control(row, &cols, top, cols.control_w - g.control_h, g.control_h, g.control_h);
    register(ui.ctx(), "icon:chartProfile", plus);
    let name = crate::i18n::tr("Create Camera Profile from Color Chart…");
    if parts::key(ui, plus, "chartProfile", Mark::Icon(Icon::Plus, name), PLAIN).clicked() {
        app.run_reported(ui.ctx(), "dialog.cameraProfile", json!({}));
    }
}

/// The white balance row inside its card: the selector key at the margin, "WB", the preset drop-down, and
/// (while the selector is armed) the sample size after it.
pub(crate) fn wb_row(app: &mut LccApp, ui: &mut Ui, d: &DevelopSettings) {
    let (row, cols, s) = row(ui, s_h(ui, |g| g.control_h + g.step));
    let g = &s.grid;
    let top = row.top();
    let mid = top + g.control_h / 2.0;
    let active = app.ui.tool == "wbPicker";
    let picker = Rect::from_min_size(pos2(row.left() + g.margin, top), vec2(g.control_h, g.control_h));
    register(ui.ctx(), "icon:wbPicker", picker);
    let name = crate::i18n::tr("White Balance Selector (W)");
    if parts::key(ui, picker, "wbPicker", Mark::Icon(Icon::Picker, name), Is { selected: active, enabled: ui.is_enabled() }).clicked() {
        if active {
            app.ui.tool.clear();
        } else if let Err(e) = app.run("tool.wbPicker", json!({})) {
            // the same as W: from Compare, Survey or the grid it opens the photo in Detail
            app.toast_error(ui.ctx(), e);
        }
    }
    look::Draw::of(ui).label(&cols, row.left(), mid, crate::i18n::tr("WB"), s.ink);
    let half = (cols.control_w / 2.0).floor();
    let dd = control(row, &cols, top, 0.0, half, g.control_h);
    let r = parts::dropdown(ui, dd, "wbMode", crate::i18n::tr(d.wb.mode.label()), PLAIN);
    register(ui.ctx(), "dropdown:wbMode", dd);
    egui::Popup::menu(&r).show(|ui| {
        for m in WbMode::ALL {
            if m == WbMode::Custom {
                continue;
            }
            if ui.selectable_label(d.wb.mode == m, crate::i18n::tr(m.label())).clicked() {
                let mode = serde_json::to_value(m).unwrap_or_default();
                app.run_reported(ui.ctx(), "develop.wb", json!({"mode": mode}));
            }
        }
    });
    if active {
        // how many pixels a click averages (#644), as Lightroom's selector toolbar offers
        let n = app.ui.wb_sample;
        let sample = control(row, &cols, top, half + g.gutter, (cols.control_w / 4.0).max(52.0), g.control_h);
        let r = parts::dropdown(ui, sample, "wbSample", &format!("{n}×{n}"), PLAIN)
            .on_hover_text(crate::i18n::tr("Sample size: the square of pixels the selector averages"));
        egui::Popup::menu(&r).show(|ui| {
            for s in crate::panels::detail::WB_SAMPLES {
                if ui.selectable_label(n == s, format!("{s}×{s}")).clicked() {
                    app.ui.wb_sample = s;
                }
            }
        });
    }
}

// ---------------------------------------------------------------------------------------------- tabbed card

/// Registers each cell of joined `rect` as `button:{reg}-{key}`.
fn register_cells(ui: &Ui, rect: Rect, reg: &str, keys: &[&str]) {
    for (j, key) in look::Draw::of(ui).joined(rect, &[keys.len()]).iter().zip(keys) {
        register(ui.ctx(), format!("button:{reg}-{key}"), j.content);
    }
}

/// Joined keys with one chosen; each cell is registered as `button:{reg}-{key}`. Returns the index clicked.
pub(crate) fn segments(ui: &Ui, rect: Rect, id: &str, keys: &[&str], labels: &[&str], chosen: Option<usize>) -> Option<usize> {
    register_cells(ui, rect, id, keys);
    let marks: Vec<Mark<'_>> = labels.iter().map(|l| Mark::Text(crate::i18n::tr(l))).collect();
    parts::segments(ui, rect, id, &marks, chosen, ui.is_enabled())
}

/// A sunken card under a strip of tabs that share the card's width and open into it. Returns the tab clicked.
pub(crate) fn tabbed_card(ui: &mut Ui, id: &'static str, tabs: &[(&str, &str)], chosen: usize, add: impl FnOnce(&mut Ui)) -> Option<usize> {
    let s = look::style_of(ui);
    let g = &s.grid;
    let panel = ui.max_rect();
    let (strip, _) = ui.allocate_exact_size(vec2(ui.available_width(), g.control_h), Sense::hover());
    let top = strip.bottom();
    let place = parts::under(ui);
    let span = [panel.left() + g.step, panel.right() - g.step];
    let cells = look::Draw::of(ui).tab_cells(span, top, tabs.len());
    for ((_, key), cell) in tabs.iter().zip(cells) {
        register(ui.ctx(), format!("button:{id}-{key}"), cell);
    }
    let names: Vec<&str> = tabs.iter().map(|(n, _)| crate::i18n::tr(n)).collect();
    let clicked = parts::tabs(ui, span, top, id, &names, chosen);
    let out = ui.scope(|ui| {
        ui.add_space(g.step);
        add(ui);
        ui.add_space(g.step);
    });
    let tray = Rect::from_min_max(pos2(span[0], top), pos2(span[1], out.response.rect.bottom()));
    let d = look::Draw::of(ui);
    let round = egui::CornerRadius { nw: 0, ne: 0, ..d.round() };
    ui.painter().set(place, look::paint::face(d.p, tray, round, &s.tray));
    clicked
}

// ---------------------------------------------------------------------------------------------- mixer

/// The target key at the panel's left margin: arms a targeted adjustment on the photo.
fn target_key(app: &mut LccApp, ui: &mut Ui, top: f32, row: Rect, key: &str, tool: &str) {
    let s = look::style_of(ui);
    let rect = Rect::from_min_size(pos2(row.left() + s.grid.margin, top), vec2(s.grid.control_h, s.grid.control_h));
    let active = app.ui.tool == tool;
    register(ui.ctx(), format!("icon:tatMixer-{key}"), rect);
    let tip = crate::i18n::tr("Targeted adjustment: drag up/down on the photo to adjust the colours there");
    if parts::key(ui, rect, format!("tatMixer-{key}"), Mark::Icon(Icon::PhotoTarget, tip), Is { selected: active, enabled: ui.is_enabled() })
        .clicked()
    {
        super::set_tat(app, ui.ctx(), tool, active);
    }
}

/// The Adjust row: its name in the label column and HSL / Color across the track's width.
fn adjust_row(app: &mut LccApp, ui: &mut Ui) {
    let (row, cols, s) = row(ui, s_h(ui, |g| g.control_h + g.step));
    let g = &s.grid;
    look::Draw::of(ui).label(&cols, row.left(), row.top() + g.control_h / 2.0, crate::i18n::tr("Adjust"), s.ink);
    let rect = control(row, &cols, row.top(), 0.0, cols.track_w, g.control_h);
    let at = super::MIXER_ADJUST.iter().position(|(_, k)| *k == app.ui.mixer_adjust).unwrap_or(0);
    let keys: Vec<&str> = super::MIXER_ADJUST.iter().map(|(_, k)| *k).collect();
    let labels: Vec<&str> = super::MIXER_ADJUST.iter().map(|(l, _)| *l).collect();
    if let Some(i) = segments(ui, rect, "mixerAdjust", &keys, &labels, Some(at)).filter(|i| *i < keys.len()) {
        app.ui.mixer_adjust = keys.get(i).map(|k| k.to_string()).unwrap_or_default();
    }
}

/// The Color Mixer's HSL view: Adjust, the group strip with its target key, then the band sliders.
pub(crate) fn mixer(app: &mut LccApp, ui: &mut Ui, d: &DevelopSettings) {
    adjust_row(app, ui);
    super::drop_hidden_mixer_tool(app);
    if app.ui.mixer_adjust == "color" {
        mixer_by_color(app, ui, d);
        return;
    }
    let groups = super::MIXER_GROUPS;
    let (row, cols, s) = row(ui, s_h(ui, |g| g.control_h + g.step));
    let g = &s.grid;
    let at = groups.iter().position(|(_, k)| *k == app.ui.mixer_group).unwrap_or(0);
    let rect = control(row, &cols, row.top(), 0.0, cols.track_w, g.control_h);
    let keys: Vec<&str> = groups.iter().map(|(_, k)| *k).collect();
    // a narrow panel takes the short words
    let narrow = cols.track_w / groups.len() as f32 <= 64.0;
    let labels: Vec<&str> = groups
        .iter()
        .map(|(l, _)| match (*l, narrow) {
            ("Saturation", true) => "Sat",
            ("Luminance", true) => "Lum",
            (l, _) => l,
        })
        .collect();
    if let Some(i) = segments(ui, rect, "mixerGroup", &keys, &labels, Some(at)).filter(|i| *i < keys.len()) {
        app.ui.mixer_group = keys.get(i).map(|k| k.to_string()).unwrap_or_default();
        super::drop_hidden_mixer_tool(app);
    }
    let shown: &[(&str, &str)] = match app.ui.mixer_group.as_str() {
        "sat" => &groups[1..2],
        "lum" => &groups[2..3],
        "all" => &groups[..3],
        _ => &groups[..1],
    };
    let all = shown.len() > 1;
    if !all && let Some((_, key)) = shown.first() {
        target_key(app, ui, row.top(), row, key, &super::tat_tool(key));
    }
    for (label, key) in shown {
        if all {
            // the group's heading with its own target key
            let (hrow, hcols, _) = self::row(ui, g.control_h + g.step);
            target_key(app, ui, hrow.top(), hrow, key, &super::tat_tool(key));
            let draw = look::Draw::of(ui);
            let room = Rect::from_min_size(pos2(hrow.left() + hcols.control_x, hrow.top()), vec2(hcols.control_w, g.control_h));
            draw.text(room, egui::Align::Min, room.center().y, draw.strong(), crate::i18n::tr(label));
            register(ui.ctx(), format!("mixerHeading:{key}"), room);
        }
        for (band, name) in lcc_develop::MIXER_BANDS.iter().zip(super::BAND_NAMES) {
            super::control_as(app, ui, d, &format!("mixer.{band}.{key}"), true, Some(name));
        }
    }
}

/// The Mixer by colour (and a B&W photo's mix): a dot per colour, the target keys, then that colour's sliders.
pub(crate) fn mixer_by_color(app: &mut LccApp, ui: &mut Ui, d: &DevelopSettings) {
    let bands = lcc_develop::MIXER_BANDS;
    let sel = bands.iter().position(|b| *b == app.ui.mixer_mode).unwrap_or(0);
    let (row, cols, s) = row(ui, s_h(ui, |g| g.control_h + g.step));
    let g = &s.grid;
    // a dot per colour across the control column
    let n = bands.len().max(1) as f32;
    for (i, b) in bands.iter().enumerate() {
        let cell =
            Rect::from_min_size(pos2(row.left() + cols.control_x + cols.control_w / n * i as f32, row.top()), vec2(cols.control_w / n, g.control_h));
        let resp = ui.interact(cell, ui.id().with(("mixer-band", i)), Sense::click());
        crate::widgets::announce(&resp, crate::i18n::tr(b));
        register(ui.ctx(), format!("mixerBand:{b}"), cell);
        let c = cell.center();
        if let Some(col) = crate::widgets::BAND_COLORS.get(i) {
            ui.painter().circle_filled(c, 8.0, crate::widgets::hex(col));
        }
        if i == sel {
            ui.painter().circle_stroke(c, 10.0, egui::Stroke::new(1.5, s.ink));
        } else if resp.hovered() {
            ui.painter().circle_stroke(c, 10.0, egui::Stroke::new(1.0, s.ink_dim));
        }
        if resp.clicked() {
            app.ui.mixer_mode = b.to_string();
        }
    }
    // targeted adjustment: pick the attribute, then drag on the photo
    let bw = crate::is_bw(d);
    let items: &[(&str, &str)] = if bw { &[("lum", "B&W Mix")] } else { &[("hue", "Hue"), ("sat", "Saturation"), ("lum", "Luminance")] };
    let (trow, tcols, _) = self::row(ui, g.control_h + g.step);
    let strip = control(trow, &tcols, trow.top(), 0.0, tcols.track_w, g.control_h);
    let at = items.iter().position(|(k, _)| app.ui.tool == super::tat_tool(k));
    let keys: Vec<&str> = items.iter().map(|(k, _)| *k).collect();
    let labels: Vec<&str> = items.iter().map(|(_, l)| *l).collect();
    for (j, k) in look::Draw::of(ui).joined(strip, &[keys.len()]).iter().zip(&keys) {
        register(ui.ctx(), format!("button:tatMixer-{k}"), j.content);
    }
    let marks: Vec<Mark<'_>> = labels.iter().map(|l| Mark::Text(crate::i18n::tr(l))).collect();
    if let Some(i) = parts::segments(ui, strip, "tatMixer", &marks, at, ui.is_enabled())
        && let Some(k) = keys.get(i)
    {
        let tool = super::tat_tool(k);
        let active = app.ui.tool == tool;
        super::set_tat(app, ui.ctx(), &tool, active);
    }
    // the target mark at the margin names what the strip does
    let mark = Rect::from_min_size(pos2(trow.left() + g.margin, trow.top()), vec2(g.control_h, g.control_h));
    look::Draw::of(ui).icon(mark.center(), g.icon, Icon::PhotoTarget, s.icon);
    let b = bands.get(sel).copied().unwrap_or("red");
    if bw {
        let (arow, acols, _) = self::row(ui, g.control_h + g.step);
        let auto = control(arow, &acols, arow.top(), 0.0, 60.0, g.control_h);
        register(ui.ctx(), "button:bwAuto", auto);
        if parts::key(ui, auto, "bwAuto", Mark::Text(crate::i18n::tr("Auto")), PLAIN)
            .on_hover_text(crate::i18n::tr("Set the mix from the photo's colours"))
            .clicked()
        {
            app.run_reported(ui.ctx(), "develop.autoBwMix", json!({}));
        }
        super::control(app, ui, d, &format!("bw.{b}"), true);
    } else {
        for (k, label) in [("hue", "Hue"), ("sat", "Saturation"), ("lum", "Luminance")] {
            super::control_as(app, ui, d, &format!("mixer.{b}.{k}"), true, Some(label));
        }
    }
}

// ---------------------------------------------------------------------------------------------- detail

/// The two pixel ticks under the Detail cards: Remove Hot Pixels and Fix Hot and Dead Pixels, side by side
/// from the control column, then (when the camera's map is used) what was fixed.
pub(crate) fn pixel_row(app: &mut LccApp, ui: &mut Ui, id: PhotoId, d: &DevelopSettings) {
    let (row, cols, s) = row(ui, s_h(ui, |g| g.tick_row + g.pad));
    let g = &s.grid;
    let y = row.top() + g.tick_row / 2.0;
    let x = row.left() + cols.control_x;
    let is = Is { selected: false, enabled: ui.is_enabled() };
    let mut outliers = d.detail.nr_outliers;
    let r = parts::tick(ui, x, y, "nrOutliers", crate::i18n::tr("Remove Hot Pixels"), false, &mut outliers, is);
    register(ui.ctx(), "check:detail.nrOutliers", r.rect);
    if r.clicked() {
        super::edit_pixels(app, ui.ctx(), super::PixelEdit::Outliers(outliers));
    }
    // hot, dead and stuck pixels this camera body has shown (its sensor map) and the clear ones in this photo
    let mut fix = d.sensor.fixes_pixels();
    let r = parts::tick(ui, x + (cols.control_w / 2.0).floor(), y, "pixelFix", crate::i18n::tr("Fix Hot and Dead Pixels"), false, &mut fix, is);
    register(ui.ctx(), "check:sensor.pixelFix", r.rect);
    if r.clicked() {
        super::edit_pixels(app, ui.ctx(), super::PixelEdit::Fix(fix));
    }
    if let Some(text) = super::pixel_fix_note(app, id) {
        let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), g.tick_row + g.pad), Sense::hover());
        let draw = look::Draw::of(ui);
        let room = Rect::from_min_max(pos2(line.left() + cols.control_x, line.top()), pos2(line.right() - g.margin, line.top() + g.tick_row));
        draw.text(room, egui::Align::Min, room.center().y, draw.dim(), &text);
    }
    highlight_row(app, ui, d);
}

/// The highlight reconstruction method: "Highlights" in the label column and a drop-down over the control column, as the
/// Classic block's combo.
fn highlight_row(app: &mut LccApp, ui: &mut Ui, d: &DevelopSettings) {
    let (row, cols, s) = row(ui, s_h(ui, |g| g.control_h + g.step));
    let g = &s.grid;
    let mid = row.top() + g.control_h / 2.0;
    look::Draw::of(ui).label(&cols, row.left(), mid, crate::i18n::tr("Highlights"), s.ink);
    let current = usize::from(d.sensor.highlight_mode());
    let dd = control(row, &cols, row.top(), 0.0, cols.track_w, g.control_h);
    let r =
        parts::dropdown(ui, dd, "sensor.highlightMode", super::highlight_name(current), PLAIN).on_hover_text(crate::i18n::tr(super::HIGHLIGHT_TIP));
    register(ui.ctx(), "dropdown:sensor.highlightMode", dd);
    let mut chosen = None;
    egui::Popup::menu(&r).show(|ui| chosen = super::highlight_menu(ui, current));
    if let Some(i) = chosen {
        super::edit_pixels(app, ui.ctx(), super::PixelEdit::Highlight(i));
    }
}

// ---------------------------------------------------------------------------------------------- witchcraft

/// The HSL curves' picker row: the key that picks a colour on the photo, and what it does.
pub(crate) fn hsl_pick_row(app: &mut LccApp, ui: &mut Ui) {
    let (row, cols, s) = row(ui, s_h(ui, |g| g.control_h + g.step));
    let g = &s.grid;
    let pick = app.ui.tool == "hslPick";
    let key = Rect::from_min_size(pos2(row.left() + g.margin, row.top()), vec2(g.control_h, g.control_h));
    register(ui.ctx(), "icon:hslPick", key);
    let tip = crate::i18n::tr("Pick a colour from the photo to add its hue to the curve");
    let hint = crate::i18n::tr("Pick a colour from the photo");
    if parts::key(ui, key, "hslPick", Mark::Icon(Icon::Picker, tip), Is { selected: pick, enabled: ui.is_enabled() }).clicked() {
        app.ui.tool = if pick { String::new() } else { "hslPick".into() };
    }
    let draw = look::Draw::of(ui);
    let room = Rect::from_min_size(pos2(row.left() + cols.control_x, row.top()), vec2(cols.control_w, g.control_h));
    draw.text(room, egui::Align::Min, room.center().y, draw.dim(), hint);
}

// ---------------------------------------------------------------------------------------------- tone curve

/// The Tone Curve's footer: "Point Curve" in the label column, the preset drop-down, and Reset at the end of
/// the control column.
pub(crate) fn curve_footer_row(app: &mut LccApp, ui: &mut Ui, d: &DevelopSettings, target: super::CurveTarget) {
    let (row, cols, s) = row(ui, s_h(ui, |g| g.control_h + g.step));
    let g = &s.grid;
    let mid = row.top() + g.control_h / 2.0;
    look::Draw::of(ui).label(&cols, row.left(), mid, crate::i18n::tr("Point Curve"), s.ink);
    let (current, label) = super::curve_preset_state(app, d, target);
    let reset_w = 56.0_f32.min(cols.control_w / 3.0);
    let dd = control(row, &cols, row.top(), 0.0, (cols.control_w - reset_w - g.step).floor(), g.control_h);
    let preset_id = target.widget("Preset");
    let r = parts::dropdown(ui, dd, &preset_id, &label, PLAIN);
    register(ui.ctx(), format!("dropdown:{preset_id}"), dd);
    egui::Popup::menu(&r).show(|ui| super::curve_preset_menu(app, ui, target, current.clone()));
    let reset = control(row, &cols, row.top(), cols.control_w - reset_w, reset_w, g.control_h);
    let reset_id = target.widget("Reset");
    register(ui.ctx(), format!("button:{reset_id}"), reset);
    if parts::key(ui, reset, &reset_id, Mark::Text(crate::i18n::tr("Reset")), PLAIN)
        .on_hover_text(crate::i18n::tr(super::curve_reset_tip(target)))
        .clicked()
    {
        super::reset_curves(app, ui.ctx(), target);
    }
}

// ---------------------------------------------------------------------------------------------- rows for cards

/// A row of joined keys in a card, from the control column across the track's width, with an optional name in
/// the label column. Each key is registered `button:{id}-{key}`; `per_row` keys share a line (the rest wrap).
/// Returns the index clicked.
pub(crate) fn choice_row(ui: &mut Ui, id: &str, items: &[(&str, &str)], active: Option<usize>, name: Option<&str>, per_row: usize) -> Option<usize> {
    let s = look::style_of(ui);
    let g = &s.grid;
    let lines = items.len().div_ceil(per_row.max(1)).max(1);
    let h = g.control_h * lines as f32 + g.step * lines as f32 - if lines > 1 { g.step } else { 0.0 };
    let (row, cols, _) = self::row(ui, h + if lines > 1 { g.step } else { 0.0 });
    if let Some(name) = name {
        look::Draw::of(ui).label(&cols, row.left(), row.top() + g.control_h / 2.0, crate::i18n::tr(name), s.ink);
        let label = Rect::from_min_size(pos2(row.left() + cols.margin, row.top()), vec2(cols.label_w, g.slider_row));
        register(ui.ctx(), format!("label:{id}"), label);
    }
    let rect = control(row, &cols, row.top(), 0.0, cols.track_w, h);
    let marks: Vec<Mark<'_>> = items.iter().map(|(l, _)| Mark::Text(crate::i18n::tr(l))).collect();
    let per_row = per_row.max(1);
    let rows: Vec<&[Mark<'_>]> = marks.chunks(per_row).collect();
    let counts: Vec<usize> = rows.iter().map(|r| r.len()).collect();
    for (j, (_, key)) in look::Draw::of(ui).joined(rect, &counts).iter().zip(items) {
        register(ui.ctx(), format!("button:{id}-{key}"), j.content);
    }
    parts::array(ui, rect, id, &rows, active, ui.is_enabled())
}

/// A tick box in the control column with its name, on a row of its own. Returns the new value when clicked.
pub(crate) fn tick_row(ui: &mut Ui, reg: &str, text: &str, value: bool) -> Option<bool> {
    tick_row_tip(ui, reg, text, value, "")
}

/// [`tick_row`] with a tooltip (none when empty).
pub(crate) fn tick_row_tip(ui: &mut Ui, reg: &str, text: &str, value: bool, tip: &str) -> Option<bool> {
    let (row, cols, _) = row(ui, s_h(ui, |g| g.tick_row));
    let mut on = value;
    let r = parts::tick(ui, row.left() + cols.control_x, row.center().y, reg, text, false, &mut on, Is { selected: false, enabled: ui.is_enabled() });
    register(ui.ctx(), format!("check:{reg}"), r.rect);
    let r = if tip.is_empty() { r } else { r.on_hover_text(tip) };
    r.clicked().then_some(on)
}

/// A dim, wrapped note in the control column.
pub(crate) fn note(ui: &mut Ui, text: &str) {
    let s = look::style_of(ui);
    let cols = s.cols(ui.available_width());
    egui::Frame::NONE.inner_margin(egui::Margin { left: cols.control_x as i8, right: s.grid.margin as i8, top: 0, bottom: s.grid.step as i8 }).show(
        ui,
        |ui| {
            ui.add(egui::Label::new(egui::RichText::new(text).size(s.text.body).color(s.ink_dim)).wrap().halign(egui::Align::LEFT));
        },
    );
}

/// A key in the control column, `w` wide (or as wide as its words), on a row of its own.
pub(crate) fn key_row(ui: &mut Ui, id: &str, text: &str, active: bool, w: Option<f32>) -> egui::Response {
    let (row, cols, s) = row(ui, s_h(ui, |g| g.control_h + g.step));
    let d = look::Draw::of(ui);
    let w = w.unwrap_or_else(|| d.key_w(text)).min(cols.control_w);
    let rect = control(row, &cols, row.top(), 0.0, w, s.grid.control_h);
    key(ui, rect, id, text, Is { selected: active, enabled: ui.is_enabled() })
}

/// Lens Corrections' default line: "New photos start from" and the preset's name from the left margin, the
/// Save as… key at the track's right end. True when the key is pressed.
pub(crate) fn start_from_row(ui: &mut Ui, starts_from: &str, reach: &str) -> bool {
    let (row, cols, s) = row(ui, s_h(ui, |g| g.control_h + g.step));
    let g = &s.grid;
    let key_w = look::Draw::of(ui).key_w(crate::i18n::tr("Save as…"));
    let end = row.left() + cols.control_x + cols.track_w;
    let rect = Rect::from_min_size(pos2(end - key_w, row.top()), vec2(key_w, g.control_h));
    register(ui.ctx(), "button:opticsNewPhotoDefault", rect);
    let draw = look::Draw::of(ui);
    let room = Rect::from_min_max(pos2(row.left() + g.margin, row.top()), pos2(rect.left() - g.step, row.top() + g.control_h));
    let text = format!("{} {}", crate::i18n::tr("New photos start from"), starts_from);
    draw.text(room, egui::Align::Min, room.center().y, draw.dim(), &text);
    ui.interact(room, ui.id().with("startFromTip"), egui::Sense::hover()).on_hover_text(reach);
    parts::key(ui, rect, "opticsNewPhotoDefault", Mark::Text(crate::i18n::tr("Save as…")), Is { selected: false, enabled: ui.is_enabled() })
        .on_hover_text(reach)
        .clicked()
}

/// A fold-out inside a section: the kit's bar (chevron at the left, the title) at the section's width.
/// Registered `flyout:{id}` as the old row was.
pub(crate) fn fold_row(ui: &mut Ui, id: &str, title: &str, open: bool) -> egui::Response {
    let s = look::style_of(ui);
    // a little lower than a section's bar: the sections stay the louder rows
    let h = s.grid.control_h + 2.0 * s.grid.step;
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), egui::Sense::click());
    let title = crate::i18n::tr(title);
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::CollapsingHeader, true, open, title.to_string()));
    register(ui.ctx(), format!("flyout:{id}"), r);
    let state = if resp.has_focus() {
        look::State::Focused
    } else if resp.hovered() {
        look::State::Hover
    } else {
        look::State::Normal
    };
    look::Draw::of(ui).header(r, title, open, state);
    resp
}

// ---------------------------------------------------------------------------------------------- point color

/// Point Color's body in the new look: the photo-target key and the swatches of the sampled colours, the
/// sliders of the chosen one, its range, Visualize range and Delete.
pub(crate) fn point_color(app: &mut LccApp, ui: &mut Ui, d: &DevelopSettings) {
    let n = d.point_colors.len();
    let sel = app.ui.point_color;
    let (row, cols, s) = row(ui, s_h(ui, |g| g.control_h + g.step));
    let g = &s.grid;
    let active = app.ui.tool == "pointColor";
    let full = n >= lcc_develop::MAX_POINT_COLORS;
    let picker = Rect::from_min_size(pos2(row.left() + g.margin, row.top()), vec2(g.control_h, g.control_h));
    register(ui.ctx(), "icon:pointColorPicker", picker);
    let tip = crate::i18n::tr("Sample a colour on the photo");
    if parts::key(ui, picker, "pointColorPicker", Mark::Icon(Icon::PhotoTarget, tip), Is { selected: active, enabled: !full }).clicked() {
        app.ui.tool = if active { String::new() } else { "pointColor".into() };
    }
    let mut x = row.left() + cols.control_x;
    for (i, p) in d.point_colors.iter().enumerate() {
        let r = Rect::from_min_size(pos2(x, row.top()), vec2(g.control_h, g.control_h));
        x += g.control_h + g.step;
        let resp = ui.interact(r, ui.id().with(("pointColor", i)), Sense::click());
        crate::widgets::announce(&resp, format!("{} {}", crate::i18n::tr("Point Color"), i + 1));
        register(ui.ctx(), format!("pointColor:{i}"), r);
        let swatch = super::oklch_color(p.lum, p.chroma, p.hue);
        let swatch_rect = r.shrink(g.line * 2.0);
        ui.painter().rect_filled(swatch_rect, 3.0, swatch);
        let resp = crate::color_readout::on_picker(resp, [swatch.r(), swatch.g(), swatch.b()]);
        if i == sel {
            ui.painter().rect_stroke(r, 3.0, egui::Stroke::new(1.5, s.ink), egui::StrokeKind::Inside);
        }
        if resp.clicked() {
            app.ui.point_color = i;
        }
    }
    if n == 0 {
        note(ui, crate::i18n::tr("Pick a colour on the photo"));
        return;
    }
    super::point_color_sliders(app, ui, d, sel);
    let (row, cols, _) = self::row(ui, s_h(ui, |g| g.control_h + g.step));
    let del_w = look::Draw::of(ui).key_w(crate::i18n::tr("Delete"));
    let del = Rect::from_min_size(pos2(row.left() + cols.control_x + cols.track_w - del_w, row.top()), vec2(del_w, g.control_h));
    register(ui.ctx(), "button:pointColorDelete", del);
    if parts::key(ui, del, "pointColorDelete", Mark::Text(crate::i18n::tr("Delete")), PLAIN).clicked() {
        app.run_reported(ui.ctx(), "pointColor.delete", json!({"index": sel}));
    }
    let mut v = app.ui.point_color_visualize;
    let tick = parts::tick(
        ui,
        row.left() + cols.control_x,
        row.top() + g.control_h / 2.0,
        "pointColorVisualize",
        crate::i18n::tr("Visualize range"),
        false,
        &mut v,
        Is { selected: false, enabled: ui.is_enabled() },
    );
    register(ui.ctx(), "check:pointColorVisualize", tick.rect);
    if tick.clicked() {
        app.ui.point_color_visualize = v;
    }
}

/// A row of icon keys from the left margin (`id-key` each, registered `icon:{id}-{key}`); the one equal to
/// `active` is lit. Returns the key clicked.
pub(crate) fn icon_keys<'a>(ui: &mut Ui, id: &str, items: &[(&'a str, Icon, &str)], active: &str) -> Option<&'a str> {
    let (row, _, s) = row(ui, s_h(ui, |g| g.control_h + g.step));
    let g = &s.grid;
    let mut clicked = None;
    for (i, (key, icon, tip)) in items.iter().enumerate() {
        let r = Rect::from_min_size(pos2(row.left() + g.margin + i as f32 * (g.control_h + g.step), row.top()), vec2(g.control_h, g.control_h));
        register(ui.ctx(), format!("icon:{id}-{key}"), r);
        let is = Is { selected: *key == active, enabled: ui.is_enabled() };
        if parts::key(ui, r, format!("{id}-{key}"), Mark::Icon(*icon, crate::i18n::tr(tip)), is).clicked() {
            clicked = Some(*key);
        }
    }
    clicked
}
