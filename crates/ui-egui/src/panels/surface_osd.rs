//! The on-screen overlay (OSD): a pill in the window that reports what just changed, as
//! Lightroom's does: the value a slider or dial moves ("Exposure +0.33", "on 56 photos" with
//! Auto Sync), a rating, flag or label ("Picked", "3 stars" on 12 photos), a profile applied, an
//! undo… and a control surface's own readout (the value a dial turns, the command a key ran, a
//! page or profile change).
//!
//! Every command that changes something reports itself in the shared dispatch
//! (`lcc_engine::change_report`, filled by `Session::execute`), whatever ran it: keyboard,
//! mouse, menus, sliders, a console or an agent. This module turns the latest report into words
//! and an icon (the control-surface icon pack). A slider dragged updates the same pill with its
//! running value. One look for both: Settings, Interface, Overlay (`osd.*` commands): what it
//! reports (Off, Control surface only, Always), its size, opacity, how long it stays, where it
//! sits and its colour. Brief and never in the way: it takes no input and fades.
//!
//! Portions © RAD Films - Roman Alurkoff (from TactileBridge), MIT: TactileBridge's OSD overlay
//! (`OsdOverlay.cs`): its pill shape, layout, positions, opacity, colour and fade; its settings
//! (SettingsForm's OSD tab).

use egui::{Align2, Color32, Rect, pos2, vec2};
use lcc_catalog::Flag;
use lcc_engine::change_report::{ChangeKind, ChangeReport};
use lcc_surface as ls;
use ls::runtime::Shown;
use ls::settings::{OsdMode, OsdPosition};
use serde_json::{Value, json};

use super::settings::{choices, row};
use crate::LccApp;
use crate::i18n::{tr, tr_format};
use crate::theme::Tokens;

/// The pill's size (points) at size 1, as TactileBridge's.
const WIDTH: f32 = 320.0;
const HEIGHT: f32 = 72.0;
/// The extra height of the line naming how many photos changed.
const CAPTION_H: f32 = 18.0;
/// The fade after the display time (s).
const FADE: f64 = 0.4;

/// What the pill says.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Readout {
    /// The name ("Exposure", "Picked", "Undo: Exposure").
    pub title: String,
    /// The value, when it reports one ("+0.33").
    pub value: String,
    /// The value's place in its range (0…1), drawn as a bar.
    pub bar: Option<f64>,
    /// The icon (the control-surface pack's), when it has one.
    pub icon: Option<&'static str>,
    /// A rating (0…5), drawn as a row of five stars where the icon goes: the pack's rating icons
    /// are laid out for a square key (four stars in a 2×2 grid), not for a line of text.
    pub stars: Option<u8>,
    /// How many photos it changed, when more than one ("on 56 photos").
    pub caption: String,
    /// Where a fader waiting to take over the value is (0…1), drawn as a mark on the bar.
    pub pickup: Option<f64>,
}

/// A change report shown in the window, and when it came (app clock, s).
#[derive(Clone, Debug)]
pub struct ActionShown {
    pub report: ChangeReport,
    pub at: f64,
    /// A sample from Settings → Notifications: it shows as a report from a control surface would, so it appears
    /// under Control surface only too.
    pub test: bool,
}

