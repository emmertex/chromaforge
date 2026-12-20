use crate::json_ext::JsonExt as _;
use crate::popup_typeahead::PopupItems;
use egui::{Align2, Rect, Sense, pos2, vec2};
use lcc_catalog::PhotoId;
use serde_json::json;

use crate::LccApp;
use crate::icons::{Icon, paint};
use crate::state::RightPanel;
use crate::text_field::{Ending, TextField};
use crate::theme::Tokens;
use crate::widgets::{divider, register, slider, text_button};
use lcc_engine::cmd::crop_aspects::{BUILTIN_ASPECTS, CustomAspect};

#[path = "classic_crop.rs"]
mod classic_crop;
pub(crate) use classic_crop::transform_body;
#[path = "classic_tools.rs"]
mod classic_tools;

pub fn show(app: &mut LccApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let frame = egui::Frame::NONE.fill(t.chrome).stroke(egui::Stroke::new(1.0, t.divider));
    frame.show(ui, |ui| {
        let held = held_offset(ui.ctx());
        let Some(id) = app.session.active() else {
            if app.ui.right == RightPanel::Keywords {
                egui::ScrollArea::vertical().id_salt("right-scroll").auto_shrink([false, false]).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    if fold_header(app, ui, "keywording", "Keywords") {
                        padded(ui, |ui| {
                            ui.label(egui::RichText::new(crate::i18n::tr("Select photos to give them keywords.")).color(t.text_dim));
                        });
                    }
                    super::keyword_list::show(app, ui);
                    crate::widgets::follow_focus(ui);
                });
                return;
            }
            let r = ui.max_rect();
            if super::empty_library::shown(&app.session) {
                super::empty_message(ui, r, "No photos yet", "Import photos to get started");
            } else {
                super::empty_message(ui, r, "No photo selected", "Select a photo to edit");
            }
            return;
        };
        let full = ui.available_rect_before_wrap();
        app.right_panel_rect = Some(full);
        let tools = classic_tools::develop_tools(app);
        let bar_h = crate::look::dense(ui).map_or(SYNC_BAR_H, |s| s.grid.footer_h);
        let footer = (app.ui.right == RightPanel::Edit || tools).then(|| footer_rect(full, bar_h));
        let mut body = footer.map_or(full, |f| Rect::from_min_max(full.min, pos2(full.right(), f.top())));
        if app.ui.right == RightPanel::Edit || tools {
            let pinned = ui.scope_builder(egui::UiBuilder::new().max_rect(body), |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                super::edit::pinned_histogram(app, ui, id);
                if tools {
                    classic_tools::row(app, ui);
                }
            });
            body = below_pinned(body, pinned.response.rect.bottom());
        }
        ui.scope_builder(egui::UiBuilder::new().max_rect(body), |ui| {
            let mut area = egui::ScrollArea::vertical().id_salt(("right-scroll", app.ui.right)).auto_shrink([false, false]);
            if let Some(offset) = held {
                area = area.vertical_scroll_offset(offset);
            }
            let area_id = ui.data(|d| d.get_temp::<egui::Id>(egui::Id::new(AREA)));
            let start = held.or_else(|| area_id.and_then(|a| egui::scroll_area::State::load(ui.ctx(), a)).map(|s| s.offset.y));
            ui.data_mut(|d| match start {
                Some(o) => {
                    d.insert_temp(egui::Id::new(OFFSET), o);
                }
                None => d.remove::<f32>(egui::Id::new(OFFSET)),
            });
            let scrolled = area.show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                if crate::theme::compact(ui.ctx()) {
                    ui.style_mut().text_styles.insert(egui::TextStyle::Body, egui::FontId::proportional(12.0));
                    ui.style_mut().text_styles.insert(egui::TextStyle::Button, egui::FontId::proportional(12.0));
                }
                match app.ui.right {
                    RightPanel::Edit => super::edit::show_controls(app, ui, id),
                    RightPanel::Profiles => super::profiles::show(app, ui, id),
                    RightPanel::Crop => classic_crop::show(app, ui, id),
                    RightPanel::Remove => remove(app, ui, id),
                    RightPanel::Masking => super::masking::show(app, ui, id),
                    RightPanel::RedEye => red_eye(app, ui, id),
                    RightPanel::Info => super::metadata::show(app, ui, id),
                    RightPanel::Keywords => keywords(app, ui, id),
                    RightPanel::Versions => versions(app, ui, id),
                    RightPanel::Activity => activity(app, ui, id),
                    RightPanel::None => {}
                }
                crate::widgets::follow_focus(ui);
            });
            ui.data_mut(|d| d.insert_temp(egui::Id::new(AREA), scrolled.id));
        });
        if let Some(f) = footer {
            ui.scope_builder(egui::UiBuilder::new().max_rect(f), |ui| sync_bar(app, ui, f));
        }
    });
}

/// The footer's rectangle: `bar_h` tall at the bottom of `full`, never reaching above it (a panel shorter than the bar gets a
/// shorter footer, not one that starts outside the panel).
pub(crate) fn footer_rect(full: Rect, bar_h: f32) -> Rect {
    Rect::from_min_max(pos2(full.left(), (full.bottom() - bar_h).max(full.top())), full.max)
}

/// `body` below the part pinned above it that ends at `pinned_bottom`. The cut is held inside `body` (a footer taller than the
/// panel leaves it no height at all), and a NaN or infinite `pinned_bottom` leaves the whole body to the page: `f32::clamp`
/// panics where its bounds cross or are NaN, so it is not used on numbers a window size or a layout produces.
pub(crate) fn below_pinned(body: Rect, pinned_bottom: f32) -> Rect {
    let top = body.top();
    let bottom = body.bottom().max(top);
    let cut = if pinned_bottom.is_finite() { pinned_bottom.max(top).min(bottom) } else { top };
    Rect::from_min_max(pos2(body.left(), cut), pos2(body.right(), bottom))
}

pub(crate) fn tool_only(app: &mut LccApp, ui: &mut egui::Ui) {
    let Some(id) = app.session.active() else { return };
    ui.spacing_mut().item_spacing.y = 0.0;
    match app.ui.right {
        RightPanel::Crop => classic_crop::show(app, ui, id),
        RightPanel::Remove => remove(app, ui, id),
        RightPanel::Masking => super::masking::show(app, ui, id),
        _ => {}
    }
}

const SYNC_BAR_H: f32 = 44.0;
const SYNC_SWITCH_PASS: &str = "rightPanelAutoSyncSwitchPass";

/// True when the Develop panel's own Auto Sync switch was drawn in this pass, so the bottom bar can leave its copy out.
pub(crate) fn sync_switch_on_screen(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<u64>(egui::Id::new(SYNC_SWITCH_PASS))) == Some(ctx.cumulative_pass_nr())
}

/// Record that the panel's own Auto Sync switch is drawn in this pass: both of the panel's bars (Classic and the new look) call
/// it, and [`sync_switch_on_screen`] is the only way the bottom bar learns whether to draw its copy.
fn mark_sync_switch(ctx: &egui::Context) {
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| d.insert_temp(egui::Id::new(SYNC_SWITCH_PASS), pass));
}

/// What a sync bar's key does, one per state of the bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SyncAction {
    AutoSyncOff,
    SyncDialog,
    PastePrevious,
}

impl SyncAction {
    /// The command the key runs.
    pub(crate) fn command(self) -> (&'static str, serde_json::Value) {
        match self {
            SyncAction::AutoSyncOff => ("develop.autoSync", json!({"on": false})),
            SyncAction::SyncDialog => ("dialog.syncSettings", json!({})),
            SyncAction::PastePrevious => ("develop.pastePrevious", json!({})),
        }
    }
}

/// The sync bar's key beside its switch: its widget id, its (English) label and what it does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SyncKey {
    pub id: &'static str,
    pub label: &'static str,
    pub action: SyncAction,
}

/// The one table of the sync bar's key: Auto Sync while it is on (a click turns it off), Sync... with several photos selected,
/// Previous with one. Both of the panel's bars read it, so they cannot say or do different things.
pub(crate) fn sync_bar_key(auto: bool, several: bool) -> SyncKey {
    match (auto, several) {
        (true, _) => SyncKey { id: "syncBar", label: "Auto Sync", action: SyncAction::AutoSyncOff },
        (false, true) => SyncKey { id: "syncBar", label: "Sync…", action: SyncAction::SyncDialog },
        (false, false) => SyncKey { id: "previousBar", label: "Previous", action: SyncAction::PastePrevious },
    }
}

/// The switch was clicked: Auto Sync goes over, and a refusal is told once.
fn toggle_auto_sync(app: &mut LccApp, ctx: &egui::Context, auto: bool) {
    app.run_reported(ctx, "develop.autoSync", json!({"on": !auto}));
}

/// The bar's key was clicked.
fn run_sync_key(app: &mut LccApp, ctx: &egui::Context, key: SyncKey) {
    let (command, params) = key.action.command();
    app.run_reported(ctx, command, params);
}

fn sync_bar(app: &mut LccApp, ui: &mut egui::Ui, r: Rect) {
    if let Some(s) = crate::look::dense(ui) {
        look_sync_bar(app, ui, r, s);
        return;
    }
    let t = Tokens::get(ui.ctx());
    ui.painter().rect_filled(r, 0.0, t.chrome);
    ui.painter().hline(r.x_range(), r.top() + 0.5, egui::Stroke::new(1.0, t.divider));
    let auto = app.session.auto_sync;
    let several = app.session.selection.ids.len() > 1;
    let (left, switch_w, gap, right) = (16.0, 30.0, 8.0, 12.0);
    let w = crate::widgets::shared_width(r.width() - left - switch_w - gap - right, 2, gap);
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        ui.add_space(left);
        ui.spacing_mut().item_spacing.x = gap;
        let (sr, resp) = ui.allocate_exact_size(vec2(switch_w, 16.0), Sense::click());
        register(ui.ctx(), "button:autoSyncSwitch", sr);
        mark_sync_switch(ui.ctx());
        resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Checkbox, true, auto, crate::i18n::tr("Auto Sync")));
        let p = ui.painter();
        p.rect_filled(sr, 8.0, if auto { t.accent } else { t.divider });
        let knob = if auto { sr.right() - 8.0 } else { sr.left() + 8.0 };
        p.circle_filled(pos2(knob, sr.center().y), 6.0, t.text);
        let tip = crate::i18n::tr(if auto { "Auto Sync is on: edits apply to every selected photo" } else { "Turn on Auto Sync" });
        if resp.on_hover_text(tip).clicked() {
            toggle_auto_sync(app, ui.ctx(), auto);
        }
        let key = sync_bar_key(auto, several);
        if crate::widgets::text_button_wide(ui, key.id, crate::i18n::tr(key.label), auto, w).clicked() {
            run_sync_key(app, ui.ctx(), key);
        }
        if crate::widgets::text_button_wide(ui, "reset", crate::i18n::tr("Reset"), false, w)
            .on_hover_text(super::edit::reset_tip(&app.ui.settings.keymap, ui.ctx().os() == egui::os::OperatingSystem::Mac))
            .clicked()
        {
            app.run_reported(ui.ctx(), "develop.reset", json!({}));
        }
    });
}

/// The new look's bar: the Auto Sync switch at the margin, then the two keys share the rest of the bar from
/// the switch to the right margin (Previous / Sync... / Auto Sync, and Reset), each as tall as `footer_key`.
fn look_sync_bar(app: &mut LccApp, ui: &mut egui::Ui, r: Rect, s: &'static crate::look::Style) {
    use crate::look::{Is, Mark, parts};
    let g = &s.grid;
    crate::look::Draw::of(ui).bar(r);
    let auto = app.session.auto_sync;
    let several = app.session.selection.ids.len() > 1;
    let key_y = r.top() + (r.height() - g.footer_key) / 2.0;
    let sw = Rect::from_min_size(pos2(r.left() + g.margin, r.top() + (r.height() - g.switch_h) / 2.0), vec2(g.switch_w, g.switch_h));
    register(ui.ctx(), "button:autoSyncSwitch", sw);
    mark_sync_switch(ui.ctx());
    let mut lit = auto;
    let tip = crate::i18n::tr(if auto { "Auto Sync is on: edits apply to every selected photo" } else { "Turn on Auto Sync" });
    let resp = parts::switch(ui, sw, "autoSyncSwitch", crate::i18n::tr("Auto Sync"), &mut lit, Is { selected: auto, enabled: ui.is_enabled() })
        .on_hover_text(tip);
    if resp.clicked() {
        toggle_auto_sync(app, ui.ctx(), auto);
    }
    let from = sw.right() + g.gutter;
    let w = ((r.right() - g.margin - from - g.step) / 2.0).max(1.0);
    let key = sync_bar_key(auto, several);
    let left = Rect::from_min_size(pos2(from, key_y), vec2(w, g.footer_key));
    register(ui.ctx(), format!("button:{}", key.id), left);
    if parts::key(ui, left, key.id, Mark::Text(crate::i18n::tr(key.label)), Is { selected: auto, enabled: ui.is_enabled() }).clicked() {
        run_sync_key(app, ui.ctx(), key);
    }
    let reset = Rect::from_min_size(pos2(left.right() + g.step, key_y), vec2(w, g.footer_key));
    register(ui.ctx(), "button:reset", reset);
    let tip = super::edit::reset_tip(&app.ui.settings.keymap, ui.ctx().os() == egui::os::OperatingSystem::Mac);
    if parts::key(ui, reset, "reset", Mark::Text(crate::i18n::tr("Reset")), crate::look::PLAIN).on_hover_text(tip).clicked() {
        app.run_reported(ui.ctx(), "develop.reset", json!({}));
    }
}

/// The Classic Metadata panel (Library's right column).
pub fn metadata_panel(app: &mut LccApp, ui: &mut egui::Ui) {
    match app.session.active() {
        Some(id) if crate::look::dense(ui).is_some() => super::metadata::show_dense(app, ui, id),
        Some(id) => super::metadata::show(app, ui, id),
        None => {
            ui.label(crate::i18n::tr("No photo selected"));
        }
    }
}

const AREA: &str = "right-scroll-id";
pub(crate) const OFFSET: &str = "right-scroll-offset";
pub(crate) const HOLD: &str = "right-scroll-hold";

pub(crate) fn held_offset(ctx: &egui::Context) -> Option<f32> {
    let (grew, asked) = ctx.data_mut(|d| d.remove_temp::<(f32, u64)>(egui::Id::new(HOLD)))?;
    if asked.checked_add(1) != Some(ctx.cumulative_pass_nr()) {
        return None;
    }
    let offset = ctx.data(|d| d.get_temp::<f32>(egui::Id::new(OFFSET)))?;
    // (checked before `max`: it answers the other number for a NaN, which would scroll the panel to the top)
    Some(offset + grew).filter(|o| o.is_finite()).map(|o| o.max(0.0))
}

pub fn header(ui: &mut egui::Ui, title: &str) {
    let t = Tokens::get(ui.ctx());
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 46.0), Sense::hover());
    ui.painter().text(pos2(r.left() + 12.0, r.center().y + 2.0), Align2::LEFT_CENTER, crate::i18n::tr(title), t.semibold(15.0), t.text);
}

pub fn fold_header(app: &mut LccApp, ui: &mut egui::Ui, id: &str, title: &str) -> bool {
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 46.0), Sense::click());
    let title = crate::i18n::tr(title);
    fold_title(app, ui, id, r, &resp, title)
}

pub fn fold_title(app: &mut LccApp, ui: &egui::Ui, id: &str, r: Rect, resp: &egui::Response, title: &str) -> bool {
    let t = Tokens::get(ui.ctx());
    let open = !app.ui.section_folded(id);
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::CollapsingHeader, true, open, title));
    register(ui.ctx(), format!("section:{id}"), r);
    let p = ui.painter();
    if resp.hovered() {
        p.rect_filled(r, 0.0, t.chrome.gamma_multiply(1.06));
    }
    if resp.has_focus() {
        p.rect_stroke(r.shrink(2.0), 4.0, egui::Stroke::new(1.5, t.accent), egui::StrokeKind::Inside);
    }
    p.text(pos2(r.left() + 12.0, r.center().y + 2.0), Align2::LEFT_CENTER, title, t.semibold(15.0), t.text);
    let chevron = Rect::from_center_size(pos2(r.right() - 30.0, r.center().y + 2.0), vec2(14.0, 14.0));
    paint(p, chevron, if open { Icon::ChevronDown } else { Icon::ChevronRight }, t.icon);
    if resp.clicked() {
        app.ui.toggle_folded(id);
    }
    open
}

pub fn label_row(ui: &mut egui::Ui, label: &str, value: &str) {
    let t = Tokens::get(ui.ctx());
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
    ui.painter().text(pos2(r.left() + 12.0, r.center().y), Align2::LEFT_CENTER, crate::i18n::tr(label), t.font(12.5), t.text_dim);
    ui.painter().text(pos2(r.left() + 110.0, r.center().y), Align2::LEFT_CENTER, value, t.font(12.5), t.text_label);
}

pub(crate) fn padded(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::NONE.inner_margin(crate::widgets::row_margin(ui, egui::Margin { left: 12, right: 16, top: 6, bottom: 6 }, 3, 3)).show(ui, add);
}

/// [`padded`] for lists of rows (Versions, History): in the new look the rows run to the panel's edges (the kit's
/// rows carry their own margin), and what is not a row goes through [`inset`].
fn padded_rows(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    if crate::look::dense(ui).is_some() {
        add(ui);
    } else {
        padded(ui, add);
    }
}

/// The margin round what is not a row in [`padded_rows`] (new look only).
fn inset(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    if let Some(s) = crate::look::dense(ui) {
        let m = s.grid.margin as i8;
        egui::Frame::NONE.inner_margin(egui::Margin { left: m, right: m, top: 0, bottom: 0 }).show(ui, add);
    } else {
        add(ui);
    }
}

/// What the aspect button says for the stored lock (`aspect` = width × 100, height × 100):
/// "Original" for the photo's own shape, else the name of a ratio the user saved, else a built-in
/// ratio's name, when the ratio matches one in either orientation; otherwise the ratio as
/// `1.37 : 1`.
pub(crate) fn aspect_label(aspect: Option<(u32, u32)>, original: Option<f64>, custom: &[CustomAspect]) -> String {
    let Some((w, h)) = aspect else { return "Free".into() };
    if w == 0 || h == 0 {
        return "Free".into();
    }
    let r = w as f64 / h as f64;
    let is = |q: f64| q.is_finite() && q > 0.0 && ((r - q).abs() / q < 0.004 || (1.0 / r - q).abs() / q < 0.004);
    if original.is_some_and(is) {
        return "Original".into();
    }
    let hundredths = |v: f64| (v * 100.0).round();
    let exact = custom.iter().find(|a| {
        let (x, y) = (hundredths(a.aspect[0]), hundredths(a.aspect[1]));
        (x, y) == (f64::from(w), f64::from(h)) || (x, y) == (f64::from(h), f64::from(w))
    });
    if let Some(a) = exact.or_else(|| custom.iter().find(|a| is(a.aspect[0] / a.aspect[1]))) {
        return a.name.clone();
    }
    for (label, key) in BUILTIN_ASPECTS {
        if let Some((x, y)) = key.split_once('x')
            && let (Ok(x), Ok(y)) = (x.parse::<f64>(), y.parse::<f64>())
            && is(x / y)
        {
            return label.to_string();
        }
    }
    format!("{:.2} : 1", r.max(1.0 / r))
}

