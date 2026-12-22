use crate::popup_typeahead::PopupItems;
use egui::{Align2, Color32, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use lcc_catalog::Flag;
use serde_json::json;

use crate::LccApp;
use crate::icons::{Icon, paint};
use crate::panels::footer_table::{self, Switch, applies};
use crate::state::ViewMode;
use crate::theme::Tokens;
use crate::widgets::{icon_button, register};

pub(super) const VIEW_MODES: &[(&str, Icon, ViewMode, &str)] = &[
    ("photoGrid", Icon::GridPhoto, ViewMode::PhotoGrid, "Photo Grid"),
    ("squareGrid", Icon::GridSquare, ViewMode::SquareGrid, "Square Grid"),
    ("detail", Icon::Single, ViewMode::Detail, "Detail"),
    ("compare", Icon::Compare, ViewMode::Compare, "Compare"),
    ("survey", Icon::Survey, ViewMode::Survey, "Survey"),
    ("people", Icon::People, ViewMode::People, "People"),
];

const SWITCH_ROOM: &str = "bottomBarAutoSyncRoom";

fn auto_sync_labelled(room: Option<f32>, label_extra: f32) -> bool {
    room.is_some_and(|room| room.is_finite() && room >= label_extra)
}

fn auto_sync_label_extra(ui: &egui::Ui, t: &Tokens) -> f32 {
    let label = crate::i18n::tr("Auto Sync");
    ui.painter().layout_no_wrap(label.to_string(), t.font(12.0), t.text_label).size().x + SWITCH_LABEL_PAD
}

const SWITCH_LABEL_PAD: f32 = 8.0;
pub(crate) const SWITCH_RADIUS: f32 = 4.0;

/// The footer's Auto Sync switch shows in Compact, except where the Develop panel's own switch is on screen.
fn footer_switch_shown(app: &LccApp, ctx: &egui::Context) -> bool {
    applies(app, Switch::AutoSync) && !app.importing() && !super::right::sync_switch_on_screen(ctx)
}

pub fn show(app: &mut LccApp, ui: &mut egui::Ui) {
    if let Some(s) = crate::look::dense(ui) {
        return super::bottombar_dense::show(app, ui, s);
    }
    let t = Tokens::get(ui.ctx());
    egui::Panel::bottom("bottom_bar")
        .exact_size(t.bottom_bar_h)
        .frame(egui::Frame::NONE.fill(t.chrome).inner_margin(egui::Margin { left: 12, right: 12, top: 0, bottom: 0 }))
        .show(ui, |ui| {
            let full = ui.max_rect();
            let room_id = egui::Id::new(SWITCH_ROOM);
            let extra = auto_sync_label_extra(ui, &t);
            let labelled = auto_sync_labelled(ui.ctx().data(|d| d.get_temp::<f32>(room_id)), extra);
            let (right_start, label_drawn) = right_side(app, ui, full, labelled);
            let right_start_bare = if label_drawn { right_start + extra } else { right_start };
            let left_rect = Rect::from_min_max(full.min, pos2((right_start - 12.0).max(full.left()), full.bottom()));
            let mut left_ui = ui.new_child(egui::UiBuilder::new().max_rect(left_rect));
            let left_end = left_ui
                .horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    if left_rect.width() >= 270.0 {
                        for &(id, icon, mode, name) in VIEW_MODES {
                            let command = format!("view.{id}");
                            if command_button(app, ui, id, icon, vec2(32.0, 32.0), app.ui.view == mode, name, &command).clicked() {
                                app.run_reported(ui.ctx(), &command, json!({}));
                            }
                        }
                        ui.add_space(10.0);
                        let (sep, _) = ui.allocate_exact_size(vec2(1.0, 22.0), Sense::hover());
                        ui.painter().rect_filled(sep, 0.0, t.button_border);
                        ui.add_space(10.0);
                        let library_grid = library_grid(app);
                        if library_grid
                            && command_button(
                                app,
                                ui,
                                "painter",
                                Icon::Brush,
                                vec2(30.0, 30.0),
                                app.ui.lib.painter.is_some(),
                                "Painter",
                                "tool.painter",
                            )
                            .clicked()
                        {
                            app.run_reported(ui.ctx(), "tool.painter", json!({}));
                        }
                        if library_grid && left_rect.width() >= 520.0 {
                            ui.add_space(6.0);
                            let label = format!("{}: {}", crate::i18n::tr("Sort"), crate::i18n::tr(sort_key_label(app.session.sort.key)));
                            let sort = crate::widgets::dropdown(ui, "sortLabel", &label, t.font(12.5), t.text_label);
                            egui::Popup::menu(&sort).show(|ui| sort_menu(app, ui));
                        } else {
                            let sort = icon_button(ui, "sort", Icon::Sort, vec2(30.0, 30.0), false, true, "Sort");
                            egui::Popup::menu(&sort).show(|ui| sort_menu(app, ui));
                        }
                    } else {
                        let current_icon = VIEW_MODES.iter().find(|(_, _, mode, _)| *mode == app.ui.view).map_or(Icon::More, |(_, icon, _, _)| *icon);
                        let more = icon_button(ui, "viewOptions", current_icon, vec2(40.0, 32.0), true, true, "View");
                        paint(
                            ui.painter(),
                            Rect::from_center_size(more.rect.right_bottom() - vec2(5.0, 5.0), vec2(7.0, 7.0)),
                            Icon::ChevronDown,
                            t.text,
                        );
                        egui::Popup::menu(&more).show(|ui| {
                            for &(id, _, mode, label) in VIEW_MODES {
                                if ui.pick_label(app.ui.view == mode, crate::i18n::tr(label)).clicked() {
                                    app.run_reported(ui.ctx(), &format!("view.{id}"), json!({}));
                                    ui.close();
                                }
                            }
                            ui.separator();
                            crate::widgets::menu_button(ui, crate::i18n::tr("Sort"), |ui| sort_menu(app, ui));
                            if narrow_zoom(full) && applies(app, Switch::Zoom) {
                                crate::widgets::menu_button(ui, crate::i18n::tr("Zoom"), |ui| crate::panels::zoom_control::overflow_menu(app, ui));
                            }
                        });
                    }
                })
                .response
                .rect
                .right();
            centre(app, ui, full, left_end + 12.0, right_start - 12.0);
            let left_full = right_start_bare - 12.0 - full.left() >= if library_grid(app) { 520.0 } else { 270.0 };
            let room = if left_full { right_start_bare - 12.0 - (left_end + 12.0) - centre_full_width(app, ui) } else { f32::NEG_INFINITY };
            ui.ctx().data_mut(|d| d.insert_temp(room_id, room));
            if auto_sync_labelled(Some(room), extra) != labelled {
                ui.ctx().request_repaint();
            }
        });
}