/// The surface's own readout: (readout, since when in s).
pub fn surface_content(app: &LccApp) -> Option<(Readout, f64)> {
    let now_ms = app.surface.now() * 1000.0;
    let (shown, at) = app.surface.runtime.shown(now_ms)?;
    let r = match shown {
        Shown::Value { target } | Shown::Pickup { target, .. } => {
            let spec = ls::targets::target_spec(target)?;
            let v = crate::surface::value(app, target);
            let title = tr(spec.label).to_string();
            // a mask's value; with none selected, the next mask's (note 24: "New mask · Exposure")
            let title = match spec.kind {
                ls::TargetKind::Mask if app.session.active_mask.is_none() => format!("{} · {}", tr("New mask"), title),
                ls::TargetKind::Mask => format!("{} · {}", tr("Mask"), title),
                _ => title,
            };
            let icon = ls::icons::icon_for(&ls::Binding::value(target));
            // a fader away from the value: a mark where it is, and how to take over
            let (pickup, caption) = match shown {
                Shown::Pickup { at, .. } => (Some(*at), tr("Move to the value to take over").to_string()),
                _ => (None, String::new()),
            };
            Readout {
                title,
                value: v.map(|v| spec.format(v)).unwrap_or_default(),
                bar: v.map(|v| spec.position(v)),
                icon,
                caption,
                pickup,
                stars: None,
            }
        }
        // a command without a short label of its own names itself by id: show its registry label
        Shown::Command { label, icon, .. } => {
            let text = if !label.contains(' ') && label.contains('.') {
                crate::surface::registry_label(app, label).unwrap_or_else(|| label.clone())
            } else {
                tr(label).to_string()
            };
            Readout { title: text, icon: *icon, ..Default::default() }
        }
        Shown::Notice { text } => Readout { title: notice_text(text), ..Default::default() },
    };
    Some((r, at / 1000.0))
}

/// Notices come in English from the engine ("Dial: Exposure", "Apply to all selected: On"):
/// translate their parts.
fn notice_text(text: &str) -> String {
    match text.split_once(": ") {
        Some((head, tail)) => {
            let tail = match tail {
                "On" | "Off" | "page" => tr(tail).to_string(),
                t => ls::targets::all_targets().into_iter().find(|s| s.label == t).map_or_else(|| t.to_string(), |s| tr(s.label).to_string()),
            };
            format!("{}: {tail}", tr(head))
        }
        None => tr(text).to_string(),
    }
}

/// "on 56 photos" (nothing for one photo).
fn photos_caption(n: usize) -> String {
    if n > 1 { tr_format!("on {n} photos", n = n) } else { String::new() }
}

/// The name of profile `id` as the profile browser shows it.
fn profile_name(app: &LccApp, id: &str) -> String {
    if let Some(p) = lcc_engine::presets::PROFILES.iter().find(|p| p.id == id) {
        return crate::i18n::profile_label(id, p.name).to_string();
    }
    if let Some(p) = app.session.lut_profiles.iter().find(|p| p.id == id) {
        return p.name.clone();
    }
    id.to_string()
}

fn command_icon(command: &str, params: Value) -> Option<&'static str> {
    ls::icons::icon_for(&ls::Binding::command_with(command, params))
}

/// What a change report says in the window.
pub fn describe(app: &LccApp, r: &ChangeReport) -> Readout {
    let caption = photos_caption(r.photos);
    // a value: its name and where it is now, on the photo being edited
    if let Some(control) = r.control.as_deref()
        && let Some(spec) = ls::targets::target_spec(control)
    {
        let v = crate::surface::value(app, control);
        return Readout {
            title: tr(spec.label).to_string(),
            value: v.map(|v| spec.format(v)).unwrap_or_default(),
            bar: v.map(|v| spec.position(v)),
            icon: ls::icons::icon_for(&ls::Binding::value(control)),
            caption,
            pickup: None,
            stars: None,
        };
    }
    match r.command.as_str() {
        "edit.undo" | "edit.redo" => {
            let what = r.detail.as_deref().map(|d| crate::i18n::history_label(d, &app.session.presets)).unwrap_or_default();
            let title = match (r.command == "edit.undo", what.is_empty()) {
                (true, true) => tr("Undo").to_string(),
                (false, true) => tr("Redo").to_string(),
                (true, false) => tr_format!("Undo: {what}", what = what),
                (false, false) => tr_format!("Redo: {what}", what = what),
            };
            let icon = command_icon(&r.command, json!({}));
            return Readout { title, icon, ..Default::default() };
        }
        "develop.profile" => {
            let name = r.params.get("id").and_then(Value::as_str).map(|id| profile_name(app, id)).unwrap_or_default();
            let title = if r.photos > 1 {
                tr_format!("Profile {name} applied to {n} photos", name = name, n = r.photos)
            } else {
                tr_format!("Profile {name}", name = name)
            };
            return Readout { title, ..Default::default() };
        }
        _ => {}
    }
    match r.kind {
        ChangeKind::Rating(n) => Readout {
            title: match n {
                0 => tr("No stars").to_string(),
                1 => tr("1 star").to_string(),
                n => tr_format!("{n} stars", n = n),
            },
            stars: Some(n),
            caption,
            ..Default::default()
        },
        ChangeKind::Flag(f) => {
            let (title, cmd) = match f {
                Flag::Pick => ("Picked", "photo.pick"),
                Flag::Reject => ("Rejected", "photo.reject"),
                Flag::None => ("Unflagged", "photo.unflag"),
            };
            Readout { title: tr(title).to_string(), icon: command_icon(cmd, json!({})), caption, ..Default::default() }
        }
        ChangeKind::Label(l) => {
            let title = match l {
                Some(c) => tr_format!("Label: {name}", name = crate::i18n::color_label(&app.session.catalog, c)),
                None => tr("No label").to_string(),
            };
            let name = l.map(|c| format!("{c:?}").to_lowercase());
            Readout { title, icon: command_icon("photo.label", json!({"label": name})), caption, ..Default::default() }
        }
        ChangeKind::Develop | ChangeKind::Other => Readout {
            title: crate::i18n::history_label(&r.label, &app.session.presets),
            icon: command_icon(&r.command, r.params.clone()),
            caption,
            ..Default::default()
        },
    }
}