fn custom_aspect(app: &mut LccApp, ui: &mut egui::Ui) {
    let key = egui::Id::new("crop-custom-aspect");
    let (mut w, mut h, mut name): (String, String, String) =
        ui.data_mut(|d| d.get_temp(key)).unwrap_or_else(|| ("3".into(), "2".into(), String::new()));
    let (mut apply, mut save) = (false, false);
    ui.horizontal(|ui| {
        ui.label(crate::i18n::tr("Custom"));
        let a = TextField::singleline("field:cropCustomW", &mut w).label(crate::i18n::tr("Width")).width(34.0).select_on_focus(true).show(ui);
        ui.label("×");
        let b = TextField::singleline("field:cropCustomH", &mut h).label(crate::i18n::tr("Height")).width(34.0).select_on_focus(true).show(ui);
        let go = text_button(ui, "cropCustomApply", "Apply", false);
        apply = go.clicked() || a.ending == Some(Ending::Return) || b.ending == Some(Ending::Return);
    });
    ui.horizontal(|ui| {
        let n = TextField::singleline("field:cropCustomName", &mut name).hint(crate::i18n::tr("Name")).width(118.0).show(ui);
        let go = text_button(ui, "cropCustomSave", "Save", false);
        save = go.clicked() || n.ending == Some(Ending::Return);
    });
    let save = save && !name.trim().is_empty();
    if !(save || apply) {
        ui.data_mut(|d| d.insert_temp(key, (w, h, name)));
        return;
    }
    let num = |t: &str| t.trim().replace(',', ".").parse::<f64>().ok();
    let done = match (num(&w), num(&h)) {
        (Some(x), Some(y)) if lcc_engine::cmd::crop_aspects::valid_ratio(x, y) => {
            let saved = if save { app.run("crop.saveAspect", json!({"name": name.trim(), "aspect": [x, y]})) } else { Ok(json!(null)) };
            match saved.and_then(|_| app.run("crop.aspect", json!({"aspect": [x, y]}))) {
                Ok(_) => true,
                Err(e) => {
                    app.toast_error(ui.ctx(), e);
                    false
                }
            }
        }
        _ => {
            app.toast_error(ui.ctx(), crate::i18n::tr("The aspect needs two positive numbers with a ratio between 1:20 and 20:1"));
            false
        }
    };
    if done {
        if save {
            name.clear();
        }
        ui.close();
    }
    ui.data_mut(|d| d.insert_temp(key, (w, h, name)));
}

const ASPECT_EDITING: &str = "crop-aspect-edit";

fn aspect_menu(app: &mut LccApp, ui: &mut egui::Ui) {
    // (Edit List, Done, the checkboxes and Save work in place: a key choosing one leaves the menu open, as a click does)
    crate::popup_typeahead::stays_open(ui);
    let editing_id = egui::Id::new(ASPECT_EDITING);
    let editing = ui.data(|d| d.get_temp::<bool>(editing_id)).unwrap_or(false);
    if editing {
        ui.set_min_width(260.0);
    }
    let max = (ui.ctx().content_rect().bottom() - ui.max_rect().top() - 160.0).max(120.0);
    egui::ScrollArea::vertical().max_height(max).auto_shrink([true, true]).show(ui, |ui| {
        for (label, key) in BUILTIN_ASPECTS {
            let hidden = app.session.crop_aspects.is_hidden(key);
            if editing {
                if matches!(key, "free" | "original") {
                    ui.add_enabled(false, egui::Checkbox::new(&mut true, crate::i18n::tr(label)));
                    continue;
                }
                let mut shown = !hidden;
                let r = ui.checkbox(&mut shown, crate::i18n::tr(label));
                register(ui.ctx(), format!("check:cropAspectShow:{key}"), r.rect);
                if r.changed()
                    && let Err(e) = app.run("crop.hideAspect", json!({"aspect": key, "hidden": !shown}))
                {
                    app.toast_error(ui.ctx(), e);
                }
            } else if !hidden {
                let r = ui.button(crate::i18n::tr(label));
                register(ui.ctx(), format!("cropAspectPreset:{key}"), r.rect);
                if r.clicked() {
                    let _ = app.run("crop.aspect", json!({"aspect": key}));
                    ui.close();
                }
            }
        }
        let custom = app.session.crop_aspects.custom.clone();
        if !custom.is_empty() {
            ui.separator();
        }
        let last = custom.len().saturating_sub(1);
        for (i, a) in custom.iter().enumerate() {
            if editing {
                ui.horizontal(|ui| {
                    ui.label(&a.name);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if text_button(ui, &format!("cropAspectDelete-{i}"), "Delete", false).clicked()
                            && let Err(e) = app.run("crop.deleteAspect", json!({"name": a.name}))
                        {
                            app.toast_error(ui.ctx(), e);
                        }
                        if i < last
                            && text_button(ui, &format!("cropAspectDown-{i}"), "↓", false).clicked()
                            && let Err(e) = app.run("crop.moveAspect", json!({"name": a.name, "to": i + 1}))
                        {
                            app.toast_error(ui.ctx(), e);
                        }
                        if i > 0
                            && text_button(ui, &format!("cropAspectUp-{i}"), "↑", false).clicked()
                            && let Err(e) = app.run("crop.moveAspect", json!({"name": a.name, "to": i - 1}))
                        {
                            app.toast_error(ui.ctx(), e);
                        }
                    });
                });
            } else {
                let r = ui.button(&a.name);
                register(ui.ctx(), format!("cropAspectSaved:{i}"), r.rect);
                if r.clicked() {
                    let _ = app.run("crop.aspect", json!({"aspect": a.aspect}));
                    ui.close();
                }
            }
        }
    });
    ui.separator();
    if !editing {
        custom_aspect(app, ui);
        ui.separator();
    }
    if text_button(ui, "cropAspectEdit", if editing { "Done" } else { "Edit List" }, editing).clicked() {
        ui.data_mut(|d| d.insert_temp(editing_id, !editing));
    }
}

#[allow(dead_code)]
fn crop(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId) {
    let d = app.session.develop_of(id).unwrap_or_default();
    header(ui, "Crop");
    padded(ui, |ui| {
        let original = app.session.catalog.photo(id).map(|p| {
            let (w, h) = (p.width.max(1) as f64, p.height.max(1) as f64);
            if d.orientation.swaps_axes() { h / w } else { w / h }
        });
        ui.horizontal(|ui| {
            ui.label(crate::i18n::tr("Aspect Ratio"));
            let cur = aspect_label(app.crop_tool_aspect(), original, &app.session.crop_aspects.custom);
            let t = Tokens::get(ui.ctx());
            let saved = app.session.crop_aspects.custom.iter().any(|a| a.name == cur);
            let text = if saved { cur.as_str() } else { crate::i18n::tr(&cur) };
            let r = crate::widgets::dropdown(ui, "cropAspect", text, t.font(12.5), t.text);

            if r.clicked() {
                ui.data_mut(|d| d.insert_temp(egui::Id::new(ASPECT_EDITING), false));
            }
            egui::Popup::menu(&r).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| aspect_menu(app, ui));
            let locked = app.crop_tool_aspect().is_some();
            let (icon, label) = if locked { (Icon::Link, "Aspect Locked") } else { (Icon::Unlink, "Lock Aspect") };
            if cmd_icon(app, ui, "cropLock", icon, label, None, locked).clicked() {
                let _ = app.run("crop.aspect", json!({"aspect": "toggle"}));
            }
        });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            let row = [
                ("cropRotateLeft", Icon::RotateLeft, "Rotate Left", "photo.rotateLeft", false),
                ("cropRotateRight", Icon::RotateRight, "Rotate Right", "photo.rotateRight", false),
                ("cropFlipH", Icon::FlipH, "Flip Horizontal", "photo.flipHorizontal", d.crop.flip_h),
                ("cropFlipV", Icon::FlipV, "Flip Vertical", "photo.flipVertical", d.crop.flip_v),
                ("cropSwapAspect", Icon::SwapAspect, "Rotate Crop Aspect", "crop.rotateAspect", false),
                ("cropReset", Icon::Reset, "Reset Crop", "crop.reset", false),
            ];
            for (id, icon, label, command, on) in row {
                if cmd_icon(app, ui, id, icon, label, Some(command), on).clicked() {
                    let _ = app.run(command, json!({}));
                }
            }
        });
    });
    let ang = lcc_develop::controls::find("crop.angle").copied();
    if let Some(spec) = ang {
        let out = slider(ui, &spec, d.crop.geometry.angle, true, Some("Straighten"));
        super::edit::apply_slider_out(app, &spec, out, |app, v| app.run("crop.straighten", json!({"angle": v})));
        padded(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(crate::i18n::tr("Angle"));
                let mut angle = d.crop.geometry.angle;
                let escape = ui.input(|i| i.key_pressed(egui::Key::Escape));
                let r = ui.add(
                    egui::DragValue::new(&mut angle)
                        .range(spec.min..=spec.max)
                        .clamp_existing_to_range(false)
                        .speed(0.05)
                        .fixed_decimals(2)
                        .custom_formatter(|v, _| super::detail::crop_angle_label(v).trim_end_matches('°').to_string())
                        .suffix("°")
                        .custom_parser(|text| crate::widgets::typed_value(&spec, text.trim().trim_end_matches('°')))
                        .update_while_editing(false),
                );
                crate::widgets::register(ui.ctx(), "cropAngleField", r.rect);
                if r.drag_started() {
                    let _ = app.run("develop.beginInteraction", json!({"label": "Straighten"}));
                }
                let cancel = egui::Id::new("cropAngleFieldEscaped");
                let escaped = ui.data_mut(|m| m.remove_temp::<bool>(cancel)).unwrap_or(false);
                if escape && r.lost_focus() {
                    ui.data_mut(|m| m.insert_temp(cancel, true));
                }
                if r.changed() && !escaped && angle.is_finite() && angle != d.crop.geometry.angle {
                    let _ = app.run("crop.straighten", json!({"angle": (angle.clamp(spec.min, spec.max) * 100.0).round() / 100.0}));
                }
                if r.drag_stopped() {
                    let _ = app.run("develop.endInteraction", json!({}));
                }
            });
        });
    }
    padded(ui, |ui| {
        ui.horizontal(|ui| {
            let on = app.ui.tool == "straighten";
            if cmd_icon(app, ui, "straightenTool", Icon::Straighten, "Straighten Tool", None, on)
                .on_hover_text(crate::i18n::tr("Drag along the horizon; double-click for Auto"))
                .clicked()
            {
                app.ui.tool = if on { String::new() } else { "straighten".into() };
            }
            if cmd_icon(app, ui, "straightenAuto", Icon::Auto, "Auto Straighten", Some("crop.autoStraighten"), false).clicked() {
                app.auto_straighten(ui.ctx());
            }
        });
    });
    padded(ui, |ui| {
        ui.label(crate::i18n::tr("Overlay"));
        {
            use crate::state::CropOverlay as O;
            let opts = [
                (O::Thirds, Icon::OverlayThirds, "Thirds", "thirds"),
                (O::Grid, Icon::OverlayGrid, "Grid", "grid"),
                (O::Golden, Icon::OverlayGolden, "Golden", "golden"),
                (O::Diagonal, Icon::OverlayDiagonal, "Diagonal", "diagonal"),
                (O::Triangle, Icon::OverlayTriangle, "Triangle", "triangle"),
                (O::Spiral, Icon::OverlaySpiral, "Spiral", "spiral"),
                (O::None, Icon::OverlayNone, "None", "none"),
            ];
            let items: Vec<(Icon, &str, &str)> = opts.iter().map(|(_, i, l, k)| (*i, *l, *k)).collect();
            let active = opts.iter().position(|(o, ..)| *o == app.ui.crop_overlay);
            if let Some(i) = crate::widgets::icon_segmented(ui, "cropOverlay", &items, active)
                && let Some(o) = opts.get(i)
            {
                app.ui.crop_overlay = o.0;
            }
            if matches!(app.ui.crop_overlay, O::Triangle | O::Spiral)
                && cmd_icon(app, ui, "cropOverlayOrient", Icon::FlipH, "Flip Overlay (⇧O)", None, false).clicked()
            {
                let _ = app.run("view.cropOverlayOrientation", json!({}));
            }
        }
    });
    padded(ui, |ui| {
        ui.label(crate::i18n::tr("Crop Mask"));
        let levels = crate::state::CROP_MASK_OPACITY_LEVELS;
        let labels: Vec<String> = levels.iter().map(|v| if *v == 0 { crate::i18n::tr("Off").to_string() } else { format!("{v}%") }).collect();
        let items: Vec<(&str, String)> = labels.iter().map(|l| (l.as_str(), format!("cropMask{l}"))).collect();
        let items: Vec<(&str, &str)> = items.iter().map(|(l, k)| (*l, k.as_str())).collect();
        let active = levels.iter().position(|v| *v == app.ui.crop_mask_opacity);
        if let Some(level) = crate::widgets::segmented(ui, "cropMask", &items, active, 6).and_then(|i| levels.get(i)) {
            let _ = app.run("view.cropMaskOpacity", json!({"opacity": level}));
        }
    });
    divider(ui);
    header(ui, "Geometry");
    crate::video_ui::video_gate(ui, false, |ui| {
        padded(ui, |ui| {
            classic_crop::upright_controls(app, ui, &d);
            ui.add_space(6.0);
            let mut c = d.geometry.constrain_crop;
            if ui.checkbox(&mut c, crate::i18n::tr("Constrain Crop")).changed() {
                let _ = app.run("develop.merge", json!({"settings": {"geometry": {"constrain_crop": c}}, "label": "Constrain Crop"}));
            }
        });
        for spec in lcc_develop::controls::in_section(lcc_develop::Section::Geometry).filter(|c| c.id != "crop.angle") {
            let v = lcc_develop::controls::get(&d, spec.id).unwrap_or(spec.default);
            let out = slider(ui, spec, v, true, None);
            super::edit::apply_slider_out(app, spec, out, |app, v| app.run("develop.set", json!({"control": spec.id, "value": v})));
        }
    });
}

/// Every mode a spot can have, to hold the two tables below (and [`REMOVE_MODES`]) to it.
#[cfg(test)]
pub(crate) const SPOT_MODES: [lcc_develop::SpotMode; 7] = {
    use lcc_develop::SpotMode as M;
    [M::Remove, M::Fill, M::Generate, M::Heal, M::Clone, M::Flat, M::Cable]
};

/// The tool that makes spots of `mode` (`spot.update {mode}` and the tool row take the same word). A new mode is a compile
/// error here, in [`spot_mode_label`] and in [`SPOT_MODES`]'s test.
pub(crate) fn spot_tool_key(mode: lcc_develop::SpotMode) -> &'static str {
    use lcc_develop::SpotMode as M;
    match mode {
        M::Remove => "remove",
        M::Fill => "fill",
        M::Heal => "heal",
        M::Clone => "clone",
        M::Generate => "generate",
        M::Flat => "flat",
        M::Cable => "cable",
    }
}

/// The name of a spot's mode (English; run it through `tr`).
pub(crate) fn spot_mode_label(mode: lcc_develop::SpotMode) -> &'static str {
    use lcc_develop::SpotMode as M;
    match mode {
        M::Heal => "Heal",
        M::Clone => "Clone",
        M::Remove => "Remove",
        M::Fill => "Content-Aware",
        M::Generate => "Generative",
        M::Flat => "Even Out",
        M::Cable => "Cable",
    }
}

pub(crate) const REMOVE_MODES: [(Icon, &str, &str, &str); 5] = [
    (
        Icon::Eraser,
        "Remove",
        "remove",
        "Paint over a distraction and {app} decides what goes there: a click copies the best-matching area nearby and blends it in; a painted stroke is rebuilt from what surrounds it.",
    ),
    (Icon::Sparkle, "Content-Aware", "fill", "An AI model on your computer fills the painted area to match what surrounds it. For larger objects."),
    (
        Icon::Cloud,
        "Generative",
        "generate",
        "Replaces the painted area using an online image service, with your own account. Nothing is sent until you click Generate.",
    ),
    (
        Icon::Bandage,
        "Heal",
        "heal",
        "Copies the texture from a source and matches it to the colour and brightness around the area, so it blends in. Drag the source pin to choose the place.",
    ),
    (Icon::Stamp, "Clone", "clone", "Copies the source exactly as it is, colour and all, with a soft edge. Drag the source pin to choose the place."),
];

/// Which AI model Content-Aware fills with. It is the Settings ▸ AI Models choice, so both always show the same one.
fn fill_model_section(app: &mut LccApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let models = super::ai_models::FILL_MODELS;
    let current = app.session.segmenter.fill_model().key();
    let items: Vec<(&str, &str)> = models.iter().map(|(k, l)| (*l, *k)).collect();
    let active = models.iter().position(|(k, _)| *k == current);
    ui.label(egui::RichText::new(crate::i18n::tr("Model")).strong());
    if let Some(i) = crate::widgets::segmented(ui, "removeFillModel", &items, active, items.len())
        && let Some((k, _)) = models.get(i)
    {
        app.run_reported(ui.ctx(), "ai.models.setFillModel", json!({"model": k}));
    }
    let waiting_for_lama = current == "lama" && app.session.segmenter.fill_model_in_use() != "lama";
    let note = if waiting_for_lama {
        crate::i18n::tr("Download LaMa to use it. MI-GAN fills until then.")
    } else {
        crate::i18n::tr("MI-GAN is faster. LaMa can fill big areas better.")
    };
    ui.label(egui::RichText::new(note).size(11.0).color(t.text_dim));
    if waiting_for_lama && text_button(ui, "removeGetLama", crate::i18n::tr("Open AI Models"), false).clicked() {
        app.run_reported(ui.ctx(), "app.settings", json!({"tab": "ai"}));
    }
}