fn centre_full_width(app: &LccApp, ui: &egui::Ui) -> f32 {
    let (pill_w, copy) = centre_widths(app, ui);
    if app.ui.module == crate::module::ModuleId::Library { pill_w } else { pill_w + copy }
}

fn centre_widths(app: &LccApp, ui: &egui::Ui) -> (f32, f32) {
    let t = Tokens::get(ui.ctx());
    let label = crate::i18n::tr(if app.session.clipboard.is_some() { "Paste Edit Settings" } else { "Copy Edit Settings" });
    let copy_width = (ui.painter().layout_no_wrap(label.to_string(), t.font(13.0), t.text_label).size().x + 24.0).max(136.0);
    let pill_w = if library_grid(app) { PILL_W + LABELS_W } else { PILL_W };
    (pill_w, 10.0 + copy_width + 4.0 + 30.0)
}

const PILL_W: f32 = 208.0;
const LABELS_W: f32 = 6.0 + 5.0 * 12.0 + 5.0 * 3.0;

pub(super) fn library_grid(app: &LccApp) -> bool {
    app.ui.module == crate::module::ModuleId::Library && matches!(app.ui.view, ViewMode::PhotoGrid | ViewMode::SquareGrid)
}

pub(super) fn sort_key_label(key: lcc_catalog::SortKey) -> &'static str {
    use lcc_catalog::SortKey::*;
    match key {
        CaptureDate => "Capture Date",
        ImportDate => "Import Date",
        EditDate => "Modified Date",
        FileName => "File Name",
        Rating => "Rating",
        FileSize => "File Size",
        Random => "Random",
        Custom => "Custom Order",
        Quality => "Quality",
        AiAesthetic => "AI Aesthetic",
    }
}