/// The part of the app a change report is about: a develop setting (a slider, a mask, a profile) or anything else.
pub fn report_area(r: &ChangeReport) -> ls::settings::OsdArea {
    if r.kind == ChangeKind::Develop || r.control.is_some() { ls::settings::OsdArea::Develop } else { ls::runtime::command_area(&r.command) }
}

/// Whether the overlay may show `r`: its mode and its area's option, asked of the settings' one rule. Change reports
/// never come from a control surface (its own readout is `surface_content`).
pub(crate) fn report_allowed(app: &LccApp, r: &ChangeReport) -> bool {
    app.surface.settings().osd.allows(report_area(r), false)
}

/// Take the newest change report, when the mode shows them (each once).
fn take_report(app: &mut LccApp) {
    let Some(r) = app.session.last_change.as_ref() else { return };
    if r.seq == app.surface.osd_seq {
        return;
    }
    app.surface.osd_seq = r.seq;
    if !report_allowed(app, r) {
        return;
    }
    let report = r.clone();
    let at = app.surface.now();
    app.surface.action = Some(ActionShown { report, at, test: false });
}

/// What the pill shows now and its age (s): the newest of the surface's readout and the last
/// change (the surface's wins a tie: a dial's readout names the value it turns, with its bar).
pub fn current(app: &mut LccApp) -> Option<(Readout, f64)> {
    take_report(app);
    peek(app)
}

/// [`current`] without taking the last change report first, for readers that only look (`ui.inspect`).
pub fn peek(app: &LccApp) -> Option<(Readout, f64)> {
    let now = app.surface.now();
    let surface = surface_content(app);
    let action = app
        .surface
        .action
        .as_ref()
        .filter(|a| app.surface.settings().osd.allows(report_area(&a.report), a.test))
        .map(|a| (describe(app, &a.report), a.at));
    let (r, at) = match (surface, action) {
        (Some(s), Some(a)) => {
            if a.1 > s.1 + 0.05 {
                a
            } else {
                s
            }
        }
        (Some(s), None) => s,
        (None, Some(a)) => a,
        (None, None) => return None,
    };
    Some((r, (now - at).max(0.0)))
}