/// The Remove tools in the new look: Remove, Heal and Clone over Content-Aware and Generative, as joined keys.
fn dense_mode_bar(ui: &mut egui::Ui, lay: super::look_rows::Lay, id: &str, active_key: &str) -> Option<&'static str> {
    let g = lay.s.grid;
    let row = lay.row(ui, 2.0 * g.form_row + g.step);
    let area = lay.whole(row);
    let area = Rect::from_min_size(area.min, vec2(area.width(), 2.0 * g.form_row));
    let order: [&[&str]; 2] = [&["remove", "heal", "clone"], &["fill", "generate"]];
    let find = |key: &str| REMOVE_MODES.iter().find(|m| m.2 == key);
    let rows: Vec<Vec<crate::look::Mark<'_>>> = order
        .iter()
        .map(|keys| keys.iter().filter_map(|k| find(k)).map(|(icon, label, _, _)| crate::look::Mark::Both(*icon, crate::i18n::tr(label))).collect())
        .collect();
    let slices: Vec<&[crate::look::Mark<'_>]> = rows.iter().map(|r| r.as_slice()).collect();
    let flat: Vec<&str> = order.iter().flat_map(|k| k.iter().copied()).collect();
    let ids: Vec<String> = flat.iter().map(|k| format!("{id}-{k}")).collect();
    let id_refs: Vec<&str> = ids.iter().map(String::as_str).collect();
    let chosen = flat.iter().position(|k| *k == active_key);
    let resps = lay.keys(ui, area, &slices, &id_refs, chosen, &|_| true);
    let mut picked = None;
    for (i, resp) in resps.into_iter().enumerate() {
        let Some(key) = flat.get(i) else { continue };
        let Some((_, label, key, tip)) = find(key) else { continue };
        let resp = resp.on_hover_text(format!("{}: {}", crate::i18n::tr(label), crate::i18n::tr(tip)));
        if resp.clicked() {
            picked = Some(*key);
        }
    }
    picked
}

fn mode_segmented_bar(ui: &mut egui::Ui, id: &str, active_key: &str) -> Option<&'static str> {
    if let Some(lay) = super::look_rows::Lay::of(ui) {
        return dense_mode_bar(ui, lay, id, active_key);
    }
    let t = Tokens::get(ui.ctx());
    let gap = 4.0;
    let n = REMOVE_MODES.len() as f32;
    let seg_w = ((ui.available_width() - gap * (n - 1.0)) / n).max(24.0);
    let mut chosen = None;

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        for (icon, label, key, tip) in REMOVE_MODES {
            let on = active_key == key;
            let (r, resp) = ui.allocate_exact_size(vec2(seg_w, 28.0), egui::Sense::click());
            resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, on, crate::i18n::tr(label)));
            register(ui.ctx(), format!("button:{id}-{key}"), r);

            let fill = if on {
                t.pressed
            } else if resp.hovered() {
                t.hover
            } else {
                t.button
            };
            let stroke = if on {
                egui::Stroke::new(1.5, t.pick)
            } else if resp.hovered() {
                egui::Stroke::new(1.0, t.text_dim)
            } else {
                egui::Stroke::new(1.0, t.button_border)
            };
            let p = ui.painter();
            p.rect(r, egui::CornerRadius::same(4), fill, stroke, egui::StrokeKind::Inside);

            let icon_col = if on {
                t.pick
            } else if resp.hovered() {
                t.text
            } else {
                t.icon
            };
            let icon_rect = egui::Rect::from_center_size(r.center(), vec2(16.0, 16.0));
            crate::icons::paint(p, icon_rect, icon, icon_col);

            let resp = resp.on_hover_text(format!("{}: {}", crate::i18n::tr(label), crate::i18n::tr(tip)));
            if resp.clicked() {
                chosen = Some(key);
            }
        }
    });

    chosen
}

fn film_dust_mask(app: &mut LccApp, ctx: &egui::Context, d: &lcc_develop::DevelopSettings) {
    app.run_reported(ctx, "spot.filmDustMask", json!({"sensitivity": d.film_dust.sensitivity, "expand": d.film_dust.expand}));
}

/// Whether the photo has a scanner's infrared pass: seen once, it stays true. The pass is a fact of the decoded source, which
/// the decode cache drops when it needs room; without this the whole Infrared Dust Removal block vanishes with the cache and
/// the View choice is thrown away with it.
fn remember_infrared(known: bool, in_source: bool) -> bool {
    known || in_source
}

/// [`remember_infrared`] for photo `id`, kept in the interface's memory for the session.
fn has_infrared(app: &LccApp, ctx: &egui::Context, id: PhotoId) -> bool {
    let key = egui::Id::new(("removeHasInfrared", id.0));
    let known = ctx.data(|d| d.get_temp::<bool>(key)).unwrap_or(false);
    let now = remember_infrared(known, app.session.source_info(id).infrared.is_some());
    if now != known {
        ctx.data_mut(|d| d.insert_temp(key, now));
    }
    now
}

fn infrared_dust(app: &mut LccApp, ui: &mut egui::Ui, d: &lcc_develop::DevelopSettings) {
    let t = Tokens::get(ui.ctx());
    padded(ui, |ui| {
        ui.horizontal(|ui| {
            let mut on = d.film_dust.on();
            let r = ui.checkbox(&mut on, egui::RichText::new(crate::i18n::tr("Infrared Dust Removal")).strong()).on_hover_text(crate::i18n::tr(
                "Fill in the dust, hairs and scratches the scanner's infrared pass shows, before the picture is converted (as the scanner's own infrared cleaning does)",
            ));
            register(ui.ctx(), "checkbox:filmDustRemove", r.rect);
            if r.changed() {
                app.run_reported(ui.ctx(), "develop.set", json!({"control": "filmDust.remove", "value": if on { 1.0 } else { 0.0 }}));
            }
        });
        ui.label(
            egui::RichText::new(crate::i18n::tr(
                "Dust, hairs and scratches block infrared light. Check the Infrared or Mask view, then switch it on.",
            ))
            .size(11.0)
            .color(t.text_dim),
        );
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(crate::i18n::tr("View")).size(11.5).color(t.text_dim));
            for (v, label, hint) in [
                (0u8, "Photo", "The photo, with dust removal as set"),
                (1, "Infrared", "The scanner's infrared pass, with what will be filled in red"),
                (2, "Mask", "What will be filled, white on black"),
            ] {
                let r = text_button(ui, &format!("filmDustView{v}"), crate::i18n::tr(label), app.ui.film_dust_view == v)
                    .on_hover_text(crate::i18n::tr(hint));
                if r.clicked() {
                    app.ui.film_dust_view = v;
                }
            }
        });
    });
    super::edit::control_as(app, ui, d, "filmDust.sensitivity", true, Some("Strength"));
    super::edit::control_as(app, ui, d, "filmDust.expand", true, Some("Grow"));
    padded(ui, |ui| {
        ui.horizontal(|ui| {
            let film_mask = lcc_engine::cmd::film_dust::find_mask(d);
            let mask_selected = film_mask.is_some() && app.session.active_mask == film_mask;
            if text_button(ui, "filmDustMask", crate::i18n::tr("Edit as Mask"), mask_selected)
                .on_hover_text(crate::i18n::tr("The same marks as a mask of the photo: brush more in or out in the Masking panel"))
                .clicked()
            {
                film_dust_mask(app, ui.ctx(), d);
            }
        });
    });
}

/// Arms `tool` for the next stroke. The cable brush belongs to the Special section, so the tool row keeps the tool it
/// had, for when the cable brush is put down.
fn arm_remove_tool(app: &mut LccApp, tool: &str) {
    app.ui.tool = tool.into();
    if tool != "cable" {
        app.ui.remove_tool = tool.into();
    }
}

/// Special: the removers made for one kind of thing (cables, sensor dust), and the view that makes dust stand out.
const CABLE_DETECT_TIP: &str =
    "Find the wires, cables and cords in the photo and rebuild each line from its surroundings, with the photo's own grain";
const FIND_DUST_TIP: &str = "Heal the small, soft dark spots sensor dust leaves on smooth areas, and the dust this camera is known to have";
/// Said by Remove Dust while a sensor job (Remove Dust itself, or a map build) runs: the engine allows one at a time.
const DUST_BUSY_TIP: &str = "Wait for the camera sensor job that is running to finish";
const CABLE_BRUSH_TIP: &str = "Brush along a cable: the stroke snaps onto the line and rebuilds it";

/// What Remove Dust (`spot.findDust`) answered: the job of a selection of photos (`what` is [`REMOVE_DUST_JOB`], `total` the
/// photos it was asked to do), or the spots added to the one active photo. Read here and nowhere else, so a reply of another
/// shape is an error that is said, not a "no dust found".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DustResult {
    Batch { total: u64 },
    Single { added: u64 },
}

impl DustResult {
    pub(crate) fn read(reply: &serde_json::Value) -> Result<DustResult, String> {
        let number = |key: &str| reply.get(key).and_then(serde_json::Value::as_u64);
        match reply.get("what").map(serde_json::Value::as_str) {
            Some(Some(what)) if what == lcc_engine::cmd::sensor::REMOVE_DUST_JOB => {
                number("total").map(|total| DustResult::Batch { total }).ok_or_else(|| "spot.findDust: the job's answer has no `total`".to_string())
            }
            Some(_) => Err("spot.findDust: the answer is another kind of job".to_string()),
            None => number("added").map(|added| DustResult::Single { added }).ok_or_else(|| "spot.findDust: the answer has no `added`".to_string()),
        }
    }
}

/// What Remove Cables (`spot.cableDetect`) answered: how many cables it made spots of. (Nothing found is an error of the
/// command, not a reply with 0.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CableResult {
    pub found: u64,
}

impl CableResult {
    pub(crate) fn read(reply: &serde_json::Value) -> Result<CableResult, String> {
        reply
            .get("found")
            .and_then(serde_json::Value::as_u64)
            .map(|found| CableResult { found })
            .ok_or_else(|| "spot.cableDetect: the answer has no `found`".to_string())
    }
}

/// What `geometry.upright` says when its mode could not do what it says: the reason, or nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UprightNote(pub Option<String>);

impl UprightNote {
    pub(crate) fn read(reply: &serde_json::Value) -> UprightNote {
        UprightNote(reply.get("note").and_then(serde_json::Value::as_str).map(str::to_string))
    }
}

/// Special > Cables > Detect.
fn detect_cables(app: &mut LccApp, ctx: &egui::Context) {
    if let Some(reply) = app.run_reported(ctx, "spot.cableDetect", json!({})) {
        let found = app.report_once(ctx, CableResult::read(&reply)).map_or(0, |r| r.found);
        if found > 0 {
            app.toast(ctx, crate::i18n::tr_format!("Removing {n} cable{}", if found == 1 { "" } else { "s" }, n = found));
        }
    }
}

/// Special > Dust > Remove Dust.
fn find_dust(app: &mut LccApp, ctx: &egui::Context) {
    let Some(reply) = app.run_reported(ctx, "spot.findDust", json!({})) else { return };
    match app.report_once(ctx, DustResult::read(&reply)) {
        Some(DustResult::Batch { total }) => app.toast(ctx, crate::i18n::tr_format!("Removing dust from {n} photos", n = total)),
        Some(DustResult::Single { added: 0 }) => app.toast(ctx, crate::i18n::tr("No dust spots found")),
        Some(DustResult::Single { added }) => {
            app.toast(ctx, crate::i18n::tr_format!("Healed {n} dust spot{}", if added == 1 { "" } else { "s" }, n = added));
        }
        None => {}
    }
}

/// A sensor job (Remove Dust, or a camera map build) is running: the engine takes one at a time.
fn dust_busy(app: &LccApp) -> bool {
    app.session.sensor_job.as_ref().is_some_and(|j| !j.finished.load(std::sync::atomic::Ordering::Relaxed))
}

/// What both looks' Special sections say and do, worked out once: the Remove Dust key's words and state, and the two notes
/// under it.
struct SpecialFacts {
    dust_label: &'static str,
    busy: bool,
    camera_note: Option<String>,
    auto_note: Option<String>,
}

fn special_facts(app: &LccApp, id: PhotoId, d: &lcc_develop::DevelopSettings) -> SpecialFacts {
    let several = app.session.selection.ids.len() > 1;
    // the camera body's dust map, when it has one
    let body = app.session.source_info(id).pixels.and_then(|p| p.body);
    let camera_note = body.as_deref().and_then(lcc_engine::sensor_maps::get).filter(|m| m.dust.iter().any(|d| d.confirmed)).map(|m| {
        let confirmed = m.dust.iter().filter(|d| d.confirmed).count();
        crate::i18n::tr_format!("Camera {}: {} known dust spots", lcc_engine::sensor_maps::body_label(&m.body), confirmed)
    });
    let auto = d.spots.iter().filter(|sp| sp.auto.is_some()).count();
    SpecialFacts {
        dust_label: if several { "Remove Dust from Selected" } else { "Remove Dust" },
        busy: dust_busy(app),
        camera_note,
        auto_note: (auto > 0).then(|| crate::i18n::tr_format!("{} spot(s) from Remove Dust (outlined in amber)", auto)),
    }
}

/// The cable brush's key: put the brush down for the tool in hand, or pick it up (and leave the selected spot).
fn toggle_cable_brush(app: &mut LccApp, ctx: &egui::Context) {
    let on = app.ui.tool == "cable";
    app.ui.tool = if on { app.ui.remove_tool.clone() } else { "cable".into() };
    app.run_reported(ctx, "spot.select", json!({"index": null}));
}

/// The Remove Dust key was clicked: it does nothing while a sensor job runs (its key is shown disabled then).
fn click_find_dust(app: &mut LccApp, ctx: &egui::Context, busy: bool) {
    if !busy {
        find_dust(app, ctx);
    }
}

/// Visualize Spots (A) was ticked.
fn set_visualize_spots(app: &mut LccApp, on: bool) {
    app.ui.visualize_spots = on;
}

/// The Threshold slider of Special (what Visualize Spots shows as a spot), written once for both looks: a `ui.set`.
fn threshold_slider(app: &mut LccApp, ui: &mut egui::Ui) {
    let spec = ui_spec("ui.spotsThreshold", "Threshold");
    let out = slider(ui, &spec, app.ui.spots_threshold as f64, app.ui.visualize_spots, None);
    super::masking::set_interface_value(app, ui.ctx(), &spec, out);
}

/// The slider spec of an interface value of the Remove panel: its range and default are the control surfaces' (the target
/// `id`'s), so the panel, `ui.set` and the surfaces agree on them.
fn ui_spec(id: &'static str, label: &'static str) -> lcc_develop::ControlSpec {
    let t = lcc_surface::targets::target_spec(id);
    lcc_develop::ControlSpec {
        id,
        label,
        section: lcc_develop::Section::Detail,
        min: t.as_ref().map_or(0.0, |t| t.min),
        max: t.as_ref().map_or(100.0, |t| t.max),
        default: t.as_ref().map_or(50.0, |t| t.default),
        step: 1.0,
        decimals: 0,
        track: lcc_develop::Track::Plain,
        shade: lcc_develop::Shade::Plain,
    }
}

/// The new look's Special card: Cables (Detect, Brush), Dust (Remove Dust, Visualize Spots) and Threshold.
fn special_card(app: &mut LccApp, ui: &mut egui::Ui, lay: super::look_rows::Lay, id: PhotoId, d: &lcc_develop::DevelopSettings) {
    use crate::look::{Is, Mark, PLAIN};
    let g = lay.s.grid;
    let facts = special_facts(app, id, d);
    super::look_rows::card(ui, Some((crate::i18n::tr("Special"), lay.cols.control_x)), |ui| {
        // above a slider, keys end where its track ends
        let half = ((lay.cols.track_w - g.step) / 2.0).floor();
        let line = lay.line(ui);
        lay.label(ui, line, crate::i18n::tr("Cables"));
        let ctl = lay.control(line);
        let (a, b) = (
            Rect::from_min_size(ctl.min, vec2(half, g.control_h)),
            Rect::from_min_size(pos2(ctl.left() + half + g.step, ctl.top()), vec2(half, g.control_h)),
        );
        if lay.key(ui, a, "cableRemover", Mark::Text(crate::i18n::tr("Detect")), PLAIN).on_hover_text(crate::i18n::tr(CABLE_DETECT_TIP)).clicked() {
            detect_cables(app, ui.ctx());
        }
        let on = app.ui.tool == "cable";
        let brush = lay
            .key(ui, b, "cableBrush", Mark::Text(crate::i18n::tr("Brush")), Is { selected: on, enabled: true })
            .on_hover_text(crate::i18n::tr(CABLE_BRUSH_TIP));
        if brush.clicked() {
            toggle_cable_brush(app, ui.ctx());
        }

        let line = lay.line(ui);
        lay.label(ui, line, crate::i18n::tr("Dust"));
        let ctl = lay.control(line);
        let a = Rect::from_min_size(ctl.min, vec2(half, g.control_h));
        let key = lay.key(ui, a, "findDust", Mark::Text(crate::i18n::tr(facts.dust_label)), Is { selected: false, enabled: !facts.busy });
        if key.on_hover_text(crate::i18n::tr(FIND_DUST_TIP)).on_disabled_hover_text(crate::i18n::tr(DUST_BUSY_TIP)).clicked() {
            click_find_dust(app, ui.ctx(), facts.busy);
        }
        let mut v = app.ui.visualize_spots;
        let text = crate::i18n::tr("Visualize Spots (A)");
        let beside = crate::look::Draw::of(ui).wide(text) + g.tick + g.pad <= ctl.width() - half - g.step - g.pad;
        let (tick_row, tick_x) = if beside { (line, ctl.left() + half + g.step + g.pad) } else { (lay.line(ui), ctl.left()) };
        let r = lay.tick(ui, tick_row, tick_x, "visualizeSpots", text, &mut v);
        register(ui.ctx(), "checkbox:visualizeSpots", r.rect);
        if r.clicked() {
            set_visualize_spots(app, v);
        }

        for note in [&facts.camera_note, &facts.auto_note].into_iter().flatten() {
            let row = lay.row(ui, g.leading + g.step);
            let dd = crate::look::Draw::of(ui);
            dd.text(lay.control(row), egui::Align::Min, row.top() + g.leading / 2.0, dd.dim(), note);
        }
        threshold_slider(app, ui);
    });
    super::look_rows::between(ui);
}

fn special_removers(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId, d: &lcc_develop::DevelopSettings) {
    if let Some(lay) = super::look_rows::Lay::of(ui) {
        special_card(app, ui, lay, id, d);
        return;
    }
    let t = Tokens::get(ui.ctx());
    let facts = special_facts(app, id, d);
    padded(ui, |ui| {
        super::edit::sub_title(ui, crate::i18n::tr("Special"));
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(crate::i18n::tr("Cable Remover")).size(12.0));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // (laid out from the right: Detect reads first)
                let on = app.ui.tool == "cable";
                if text_button(ui, "cableBrush", crate::i18n::tr("Brush"), on).on_hover_text(crate::i18n::tr(CABLE_BRUSH_TIP)).clicked() {
                    toggle_cable_brush(app, ui.ctx());
                }
                if text_button(ui, "cableRemover", crate::i18n::tr("Detect"), false).on_hover_text(crate::i18n::tr(CABLE_DETECT_TIP)).clicked() {
                    detect_cables(app, ui.ctx());
                }
            });
        });
        ui.add_space(4.0);

        let key = ui.add_enabled_ui(!facts.busy, |ui| text_button(ui, "findDust", crate::i18n::tr(facts.dust_label), false)).inner;
        if key.on_hover_text(crate::i18n::tr(FIND_DUST_TIP)).on_disabled_hover_text(crate::i18n::tr(DUST_BUSY_TIP)).clicked() {
            click_find_dust(app, ui.ctx(), facts.busy);
        }
        for note in [&facts.camera_note, &facts.auto_note].into_iter().flatten() {
            ui.label(egui::RichText::new(note).size(11.0).color(t.text_dim));
        }
        ui.add_space(4.0);

        // Visualize Spots (A): a black/white high-pass view that makes dust and specks stand out
        let mut v = app.ui.visualize_spots;
        let r = ui.checkbox(&mut v, crate::i18n::tr("Visualize Spots (A)"));
        register(ui.ctx(), "checkbox:visualizeSpots", r.rect);
        if r.changed() {
            set_visualize_spots(app, v);
        }
    });
    threshold_slider(app, ui);
}