fn centre(app: &mut LccApp, ui: &mut egui::Ui, full: Rect, from: f32, to: f32) {
    let t = Tokens::get(ui.ctx());
    let has_clip = app.session.clipboard.is_some();
    let label = crate::i18n::tr(if has_clip { "Paste Edit Settings" } else { "Copy Edit Settings" });
    let labels = library_grid(app);
    let (pill_w, copy_w) = centre_widths(app, ui);
    let copy_width = copy_w - 10.0 - 4.0 - 30.0;
    let centre_width = pill_w + copy_w;
    let room = to - from;
    if room < pill_w {
        return;
    }
    let with_copy = room >= centre_width && app.ui.module != crate::module::ModuleId::Library;
    let w = if with_copy { centre_width } else { pill_w };
    let left = (full.center().x - 60.0 - pill_w / 2.0).clamp(from, to - w);
    let active = app.session.active().and_then(|id| app.session.catalog.photo(id).cloned());
    let pill = Rect::from_min_size(pos2(left, full.center().y - 15.0), vec2(pill_w, 30.0));
    ui.painter().rect_filled(pill, t.radius(15.0), t.canvas);
    let mut pill_ui =
        ui.new_child(egui::UiBuilder::new().max_rect(pill.shrink2(vec2(10.0, 4.0))).layout(egui::Layout::left_to_right(egui::Align::Center)));
    pill_ui.spacing_mut().item_spacing.x = 3.0;
    let rating = active.as_ref().map(|p| p.rating).unwrap_or(0);
    if let Some(r) = crate::rating::Rating::new("bottom", rating).show(&mut pill_ui) {
        let mut params = json!({"rating": r});
        crate::panels::compare::target_active(app, &mut params);
        app.run_reported(ui.ctx(), "photo.rate", params);
    }
    pill_ui.add_space(6.0);
    let flag = active.as_ref().map(|p| p.flag).unwrap_or_default();
    for (id, icon, f) in [("unflag", Icon::Circle, Flag::None), ("pick", Icon::FlagPick, Flag::Pick), ("reject", Icon::FlagReject, Flag::Reject)] {
        let (r, resp) = pill_ui.allocate_exact_size(vec2(22.0, 22.0), Sense::click());
        crate::widgets::announce_selected(
            &resp,
            crate::i18n::tr(match f {
                Flag::None => "Unflagged",
                Flag::Pick => "Pick",
                Flag::Reject => "Reject",
            }),
            flag == f,
        );
        register(pill_ui.ctx(), format!("flag:{id}"), r);
        let on = flag == f && f != Flag::None;
        let c = if on {
            if f == Flag::Reject { t.reject } else { t.pick }
        } else if resp.hovered() {
            t.text
        } else {
            t.icon
        };
        let icon = if on && f == Flag::Pick { Icon::FlagPickFilled } else { icon };
        paint(pill_ui.painter(), r.shrink(3.0), icon, c);
        if resp.clicked() {
            let mut params = json!({"flag": match f { Flag::Pick => "pick", Flag::Reject => "reject", Flag::None => "none" }});
            crate::panels::compare::target_active(app, &mut params);
            app.run_reported(ui.ctx(), "photo.flag", params);
        }
    }
    if labels {
        use lcc_catalog::ColorLabel as L;
        pill_ui.add_space(6.0);
        let current = active.as_ref().and_then(|p| p.label);
        for (l, key, name) in [
            (L::Red, "red", "Red"),
            (L::Yellow, "yellow", "Yellow"),
            (L::Green, "green", "Green"),
            (L::Blue, "blue", "Blue"),
            (L::Purple, "purple", "Purple"),
        ] {
            let (r, resp) = pill_ui.allocate_exact_size(vec2(12.0, 12.0), Sense::click());
            crate::widgets::announce_selected(&resp, crate::i18n::tr(name), current == Some(l));
            register(pill_ui.ctx(), format!("toolbarLabel:{key}"), r);
            let c = crate::theme::label_color(l);
            pill_ui.painter().rect_filled(r.shrink(1.0), 2.0, if current == Some(l) || resp.hovered() { c } else { c.gamma_multiply(0.75) });
            if current == Some(l) {
                pill_ui.painter().rect_stroke(r, t.radius(3.0), egui::Stroke::new(1.5, t.text), egui::StrokeKind::Outside);
            }
            if resp.clicked() {
                let mut params = json!({"label": if current == Some(l) { "none" } else { key }});
                crate::panels::compare::target_active(app, &mut params);
                app.run_reported(ui.ctx(), "photo.label", params);
            }
        }
    }
    if !with_copy {
        return;
    }
    let copy_r = Rect::from_min_size(pos2(pill.right() + 10.0, pill.top()), vec2(copy_width, 30.0));
    let cresp = ui.interact(copy_r, egui::Id::new("copy-settings"), Sense::click());
    crate::widgets::announce(&cresp, label.to_string());
    register(ui.ctx(), "button:copySettings", copy_r);
    ui.painter().rect_filled(copy_r, t.radius(15.0), if cresp.hovered() { t.hover } else { t.canvas });
    ui.painter().text(copy_r.center(), Align2::CENTER_CENTER, label, t.font(13.0), if active.is_some() { t.text_label } else { t.text_disabled });
    if cresp.clicked() && active.is_some() {
        copy_or_paste_settings(app, ui.ctx(), has_clip);
    }
    let gear_r = Rect::from_min_size(pos2(copy_r.right() + 4.0, pill.top()), vec2(30.0, 30.0));
    let gresp = ui.interact(gear_r, egui::Id::new("copy-gear"), Sense::click());
    crate::widgets::announce(&gresp, crate::i18n::tr("Copy Settings…"));
    register(ui.ctx(), "icon:copyGear", gear_r);
    ui.painter().rect_filled(gear_r, t.radius(15.0), if gresp.hovered() { t.hover } else { t.canvas });
    paint(ui.painter(), gear_r.shrink(7.0), Icon::Gear, t.icon);
    if gresp.clicked() {
        app.run_reported(ui.ctx(), "dialog.copySettings", json!({}));
    }
}