/// Whether an on-photo tool is in use: cropping, brushing, healing or cloning, drawing a mask, a picker or targeted
/// adjustment armed, or a drag on the photo going on. The overlay stays off the photo then: "The photographer needs to
/// see the pixels he is working with" (test notes 2026-10-24 note 15); the tool's own readout (the brush cursor, the
/// crop's angle by the pointer) says what changes. Sliders in the panel still show it.
pub fn on_photo_tool(app: &LccApp, ctx: &egui::Context) -> bool {
    use crate::state::RightPanel;
    let photo_view = matches!(app.ui.view, crate::state::ViewMode::Detail);
    if !photo_view {
        return false;
    }
    if !app.ui.tool.is_empty() || matches!(app.ui.right, RightPanel::Crop | RightPanel::Remove | RightPanel::RedEye) {
        return true;
    }
    // a drag that started on the photo (panning, a mask handle, a pin)
    let canvas = app.canvas_rect;
    ctx.input(|i| i.pointer.any_down() && i.pointer.press_origin().zip(canvas).is_some_and(|(at, c)| c.contains(at)))
}

pub fn show(app: &mut LccApp, ctx: &egui::Context) {
    app.surface.osd_held = on_photo_tool(app, ctx);
    if app.surface.osd_held {
        // nothing over the photo; what changed meanwhile is not saved up for later either
        take_report(app);
        app.surface.action = None;
        app.surface.pill_since = None;
        app.surface.pill_d = None;
        return;
    }
    take_report(app);
    let Some((readout, _, fade)) = visible(app) else {
        if peek(app).is_some_and(|(_, age)| fade_at(&app.surface.settings().osd, age) <= 0.0) {
            app.surface.action = None;
        }
        app.surface.pill_since = None;
        app.surface.pill_d = None;
        return;
    };
    let osd = app.surface.settings().osd.clone();
    app.surface.pill_since.get_or_insert_with(|| ctx.input(|i| i.time));
    ctx.request_repaint_after(std::time::Duration::from_millis(30));
    // where it sits is the stack's to say: the messages on screen share the window with it
    if let Some(rect) = crate::stack::layout(app, ctx).pill() {
        let area = app.canvas_rect.unwrap_or_else(|| ctx.content_rect());
        let from_top = matches!(osd.position, OsdPosition::Top | OsdPosition::TopEdge);
        app.surface.pill_d = Some((osd.position, if from_top { rect.top() - area.top() } else { area.bottom() - rect.bottom() }));
        paint(ctx, rect, &osd, &readout, fade);
    }
}

/// How opaque the pill is `age` seconds after its change (1 while it shows, then fading out over [`FADE`]).
fn fade_at(osd: &ls::settings::OsdSettings, age: f64) -> f32 {
    let display = f64::from(osd.display_ms) / 1000.0;
    (if age <= display { 1.0 } else { (1.0 - (age - display) / FADE).clamp(0.0, 1.0) }) as f32
}

/// What the pill shows now, its age (s) and how opaque it is, or `None` while nothing shows (nothing to say, faded
/// out, or held off the photo). Reads only.
pub fn visible(app: &LccApp) -> Option<(Readout, f64, f32)> {
    if app.surface.osd_held {
        return None;
    }
    let (readout, age) = peek(app)?;
    let fade = fade_at(&app.surface.settings().osd, age);
    (fade > 0.0 && !readout.title.is_empty()).then_some((readout, age, fade))
}

/// The size of the pill saying `r` in `area` at the settings' size.
pub fn pill_size(area: Rect, osd: &ls::settings::OsdSettings, r: &Readout) -> egui::Vec2 {
    let s = osd.size.clamp(0.5, 2.0) as f32;
    let height = (HEIGHT + if r.caption.is_empty() { 0.0 } else { CAPTION_H }) * s;
    vec2((WIDTH * s).min(area.width() - 16.0).max(160.0), height)
}

/// Draw `r` in `rect` (where the stack puts it) with the overlay settings `osd` (`fade` 0…1).
/// A rating's stars in the pill: how many, how big and how far apart (points, before the size setting).
const STARS: u8 = 5;
const STAR_SIDE: f32 = 18.0;
const STAR_STEP: f32 = 22.0;