/// The Remove panel's brush size is shown in thousandths of the photo's long edge (the engine keeps a fraction of it).
pub(crate) const REMOVE_SIZE_SCALE: f64 = 1000.0;

/// One of the Remove panel's three brush sliders: its spec (the id is an interface value of `ui.set`), the name `spot.update`
/// gives the same thing, how much a slider step is of it, and where its value is read from: the selected spot when it is
/// being edited, the panel's own (the next stroke's) otherwise.
pub(crate) struct RemoveSlider {
    pub(crate) spec: lcc_develop::ControlSpec,
    pub(crate) key: &'static str,
    pub(crate) scale: f64,
    pub(crate) of_spot: fn(&lcc_develop::Spot) -> f64,
    pub(crate) of_panel: fn(&crate::state::UiState) -> f64,
}

/// Size, Feather and Opacity, in the panel's order.
pub(crate) fn remove_sliders() -> [RemoveSlider; 3] {
    [
        RemoveSlider {
            spec: ui_spec("ui.removeSize", "Size"),
            key: "size",
            scale: REMOVE_SIZE_SCALE,
            of_spot: |sp| sp.size * REMOVE_SIZE_SCALE,
            of_panel: |ui| f64::from(ui.remove_size) * REMOVE_SIZE_SCALE,
        },
        RemoveSlider {
            spec: ui_spec("ui.removeFeather", "Feather"),
            key: "feather",
            scale: 1.0,
            of_spot: |sp| sp.feather,
            of_panel: |ui| f64::from(ui.remove_feather),
        },
        RemoveSlider {
            spec: ui_spec("ui.removeOpacity", "Opacity"),
            key: "opacity",
            scale: 1.0,
            of_spot: |sp| sp.opacity,
            of_panel: |ui| f64::from(ui.remove_opacity),
        },
    ]
}

/// The three brush sliders. A slider moves the panel's value through `ui.set` (the next stroke's size, feather and opacity);
/// with `bound`, the spot being edited, it moves that spot too, inside one interaction (one Undo step per drag).
fn remove_brush_sliders(app: &mut LccApp, ui: &mut egui::Ui, bound: Option<(usize, &lcc_develop::Spot)>) {
    for s in remove_sliders() {
        let v = bound.map_or_else(|| (s.of_panel)(&app.ui), |(_, sp)| (s.of_spot)(sp));
        let out = slider(ui, &s.spec, v, true, None);
        match bound {
            Some((i, _)) => {
                let (id, key, scale) = (s.spec.id, s.key, s.scale);
                super::edit::apply_slider_out_in(app, &ui.ctx().clone(), &s.spec, out, |app, v| {
                    app.run("ui.set", json!({"id": id, "value": v}))?;
                    app.run("spot.update", json!({"index": i, key: v / scale}))
                });
            }
            None => super::masking::set_interface_value(app, ui.ctx(), &s.spec, out),
        }
    }
}

fn remove(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId) {
    let d = app.session.develop_of(id).unwrap_or_default();
    let lay = super::look_rows::Lay::of(ui);
    if lay.is_none() {
        header(ui, "Remove");
    }
    // (the new look has no lines between its cards)
    let rule = |ui: &mut egui::Ui| {
        if lay.is_none() {
            divider(ui);
        }
    };
    let t = Tokens::get(ui.ctx());
    if has_infrared(app, ui.ctx(), id) {
        infrared_dust(app, ui, &d);
        rule(ui);
    } else if app.ui.film_dust_view != 0 {
        app.ui.film_dust_view = 0;
    }

    // One tool row: it shows the picked spot's tool and changes it; otherwise it arms the next one. A spot just
    // painted is selected but not picked: the tool row and the sliders are for the next stroke, and leave it as it is.
    use lcc_develop::SpotMode;
    let sel = app.session.active_spot.and_then(|i| d.spots.get(i).map(|sp| (i, sp.clone())));
    let picked = sel.as_ref().filter(|(i, _)| app.session.picked_spot() == Some(*i));
    let spot_tool = picked.map(|(_, sp)| spot_tool_key(sp.mode));
    // picking a spot (its pin, its area, the keyboard) arms its tool, so the next stroke is made with it
    let seen = egui::Id::new("removeSeenSpot");
    let now = app.session.picked_spot();
    if ui.data(|m| m.get_temp::<Option<usize>>(seen)) != Some(now) {
        ui.data_mut(|m| m.insert_temp(seen, now));
        if let Some(tool) = spot_tool.filter(|t| *t != "flat") {
            arm_remove_tool(app, tool);
        }
    }
    let armed = spot_tool.map(str::to_string).unwrap_or_else(|| app.ui.tool.clone());
    let pick_mode = |app: &mut LccApp, ui: &mut egui::Ui| {
        if let Some(tool) = mode_segmented_bar(ui, "removeMode", &armed) {
            arm_remove_tool(app, tool);
            if let Some((i, _)) = picked.filter(|_| spot_tool != Some(tool)) {
                app.run_reported(ui.ctx(), "spot.update", json!({"index": i, "mode": tool}));
            }
        }
    };
    if lay.is_some() {
        pick_mode(app, ui);
    } else {
        padded(ui, |ui| pick_mode(app, ui));
    }
    // The selection row (Heal and Clone have none: every stroke is a spot with its own source)
    // (Add and Subtract work on the selected spot, picked or just painted)
    let selectable = match picked.or(sel.as_ref().filter(|_| app.ui.remove_sel_refine)) {
        Some((_, sp)) => matches!(sp.mode, SpotMode::Remove | SpotMode::Fill | SpotMode::Generate),
        None => app.ui.tool != "cable" && matches!(app.ui.remove_tool.as_str(), "remove" | "fill" | "generate"),
    };
    if let Some(lay) = lay {
        selection_card(app, ui, lay, selectable, spot_tool, sel.as_ref().map(|(i, sp)| (*i, sp)));
    } else {
        padded(ui, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if selectable {
                    ui.label(egui::RichText::new(crate::i18n::tr("Selection")).strong());
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    // latched like Add: while it is, every click or stroke starts a Remove of its own (Heal and Clone
                    // always do)
                    let latched = !app.ui.remove_sel_refine || !selectable;
                    let r = text_button(ui, "removeNew", crate::i18n::tr("+ New"), latched).on_hover_text(crate::i18n::tr("Start another Remove"));
                    if r.clicked() {
                        app.ui.remove_sel_refine = false;
                        app.ui.remove_sel_subtract = false;
                        if let Some(tool) = spot_tool.filter(|t| *t != "flat") {
                            arm_remove_tool(app, tool);
                        }
                        app.run_reported(ui.ctx(), "spot.select", json!({"index": null}));
                    }
                });
            });
            if selectable {
                remove_selection_section(app, ui, sel.as_ref().map(|(i, sp)| (*i, sp)));
            }
        });
    }

    if lay.is_some() {
        // (the new look counts the spots in the footer card)
    } else {
        padded(ui, |ui| {
            ui.label(egui::RichText::new(spots_on_photo(d.spots.len())).size(12.0).color(t.text_dim));
            if d.spots.is_empty() {
                ui.add_space(2.0);
                ui.label(egui::RichText::new(crate::i18n::tr("Paint over a distraction on the photo to remove it.")).size(11.0).color(t.text_dim));
            }
        });
    }

    let sel = app.session.active_spot.and_then(|i| d.spots.get(i).map(|sp| (i, sp.clone())));
    let bound = sel.as_ref().is_some_and(|(i, sp)| app.session.picked_spot() == Some(*i) && sp.shown_gen().is_none());

    let bound_spot = sel.as_ref().filter(|_| bound).map(|(i, sp)| (*i, sp.clone()));
    let brush_sliders = |app: &mut LccApp, ui: &mut egui::Ui| remove_brush_sliders(app, ui, bound_spot.as_ref().map(|(i, sp)| (*i, sp)));
    if lay.is_some() {
        super::look_rows::card(ui, None, |ui| brush_sliders(app, ui));
        super::look_rows::between(ui);
    } else {
        brush_sliders(app, ui);
    }
    let generative = sel.as_ref().is_some_and(|(_, sp)| sp.mode == lcc_develop::SpotMode::Generate);
    if generative || (sel.is_none() && app.ui.tool == "generate") {
        if let Some(lay) = lay {
            super::look_rows::card(ui, Some((crate::i18n::tr("Generative Fill"), lay.cols.control_x)), |ui| {
                egui::Frame::NONE
                    .inner_margin(egui::Margin { left: 12, right: 12, top: 0, bottom: 0 })
                    .show(ui, |ui| super::genfill::remove_section(app, ui, sel.clone().filter(|_| generative)));
            });
            super::look_rows::between(ui);
        } else {
            divider(ui);
            padded(ui, |ui| super::genfill::remove_section(app, ui, sel.clone().filter(|_| generative)));
        }
    }
    // Content-Aware's model: for a Content-Aware spot, or with the Content-Aware tool
    let content_aware = sel.as_ref().map_or(app.ui.tool == "fill", |(_, sp)| sp.mode == lcc_develop::SpotMode::Fill);
    // (the web build has no fill models)
    if content_aware && cfg!(not(target_arch = "wasm32")) {
        if let Some(lay) = lay {
            super::look_rows::card(ui, Some((crate::i18n::tr("Model"), lay.cols.control_x)), |ui| {
                egui::Frame::NONE.inner_margin(egui::Margin { left: 12, right: 12, top: 0, bottom: 0 }).show(ui, |ui| fill_model_section(app, ui));
            });
            super::look_rows::between(ui);
        } else {
            divider(ui);
            padded(ui, |ui| fill_model_section(app, ui));
        }
    }

    // --- Dedicated Selected Spot Section ---
    if let (Some(lay), Some((i, sp))) = (lay, sel.as_ref()) {
        selected_spot_card(app, ui, lay, *i, sp, d.spots.len());
    } else if let Some((i, sp)) = sel {
        divider(ui);
        padded(ui, |ui| {
            ui.horizontal(|ui| {
                super::edit::sub_title(
                    ui,
                    &format!(
                        "{}: {}",
                        crate::i18n::tr("Selected"),
                        crate::i18n::tr_format!("{mode} spot {} of {}", i + 1, d.spots.len(), mode = crate::i18n::tr(spot_mode_label(sp.mode))),
                    ),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    classic_spot_key(app, ui, SpotKey::Deselect, i, vec2(18.0, 18.0));
                });
            });
        });

        padded(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if spot_has_source(&sp) {
                    classic_spot_key(app, ui, SpotKey::Refresh, i, vec2(32.0, 26.0));
                }
                classic_spot_key(app, ui, SpotKey::Reset, i, vec2(32.0, 26.0));
                classic_spot_key(app, ui, SpotKey::Delete, i, vec2(32.0, 26.0));
            });
        });
    }
    rule(ui);
    special_removers(app, ui, id, &d);
    if let Some(lay) = lay {
        remove_footer_card(app, ui, lay, d.spots.len());
        return;
    }
    rule(ui);
    padded(ui, |ui| {
        let mut pins = app.ui.spot_pins;
        let r = ui.checkbox(&mut pins, crate::i18n::tr("Show Spot Pins (H)"));
        register(ui.ctx(), "checkbox:spotPins", r.rect);
        if r.changed() {
            app.run_reported(ui.ctx(), "view.spotPins", json!({"show": pins}));
        }
        tool_overlay_options(app, ui);
        ui.add_space(4.0);
        if !d.spots.is_empty() && text_button(ui, "removeClear", crate::i18n::tr("Delete all spots"), false).clicked() {
            delete_all(app, ui.ctx(), "Delete All Spots", "spot.delete", d.spots.len());
        }
    });
}

const TOOL_OVERLAY_TIP: &str = "When pins show on the photo (Shift+H cycles)";

/// The list of when the pins show on the photo, under the dropdown `r` of both looks.
fn tool_overlay_menu(app: &mut LccApp, r: &egui::Response) {
    let current = app.ui.tool_overlay;
    egui::Popup::menu(r).show(|ui| {
        for m in crate::state::ToolOverlay::ALL {
            let item = ui.pick_label(m == current, crate::i18n::tr(m.label()));
            register(ui.ctx(), format!("toolOverlay:{}", m.name()), item.rect);
            if item.clicked() {
                app.run_reported(ui.ctx(), "view.toolOverlay", json!({"mode": m.name()}));
            }
        }
    });
}

pub(crate) fn tool_overlay_options(app: &mut LccApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(crate::i18n::tr("Tool Overlay")).color(t.text_dim));
        let current = app.ui.tool_overlay;
        let r = crate::widgets::dropdown(ui, "toolOverlay", crate::i18n::tr(current.label()), t.font(12.5), t.text_label)
            .on_hover_text(crate::i18n::tr(TOOL_OVERLAY_TIP));
        tool_overlay_menu(app, &r);
    });
}

pub fn dust_pump(app: &mut LccApp, ctx: &egui::Context) {
    let Some(job) = app.session.sensor_job.clone() else { return };
    if job.what != lcc_engine::cmd::sensor::REMOVE_DUST_JOB {
        return;
    }
    let running = !job.finished.load(std::sync::atomic::Ordering::Relaxed);
    if let Ok(v) = app.session.execute("dust.pump", &json!({}))
        && v.field("applied").as_u64().unwrap_or(0) > 0
    {
        ctx.request_repaint();
    }
    if running {
        ctx.request_repaint_after(std::time::Duration::from_millis(200));
    }
}

/// The eye in use: `app.ui.eye` held to the `n` eyes there are (0 when there is none).
pub(crate) fn clamp_eye(app: &mut LccApp, n: usize) -> usize {
    app.ui.eye = app.ui.eye.min(n.saturating_sub(1));
    app.ui.eye
}

/// Pupil Size and Darken of eye `i`: the same two sliders in both looks.
fn red_eye_sliders(app: &mut LccApp, ui: &mut egui::Ui, d: &lcc_develop::DevelopSettings, i: usize) {
    for k in ["pupilSize", "darken"] {
        let cid = format!("redEye.{i}.{k}");
        let Some(spec) = lcc_develop::controls::find(&cid) else { continue };
        let v = lcc_develop::controls::get(d, &cid).unwrap_or(spec.default);
        let out = slider(ui, spec, v, true, None);
        super::edit::apply_slider_out_in(app, &ui.ctx().clone(), spec, out, |app, v| app.run("develop.set", json!({"control": cid, "value": v})));
    }
}

/// Delete `n` things of a list, one `command` each from the last, as ONE step of the History and of Undo (and none at all
/// where the first refuses: the first refusal is said, once, and the rest are left alone, so a failure never leaves half a
/// list deleted behind several steps).
fn delete_all(app: &mut LccApp, ctx: &egui::Context, label: &str, command: &str, n: usize) {
    if app.run_reported(ctx, "develop.beginInteraction", json!({"label": label})).is_none() {
        return;
    }
    for i in (0..n).rev() {
        if app.run_reported(ctx, command, json!({"index": i})).is_none() {
            break;
        }
    }
    app.run_reported(ctx, "develop.endInteraction", json!({}));
}

/// The new look's Red Eye: the two kinds as joined keys, what to do in the second ink, the eye in use as a card.
fn red_eye_dense(app: &mut LccApp, ui: &mut egui::Ui, lay: super::look_rows::Lay, d: &lcc_develop::DevelopSettings) {
    use crate::look::{Mark, PLAIN};
    let g = lay.s.grid;
    let row = lay.line(ui);
    let keys = lay.whole(row);
    let marks = [Mark::Text(crate::i18n::tr("Red Eye")), Mark::Text(crate::i18n::tr("Pet Eye"))];
    let resps = lay.keys(ui, keys, &[&marks], &["eyeMode-red", "eyeMode-pet"], Some(usize::from(app.ui.eye_pet)), &|_| true);
    for (i, r) in resps.iter().enumerate() {
        if r.clicked() {
            app.ui.eye_pet = i == 1;
        }
    }
    dense_note(ui, lay, crate::i18n::tr("Drag over an eye on the photo; the pupil inside is found automatically."));
    let n = d.red_eye.len();
    if n == 0 {
        return;
    }
    let i = clamp_eye(app, n);
    let Some(eye) = d.red_eye.get(i).copied() else { return };
    let title =
        crate::i18n::tr_format!("{label} {index} of {n}", label = crate::i18n::tr(if eye.pet { "Pet Eye" } else { "Red Eye" }), index = i + 1, n = n);
    super::look_rows::card(ui, Some((&title, lay.cols.control_x)), |ui| {
        red_eye_sliders(app, ui, d, i);
        if eye.pet {
            let line = lay.line(ui);
            let mut on = eye.catchlight.is_some();
            let r = lay.tick(ui, line, line.left() + lay.cols.control_x, "catchlight", crate::i18n::tr("Add Catchlight"), &mut on);
            if r.clicked() {
                app.run_reported(ui.ctx(), "redeye.catchlight", json!({"index": i, "on": on}));
            }
        }
        let line = lay.line(ui);
        let ctl = lay.control(line);
        let half = ((lay.cols.track_w - g.step) / 2.0).floor();
        let a = Rect::from_min_size(ctl.min, vec2(half, g.control_h));
        if lay.key(ui, a, "eyeDelete", Mark::Text(crate::i18n::tr("Delete")), PLAIN).clicked() {
            app.run_reported(ui.ctx(), "redeye.delete", json!({"index": i}));
        }
        if n > 1 {
            let b = Rect::from_min_size(pos2(ctl.left() + half + g.step, ctl.top()), vec2(half, g.control_h));
            if lay.key(ui, b, "eyeDeleteAll", Mark::Text(crate::i18n::tr("Delete all")), PLAIN).clicked() {
                delete_all(app, ui.ctx(), "Delete All Eyes", "redeye.delete", n);
            }
        }
    });
    super::look_rows::between(ui);
}