/// A window too narrow for the zoom control beside the view buttons: it is in the overflow menu then.
/// The key beside the rating pill (both looks): Copy Edit Settings, or Paste when the session holds a copy. The note that it
/// was done is shown only when it was: a refused copy or paste says why and claims nothing.
pub(crate) fn copy_or_paste_settings(app: &mut LccApp, ctx: &egui::Context, has_clip: bool) {
    let (command, done) = if has_clip { ("develop.paste", "Settings pasted") } else { ("develop.copy", "Edit settings copied") };
    if app.run_reported(ctx, command, json!({})).is_some() {
        app.toast(ctx, crate::i18n::tr(done));
    }
}

fn narrow_zoom(full: Rect) -> bool {
    full.width() < 360.0
}

fn right_side(app: &mut LccApp, ui: &mut egui::Ui, full: Rect, labelled: bool) -> (f32, bool) {
    let t = Tokens::get(ui.ctx());
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(Rect::from_min_max(
                // as far left as the overlay switches may go (they keep the rest of the footer its room: `keys_that_fit`)
                full.left_top(),
                full.right_bottom(),
            ))
            .layout(egui::Layout::right_to_left(egui::Align::Center)),
    );
    child.spacing_mut().item_spacing.x = 6.0;
    let mut label_drawn = false;
    if footer_switch_shown(app, child.ctx()) && full.width() >= 360.0 {
        let on = app.session.auto_sync;
        label_drawn = labelled;
        if auto_sync_switch(&mut child, &t, on, labelled).clicked() {
            app.run_reported(child.ctx(), "develop.autoSync", json!({"on": !on}));
        }
        child.add_space(10.0);
        let (sep, _) = child.allocate_exact_size(vec2(1.0, 22.0), Sense::hover());
        child.painter().rect_filled(sep, 0.0, t.button_border);
        child.add_space(10.0);
    }
    if applies(app, Switch::AutoAdvance)
        && command_button(
            app,
            &mut child,
            "autoAdvance",
            Icon::ChevronRight,
            vec2(30.0, 30.0),
            app.ui.auto_advance,
            "Auto Advance after rating or flagging",
            "view.autoAdvance",
        )
        .clicked()
    {
        app.run_reported(ui.ctx(), "view.autoAdvance", json!({}));
    }
    if applies(app, Switch::FilmSize) {
        survey_film_slider(app, &mut child, &t);
    } else if [Switch::BeforeAfter, Switch::FaceBoxes, Switch::Filmstrip, Switch::Zoom].into_iter().any(|s| applies(app, s)) {
        if applies(app, Switch::BeforeAfter)
            && command_button(
                app,
                &mut child,
                "beforeAfter",
                Icon::BeforeAfter,
                vec2(30.0, 30.0),
                app.ui.before_after.is_layout(),
                "Before/After",
                "view.beforeAfter",
            )
            .clicked()
        {
            app.run_reported(ui.ctx(), "view.beforeAfter", json!({}));
        }
        if applies(app, Switch::FaceBoxes)
            && command_button(app, &mut child, "faceBoxes", Icon::FaceBox, vec2(30.0, 30.0), app.ui.face_boxes, "Face boxes", "view.faceBoxes")
                .clicked()
        {
            app.run_reported(ui.ctx(), "view.faceBoxes", json!({}));
        }
        if applies(app, Switch::Filmstrip)
            && command_button(app, &mut child, "filmstrip", Icon::Filmstrip, vec2(30.0, 30.0), app.ui.filmstrip, "Filmstrip", "panel.bottom")
                .clicked()
        {
            app.run_reported(ui.ctx(), "panel.bottom", json!({}));
        }
        child.add_space(10.0);
        // in a narrow window the control moves into the overflow menu (`zoom_control::overflow_menu`)
        if applies(app, Switch::Zoom) && !narrow_zoom(full) {
            let size = 13.0;
            let (area, _) = child.allocate_exact_size(vec2(crate::panels::zoom_control::width(app, &child, size), 26.0), egui::Sense::hover());
            crate::panels::zoom_control::show(app, &mut child, "zoom", area, size);
        }
    } else if applies(app, Switch::ThumbSize) {
        thumb_slider(app, &mut child, &t);
        if library_grid(app) && full.width() >= 760.0 {
            child.add_space(8.0);
            for (id, icon, tip, command) in [
                ("slideshowPlay", Icon::Play, "Impromptu Slideshow", "view.slideshow"),
                ("navNext", Icon::ChevronRight, "Next Photo", "library.next"),
                ("navPrevious", Icon::ChevronLeft, "Previous Photo", "library.previous"),
                ("rotateRight", Icon::RotateRight, "Rotate Right", "photo.rotateRight"),
                ("rotateLeft", Icon::RotateLeft, "Rotate Left", "photo.rotateLeft"),
            ] {
                if command_button(app, &mut child, id, icon, vec2(26.0, 26.0), false, tip, command).clicked() {
                    app.run_reported(ui.ctx(), command, json!({}));
                }
            }
        }
    }
    overlay_switches(app, &mut child);
    (if child.min_rect().width() > 0.0 { child.min_rect().left() } else { full.right() }, label_drawn)
}