pub fn paint(ctx: &egui::Context, rect: Rect, osd: &ls::settings::OsdSettings, r: &Readout, fade: f32) {
    let s = osd.size.clamp(0.5, 2.0) as f32;
    let height = rect.height();
    let opacity = osd.opacity.clamp(0.1, 1.0) as f32 * fade;
    let (cr, cg, cb) = ls::settings::rgb(&osd.background).unwrap_or((32, 32, 32));
    let t = Tokens::get(ctx);
    let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("surface_osd")));
    let radius = (HEIGHT * s / 2.0).min(height / 2.0);
    painter.rect_filled(rect, radius, Color32::from_rgb(cr, cg, cb).gamma_multiply(opacity));
    painter.rect_stroke(rect, radius, egui::Stroke::new(1.0, Color32::from_white_alpha(40).gamma_multiply(fade)), egui::StrokeKind::Inside);
    crate::widgets::register(ctx, "osd:surface", rect);
    let title_c = Color32::from_rgb(220, 220, 220).gamma_multiply(fade);
    let value_c = Color32::WHITE.gamma_multiply(fade);
    let main = Rect::from_min_size(rect.min, vec2(rect.width(), HEIGHT * s));
    // at the left of the pill: a rating's five stars, else the icon (the same one the surface's key shows)
    let (has_icon, left) = if let Some(n) = r.stars {
        let (side, step) = (STAR_SIDE * s, STAR_STEP * s);
        for i in 0..STARS {
            let star = Rect::from_min_size(pos2(rect.left() + 24.0 * s + f32::from(i) * step, main.center().y - side / 2.0), vec2(side, side));
            let lit = i < n.min(STARS);
            crate::rating::paint_star(&painter, star, lit, if lit { t.star } else { Color32::from_white_alpha(110) }.gamma_multiply(fade));
        }
        (true, rect.left() + 24.0 * s + f32::from(STARS) * step + 14.0 * s)
    } else {
        let icon_rect = Rect::from_center_size(pos2(rect.left() + 40.0 * s, main.center().y), vec2(40.0 * s, 40.0 * s));
        let has = r.icon.is_some_and(|name| crate::surface_icons::paint_with(ctx, &painter, name, icon_rect, Color32::WHITE.gamma_multiply(fade)));
        (has, if has { rect.left() + 70.0 * s } else { rect.left() + 30.0 * s })
    };
    let right = rect.right() - 30.0 * s;
    if !r.caption.is_empty() {
        let at = pos2(if has_icon { left } else { rect.center().x }, main.bottom() - 2.0 * s);
        let align = if has_icon { Align2::LEFT_CENTER } else { Align2::CENTER_CENTER };
        painter.text(at, align, &r.caption, t.font(12.5 * s), title_c);
    }
    if r.value.is_empty() {
        let center = if has_icon { pos2((left + right) / 2.0, main.center().y) } else { main.center() };
        painter.text(center, Align2::CENTER_CENTER, &r.title, t.semibold(17.0 * s), value_c);
        return;
    }
    let text_y = rect.top() + 26.0 * s;
    painter.text(pos2(left, text_y), Align2::LEFT_CENTER, &r.title, t.font(14.0 * s), title_c);
    painter.text(pos2(right, text_y), Align2::RIGHT_CENTER, &r.value, t.semibold(18.0 * s), value_c);
    if let Some(p) = r.bar {
        let track = Rect::from_min_max(pos2(left, rect.top() + 46.0 * s), pos2(right, rect.top() + 50.0 * s));
        painter.rect_filled(track, 2.0, Color32::from_white_alpha(80).gamma_multiply(fade));
        let fill = Rect::from_min_max(track.min, pos2(track.left() + track.width() * p.clamp(0.0, 1.0) as f32, track.bottom()));
        painter.rect_filled(fill, 2.0, Color32::from_rgb(100, 180, 255).gamma_multiply(fade));
        if let Some(at) = r.pickup {
            let x = track.left() + track.width() * at.clamp(0.0, 1.0) as f32;
            let mark = Rect::from_center_size(pos2(x, track.center().y), vec2(3.0 * s, 12.0 * s));
            painter.rect_filled(mark, 1.0, Color32::WHITE.gamma_multiply(fade));
        }
    }
}