fn red_eye(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId) {
    let d = app.session.develop_of(id).unwrap_or_default();
    if let Some(lay) = super::look_rows::Lay::of(ui) {
        red_eye_dense(app, ui, lay, &d);
        return;
    }
    header(ui, "Red Eye");
    padded(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            for (label, pet) in [("Red Eye", false), ("Pet Eye", true)] {
                if text_button(ui, &format!("eyeMode-{}", if pet { "pet" } else { "red" }), label, app.ui.eye_pet == pet).clicked() {
                    app.ui.eye_pet = pet;
                }
            }
        });
        ui.add_space(8.0);
        ui.label(
            egui::RichText::new(crate::i18n::tr("Drag over an eye on the photo; the pupil inside is found automatically."))
                .color(Tokens::get(ui.ctx()).text_dim),
        );
    });
    let n = d.red_eye.len();
    if n == 0 {
        return;
    }
    let i = clamp_eye(app, n);
    let Some(&eye) = d.red_eye.get(i) else { return };
    divider(ui);
    super::edit::sub_title(
        ui,
        &crate::i18n::tr_format!(
            "{label} {index} of {n}",
            label = crate::i18n::tr(if eye.pet { "Pet Eye" } else { "Red Eye" }),
            index = i + 1,
            n = n
        ),
    );
    red_eye_sliders(app, ui, &d, i);
    padded(ui, |ui| {
        if eye.pet {
            let mut on = eye.catchlight.is_some();
            if ui.checkbox(&mut on, crate::i18n::tr("Add Catchlight")).changed() {
                app.run_reported(ui.ctx(), "redeye.catchlight", json!({"index": i, "on": on}));
            }
            ui.add_space(4.0);
        }
        ui.horizontal(|ui| {
            if text_button(ui, "eyeDelete", crate::i18n::tr("Delete"), false).clicked() {
                app.run_reported(ui.ctx(), "redeye.delete", json!({"index": i}));
            }
            if n > 1 && text_button(ui, "eyeDeleteAll", crate::i18n::tr("Delete all"), false).clicked() {
                delete_all(app, ui.ctx(), "Delete All Eyes", "redeye.delete", n);
            }
        });
    });
}

/// `panel.keywords` (⌘K): put the cursor in the Keywording panel's Add keyword box, as Lightroom
/// Classic's ⌘K does. Keywording is the Library module's panel, so this does nothing elsewhere.
/// Where the box isn't on screen yet (both sides hidden by `Tab`, the right side folded away, a
/// different docked panel standing alone, the section folded) the right side and the Keywords panel
/// are brought back first. The column's layout is otherwise left as it is: the pinned histogram and
/// the other panels stay put; the command no longer toggles the side panel on and off.
pub fn focus_add_keyword(app: &mut LccApp, ctx: &egui::Context) {
    if app.ui.module != crate::module::ModuleId::Library {
        return;
    }
    // a docked panel other than Keywords standing alone: switch it to Keywords
    if !matches!(app.ui.right, RightPanel::None | RightPanel::Keywords) {
        app.ui.right = RightPanel::Keywords;
    }
    // bring the right side back (Tab, the top bar's button, or a tool may have hidden it)
    if !app.ui.right_edge || app.ui.right_collapsed {
        app.ui.right_edge = true;
        app.ui.right_collapsed = false;
    }
    app.ui.hidden_panels.retain(|h| h.right_panel() != Some(RightPanel::Keywords));
    // the box is drawn by keywording(); unfold it in whichever view is showing (a no-op in the other)
    crate::panels::classic::set_open(app, crate::module::PanelId::Keywording, true);
    if app.ui.section_folded("keywording") {
        app.ui.toggle_folded("keywording");
    }
    ctx.memory_mut(|m| m.request_focus(crate::text_field::id("field:keyword")));
}

fn keywords(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId) {
    if app.session.catalog.photo(id).is_none() {
        return;
    }
    let top = ui.cursor().top();
    if fold_header(app, ui, "keywording", "Keywords") {
        keywording(app, ui);
    }
    hold_list_in_place(ui, top);
    super::keyword_list::show(app, ui);
}

/// What the Add keyword box keeps from one frame to the next (in egui memory): what was typed when the offers under it were
/// drawn, which offer the arrow keys stand on, where the offers were drawn (a click on them is not a click away from the box),
/// the pass they were drawn in, and whether the box itself was scrolled out of sight (its offers are not drawn then).
#[derive(Clone, Debug)]
struct OffersState {
    typed: String,
    at: Option<String>,
    drawn: Rect,
    pass: u64,
    hidden: bool,
}

impl Default for OffersState {
    fn default() -> Self {
        OffersState { typed: String::new(), at: None, drawn: Rect::NOTHING, pass: 0, hidden: false }
    }
}

/// How many suggestions the Keywording box offers: three to a row, three rows (both looks).
const SUGGESTIONS: usize = 9;

/// One suggestion of the Keywording box: the keyword it adds, its whole name (the hover) and what its chip says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SuggestionChip {
    pub(crate) keyword: String,
    pub(crate) whole: String,
    pub(crate) text: String,
}

/// The suggestions as both looks show them: a chip says the keyword's own name when the box is grouped and no other
/// suggestion has the same name, else the whole path; a path is always written with ` › ` between its parts, never the
/// catalog's `|`.
pub(crate) fn suggestion_chips(suggestions: &[String], grouped: bool) -> Vec<SuggestionChip> {
    let names = if grouped { super::keywording::suggestion_names(suggestions) } else { Vec::new() };
    suggestions
        .iter()
        .enumerate()
        .map(|(i, k)| {
            let shown = names.get(i).filter(|n| !n.contains(" › ")).map_or(k.as_str(), String::as_str);
            SuggestionChip { keyword: k.clone(), whole: k.replace('|', " › "), text: shown.replace('|', " › ") }
        })
        .collect()
}

/// The keyword the painter is painting with, if it is painting keywords.
fn keyword_painting(app: &LccApp) -> Option<String> {
    app.ui.lib.painter.as_ref().filter(|p| p.kind == crate::libtools::PaintKind::Keywords).map(|p| p.value.clone())
}

/// The Paint / Stop key and Return in the painter's field (both looks): Stop always stops; Paint starts only with a keyword to
/// paint (an empty field made a painter with nothing in it in Classic).
fn paint_keyword(app: &mut LccApp, ctx: &egui::Context, painting: bool, typed: &str) {
    if !painting && typed.trim().is_empty() {
        return;
    }
    let keyword = if painting { serde_json::Value::Null } else { json!(typed) };
    app.run_reported(ctx, "tool.keywordPainter", json!({"keyword": keyword}));
}

/// What Return or an offer gives: nothing when the text has no keyword in it (the field keeps what was typed and a message
/// says why), else the keywords to add. `true` when the keywords were given.
fn give_keywords(app: &mut LccApp, ctx: &egui::Context, keywords: Vec<String>) -> bool {
    if keywords.is_empty() {
        app.toast(ctx, crate::i18n::tr("Nothing to add: type a keyword, or several with commas between them"));
        return false;
    }
    app.run_reported(ctx, "photo.setMeta", json!({"addKeywords": keywords})).is_some()
}

pub(crate) fn keywording(app: &mut LccApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let dense = crate::look::dense(ui).is_some();
    // the new look has no margin of its own: its cards span the column
    padded_if(ui, !dense, |ui| {
        let kid = egui::Id::new("kw-input");
        let mut text = ui.data_mut(|d| d.get_temp::<String>(kid).unwrap_or_default());
        let selection = app.session.selected();
        let have: Vec<String> =
            app.caches.keyword_chips(&app.session.catalog, &selection).iter().filter(|c| c.on_all()).map(|c| c.path.clone()).collect();
        let field = crate::text_field::id("field:keyword");
        let oid = egui::Id::new("kw-offers");
        let pass = ui.ctx().cumulative_pass_nr();
        let before: OffersState = ui.data(|d| d.get_temp(oid)).unwrap_or_default();
        let last_frame = before.pass.checked_add(1) == Some(pass);
        let clicking = last_frame
            && ui.input(|i| (i.pointer.any_down() || i.pointer.any_released()) && i.pointer.interact_pos().is_some_and(|p| before.drawn.contains(p)));
        let typed = super::keywording::typing(&text).to_string();
        let offers = ((ui.memory(|m| m.has_focus(field)) || clicking) && !(last_frame && before.hidden))
            .then(|| app.caches.completions(&app.session.catalog, &have, &typed))
            .filter(|o| !o.keywords.is_empty() || o.create.is_some());
        let mut at = before.at.filter(|k| before.typed == typed && offers.as_ref().is_some_and(|o| o.keywords.contains(k)));
        let mut picked = None;
        if let Some(o) = offers.as_ref().filter(|o| !o.keywords.is_empty()) {
            let pressed = |ui: &mut egui::Ui, key: egui::Key| {
                ui.input_mut(|i| {
                    let plain =
                        |e: &egui::Event| matches!(e, egui::Event::Key { key: k, pressed: true, modifiers, .. } if *k == key && modifiers.is_none());
                    let found = i.events.iter().any(plain);
                    i.events.retain(|e| !plain(e));
                    found
                })
            };
            let line = at.as_ref().and_then(|k| o.keywords.iter().position(|x| x == k));
            if pressed(ui, egui::Key::ArrowDown) {
                let next = line.map_or(0, |a| a.saturating_add(1)).min(o.keywords.len().saturating_sub(1));
                at = o.keywords.get(next).cloned();
            } else if pressed(ui, egui::Key::ArrowUp) {
                at = line.and_then(|a| a.checked_sub(1)).and_then(|a| o.keywords.get(a).cloned());
            }
            if let Some(k) = &at
                && pressed(ui, egui::Key::Enter)
            {
                picked = Some(super::keywording::Picked::Keyword(k.clone()));
            }
        }
        let bid = egui::Id::new("kw-begin");
        let begin = ui.data_mut(|d| d.remove_temp::<u64>(bid)).is_some_and(|asked| asked.checked_add(1) == Some(pass));
        let field = crate::text_field::TextField::singleline("field:keyword", &mut text)
            .hint(crate::i18n::tr("Add keyword"))
            .width(f32::INFINITY)
            .begin_edit(begin);
        let r = if dense {
            let h = crate::look::style_of(ui).grid.control_h;
            super::lib_form::card(ui, None, |ui| {
                super::lib_form::row(ui, "Keywords", h, |ui, rect| super::lib_form::text_in(ui, rect, field, "field:keyword", 1))
            })
        } else {
            field.show(ui)
        };
        let in_sight = ui.clip_rect().contains(r.response.rect.center());
        let mut drawn = Rect::NOTHING;
        if !in_sight {
            picked = None;
        }
        if offers.is_none() {
            r.response.clone().on_hover_text(crate::i18n::tr("Separate several keywords with commas. Return gives them to the selected photos."));
        }
        if let Some(o) = offers.as_ref().filter(|_| in_sight) {
            let (clicked, rect) = super::keywording::offers_below(ui, r.response.rect, o, at.as_deref());
            drawn = rect;
            picked = picked.or(clicked);
        }
        ui.data_mut(|d| d.insert_temp(oid, OffersState { typed: typed.clone(), at, drawn, pass, hidden: !in_sight }));
        let returned = r.ending == Some(crate::text_field::Ending::Return) && !text.trim().is_empty();
        let as_typed = |app: &LccApp, text: &str| -> Vec<String> {
            text.split(',').map(|s| app.session.catalog.typed_keyword(s)).filter(|s| !s.is_empty()).collect()
        };
        let adding: Option<Vec<String>> = match picked {
            Some(super::keywording::Picked::Keyword(k)) => {
                let mut kws = super::keywording::typed_before(&app.session.catalog, &text);
                kws.push(k);
                Some(kws)
            }
            Some(super::keywording::Picked::Typed) => Some(as_typed(app, &text)),
            None if returned => Some(as_typed(app, &text)),
            None => None,
        };
        if let Some(kws) = adding
            && give_keywords(app, ui.ctx(), kws)
        {
            text.clear();
            if !returned {
                ui.data_mut(|d| d.insert_temp(bid, pass));
            }
        }
        ui.data_mut(|d| d.insert_temp(kid, text));
        if dense {
            keywording_dense(app, ui, &selection, &have);
            return;
        }
        ui.add_space(8.0);
        super::keywording::view_switch(app, ui);
        ui.add_space(4.0);
        super::keywording::scope(app, ui, &selection);
        if app.ui.keywording_view == crate::state::KeywordingView::Keywords {
            super::keywording::chip_row(app, ui, &selection);
        } else {
            super::keywording::names_row(app, ui);
        }
        ui.add_space(10.0);
        keyword_set(app, ui);
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let pid = egui::Id::new("kw-painter");
            let painting = keyword_painting(app);
            let mut k: String = ui.data(|d| d.get_temp(pid)).unwrap_or_else(|| painting.clone().unwrap_or_default());
            let field = ui
                .add_enabled_ui(painting.is_none(), |ui| {
                    crate::text_field::TextField::singleline("field:keywordPainter", &mut k)
                        .hint(crate::i18n::tr("Keyword to paint"))
                        .width(130.0)
                        .show(ui)
                })
                .inner;
            ui.data_mut(|d| d.insert_temp(pid, k.clone()));
            let label = if painting.is_some() { "Stop" } else { "Paint" };
            let returned = field.ending == Some(crate::text_field::Ending::Return) && painting.is_none();
            if text_button(ui, "keywordPaint", label, painting.is_some())
                .on_hover_text(crate::i18n::tr("Click photos in the grid to toggle the keyword; Esc stops"))
                .clicked()
                || returned
            {
                paint_keyword(app, ui.ctx(), painting.is_some(), &k);
            }
        });
        ui.add_space(10.0);
        let suggestions = (*app.caches.suggestions(&app.session.catalog, &have, "", SUGGESTIONS)).clone();
        if !suggestions.is_empty() {
            ui.label(egui::RichText::new(crate::i18n::tr("Suggestions")).color(t.text_dim));
            let chips = suggestion_chips(&suggestions, app.ui.settings.keyword_chips == crate::state::KeywordChips::Grouped);
            let bw = ((ui.available_width() - 8.0) / 3.0).floor().max(40.0);
            let font = t.font(11.5);
            egui::Grid::new("kw-suggest-grid").num_columns(3).spacing([4.0, 4.0]).show(ui, |ui| {
                for (i, chip) in chips.iter().enumerate() {
                    let name = super::keywording::chip_label(&chip.text, false, bw - 12.0, |s| {
                        ui.painter().layout_no_wrap(s.to_string(), font.clone(), t.text_label).size().x
                    });
                    let r = ui
                        .add_sized([bw, 22.0], egui::Button::new(egui::RichText::new(name).font(font.clone()).color(t.text_label)).truncate())
                        .on_hover_text(&chip.whole);
                    register(ui.ctx(), format!("kwSuggest:{}", chip.keyword), r.rect);
                    if r.clicked() {
                        app.run_reported(ui.ctx(), "photo.setMeta", json!({"addKeywords": [chip.keyword]}));
                    }
                    if i % 3 == 2 {
                        ui.end_row();
                    }
                }
            });
        }
    });
}

/// [`padded`] when `pad`; else `add` as it is (the new look's cards span the column).
fn padded_if(ui: &mut egui::Ui, pad: bool, add: impl FnOnce(&mut egui::Ui)) {
    if pad {
        padded(ui, add);
    } else {
        add(ui);
    }
}