/// The overlay switches the table lists here (Info Overlay, Show changes, Eye Focus Strip, Clipping, Focus Point), left of
/// the other switches; the ones the window has no room for are in a menu at their left end.
fn overlay_switches(app: &mut LccApp, child: &mut egui::Ui) {
    let overlays = footer_table::overlays(app);
    // the left end (the views, and in the grids sort and painter) and the middle (the pill, and Copy Edit Settings in Develop)
    // keep the room they have now: the footer is unchanged where it has no room to spare, and the switches that don't fit
    // go into the menu
    let reserve = 12.0 + if library_grid(app) { 520.0 } else { 270.0 } + centre_full_width(app, child) + 12.0 + 10.0;
    let Some(shown) = footer_table::keys_that_fit(child.available_width(), reserve, 30.0, child.spacing().item_spacing.x, overlays.len()) else {
        return;
    };
    child.add_space(10.0);
    let blink = footer_table::eye_blink(app, child.ctx());
    let accent = crate::theme::Tokens::get(child.ctx()).accent;
    let (now, rest) = overlays.split_at(shown);
    // right to left, so the first of the table reads leftmost
    for d in now.iter().rev() {
        let tip = d.tooltip(child, app);
        let resp = crate::widgets::icon_button_named(child, d.id, d.icon, vec2(30.0, 30.0), d.on, true, crate::i18n::tr(d.label), &tip);
        if footer_table::blinks(d.id) {
            footer_table::paint_blink(child.painter(), resp.rect, blink, accent);
        }
        if resp.clicked() {
            app.run_reported(child.ctx(), d.command, json!({}));
        }
    }
    if !rest.is_empty() {
        let mut run = None;
        let more = crate::widgets::icon_button_named(
            child,
            "moreSwitches",
            Icon::More,
            vec2(30.0, 30.0),
            false,
            true,
            crate::i18n::tr("More"),
            crate::i18n::tr("More"),
        );
        if rest.iter().any(|d| footer_table::blinks(d.id)) {
            footer_table::paint_blink(child.painter(), more.rect, blink, accent);
        }
        egui::Popup::menu(&more).show(|ui| run = footer_table::more_menu(ui, rest));
        if let Some(command) = run {
            app.run_reported(child.ctx(), command, json!({}));
        }
    }
}

/// A footer icon button whose tooltip is `name` plus the key `command` has in the user's keymap right now (none when unbound).
#[allow(clippy::too_many_arguments)]
fn command_button(
    app: &LccApp,
    ui: &mut egui::Ui,
    id: &str,
    icon: Icon,
    size: egui::Vec2,
    active: bool,
    name: &str,
    command: &str,
) -> egui::Response {
    let tip = crate::widgets::command_tooltip(ui, name, crate::shortcuts::shortcut_of(&app.ui.settings.keymap, command));
    crate::widgets::icon_button_named(ui, id, icon, size, active, true, crate::i18n::tr(name), &tip)
}