// ------------------------------------------------------------------------------------- settings

/// What the overlay reports, as Settings names it.
pub const MODES: &[(OsdMode, &str)] = &[(OsdMode::Off, "Off"), (OsdMode::Surface, "Control surface only"), (OsdMode::Always, "Always")];
/// Where it sits (TactileBridge's names).
pub const POSITIONS: &[(OsdPosition, &str)] =
    &[(OsdPosition::BottomEdge, "Down Low"), (OsdPosition::Bottom, "Down"), (OsdPosition::Top, "Up"), (OsdPosition::TopEdge, "Up High")];

/// The five controls the overlay pill and the messages share (Settings ▸ Notifications): size, opacity, how long,
/// where, and the background. `messages` picks the ids they register under (`slider:osd.size`, `field:osdBackground`;
/// `slider:messages.size`…).
pub fn look_editor(
    ui: &mut egui::Ui,
    t: &Tokens,
    messages: bool,
    (size, opacity, display_ms, position, background): (&mut f64, &mut f64, &mut u32, &mut OsdPosition, &mut String),
) {
    let (size_id, opacity_id, time_id, position_id, background_id) = if messages {
        ("slider:messages.size", "slider:messages.opacity", "slider:messages.duration", "messagesPosition", "field:messagesBackground")
    } else {
        ("slider:osd.size", "slider:osd.opacity", "slider:osd.duration", "osdPosition", "field:osdBackground")
    };
    row(ui, t, "Size", |ui| {
        let r = ui.add(egui::Slider::new(size, 0.5..=2.0).fixed_decimals(2).suffix("×"));
        crate::widgets::register(ui.ctx(), size_id, r.rect);
    });
    row(ui, t, "Opacity", |ui| {
        let r = ui.add(egui::Slider::new(opacity, 0.1..=1.0).fixed_decimals(2));
        crate::widgets::register(ui.ctx(), opacity_id, r.rect);
    });
    row(ui, t, "Shown for", |ui| {
        let r = ui.add(egui::Slider::new(display_ms, 500..=10_000).suffix(" ms"));
        crate::widgets::register(ui.ctx(), time_id, r.rect);
    });
    row(ui, t, "Position", |ui| {
        choices(ui, position_id, POSITIONS, position);
    });
    row(ui, t, "Background", |ui| {
        crate::text_field::TextField::singleline(background_id, background).width(90.0).show(ui);
    });
}

// ------------------------------------------------------------------------------------- commands

fn parse_mode(s: &str) -> Option<OsdMode> {
    Some(match s.to_ascii_lowercase().replace([' ', '_', '-'], "").as_str() {
        "off" => OsdMode::Off,
        "surface" | "controlsurface" | "controlsurfaceonly" => OsdMode::Surface,
        "always" | "on" => OsdMode::Always,
        _ => return None,
    })
}

pub(crate) fn parse_position(s: &str) -> Option<OsdPosition> {
    Some(match s.to_ascii_lowercase().replace([' ', '_', '-'], "").as_str() {
        "down" | "bottom" => OsdPosition::Bottom,
        "downlow" | "bottomedge" => OsdPosition::BottomEdge,
        "up" | "top" => OsdPosition::Top,
        "uphigh" | "topedge" => OsdPosition::TopEdge,
        _ => return None,
    })
}

pub(crate) fn position_name(p: OsdPosition) -> &'static str {
    match p {
        OsdPosition::Bottom => "down",
        OsdPosition::BottomEdge => "downLow",
        OsdPosition::Top => "up",
        OsdPosition::TopEdge => "upHigh",
    }
}

fn settings_json(osd: &ls::settings::OsdSettings) -> Value {
    let position = position_name(osd.position);
    json!({
        "mode": osd.mode,
        "inDevelop": osd.in_develop,
        "elsewhere": osd.elsewhere,
        "size": osd.size,
        "opacity": osd.opacity,
        "displayMs": osd.display_ms,
        "position": position,
        "background": osd.background,
    })
}