/// The Keywording box under its keyword field, in the new look: tabs over the chips, then the keyword set, the
/// painter and the suggestions on one card, each on the form's columns.
fn keywording_dense(app: &mut LccApp, ui: &mut egui::Ui, selection: &[PhotoId], have: &[String]) {
    use crate::look::{Draw, Is, Mark, PLAIN, State, parts};
    use crate::panels::lib_form as form;
    use crate::state::KeywordingView as V;
    let s = crate::look::style_of(ui);
    let g = s.grid;
    let views = [V::Keywords, V::Containing, V::WillExport];
    let items = [("Keywords", "keywords"), ("& Containing", "containing"), ("Will Export", "willExport")];
    let view = app.ui.keywording_view;
    let chosen = views.iter().position(|v| *v == view).unwrap_or(0);
    let photos = app.caches.selected_photos(&app.session.catalog, selection);
    let (clicked, ()) = form::card_tabbed(ui, None, Some(("keywordView", &items, chosen)), |ui| {
        // "On 4 photos": whose keywords these are, when there are several
        let label = if photos >= 2 { crate::i18n::tr_format!("On {n} photos", n = photos) } else { String::new() };
        let f = form::Form::of(ui);
        let top = ui.cursor().top();
        form::flow(ui, &label, |ui| {
            if view == V::Keywords {
                super::keywording::chip_row(app, ui, selection);
            } else {
                super::keywording::names_row(app, ui);
            }
        });
        if photos >= 2 {
            let at = Rect::from_min_size(pos2(f.left + f.cols.margin, top), vec2(f.cols.label_w, g.control_h));
            register(ui.ctx(), "keywordScope", at);
        }
    });
    if let Some(v) = clicked.and_then(|i| views.get(i)) {
        app.ui.keywording_view = *v;
    }

    let t = Tokens::get(ui.ctx());
    let sets = lcc_engine::cmd::keywords::keyword_sets_json(&app.session);
    let current = sets.get("current").and_then(|c| c.as_str()).unwrap_or_default().to_string();
    let chips = app.caches.keyword_chips(&app.session.catalog, selection);
    let suggestions = (*app.caches.suggestions(&app.session.catalog, have, "", SUGGESTIONS)).clone();
    form::card(ui, None, |ui| {
        // the set's drop-down
        form::row(ui, "Keyword Set", g.control_h, |ui, rect| {
            let shown = crate::i18n::builtin_label(&current, current == lcc_engine::cmd::keywords::RECENT);
            let r = parts::dropdown(ui, rect, "kw-set", shown, PLAIN);
            register(ui.ctx(), "keywordSetCombo", r.rect);
            egui::Popup::menu(&r).show(|ui| keyword_set_menu(app, ui, &sets, &current));
        });
        // its nine keys, three to a row (⌥1–⌥9; Alt+1–Alt+9 off macOS)
        let mut kws: Vec<String> =
            sets.get("keywords").and_then(|k| k.as_array()).into_iter().flatten().filter_map(|k| k.as_str().map(str::to_string)).collect();
        let none_in_set = kws.is_empty();
        kws.resize(lcc_engine::cmd::keywords::KEYWORD_SET_SLOTS, String::new());
        let mac = ui.ctx().os() == egui::os::OperatingSystem::Mac;
        let key = |i: usize| crate::menubar::shortcut_text(&format!("Alt+{}", i + 1), mac);
        // a set with nothing in it is one quiet line, not nine empty keys
        let toggled = if none_in_set {
            form::row(ui, "", g.number_h, |ui, rect| {
                let d = Draw::of(ui);
                d.text(rect, egui::Align::Min, rect.center().y, d.dim(), crate::i18n::tr("Keywords you add to this set appear here."));
                None
            })
        } else {
            form::row(ui, "", 3.0 * g.control_h, |ui, rect| {
                let d = Draw::of(ui);
                let joints = d.joined(rect, &[3, 3, 3]);
                let mut toggled = None;
                for (i, (k, j)) in kws.iter().zip(joints.iter()).enumerate() {
                    if k.is_empty() {
                        let resp = ui.interact(j.content, ui.id().with(("kw-set-slot", i)), Sense::hover());
                        d.joint(j, Mark::Text(""), State::Disabled);
                        let said = format!("{} {}", crate::i18n::tr("Keyword Set"), key(i));
                        resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, false, &said));
                        register(ui.ctx(), format!("kwSetEmpty:{}", i + 1), j.content);
                        resp.on_hover_text(key(i));
                        continue;
                    }
                    let chip = chips.iter().find(|c| lcc_catalog::keywords::same(&c.path, &lcc_catalog::keywords::clean(k)));
                    let on = chip.is_some_and(|c| c.on_all());
                    let some = chip.is_some() && !on;
                    let short = format!("{}{}", k.rsplit('|').next().unwrap_or(k), if some { " *" } else { "" });
                    let resp = ui.interact(j.content, ui.id().with(("kw-set-slot", i)), Sense::click());
                    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, on, &short));
                    register(ui.ctx(), format!("kwSet:{}", i + 1), j.content);
                    if on {
                        register(ui.ctx(), format!("kwSetOn:{}", i + 1), j.content);
                    } else if some {
                        register(ui.ctx(), format!("kwSetSome:{}", i + 1), j.content);
                    }
                    let fitted = form::cut_end(&short, j.content.width() - 2.0 * g.pad, |s| d.wide(s));
                    d.joint(j, Mark::Text(&fitted), parts::state_of(&resp, Is { selected: on, enabled: true }));
                    if resp.on_hover_text(format!("{}: {}", k.replace('|', " › "), key(i))).clicked() {
                        toggled = Some(i + 1);
                    }
                }
                toggled
            })
        };
        if let Some(n) = toggled {
            app.run_reported(ui.ctx(), "keyword.toggleFromSet", json!({"index": n}));
        }
        // the painter: click photos in the grid to give them (or take away) a keyword
        let pid = egui::Id::new("kw-painter");
        let painting = keyword_painting(app);
        let mut k: String = ui.data(|d| d.get_temp(pid)).unwrap_or_else(|| painting.clone().unwrap_or_default());
        let go = form::row(ui, "Keyword to paint", g.control_h, |ui, rect| {
            let key_w = (rect.width() / 3.0).floor();
            let field = Rect::from_min_size(rect.min, vec2(rect.width() - key_w - g.step, rect.height()));
            let paint = Rect::from_min_size(pos2(rect.right() - key_w, rect.top()), vec2(key_w, rect.height()));
            let r = ui
                .add_enabled_ui(painting.is_none(), |ui| {
                    let tf = crate::text_field::TextField::singleline("field:keywordPainter", &mut k).hint(crate::i18n::tr("Keyword"));
                    form::text_in(ui, field, tf, "field:keywordPainter", 1)
                })
                .inner;
            let label = crate::i18n::tr(if painting.is_some() { "Stop" } else { "Paint" });
            let resp = parts::key(ui, paint, "keywordPaint", Mark::Text(label), Is { selected: painting.is_some(), enabled: true })
                .on_hover_text(crate::i18n::tr("Click photos in the grid to toggle the keyword; Esc stops"));
            register(ui.ctx(), "button:keywordPaint", paint);
            resp.clicked() || (r.ending == Some(crate::text_field::Ending::Return) && painting.is_none())
        });
        ui.data_mut(|d| d.insert_temp(pid, k.clone()));
        if go {
            paint_keyword(app, ui.ctx(), painting.is_some(), &k);
        }
        // suggestions: keywords used with the selection's keywords, else the most used (nine, three to a row)
        if !suggestions.is_empty() {
            let chips = suggestion_chips(&suggestions, app.ui.settings.keyword_chips == crate::state::KeywordChips::Grouped);
            let picked = form::row(ui, "Suggestions", 3.0 * g.control_h, |ui, rect| {
                let d = Draw::of(ui);
                let joints = d.joined(rect, &[3, 3, 3]);
                let mut picked = None;
                for (i, j) in joints.iter().enumerate() {
                    let Some(chip) = chips.get(i) else {
                        d.joint(j, Mark::Text(""), State::Disabled);
                        continue;
                    };
                    let name = form::cut_end(&chip.text, j.content.width() - 2.0 * g.pad, |s| d.wide(s));
                    let resp = ui.interact(j.content, ui.id().with(("kw-suggest", i)), Sense::click());
                    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &chip.whole));
                    register(ui.ctx(), format!("kwSuggest:{}", chip.keyword), j.content);
                    d.joint(j, Mark::Text(&name), parts::state_of(&resp, PLAIN));
                    if resp.on_hover_text(&chip.whole).clicked() {
                        picked = Some(chip.keyword.clone());
                    }
                }
                picked
            });
            if let Some(k) = picked {
                app.run_reported(ui.ctx(), "photo.setMeta", json!({"addKeywords": [k]}));
            }
        }
        let _ = t;
    });
}

/// Whether the user can delete the keyword set `name`: only a set they saved. Recent Keywords and the sets the app comes with
/// (`builtin` in `keyword.sets`) can't be, and a name no set has is nothing to delete.
pub(crate) fn set_can_be_deleted(sets: &serde_json::Value, name: &str) -> bool {
    sets["sets"].as_array().into_iter().flatten().any(|s| s["name"].as_str() == Some(name) && s["builtin"].as_bool() == Some(false))
}

/// Delete the keyword set `name`; the engine's refusal (a set the app comes with, a set that is gone) is told.
pub(crate) fn delete_keyword_set(app: &mut LccApp, ctx: &egui::Context, name: &str) {
    app.run_reported(ctx, "keyword.deleteSet", json!({"name": name}));
}

/// The keyword set drop-down's list, in both looks: the sets, Edit Set…, Save Current Keywords as Set… and, for a set the user
/// saved, Delete.
fn keyword_set_menu(app: &mut LccApp, ui: &mut egui::Ui, sets: &serde_json::Value, current: &str) {
    for set in sets["sets"].as_array().into_iter().flatten() {
        let name = set["name"].as_str().unwrap_or_default();
        if ui.pick_label(name == current, crate::i18n::builtin_label(name, name == lcc_engine::cmd::keywords::RECENT)).clicked() {
            app.run_reported(ui.ctx(), "keyword.useSet", json!({"name": name}));
            ui.close();
        }
    }
    ui.separator();
    let edit = ui.button(crate::i18n::tr("Edit Set…"));
    register(ui.ctx(), "keywordSetMenu:edit", edit.rect);
    if edit.clicked() {
        edit_keyword_set(app);
        ui.close();
    }
    if ui.button(crate::i18n::tr("Save Current Keywords as Set…")).clicked() {
        app.ui.dialog = Some(crate::state::Dialog::TextPrompt {
            title: "Save Keyword Set".into(),
            hint: "Set name".into(),
            value: String::new(),
            command: "keyword.saveSet".into(),
            params: json!({}),
            key: "name".into(),
        });
        ui.close();
    }
    if set_can_be_deleted(sets, current) {
        let delete = ui.button(crate::i18n::tr_format!("Delete “{current}”", current = current));
        register(ui.ctx(), "keywordSetMenu:delete", delete.rect);
        if delete.clicked() {
            delete_keyword_set(app, ui.ctx(), current);
            ui.close();
        }
    }
}

/// Keeps the Keyword List where it is on screen when the Keywords box above it (starting at
/// `top`) grows or shrinks: a keyword ticked or unticked in the list, another selection. Without it
/// a long tree slides away from under the pointer by a row of chips each time. It holds only while
/// the box's top is scrolled out of sight (at the top of the panel the box is watched growing) and
/// while the change does not come from the box itself (the pointer on it, or typing in its field).
fn hold_list_in_place(ui: &mut egui::Ui, top: f32) {
    let height = ui.cursor().top() - top;
    let key = egui::Id::new("kw-box-height");
    let pass = ui.ctx().cumulative_pass_nr();
    let before = ui.data(|d| d.get_temp::<(f32, u64)>(key)).filter(|&(_, drawn)| drawn.checked_add(1) == Some(pass)).map(|(h, _)| h);
    ui.data_mut(|d| d.insert_temp(key, (height, pass)));
    let Some(before) = before else { return };
    let grew = height - before;
    if !grew.is_finite() || grew.abs() < 0.5 || top >= ui.clip_rect().top() - 0.5 {
        return;
    }
    let old_box = Rect::from_x_y_ranges(ui.max_rect().x_range(), top..=top + before).intersect(ui.clip_rect());
    let on_box = ui.input(|i| i.pointer.latest_pos()).is_some_and(|p| old_box.contains(p));
    let typing = ui.memory(|m| m.has_focus(crate::text_field::id("field:keyword")));
    if on_box || typing {
        return;
    }
    ui.data_mut(|d| d.insert_temp(egui::Id::new(HOLD), (grew, pass)));
    ui.ctx().request_discard("the Keyword List holds its place");
}

pub(crate) fn edit_keyword_set(app: &mut LccApp) {
    let sets = lcc_engine::cmd::keywords::keyword_sets_json(&app.session);
    let current = sets.field("current").as_str().unwrap_or_default().to_string();
    let mut slots: Vec<String> = sets.field("keywords").as_array().into_iter().flatten().filter_map(|k| k.as_str().map(str::to_string)).collect();
    slots.resize(lcc_engine::cmd::keywords::KEYWORD_SET_SLOTS, String::new());
    let named = current != lcc_engine::cmd::keywords::RECENT;
    app.ui.dialog = Some(crate::state::Dialog::KeywordSet {
        replaces: named.then(|| current.clone()),
        name: if named { current } else { String::new() },
        slots,
        as_new: false,
    });
}

fn keyword_set(app: &mut LccApp, ui: &mut egui::Ui) {
    let selection = app.session.selected();
    let chips = app.caches.keyword_chips(&app.session.catalog, &selection);
    let t = Tokens::get(ui.ctx());
    let sets = lcc_engine::cmd::keywords::keyword_sets_json(&app.session);
    let current = sets.field("current").as_str().unwrap_or_default().to_string();
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(crate::i18n::tr("Keyword Set")).color(t.text_dim));
        let combo = crate::widgets::combo_box("kw-set")
            .selected_text(crate::i18n::builtin_label(&current, current == lcc_engine::cmd::keywords::RECENT))
            .show_ui(ui, |ui| keyword_set_menu(app, ui, &sets, &current));
        register(ui.ctx(), "keywordSetCombo", combo.response.rect);
    });
    let mut kws: Vec<String> = sets.field("keywords").as_array().into_iter().flatten().filter_map(|k| k.as_str().map(str::to_string)).collect();
    if kws.is_empty() {
        kws = vec![String::new(); lcc_engine::cmd::keywords::KEYWORD_SET_SLOTS];
    }
    let mac = ui.ctx().os() == egui::os::OperatingSystem::Mac;
    let key = |i: usize| crate::menubar::shortcut_text(&format!("Alt+{}", i + 1), mac);
    let bw = ((ui.available_width() - 8.0) / 3.0).floor().max(40.0);
    egui::Grid::new("kw-set-grid").num_columns(3).spacing([4.0, 4.0]).show(ui, |ui| {
        for (i, k) in kws.iter().enumerate() {
            if k.is_empty() {
                let r = ui.add_enabled_ui(false, |ui| ui.add_sized([bw, 22.0], egui::Button::new(""))).inner.on_disabled_hover_text(key(i));
                let said = format!("{} {}", crate::i18n::tr("Keyword Set"), key(i));
                r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, false, &said));
                register(ui.ctx(), format!("kwSetEmpty:{}", i + 1), r.rect);
                if i % 3 == 2 {
                    ui.end_row();
                }
                continue;
            }
            let chip = chips.iter().find(|c| lcc_catalog::keywords::same(&c.path, &lcc_catalog::keywords::clean(k)));
            let on = chip.is_some_and(|c| c.on_all());
            let some = chip.is_some() && !on;
            let short = format!("{}{}", k.rsplit('|').next().unwrap_or(k), if some { " *" } else { "" });
            let r = ui
                .add_sized(
                    [bw, 22.0],
                    egui::Button::new(egui::RichText::new(short).size(11.5).color(if on { t.text } else { t.text_label })).selected(on).truncate(),
                )
                .on_hover_text(format!("{}: {}", k.replace('|', " › "), key(i)));
            register(ui.ctx(), format!("kwSet:{}", i + 1), r.rect);
            if on {
                register(ui.ctx(), format!("kwSetOn:{}", i + 1), r.rect);
            } else if some {
                register(ui.ctx(), format!("kwSetSome:{}", i + 1), r.rect);
            }
            if r.clicked() {
                app.run_reported(ui.ctx(), "keyword.toggleFromSet", json!({"index": i + 1}));
            }
            if i % 3 == 2 {
                ui.end_row();
            }
        }
    });
}

fn versions(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId) {
    header(ui, "Versions");
    versions_body(app, ui, id);
}

pub(crate) fn versions_body(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId) {
    let Some(p) = app.session.catalog.photo(id).cloned() else { return };
    let t = Tokens::get(ui.ctx());
    padded_rows(ui, |ui| {
        let dense = crate::look::dense(ui);
        inset(ui, |ui| {
            let clicked = if dense.is_some() {
                // the whole width of the panel between the margins
                crate::widgets::text_button_wide(ui, "versionCreate", "Create Version", false, ui.available_width()).clicked()
            } else {
                text_button(ui, "versionCreate", crate::i18n::tr("Create Version"), false).clicked()
            };
            if clicked {
                app.run_reported(ui.ctx(), "version.create", json!({}));
            }
            ui.add_space(8.0);
        });
        // Named (made by you) and Auto (made by the app) versions
        let tab_id = egui::Id::new("versions-tab");
        let mut auto: bool = ui.data(|d| d.get_temp(tab_id)).unwrap_or(false);
        let named_n = p.versions.iter().filter(|v| !v.auto).count();
        let items = [("Named", "named"), ("Auto", "auto")];
        let labels =
            [crate::i18n::tr_format!("Named ({named_n})", named_n = named_n), crate::i18n::tr_format!("Auto ({})", p.versions.len() - named_n)];
        let items: Vec<(&str, &str)> = items.iter().zip(&labels).map(|((_, k), l)| (l.as_str(), *k)).collect();
        // new look: Named and Auto are the tabs of the card the rows sit on, end to end
        let mut card: Option<(egui::layers::ShapeIdx, f32, f32, f32)> = None;
        if let Some(s) = dense {
            let g = &s.grid;
            let panel = ui.max_rect();
            let (x0, x1) = (panel.left() + g.step, panel.right() - g.step);
            let (strip, _) = ui.allocate_exact_size(vec2(panel.width(), g.control_h), Sense::hover());
            let top = strip.bottom();
            let names: Vec<&str> = items.iter().map(|(l, _)| *l).collect();
            if let Some(i) = crate::look::parts::tabs(ui, [x0, x1], top, "versionsTab", &names, auto as usize) {
                auto = i == 1;
                ui.data_mut(|d| d.insert_temp(tab_id, auto));
            }
            let cells = crate::look::Draw::of(ui).tab_cells([x0, x1], top, 2);
            for ((_, key), cell) in items.iter().zip(cells) {
                register(ui.ctx(), format!("versionsTab:{key}"), cell);
            }
            card = Some((crate::look::parts::under(ui), x0, x1, top));
            ui.add_space(g.step);
        } else {
            inset(ui, |ui| {
                if let Some(i) = crate::widgets::segmented(ui, "versionsTab", &items, Some(auto as usize), 2) {
                    auto = i == 1;
                    ui.data_mut(|d| d.insert_temp(tab_id, auto));
                }
                ui.add_space(6.0);
            });
        }
        let shown: Vec<(usize, &lcc_catalog::Version)> = p.versions.iter().enumerate().filter(|(_, v)| v.auto == auto).collect();
        if shown.is_empty() {
            let msg = if auto { "No automatic versions." } else { "No versions yet. Create one to keep this look." };
            inset(ui, |ui| {
                ui.label(egui::RichText::new(crate::i18n::tr(msg)).color(t.text_dim));
            });
        }
        for (i, v) in shown.into_iter().rev() {
            let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), dense.map_or(58.0, |s| s.grid.list_row)), Sense::click());
            crate::widgets::announce(&resp, format!("{} {}", crate::i18n::tr("Version"), i + 1));
            register(ui.ctx(), format!("version:{i}"), r);
            let current = v.settings.same_ignoring_analyses(&p.develop);
            if let Some(s) = dense {
                // the kit's row: a small picture of the version's look, its name, and when it was made at the right
                // end; the version the photo has is chosen and carries a tick
                let when = short_time(&v.created);
                let tex = if ui.is_rect_visible(r) {
                    app.session.variant_job(id, &v.settings, 160).and_then(|job| app.renderer.variant(job))
                } else {
                    None
                };
                let picture = |p: &egui::Painter, tr: Rect| {
                    p.rect_filled(tr, 2.0, t.canvas);
                    if let Some(tex) = tex {
                        p.image(tex.id(), tr, crate::panels::presets::cover_uv(tr, tex.size), egui::Color32::WHITE);
                    }
                };
                let tails = [crate::look::Tail { icon: Icon::Check, name: "Current", on_hover: false }];
                let row = crate::look::Row {
                    name: &v.name,
                    end: &when,
                    picture: Some(&picture),
                    tail: if current { &tails } else { &[] },
                    ..Default::default()
                };
                let d = crate::look::Draw::new(ui.painter(), s);
                d.row(r, &row, crate::look::parts::state_of(&resp, crate::look::Is { selected: current, enabled: true }));
            } else {
                if resp.hovered() {
                    ui.painter().rect_filled(r, 4.0, t.hover.gamma_multiply(0.7));
                }
                let tr = Rect::from_min_size(r.min + vec2(4.0, 5.0), vec2(72.0, 48.0));
                ui.painter().rect_filled(tr, 2.0, t.canvas);
                if ui.is_rect_visible(tr)
                    && let Some(job) = app.session.variant_job(id, &v.settings, 160)
                    && let Some(tex) = app.renderer.variant(job)
                {
                    ui.painter().image(tex.id(), tr, crate::panels::presets::cover_uv(tr, tex.size), egui::Color32::WHITE);
                }
                let x = tr.right() + 10.0;
                ui.painter().with_clip_rect(r.with_max_x(r.right() - 24.0)).text(
                    pos2(x, r.top() + 18.0),
                    Align2::LEFT_CENTER,
                    &v.name,
                    t.semibold(13.0),
                    t.text,
                );
                let painter = ui.painter().with_clip_rect(r);
                painter.text(pos2(x, r.top() + 38.0), Align2::LEFT_CENTER, short_time(&v.created), t.font(11.0), t.text_dim);
                if current {
                    paint(ui.painter(), Rect::from_center_size(pos2(r.right() - 14.0, r.center().y), vec2(14.0, 14.0)), Icon::Check, t.accent);
                }
            }
            // resting on a version shows it in the loupe (nothing is changed)
            if resp.hovered() && !current {
                app.hover_preview =
                    Some(crate::HoverPreview { label: crate::i18n::tr_format!("Version: {}", v.name), settings: (*v.settings).clone() });
            }
            if resp.double_clicked() {
                crate::panels::dialogs::prompt(app, "Rename Version", "Version name", &v.name, "version.rename", json!({"index": i}), "name");
            } else if resp.clicked() && !current {
                app.run_reported(ui.ctx(), "version.restore", json!({"index": i}));
            }
            let resp = resp.on_hover_text(crate::i18n::tr(if current {
                "The photo has these settings"
            } else {
                "Click to restore · double-click to rename"
            }));
            crate::widgets::context_menu(&resp, |ui| {
                if ui.button(crate::i18n::tr("Restore")).clicked() {
                    app.run_reported(ui.ctx(), "version.restore", json!({"index": i}));
                }
                if ui.button(crate::i18n::tr("Update with Current Settings")).clicked() {
                    app.run_reported(ui.ctx(), "version.update", json!({"index": i}));
                }
                if ui.button(crate::i18n::tr("Rename…")).clicked() {
                    crate::panels::dialogs::prompt(app, "Rename Version", "Version name", &v.name, "version.rename", json!({"index": i}), "name");
                }
                if ui.button(crate::i18n::tr("Set as Before")).clicked() {
                    app.run_reported(ui.ctx(), "beforeAfter.setBefore", set_before_version_params(i));
                }
                ui.separator();
                if ui.button(crate::i18n::tr("Delete")).clicked() {
                    app.run_reported(ui.ctx(), "version.delete", json!({"index": i}));
                }
            });
        }
        if let (Some((place, x0, x1, top)), Some(s)) = (card, dense) {
            let d = crate::look::Draw::of(ui);
            let rect = Rect::from_min_max(pos2(x0, top), pos2(x1, ui.cursor().top() + s.grid.step));
            ui.painter().set(place, crate::look::paint::face(d.p, rect, egui::CornerRadius { nw: 0, ne: 0, ..d.round() }, &s.tray));
            ui.add_space(s.grid.step * 2.0);
        }
    });
}