fn auto_sync_switch(ui: &mut egui::Ui, t: &Tokens, on: bool, labelled: bool) -> egui::Response {
    let label = crate::i18n::tr("Auto Sync");
    let text = if on { Color32::WHITE } else { t.text_label };
    let g = ui.painter().layout_no_wrap(if labelled { label.to_string() } else { String::new() }, t.font(12.0), text);
    let knob_w = 22.0;
    let w = if labelled { g.size().x + SWITCH_LABEL_PAD + knob_w + 14.0 } else { knob_w + 14.0 };
    let (r, resp) = ui.allocate_exact_size(vec2(w, 26.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Checkbox, true, on, label));
    register(ui.ctx(), "toggle:autoSync", r);
    let p = ui.painter();
    let fill = if on {
        t.accent
    } else if resp.hovered() {
        t.hover
    } else {
        t.button
    };
    p.rect_filled(r, SWITCH_RADIUS, fill);
    p.rect_stroke(r, SWITCH_RADIUS, Stroke::new(1.0, if on { t.accent } else { t.button_border }), StrokeKind::Inside);
    if labelled {
        p.galley(pos2(r.left() + 8.0, r.center().y - g.size().y / 2.0), g, text);
    }
    let track = Rect::from_center_size(pos2(r.right() - 8.0 - knob_w / 2.0, r.center().y), vec2(knob_w, 12.0));
    p.rect_filled(track, 6.0, if on { Color32::from_white_alpha(90) } else { t.track });
    let kx = if on { track.right() - 6.0 } else { track.left() + 6.0 };
    p.circle_filled(pos2(kx, track.center().y), 5.0, if on { Color32::WHITE } else { t.thumb });
    let tip = if on { "Auto Sync is on: edits change every selected photo" } else { "Auto Sync is off: edits change the active photo only" };
    resp.on_hover_text(crate::i18n::tr(tip))
}

fn survey_film_slider(app: &mut LccApp, child: &mut egui::Ui, t: &Tokens) {
    const RANGE: (f32, f32) = (100.0, 240.0);
    let (r, resp) = child.allocate_exact_size(vec2(110.0, 20.0), Sense::click_and_drag());
    crate::widgets::announce(&resp, crate::i18n::tr("Filmstrip size"));
    register(child.ctx(), "slider:filmSize", r);
    let p = child.painter();
    let y = r.center().y;
    p.line_segment([pos2(r.left(), y), pos2(r.right(), y)], egui::Stroke::new(2.0, t.track));
    let f = ((app.ui.film_height() - RANGE.0) / (RANGE.1 - RANGE.0)).clamp(0.0, 1.0);
    p.rect_filled(Rect::from_center_size(pos2(r.left() + f * r.width(), y), vec2(3.0, 14.0)), 1.0, t.thumb_hover);
    if let Some(pp) = resp.interact_pointer_pos()
        && (resp.dragged() || resp.clicked())
    {
        let f = ((pp.x - r.left()) / r.width()).clamp(0.0, 1.0);
        app.ui.film_height = crate::state::FILM_HEIGHT.clamp(RANGE.0 + f * (RANGE.1 - RANGE.0));
    }
}

fn thumb_slider(app: &mut LccApp, child: &mut egui::Ui, t: &Tokens) {
    {
        let (r, resp) = child.allocate_exact_size(vec2(110.0, 20.0), Sense::click_and_drag());
        crate::widgets::announce(&resp, crate::i18n::tr("Thumbnail size"));
        register(child.ctx(), "slider:thumbSize", r);
        let p = child.painter();
        let y = r.center().y;
        p.line_segment([pos2(r.left(), y), pos2(r.right(), y)], egui::Stroke::new(2.0, t.track));
        let min = crate::state::THUMB_SIZE_MIN;
        let max = crate::panels::grid::thumb_max(app).max(min);
        let f = if max > min { ((app.ui.thumb_size - min) / (max - min)).clamp(0.0, 1.0) } else { 1.0 };
        let x = r.left() + f * r.width();
        p.rect_filled(Rect::from_center_size(pos2(x, y), vec2(3.0, 14.0)), 1.0, t.thumb_hover);
        if let Some(pp) = resp.interact_pointer_pos()
            && (resp.dragged() || resp.clicked())
        {
            app.ui.thumb_size = min + ((pp.x - r.left()) / r.width()).clamp(0.0, 1.0) * (max - min);
        }
    }
}

pub(super) fn click_zoom_menu(app: &mut LccApp, ui: &mut egui::Ui) {
    for pct in crate::state::CLICK_ZOOMS {
        if ui.pick_label(app.ui.click_zoom_whole == pct, format!("{pct}%")).clicked() {
            app.run_reported(ui.ctx(), "view.clickZoom", json!({"ratio": pct / 100}));
        }
    }
}