/// What the pill is doing now, for `osd.state` and `ui.inspect`: its settings, the readout it holds with its age, and
/// `held` (kept off the photo while an on-photo tool is in use, note 15).
pub fn state_json(app: &LccApp) -> Value {
    let shown =
        peek(app).map(|(r, age)| json!({"title": r.title, "value": r.value, "caption": r.caption, "icon": r.icon, "stars": r.stars, "ageS": age}));
    json!({"settings": settings_json(&app.surface.settings().osd), "shown": shown, "held": app.surface.osd_held})
}

/// `osd.*` commands: `osd.settings {mode?, inDevelop?, elsewhere?, size?, opacity?, displayMs?, position?, background?}`
/// (every overlay setting; replies with them all), `osd.mode {mode?}` (no mode: the next one,
/// Off → Control surface only → Always, for a console key) and `osd.state` (what it shows now).
pub fn command(app: &mut LccApp, id: &str, p: &Value) -> Result<Value, String> {
    crate::surface::ensure_loaded(app);
    let mut osd = app.surface.settings().osd.clone();
    match id {
        "osd.settings" => {
            if let Some(m) = p.get("mode") {
                let m = m.as_str().and_then(parse_mode).ok_or("osd.settings: `mode` is off, surface or always")?;
                osd.set_mode(m);
            }
            if p.get("inDevelop").is_some() || p.get("elsewhere").is_some() {
                let flag = |key: &str, now: bool| match p.get(key) {
                    None => Ok(now),
                    Some(v) => v.as_bool().ok_or_else(|| format!("osd.settings: `{key}` is true or false")),
                };
                let (in_develop, elsewhere) = (flag("inDevelop", osd.in_develop)?, flag("elsewhere", osd.elsewhere)?);
                if !in_develop && !elsewhere {
                    return Err("osd.settings: `inDevelop` and `elsewhere` can't both be off; turn off Show changes with `mode`".into());
                }
                osd.set_areas(in_develop, elsewhere);
            }
            if let Some(v) = p.get("size") {
                osd.size = v.as_f64().filter(|v| v.is_finite()).ok_or("osd.settings: `size` must be a number (0.5–2)")?.clamp(0.5, 2.0);
            }
            if let Some(v) = p.get("opacity") {
                osd.opacity = v.as_f64().filter(|v| v.is_finite()).ok_or("osd.settings: `opacity` must be a number (0.1–1)")?.clamp(0.1, 1.0);
            }
            if let Some(v) = p.get("displayMs") {
                let ms = v.as_f64().filter(|v| v.is_finite()).ok_or("osd.settings: `displayMs` must be a number (500–10000)")?;
                osd.display_ms = ms.clamp(500.0, 10_000.0) as u32;
            }
            if let Some(v) = p.get("position") {
                osd.position = v.as_str().and_then(parse_position).ok_or("osd.settings: `position` is down, downLow, up or upHigh")?;
            }
            if let Some(v) = p.get("background") {
                let c = v.as_str().filter(|c| ls::settings::rgb(c).is_some()).ok_or("osd.settings: `background` is a colour like #202020")?;
                osd.background = ls::settings::hex_color(c, "#202020");
            }
        }
        "osd.mode" => {
            let next = match p.get("mode") {
                Some(m) => m.as_str().and_then(parse_mode).ok_or("osd.mode: `mode` is off, surface or always")?,
                None => match osd.mode {
                    OsdMode::Off => OsdMode::Surface,
                    OsdMode::Surface => OsdMode::Always,
                    OsdMode::Always => OsdMode::Off,
                },
            };
            osd.set_mode(next);
        }
        "osd.state" => {
            take_report(app);
            return Ok(state_json(app));
        }
        other => return Err(format!("unknown command `{other}`")),
    }
    if app.surface.settings().osd != osd {
        app.surface.runtime.settings_mut().osd = osd.clone();
        app.surface.changed();
    }
    Ok(settings_json(&osd))
}