/// A capture or creation time for a list row, in the UI language: English "Sep 30, 2026, 12:00 PM" (no seconds, 12-hour clock),
/// the others their date label and "HH:MM". Read from the ISO time itself, not from the long text the date code makes of it.
/// A year or a month alone is shown as that; a time that can't be read is shown as it is.
pub(crate) fn short_time(iso: &str) -> String {
    use chrono::{Datelike as _, NaiveDate, NaiveDateTime};
    let english = crate::i18n::language() == crate::i18n::Locale::En;
    if let Some((year, month)) = lcc_catalog::dates::partial_capture(iso) {
        if !english {
            return crate::i18n::display_time(iso);
        }
        // (chrono's `%b` is the English short month name)
        return month
            .and_then(|m| NaiveDate::from_ymd_opt(i32::from(year), u32::from(m), 1))
            .map_or_else(|| year.to_string(), |d| format!("{} {}", d.format("%b"), d.year()));
    }
    let Some(whole) = lcc_catalog::dates::normalize_iso(iso) else { return iso.to_string() };
    let Ok(at) = NaiveDateTime::parse_from_str(&whole, "%Y-%m-%dT%H:%M:%S") else { return iso.to_string() };
    // a date alone (no clock in what was given) shows no clock
    let clock = iso.trim().len() > 10;
    if english {
        let date = at.format("%b %-d, %Y").to_string();
        return if clock { format!("{date}, {}", at.format("%-I:%M %p")) } else { date };
    }
    let date = whole.get(..10).map_or_else(|| iso.to_string(), |d| crate::i18n::date_group_label(d, false));
    if clock { format!("{date} {}", at.format("%H:%M")) } else { date }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HistoryRow {
    Done,
    Current,
    Undone,
}

pub(crate) fn upright_note(app: &mut LccApp, ctx: &egui::Context, result: Option<&serde_json::Value>) {
    if let Some(UprightNote(Some(note))) = result.map(UprightNote::read) {
        app.toast(ctx, note);
    }
}

fn history_row(i: usize, cursor: Option<usize>) -> HistoryRow {
    match cursor {
        Some(c) if i == c => HistoryRow::Current,
        Some(c) if i > c => HistoryRow::Undone,
        _ => HistoryRow::Done,
    }
}

fn activity(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId) {
    header(ui, "History");
    history_body(app, ui, id);
}

/// The Develop panel's section a History section id stands for, where the panel has a bar for it: the History groups steps by
/// the engine's section ids ([`lcc_engine::history_groups::section_ids`]), which differ from the bars' ids in two places.
fn panel_section_of(section: &str) -> &str {
    match section {
        "basic" => "light",
        "lens" => "optics",
        other => other,
    }
}

/// What a History group made on `section` is called when the Develop panel has no bar of that name (English; `tr` it): what
/// the engine groups that the panel does not draw as a section of its own. "visibility" is the group an eye makes
/// (`develop.sectionEnabled`).
const GROUP_NAMES: &[(&str, &str)] = &[
    ("color", "Color"),
    ("crop", "Crop"),
    ("masking", "Masking"),
    ("healing", "Remove"),
    ("enhance", "Enhance"),
    ("visibility", "Section Visibility"),
];

/// The English name of the History group on `section`: the Develop panel's bar title where the panel has the bar (one source of
/// the words), else [`GROUP_NAMES`]. `None` for an id neither knows.
pub(crate) fn group_name(section: &str) -> Option<&str> {
    let panel = panel_section_of(section);
    super::edit::SECTIONS
        .iter()
        .find(|(id, _)| *id == panel)
        .map(|(_, title)| *title)
        .or_else(|| GROUP_NAMES.iter().find(|(id, _)| *id == section).map(|(_, name)| *name))
}

pub(crate) fn group_title(section: Option<&str>, step_label: &str, presets: &[lcc_develop::Preset]) -> String {
    match section {
        Some(section) => match group_name(section) {
            Some(name) => crate::i18n::tr(name).to_string(),
            // an id this build has no name for (a newer engine's): said as it is (a test holds every id of this build to a name)
            None => section.to_string(),
        },
        None => crate::i18n::history_label(step_label, presets),
    }
}

pub(crate) fn history_body(app: &mut LccApp, ui: &mut egui::Ui, id: PhotoId) {
    let Some(p) = app.session.catalog.photo(id).cloned() else { return };
    let t = Tokens::get(ui.ctx());
    padded_rows(ui, |ui| {
        inset(ui, |ui| {
            if p.history.is_empty() {
                ui.label(egui::RichText::new(crate::i18n::tr("No edits yet.")).color(t.text_dim));
            }
        });
        let cursor = p.history_index();
        if p.history_cursor.is_some_and(|c| c.saturating_add(1) < p.history.len()) {
            let mut back = false;
            inset(ui, |ui| back = text_button(ui, "historyLatest", "Return to Latest", false).clicked());
            if back {
                app.run_reported(ui.ctx(), "history.latest", json!({}));
            }
        }
        for g in lcc_engine::history_groups::groups(&p.history).into_iter().rev() {
            let several = g.end > g.start;
            let open_id = egui::Id::new(("historyGroupOpen", id.0, g.start));
            let open = several && ui.ctx().data(|d| d.get_temp::<bool>(open_id)).unwrap_or(false);
            let Some(newest) = p.history.get(g.end) else { continue };
            let first = p.history.get(g.start).map_or("", |h| h.label.as_str());
            let title = group_title(g.section.as_deref(), first, &app.session.presets);
            let title = if several { format!("{title} ({})", g.end - g.start + 1) } else { title };
            let holds_cursor = cursor.is_some_and(|c| (g.start..=g.end).contains(&c));
            let row = if holds_cursor && !open { HistoryRow::Current } else { history_row(g.end, cursor) };
            let lead = if !several {
                Icon::Clock
            } else if open {
                Icon::ChevronDown
            } else {
                Icon::ChevronRight
            };
            let (r, resp) = history_row_ui(ui, &t, &title, lead, row, 0.0, true);
            register(ui.ctx(), format!("historyGroup:{}", g.start), r);
            if !several {
                register(ui.ctx(), format!("history:{}", g.end), r);
            }
            if resp.clicked() {
                // the chevron expands; the rest of the row goes to the group's newest step
                if several
                    && resp.interact_pointer_pos().is_some_and(|pos| pos.x < r.left() + if crate::look::dense(ui).is_some() { 44.0 } else { 20.0 })
                {
                    ui.ctx().data_mut(|d| d.insert_temp(open_id, !open));
                } else {
                    app.run_reported(ui.ctx(), "history.restore", json!({"index": g.end}));
                }
            }
            step_menu(app, &resp, &newest.label, g.end);
            if !open {
                continue;
            }
            for i in (g.start..=g.end).rev() {
                let Some(h) = p.history.get(i) else { continue };
                let label = crate::i18n::history_label(&h.label, &app.session.presets);
                let (r, resp) = history_row_ui(ui, &t, &label, Icon::Clock, history_row(i, cursor), 20.0, false);
                register(ui.ctx(), format!("history:{i}"), r);
                if resp.clicked() {
                    app.run_reported(ui.ctx(), "history.restore", json!({"index": i}));
                }
                step_menu(app, &resp, &h.label, i);
            }
        }
    });
}

fn history_row_ui(ui: &mut egui::Ui, t: &Tokens, text: &str, icon: Icon, row: HistoryRow, indent: f32, heading: bool) -> (Rect, egui::Response) {
    if let Some(s) = crate::look::dense(ui) {
        // the kit's history row: the clock (or the chevron of a group) and the step; the step the photo is at is
        // chosen, the steps after it wait in the off ink; a step inside a group sits one gutter in
        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), s.grid.list_row), Sense::click());
        crate::widgets::announce(&resp, text);
        let depth = if indent > 0.0 { 1 } else { 0 };
        let r_row = crate::look::Row { depth, icon: Some(icon), name: text, strong: heading, quiet: row == HistoryRow::Undone, ..Default::default() };
        let is = match row {
            HistoryRow::Current => crate::look::Is { selected: true, enabled: true },
            HistoryRow::Undone => crate::look::Is { selected: false, enabled: true },
            HistoryRow::Done => crate::look::PLAIN,
        };
        crate::look::Draw::new(ui.painter(), s).row(r, &r_row, crate::look::parts::state_of(&resp, is));
        return (r, resp);
    }
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::click());
    crate::widgets::announce(&resp, text);
    if row == HistoryRow::Current {
        ui.painter().rect_filled(r, 3.0, t.pressed);
    } else if resp.hovered() {
        ui.painter().rect_filled(r, 3.0, t.hover);
    }
    let (ic, tc) = if row == HistoryRow::Undone { (t.text_disabled, t.text_disabled) } else { (t.icon, t.text_label) };
    paint(ui.painter(), Rect::from_min_size(r.min + vec2(indent, 4.0), vec2(16.0, 16.0)), icon, ic);
    let font = if heading { t.semibold(12.5) } else { t.font(12.5) };
    ui.painter().text(pos2(r.left() + indent + 24.0, r.center().y), Align2::LEFT_CENTER, text, font, tc);
    (r, resp)
}

/// "Set as Before" on version `i`: by its position, which is unique (version names are not).
fn set_before_version_params(i: usize) -> serde_json::Value {
    json!({"source": "version", "index": i})
}

/// "Create Version from Step": a version holding the settings of History step `i`, named after the step. The engine makes a version
/// of the photo's current settings, so the photo goes to the step first (as clicking the step does, and the cursor stays there). A
/// step that can't be gone to makes no version: the refusal is told, once, and nothing is made.
pub(crate) fn create_version_from_step(app: &mut LccApp, ctx: &egui::Context, i: usize, label: &str) {
    let already_there = app
        .session
        .active()
        .and_then(|id| app.session.catalog.photo(id))
        .is_some_and(|p| p.history_index() == Some(i) && p.history.get(i).is_some_and(|h| h.settings.same_ignoring_analyses(&p.develop)));
    let mut steps = Vec::with_capacity(2);
    if !already_there {
        steps.push(("history.restore", json!({"index": i})));
    }
    steps.push(("version.create", json!({"name": label})));
    app.run_sequence_reported(ctx, steps);
}

/// The context menu of History step `i` (labelled `label`).
fn step_menu(app: &mut LccApp, resp: &egui::Response, label: &str, i: usize) {
    crate::widgets::context_menu(resp, |ui| {
        if ui.button(crate::i18n::tr("Copy History Step Settings to Before")).clicked() {
            app.run_reported(ui.ctx(), "beforeAfter.setBefore", json!({"source": "history", "index": i}));
        }
        if ui.button(crate::i18n::tr("Create Version from Step")).clicked() {
            create_version_from_step(app, ui.ctx(), i, label);
        }
        ui.separator();
        if ui.button(crate::i18n::tr("Clear History")).clicked() {
            app.run_reported(ui.ctx(), "history.clear", json!({}));
        }
    });
}

pub(crate) fn cmd_icon(app: &LccApp, ui: &mut egui::Ui, id: &str, icon: Icon, label: &str, command: Option<&str>, active: bool) -> egui::Response {
    let sc = command.and_then(|c| crate::shortcuts::shortcut_of(&app.ui.settings.keymap, c));
    let tip = crate::widgets::command_tooltip(ui, label, sc);
    let r = crate::widgets::icon_button_named(ui, id, icon, vec2(28.0, 24.0), active, true, crate::i18n::tr(label), &tip);
    register(ui.ctx(), format!("button:{id}"), r.rect);
    r
}

/// How a Remove selection is made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SelectHow {
    /// A tool that waits for strokes or a click on the photo: the brush in use (`None`), Object, or the Colour key.
    Tool(Option<&'static str>),
    /// An area the engine finds at once (`spot.selection {kind}`).
    OneClick,
}

/// One way of making the Remove selection ("Select with"): its widget id, the kind it makes (a mask kind of the masking
/// table, or Clothing, which is a part of People and has no kind of its own) and how.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SelectWay {
    pub(crate) id: &'static str,
    pub(crate) kind: &'static str,
    pub(crate) how: SelectHow,
}

/// The one table of the ways, in the order both looks show them. Their words come from the masking table of mask kinds
/// ([`super::masking::KINDS`]), so Remove calls a kind what the Create New Mask tiles call it.
pub(crate) const SELECT_WAYS: [SelectWay; 8] = [
    SelectWay { id: "removeSelBrush", kind: "brush", how: SelectHow::Tool(None) },
    SelectWay { id: "removeSelObject", kind: "object", how: SelectHow::Tool(Some("object")) },
    SelectWay { id: "removeSelColour", kind: "colorRange", how: SelectHow::Tool(Some("colour")) },
    SelectWay { id: "removeSelSubject", kind: "subject", how: SelectHow::OneClick },
    SelectWay { id: "removeSelSky", kind: "sky", how: SelectHow::OneClick },
    SelectWay { id: "removeSelClothing", kind: "clothing", how: SelectHow::OneClick },
    SelectWay { id: "removeSelPeople", kind: "people", how: SelectHow::OneClick },
    SelectWay { id: "removeSelBackground", kind: "background", how: SelectHow::OneClick },
];

impl SelectWay {
    /// The way's name (English; run it through `tr`).
    pub(crate) fn label(&self) -> &'static str {
        super::masking::kind_of_id(self.kind).map_or("Clothing", |k| k.tile)
    }

    /// Whether this way is the one in use (a one-click way never is: it acts at once).
    fn on(&self, app: &LccApp) -> bool {
        match self.how {
            SelectHow::Tool(tool) => app.ui.remove_sel_tool.as_deref().filter(|t| *t != "brush") == tool,
            SelectHow::OneClick => false,
        }
    }

    /// The way was picked.
    fn pick(&self, app: &mut LccApp, ctx: &egui::Context, sel: Option<(usize, &lcc_develop::Spot)>) {
        match self.how {
            SelectHow::Tool(tool) => app.ui.remove_sel_tool = tool.map(str::to_string),
            SelectHow::OneClick => one_click_selection(app, ctx, self.kind, sel),
        }
    }
}

/// The selection tools of the Remove panel. With Add or Subtract they write into the selected spot's own selection;
/// with + New (and when no spot is selected) each makes a new spot. They never touch the mask list.
fn remove_selection_section(app: &mut LccApp, ui: &mut egui::Ui, sel: Option<(usize, &lcc_develop::Spot)>) {
    ui.horizontal_wrapped(|ui| {
        let (refine, subtract) = (app.ui.remove_sel_refine, app.ui.remove_sel_subtract);
        if text_button(ui, "removeSelAdd", crate::i18n::tr("Add"), refine && !subtract).clicked() {
            app.ui.remove_sel_refine = true;
            app.ui.remove_sel_subtract = false;
        }
        if text_button(ui, "removeSelSubtract", crate::i18n::tr("Subtract"), refine && subtract).clicked() {
            app.ui.remove_sel_refine = true;
            app.ui.remove_sel_subtract = true;
        }
    });
    // tools that wait for a stroke or a click on the photo (the brush is the one in use unless another is picked), then the
    // one-click selections
    for how in [SelectHow::Tool(None), SelectHow::OneClick] {
        ui.horizontal_wrapped(|ui| {
            for way in SELECT_WAYS.iter().filter(|w| std::mem::discriminant(&w.how) == std::mem::discriminant(&how)) {
                if text_button(ui, way.id, crate::i18n::tr(way.label()), way.on(app)).clicked() {
                    way.pick(app, ui.ctx(), sel);
                }
            }
        });
        if how == SelectHow::Tool(None) && app.ui.remove_sel_tool.as_deref() == Some("colour") {
            ui.add(egui::Slider::new(&mut app.ui.remove_sel_tolerance, 0.0..=100.0).text(crate::i18n::tr("Tolerance")));
        }
    }
    if let Some((i, sp)) = sel
        && sp.selection.as_ref().is_some_and(|s| !s.is_empty())
    {
        ui.horizontal_wrapped(|ui| {
            if text_button(ui, "removeSelUndo", crate::i18n::tr("Undo Step"), false).clicked() {
                app.run_reported(ui.ctx(), "spot.selection.undo", json!({"index": i}));
            }
            if text_button(ui, "removeSelClear", crate::i18n::tr("Clear Selection"), false).clicked() {
                app.run_reported(ui.ctx(), "spot.selection.clear", json!({"index": i}));
            }
        });
    }
}