pub(super) fn sort_menu(app: &mut LccApp, ui: &mut egui::Ui) {
    use lcc_catalog::GroupBy;
    use lcc_catalog::SortKey::*;
    let cur = app.session.sort;
    ui.label(egui::RichText::new(crate::i18n::tr("Sort by")).weak());
    for (label, key, k) in [
        ("Capture Date", CaptureDate, "captureDate"),
        ("Import Date", ImportDate, "importDate"),
        ("Modified Date", EditDate, "editDate"),
        ("File Name", FileName, "fileName"),
        ("Rating", Rating, "rating"),
        ("File Size", FileSize, "fileSize"),
        ("Random", Random, "random"),
        ("Quality", Quality, "quality"),
        ("AI Aesthetic", AiAesthetic, "aiAesthetic"),
    ] {
        if ui.pick_label(cur.key == key, crate::i18n::tr(label)).clicked() {
            app.run_reported(ui.ctx(), "library.sort", json!({"key": k}));
        }
    }
    let can_custom = crate::panels::grid::custom_order_source(app).is_some();
    ui.add_enabled_ui(can_custom, |ui| {
        if ui.pick_label(cur.key == Custom && can_custom, crate::i18n::tr("Custom Order")).clicked() {
            app.run_reported(ui.ctx(), "library.sort", json!({"key": "custom"}));
        }
    });
    if cur.key == Random && ui.button(crate::i18n::tr("Reshuffle")).clicked() {
        app.run_reported(ui.ctx(), "library.shuffle", json!({}));
    }
    if app.session.hold_view {
        let r = ui.button(crate::i18n::tr("Refresh View"));
        crate::widgets::register(ui.ctx(), "button:refreshView", r.rect);
        if r.clicked() {
            app.run_reported(ui.ctx(), "library.refresh", json!({}));
        }
    }
    ui.separator();
    ui.add_enabled_ui(cur.key != Random, |ui| {
        if ui.pick_label(cur.key != Random && cur.ascending, crate::i18n::tr("Ascending")).clicked() {
            app.run_reported(ui.ctx(), "library.sort", json!({"ascending": true}));
        }
        if ui.pick_label(cur.key != Random && !cur.ascending, crate::i18n::tr("Descending")).clicked() {
            app.run_reported(ui.ctx(), "library.sort", json!({"ascending": false}));
        }
    });
    ui.separator();
    ui.label(egui::RichText::new(crate::i18n::tr("Group by date")).weak());
    for (label, g, k) in [
        ("Automatic", GroupBy::Auto, "auto"),
        ("Day", GroupBy::Day, "day"),
        ("Month", GroupBy::Month, "month"),
        ("Year", GroupBy::Year, "year"),
        ("None", GroupBy::None, "none"),
    ] {
        if ui.pick_label(cur.group == g, crate::i18n::tr(label)).clicked() {
            app.run_reported(ui.ctx(), "library.sort", json!({"group": k}));
        }
    }
}

#[cfg(test)]
mod visual_regressions {
    use super::*;