/// A one-click selection (Subject, Sky, Clothing, People, Background) for Remove, in the selected spot's mode.
fn one_click_selection(app: &mut LccApp, ctx: &egui::Context, kind: &str, sel: Option<(usize, &lcc_develop::Spot)>) {
    // + New: a selection of its own, in the selected spot's mode
    let mut params = json!({"kind": kind, "op": if app.ui.remove_sel_subtract { "subtract" } else { "add" }});
    if !app.ui.remove_sel_refine && sel.is_some() {
        let mode = match sel.map(|(_, sp)| sp.mode) {
            Some(lcc_develop::SpotMode::Fill) => "fill",
            Some(lcc_develop::SpotMode::Generate) => "generate",
            _ => "remove",
        };
        app.run_reported(ctx, "spot.select", json!({"index": null}));
        if let Some(o) = params.as_object_mut() {
            o.insert("mode".into(), json!(mode));
        }
    } else if let Some(o) = params.as_object_mut().filter(|_| sel.is_none()) {
        let mode = app.ui.remove_tool.as_str();
        if matches!(mode, "remove" | "fill" | "generate") {
            o.insert("mode".into(), json!(mode));
        }
    }
    if let Err(e) = app.run_typed("spot.selection", params) {
        app.ai_error(ctx, e, None);
    }
}

/// "2 spots on this photo", with the plural of the count.
pub(crate) fn spots_on_photo(n: usize) -> String {
    match n {
        1 => crate::i18n::tr("1 spot on this photo").to_string(),
        n => crate::i18n::tr_format!("{n} spots on this photo", n = n),
    }
}

/// The new look's last Remove card: how many spots the photo has, Show Spot Pins, Tool Overlay and Delete all spots.
fn remove_footer_card(app: &mut LccApp, ui: &mut egui::Ui, lay: super::look_rows::Lay, spots: usize) {
    use crate::look::{Mark, PLAIN};
    let g = lay.s.grid;
    super::look_rows::card(ui, None, |ui| {
        let line = lay.line(ui);
        let d = crate::look::Draw::of(ui);
        d.text(lay.whole(line), egui::Align::Min, line.center().y, d.dim(), &spots_on_photo(spots));
        if spots == 0 {
            let line = lay.line(ui);
            let d = crate::look::Draw::of(ui);
            d.text(
                lay.whole(line),
                egui::Align::Min,
                line.center().y,
                d.dim(),
                crate::i18n::tr("Paint over a distraction on the photo to remove it."),
            );
        }
        let line = lay.line(ui);
        let mut pins = app.ui.spot_pins;
        let r = lay.tick(ui, line, lay.control(line).left(), "spotPins", crate::i18n::tr("Show Spot Pins (H)"), &mut pins);
        register(ui.ctx(), "checkbox:spotPins", r.rect);
        if r.clicked() {
            app.run_reported(ui.ctx(), "view.spotPins", json!({"show": pins}));
        }
        // Tool Overlay: when the pins show on the photo
        let line = lay.line(ui);
        lay.label(ui, line, crate::i18n::tr("Tool Overlay"));
        let current = app.ui.tool_overlay;
        let rect = lay.track(line);
        register(ui.ctx(), "dropdown:toolOverlay", rect);
        let r = crate::look::parts::dropdown(ui, rect, "toolOverlay", crate::i18n::tr(current.label()), PLAIN)
            .on_hover_text(crate::i18n::tr(TOOL_OVERLAY_TIP));
        tool_overlay_menu(app, &r);
        if spots > 0 {
            let line = lay.line(ui);
            let ctl = lay.control(line);
            let a = Rect::from_min_size(ctl.min, vec2(lay.cols.track_w.min(ctl.width()), g.control_h));
            if lay.key(ui, a, "removeClear", Mark::Text(crate::i18n::tr("Delete all spots")), PLAIN).clicked() {
                delete_all(app, ui.ctx(), "Delete All Spots", "spot.delete", spots);
            }
        }
    });
    super::look_rows::between(ui);
}

/// A line in the second ink at the margin, between cards.
fn dense_note(ui: &mut egui::Ui, lay: super::look_rows::Lay, text: &str) {
    let g = lay.s.grid;
    let row = lay.row(ui, g.reading_row.min(g.form_row));
    let d = crate::look::Draw::of(ui);
    d.text(lay.whole(row), egui::Align::Min, row.center().y, d.dim(), text);
}

/// The new look's Remove selection: Selection (New latched, Add, Subtract), Select with, Undo Step, Clear Selection.
/// Heal and Clone make no selection: New stays, and the rest waits.
fn selection_card(
    app: &mut LccApp,
    ui: &mut egui::Ui,
    lay: super::look_rows::Lay,
    selectable: bool,
    spot_tool: Option<&str>,
    sel: Option<(usize, &lcc_develop::Spot)>,
) {
    use crate::look::Mark;
    let g = lay.s.grid;
    super::look_rows::card(ui, None, |ui| {
        let line = lay.line(ui);
        lay.label(ui, line, crate::i18n::tr("Selection"));
        let ctl = lay.control(line);
        // three quarters of the column, all of it when the names would not fit
        let part = if lay.text_fits(ui, ctl.width() * 0.75 / 3.0, &[crate::i18n::tr("Subtract")]) { 0.75 } else { 1.0 };
        let keys = Rect::from_min_size(ctl.min, vec2(ctl.width() * part, g.control_h));
        let (refine, subtract) = (app.ui.remove_sel_refine, app.ui.remove_sel_subtract);
        // latched like Add: while it is, every click or stroke starts a Remove of its own (Heal and Clone always do)
        let latched = !refine || !selectable;
        let chosen = if latched {
            0
        } else if subtract {
            2
        } else {
            1
        };
        let marks = [Mark::Both(Icon::Plus, crate::i18n::tr("New")), Mark::Text(crate::i18n::tr("Add")), Mark::Text(crate::i18n::tr("Subtract"))];
        let resps = lay.keys(ui, keys, &[&marks], &["removeNew", "removeSelAdd", "removeSelSubtract"], Some(chosen), &|i| i == 0 || selectable);
        for (i, r) in resps.into_iter().enumerate() {
            let r = if i == 0 { r.on_hover_text(crate::i18n::tr("Start another Remove")) } else { r };
            if !r.clicked() {
                continue;
            }
            match i {
                0 => {
                    app.ui.remove_sel_refine = false;
                    app.ui.remove_sel_subtract = false;
                    if let Some(tool) = spot_tool.filter(|t| *t != "flat") {
                        arm_remove_tool(app, tool);
                    }
                    app.run_reported(ui.ctx(), "spot.select", json!({"index": null}));
                }
                _ => {
                    app.ui.remove_sel_refine = true;
                    app.ui.remove_sel_subtract = i == 2;
                }
            }
        }
        if !selectable {
            return;
        }
        // what makes the selection: the brush in use, or a tool that waits for a click on the photo, or a one-click kind
        let line = lay.line(ui);
        lay.label(ui, line, crate::i18n::tr("Select with"));
        let ctl = lay.control(line);
        // two rows of four; more rows of fewer when the names would not fit
        let longest = [crate::i18n::tr("Background"), crate::i18n::tr("Clothing"), crate::i18n::tr("Color")];
        let per = [4_usize, 3, 2].into_iter().find(|n| lay.text_fits(ui, ctl.width() / *n as f32, &longest)).unwrap_or(2);
        let rows_n = SELECT_WAYS.len().div_ceil(per);
        let area = Rect::from_min_size(ctl.min, vec2(ctl.width(), rows_n as f32 * g.control_h));
        ui.add_space((rows_n as f32 - 1.0) * g.control_h);
        let marks: Vec<Mark<'_>> = SELECT_WAYS.iter().map(|w| Mark::Text(crate::i18n::tr(w.label()))).collect();
        let ids: Vec<&str> = SELECT_WAYS.iter().map(|w| w.id).collect();
        // (the brush in use is lit unless another tool is picked)
        let chosen = SELECT_WAYS.iter().position(|w| w.on(app)).unwrap_or(0);
        let rows: Vec<&[Mark<'_>]> = marks.chunks(per).collect();
        let resps = lay.keys(ui, area, &rows, &ids, Some(chosen), &|_| true);
        for (way, r) in SELECT_WAYS.iter().zip(resps) {
            if r.clicked() {
                way.pick(app, ui.ctx(), sel);
            }
        }
        if app.ui.remove_sel_tool.as_deref() == Some("colour") {
            let line = lay.line(ui);
            lay.label(ui, line, crate::i18n::tr("Tolerance"));
            let mut v = app.ui.remove_sel_tolerance;
            let r = ui.put(lay.track(line), egui::Slider::new(&mut v, 0.0..=100.0).show_value(true));
            if r.changed() {
                app.ui.remove_sel_tolerance = v;
            }
        }
        if let Some((i, sp)) = sel
            && sp.selection.as_ref().is_some_and(|s| !s.is_empty())
        {
            let line = lay.line(ui);
            let whole = lay.whole(line);
            let half = ((whole.width() - g.step) / 2.0).floor();
            let (a, b) = (
                Rect::from_min_size(whole.min, vec2(half, g.control_h)),
                Rect::from_min_size(pos2(whole.left() + half + g.step, whole.top()), vec2(half, g.control_h)),
            );
            if lay.key(ui, a, "removeSelUndo", Mark::Text(crate::i18n::tr("Undo Step")), crate::look::PLAIN).clicked() {
                app.run_reported(ui.ctx(), "spot.selection.undo", json!({"index": i}));
            }
            if lay.key(ui, b, "removeSelClear", Mark::Text(crate::i18n::tr("Clear Selection")), crate::look::PLAIN).clicked() {
                app.run_reported(ui.ctx(), "spot.selection.clear", json!({"index": i}));
            }
        }
    });
    super::look_rows::between(ui);
}

/// A key of the selected spot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SpotKey {
    Refresh,
    Reset,
    Delete,
    Deselect,
}

impl SpotKey {
    /// In the order the new look lays them out, from the right: Deselect, Delete, Reset, Refresh Source.
    pub(crate) const ALL: [SpotKey; 4] = [SpotKey::Refresh, SpotKey::Reset, SpotKey::Delete, SpotKey::Deselect];

    pub(crate) fn id(self) -> &'static str {
        match self {
            SpotKey::Refresh => "spotRefresh",
            SpotKey::Reset => "spotReset",
            SpotKey::Delete => "spotDelete",
            SpotKey::Deselect => "spotDeselect",
        }
    }

    pub(crate) fn icon(self) -> Icon {
        match self {
            SpotKey::Refresh => Icon::RotateRight,
            SpotKey::Reset => Icon::Reset,
            SpotKey::Delete => Icon::Trash,
            SpotKey::Deselect => Icon::Close,
        }
    }

    /// The key's name (English; run it through `tr`).
    pub(crate) fn label(self) -> &'static str {
        match self {
            SpotKey::Refresh => "Refresh Source",
            SpotKey::Reset => "Reset",
            SpotKey::Delete => "Delete Spot",
            SpotKey::Deselect => "Deselect",
        }
    }

    /// The command the keyboard runs for this key while the Remove panel has a spot selected, whose shortcut the tooltip names:
    /// `/` (Deselect Active Photo elsewhere) refreshes the source, Delete deletes the spot, Escape (Back to Grid elsewhere)
    /// deselects it. Reset has no key.
    pub(crate) fn shortcut_command(self) -> Option<&'static str> {
        match self {
            SpotKey::Refresh => Some("library.deselectActive"),
            SpotKey::Reset => None,
            SpotKey::Delete => Some("photo.delete"),
            SpotKey::Deselect => Some("view.back"),
        }
    }
}

/// The tooltip of a spot key: its name and the shortcut the keymap gives its command now (not the one it had by default).
pub(crate) fn spot_key_tip(keymap: &crate::shortcuts::Keymap, mac: bool, key: SpotKey) -> String {
    let shortcut = key.shortcut_command().and_then(|c| crate::shortcuts::shortcut_of(keymap, c));
    crate::widgets::command_tooltip_for(mac, key.label(), shortcut)
}

/// A spot with a source to refresh (Heal and Clone; a fill, a generated patch, Even Out and a cable have none).
fn spot_has_source(sp: &lcc_develop::Spot) -> bool {
    sp.source_offset.is_some()
        && !matches!(
            sp.mode,
            lcc_develop::SpotMode::Fill | lcc_develop::SpotMode::Generate | lcc_develop::SpotMode::Flat | lcc_develop::SpotMode::Cable
        )
}

/// Reset: the selected spot's feather and opacity go back to a new spot's, and its size on its own (a Generative spot whose
/// fill is showing refuses a size, and says so; it must not stop the other two). The panel's own sliders (the next stroke's)
/// follow only for what the engine took.
fn reset_spot(app: &mut LccApp, ctx: &egui::Context, i: usize) {
    let def = lcc_develop::Spot::default();
    if app.run_reported(ctx, "spot.update", json!({"index": i, "feather": def.feather, "opacity": def.opacity})).is_some() {
        app.ui.remove_feather = def.feather as f32;
        app.ui.remove_opacity = def.opacity as f32;
    }
    if app.run_reported(ctx, "spot.update", json!({"index": i, "size": def.size})).is_some() {
        app.ui.remove_size = def.size as f32;
    }
}

/// A key of the selected spot was clicked: what it does, for both looks.
fn run_spot_key(app: &mut LccApp, ctx: &egui::Context, key: SpotKey, i: usize) {
    match key {
        SpotKey::Refresh => {
            app.run_reported(ctx, "spot.refreshSource", json!({"index": i}));
        }
        SpotKey::Reset => reset_spot(app, ctx, i),
        SpotKey::Delete => {
            app.run_reported(ctx, "spot.delete", json!({"index": i}));
        }
        SpotKey::Deselect => {
            app.run_reported(ctx, "spot.select", json!({"index": null}));
        }
    }
}

/// A spot key as an icon button of the Classic panel.
fn classic_spot_key(app: &mut LccApp, ui: &mut egui::Ui, key: SpotKey, i: usize, size: egui::Vec2) {
    let tip = spot_key_tip(&app.ui.settings.keymap, ui.ctx().os() == egui::os::OperatingSystem::Mac, key);
    let r = crate::widgets::icon_button_named(ui, key.id(), key.icon(), size, false, true, crate::i18n::tr(key.label()), &tip);
    register(ui.ctx(), format!("button:{}", key.id()), r.rect);
    if r.clicked() {
        run_spot_key(app, ui.ctx(), key, i);
    }
}

/// The new look's Selected row: the spot in use, and the keys that refresh its source, reset, delete and deselect it.
fn selected_spot_card(app: &mut LccApp, ui: &mut egui::Ui, lay: super::look_rows::Lay, i: usize, sp: &lcc_develop::Spot, count: usize) {
    use crate::look::{Mark, PLAIN};
    let g = lay.s.grid;
    super::look_rows::card(ui, None, |ui| {
        let line = lay.line(ui);
        lay.label(ui, line, crate::i18n::tr("Selected"));
        // from the right: Deselect, Delete, Reset and Refresh Source (when the spot has a source)
        let mac = ui.ctx().os() == egui::os::OperatingSystem::Mac;
        let keys: Vec<(SpotKey, String)> = SpotKey::ALL
            .into_iter()
            .filter(|k| *k != SpotKey::Refresh || spot_has_source(sp))
            .map(|k| (k, spot_key_tip(&app.ui.settings.keymap, mac, k)))
            .collect();
        let ctl = lay.control(line);
        let w = g.control_h + g.step;
        let from = ctl.right() - w * keys.len() as f32 + g.step;
        let text = Rect::from_min_max(ctl.min, pos2(from - g.pad, ctl.max.y));
        let d = crate::look::Draw::of(ui);
        let words = crate::i18n::tr_format!("{mode} spot {} of {}", i + 1, count, mode = crate::i18n::tr(spot_mode_label(sp.mode)));
        d.text(text, egui::Align::Min, line.center().y, d.body(), &words);
        let mut clicked = None;
        for (n, (key, tip)) in keys.iter().enumerate() {
            let r = Rect::from_min_size(pos2(from + w * n as f32, line.top()), vec2(g.control_h, g.control_h));
            register(ui.ctx(), format!("icon:{}", key.id()), r);
            if lay.key(ui, r, key.id(), Mark::Icon(key.icon(), tip), PLAIN).clicked() {
                clicked = Some(*key);
            }
        }
        if let Some(key) = clicked {
            run_spot_key(app, ui.ctx(), key, i);
        }
    });
    super::look_rows::between(ui);
}

#[cfg(test)]
mod tests {
    /// "Set as Before" picks the version that was clicked even when another has the same name.
    #[test]
    fn set_as_before_addresses_the_clicked_version_by_index() {
        let mut s = lcc_engine::Session::with_demo();
        s.execute("develop.set", &serde_json::json!({"values": {"light.exposure": 1.0}})).unwrap();
        s.execute("version.create", &serde_json::json!({"name": "Snap"})).unwrap();
        s.execute("develop.set", &serde_json::json!({"values": {"light.exposure": -1.0}})).unwrap();
        s.execute("version.create", &serde_json::json!({"name": "Snap"})).unwrap();
        let exposure = |s: &lcc_engine::Session| {
            let p = s.catalog.photo(s.active().unwrap()).unwrap();
            s.before_settings(p).light.exposure
        };
        for (i, expect) in [(1, -1.0), (0, 1.0)] {
            s.execute("beforeAfter.setBefore", &super::set_before_version_params(i)).unwrap();
            assert_eq!(exposure(&s), expect, "version {i}");
        }
    }

    // Feature: the History panel greys out the steps after the cursor
    #[test]
    fn history_rows_after_the_cursor_are_greyed() {
        use super::{HistoryRow, history_row};
        let rows: Vec<_> = (0..4).map(|i| history_row(i, Some(1))).collect();
        assert_eq!(rows, [HistoryRow::Done, HistoryRow::Current, HistoryRow::Undone, HistoryRow::Undone]);
        assert_eq!(history_row(3, Some(3)), HistoryRow::Current, "at the latest step nothing is greyed");
        assert_eq!(history_row(0, None), HistoryRow::Done);
    }

    #[test]
    fn aspect_label_names_presets_in_either_orientation() {
        assert_eq!(super::aspect_label(None, Some(1.5), &[]), "Free");
        assert_eq!(super::aspect_label(Some((1600, 900)), None, &[]), "16 × 9");
        assert_eq!(super::aspect_label(Some((900, 1600)), None, &[]), "16 × 9", "portrait 16:9");
        assert_eq!(super::aspect_label(Some((400, 500)), None, &[]), "4 × 5 / 8 × 10");
    }

    #[test]
    fn aspect_label_prefers_original_over_a_coinciding_preset_and_never_shows_pixel_sizes() {
        assert_eq!(super::aspect_label(Some((300, 200)), Some(1.5), &[]), "Original");
        assert_eq!(super::aspect_label(Some((600_000, 400_000)), Some(1.5), &[]), "Original");
        assert_eq!(super::aspect_label(Some((137, 100)), Some(1.5), &[]), "1.37 : 1");
        assert_eq!(super::aspect_label(Some((0, 5)), None, &[]), "Free");
    }

    #[test]
    fn short_times() {
        assert_eq!(super::short_time("2026-09-30T12:00:05"), "Sep 30, 2026, 12:00 PM");
        assert_eq!(super::short_time("2026-01-02"), "Jan 2, 2026");
    }
}