    fn scaled_input(size: egui::Vec2, scale: f32) -> egui::RawInput {
        let mut input = egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, size)), ..Default::default() };
        input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(scale);
        input
    }

    #[test]
    fn capture_bottom_bar_visual_fixtures() {
        let Some(directory) = std::env::var_os("CRAFT_UI_VISUAL_FIXTURES").map(std::path::PathBuf::from) else { return };
        std::fs::create_dir_all(&directory).unwrap();
        for width in [280.0, 400.0, 600.0, 1000.0] {
            for view in [
                ViewMode::PhotoGrid,
                ViewMode::SquareGrid,
                ViewMode::Detail,
                ViewMode::Compare,
                ViewMode::Survey,
                ViewMode::Reference,
                ViewMode::People,
            ] {
                for scale in [1.0, 1.5, 2.0] {
                    let mut app = LccApp::new(lcc_engine::Session::new(), Default::default());
                    app.ui.view = view;
                    let mut ready = false;
                    let mut harness =
                        egui_kittest::Harness::builder().with_size(vec2(width, 100.0)).with_pixels_per_point(scale).wgpu().build_ui_state(
                            move |ui, app: &mut LccApp| {
                                if !ready {
                                    crate::theme::install_fonts(ui.ctx());
                                    crate::theme::apply(ui.ctx());
                                    ready = true;
                                    return;
                                }
                                crate::widgets::take_registry(ui.ctx());
                                show(app, ui);
                            },
                            app,
                        );
                    harness.input_mut().max_texture_side = Some(8192);
                    harness.run_steps(4);
                    let stem = format!("app-bottom-{view:?}-{width}-{scale}x");
                    harness.render().unwrap().save(directory.join(format!("{stem}.png"))).unwrap();
                    let panel = egui::containers::panel::PanelState::load(&harness.ctx, egui::Id::new("bottom_bar")).unwrap().outer_rect;
                    let controls: serde_json::Map<String, serde_json::Value> = crate::widgets::take_registry(&harness.ctx)
                        .into_iter()
                        .map(|(id, r)| (id, json!([r.left(), r.top(), r.width(), r.height()])))
                        .collect();
                    std::fs::write(
                        directory.join(format!("{stem}.json")),
                        serde_json::to_vec_pretty(&json!({
                            "screen": [width, 100.0], "scale": scale,
                            "regions": {"bottom-bar": [panel.left(), panel.top(), panel.width(), panel.height()]},
                            "controls": controls
                        }))
                        .unwrap(),
                    )
                    .unwrap();
                }
            }
        }
    }

    #[test]
    fn bottom_bar_controls_do_not_overlap_in_narrow_canvas() {
        for width in [280.0, 400.0, 600.0, 1000.0] {
            for view in [
                ViewMode::PhotoGrid,
                ViewMode::SquareGrid,
                ViewMode::Detail,
                ViewMode::Compare,
                ViewMode::Survey,
                ViewMode::Reference,
                ViewMode::People,
            ] {
                for scale in [1.0, 1.5, 2.0] {
                    let ctx = egui::Context::default();
                    crate::theme::install_fonts(&ctx);
                    crate::theme::apply(&ctx);
                    let mut app = LccApp::new(lcc_engine::Session::new(), Default::default());
                    app.ui.view = view;
                    let mut output = ctx.run_ui(scaled_input(vec2(width, 100.0), scale), |ui| show(&mut app, ui));
                    output.textures_delta.clear();
                    assert_eq!(ctx.content_rect().size(), vec2(width, 100.0));
                    assert_eq!(ctx.pixels_per_point(), scale);
                    let controls = crate::widgets::take_registry(&ctx);
                    assert!(!controls.is_empty());
                    for (index, (id, rect)) in controls.iter().enumerate() {
                        assert!(rect.left() >= 0.0 && rect.right() <= width, "{view:?} at {width}: {id} outside viewport: {rect:?}");
                        for (other_id, other) in controls.iter().skip(index + 1) {
                            assert!(!rect.intersect(*other).is_positive(), "{view:?} at {width}: {id} overlaps {other_id}: {rect:?} / {other:?}");
                        }
                    }
                }
            }
        }
    }
    #[test]
    fn compact_view_menu_opens_and_changes_view_by_keyboard() {
        use egui_kittest::kittest::Queryable;

        for scale in [1.0, 1.5, 2.0] {
            let app = LccApp::new(lcc_engine::Session::new(), Default::default());
            let mut ready = false;
            let mut harness = egui_kittest::Harness::builder().with_size(vec2(280.0, 640.0)).with_pixels_per_point(scale).build_ui_state(
                move |ui, app: &mut LccApp| {
                    if !ready {
                        crate::theme::install_fonts(ui.ctx());
                        crate::theme::apply(ui.ctx());
                        ready = true;
                        return;
                    }
                    crate::shortcuts::handle(app, ui.ctx());
                    crate::widgets::take_registry(ui.ctx());
                    show(app, ui);
                },
                app,
            );
            harness.run_steps(4);
            assert_eq!(harness.ctx.content_rect().size(), vec2(280.0, 640.0));
            assert_eq!(harness.ctx.pixels_per_point(), scale);
            let mut focused = false;
            for _ in 0..12 {
                harness.key_press(egui::Key::Tab);
                harness.run_steps(3);
                focused = harness.get_by_label("View").is_focused();
                if focused {
                    break;
                }
            }
            assert!(focused, "Tab reaches the compact View control at {scale}x");
            harness.key_press(egui::Key::Space);
            harness.run_steps(3);
            let mut people_focused = false;
            for _ in 0..20 {
                harness.key_press(egui::Key::Tab);
                harness.run_steps(3);
                people_focused = harness.get_by_label("People").is_focused();
                if people_focused {
                    break;
                }
            }
            assert!(people_focused, "Tab reaches People at {scale}x");
            harness.key_press(egui::Key::Space);
            harness.run_steps(3);
            assert_eq!(harness.state().ui.view, ViewMode::People, "keyboard activation dispatches the view command");
        }
    }
}
