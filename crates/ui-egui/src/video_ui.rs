//! Video in the loupe and the Edit panel (M14.3 / M14.4 / M14.6): the control bar under the image
//! (play / pause, time, scrub bar with trim handles and the poster marker, frame steps), the
//! grid's video badge, and greying out the develop controls video can't take.
//!
//! The bar is drawn from a plain [`VideoUiState`] and only *asks* for changes: it returns command
//! requests by id (`video.togglePlay`, `video.seek`, `video.setTrim`, `video.stepFrame`,
//! `video.setPoster`), which [`show_bar`] sends through [`LccApp::run`] like every other control.
//! Photos never reach any of this: everything is gated on the catalog kind being video.
//!
//! The clip's keys ([`VideoFocus`]): Space and ← / → act on the clip only once the user gives its
//! playback controls the keys (a click in the frame or on the scrubber, Return, `video.focus`).
//! Until then they act as on a photo (zoom, previous / next photo). Esc, Return, a click outside the
//! frame and the bar, or another photo shown takes them back. The bar draws a ring around the
//! scrubber while the clip holds them.

use egui::{Color32, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};
use lcc_catalog::{MediaKind, Photo, PhotoId};
use serde_json::{Value, json};

use crate::LccApp;
use crate::icons::{Icon, paint};
use crate::menus::UiCommand;
use crate::theme::Tokens;
use crate::widgets::{command_tooltip, icon_button_named, register};

/// The tooltip of a develop control that video can't take.
pub const NOT_FOR_VIDEO: &str = "Not available for video";

/// The bar's height in points.
pub const BAR_H: f32 = 44.0;

/// What the control bar shows. Times are in seconds.
#[derive(Clone, Debug, PartialEq)]
pub struct VideoUiState {
    pub duration: f64,
    pub current: f64,
    pub playing: bool,
    pub trim_in: f64,
    /// `None`: the end of the clip.
    pub trim_out: Option<f64>,
    /// `None`: the default poster frame (10 % into the clip).
    pub poster: Option<f64>,
    /// Frames per second (for display; frame steps are the engine's).
    pub fps: f64,
    /// The playback controls hold Space and the arrow keys ([`VideoFocus`]): the bar rings the scrubber.
    pub focused: bool,
}

impl Default for VideoUiState {
    fn default() -> Self {
        VideoUiState { duration: 0.0, current: 0.0, playing: false, trim_in: 0.0, trim_out: None, poster: None, fps: 30.0, focused: false }
    }
}

impl VideoUiState {
    /// The clip's length, never negative or NaN.
    fn len(&self) -> f64 {
        if self.duration.is_finite() { self.duration.max(0.0) } else { 0.0 }
    }
    fn clamp(&self, t: f64) -> f64 {
        if t.is_finite() { t.clamp(0.0, self.len()) } else { 0.0 }
    }
    /// The trim range in effect, `in ≤ out`.
    pub fn trim(&self) -> (f64, f64) {
        let a = self.clamp(self.trim_in);
        let b = self.clamp(self.trim_out.unwrap_or(self.len()));
        (a.min(b), a.max(b))
    }
    /// The poster time in effect.
    pub fn poster_time(&self) -> f64 {
        self.clamp(self.poster.unwrap_or(self.len() * 0.1))
    }

    /// Read `video.get`'s answer; unknown or missing fields keep `fallback`'s values.
    pub fn from_value(v: &Value, fallback: &VideoUiState) -> VideoUiState {
        let num = |keys: &[&str]| keys.iter().find_map(|k| v.get(*k).and_then(Value::as_f64));
        let opt = |keys: &[&str], d: Option<f64>| match keys.iter().find_map(|k| v.get(*k)) {
            Some(Value::Null) => None,
            Some(x) => x.as_f64().or(d),
            None => d,
        };
        VideoUiState {
            duration: num(&["duration"]).unwrap_or(fallback.duration),
            current: num(&["current", "time", "position"]).unwrap_or(fallback.current),
            playing: v.get("playing").and_then(Value::as_bool).unwrap_or(fallback.playing),
            trim_in: num(&["trimIn", "trim_in"]).unwrap_or(fallback.trim_in),
            trim_out: opt(&["trimOut", "trim_out"], fallback.trim_out),
            poster: opt(&["poster", "posterTime", "poster_time"], fallback.poster),
            fps: num(&["fps"]).filter(|f| *f > 0.0).unwrap_or(fallback.fps),
            focused: fallback.focused,
        }
    }
}

/// A command the bar asks for: its id and parameters.
pub type Request = (&'static str, Value);

/// Whether a catalog record is a video.
pub fn is_video(p: &Photo) -> bool {
    p.kind == MediaKind::Video
}

/// Whether the photo with this id is a video.
pub fn photo_is_video(app: &LccApp, id: PhotoId) -> bool {
    app.session.catalog.photo(id).is_some_and(|p| is_video(p))
}

/// A time as `m:ss` (`h:mm:ss` from an hour). Negative, NaN and infinite read `0:00`.
pub fn format_time(t: f64) -> String {
    let s = if t.is_finite() && t > 0.0 { t.floor().min(u32::MAX as f64) as u64 } else { 0 };
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// The bar's state for a video: `video.get` when the engine has it, else the catalog record.
pub fn state_of(app: &mut LccApp, id: PhotoId) -> Option<VideoUiState> {
    let photo = app.session.catalog.photo(id).filter(|p| is_video(p))?;
    let fallback =
        VideoUiState { duration: photo.duration.unwrap_or(0.0), focused: focused(app) && app.video_focus.clip == Some(id), ..Default::default() };
    if !has_command("video.get") {
        return Some(fallback);
    }
    match app.session.execute("video.get", &json!({"id": id.0})) {
        Ok(v) => Some(VideoUiState::from_value(&v, &fallback)),
        Err(_) => Some(fallback),
    }
}

fn has_command(id: &str) -> bool {
    lcc_engine::command_specs().iter().any(|c| c.id == id)
}

/// Draw the control bar in `rect` and send what it asks for through the command dispatch.
/// Returns the state after the requests ran (what the loupe shows).
pub fn show_bar(app: &mut LccApp, ui: &mut Ui, rect: Rect, id: PhotoId) -> Option<VideoUiState> {
    let state = state_of(app, id)?;
    let out = ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| control_bar(ui, &state)).inner;
    for (cmd, params) in out.requests {
        let result = app.run(cmd, params);
        app.report(ui.ctx(), result);
    }
    state_of(app, id)
}

/// What [`control_bar`] drew and asked for.
pub struct BarOutput {
    pub requests: Vec<Request>,
    /// The scrub track (time 0 at its left edge, the duration at its right).
    pub track: Rect,
}

/// The track's x for a time.
pub fn time_x(track: Rect, s: &VideoUiState, t: f64) -> f32 {
    let len = s.len();
    if len <= 0.0 {
        return track.left();
    }
    track.left() + (s.clamp(t) / len) as f32 * track.width()
}

fn x_time(track: Rect, s: &VideoUiState, x: f32) -> f64 {
    if track.width() <= 0.0 {
        return 0.0;
    }
    s.clamp(((x - track.left()) / track.width()).clamp(0.0, 1.0) as f64 * s.len())
}

/// The bar itself: buttons, times and the scrub track over the whole of `ui`'s width.
pub fn control_bar(ui: &mut Ui, s: &VideoUiState) -> BarOutput {
    let t = Tokens::get(ui.ctx());
    let mut requests: Vec<Request> = Vec::new();
    let full = ui.max_rect();
    let bar = Rect::from_min_size(full.min, vec2(full.width(), BAR_H.min(full.height().max(0.0))));
    ui.painter().rect_filled(bar, 0.0, Color32::from_black_alpha(170));
    register(ui.ctx(), "video:bar", bar);
    let btn = vec2(30.0, 30.0);
    let y = bar.center().y;
    let mut x = bar.left() + 8.0;
    let mut place = |w: f32| {
        let r = Rect::from_center_size(pos2(x + w / 2.0, y), vec2(w, 30.0));
        x += w + 4.0;
        r
    };
    // the buttons, left to right
    let button = |ui: &mut Ui, r: Rect, key: &str, icon: Icon, name: &str, shortcut: Option<&str>| {
        let name_t = crate::i18n::tr(name).to_string();
        let tip = command_tooltip(ui, name, shortcut);
        ui.scope_builder(egui::UiBuilder::new().max_rect(r), |ui| icon_button_named(ui, key, icon, btn, false, true, &name_t, &tip)).inner.clicked()
    };
    let r = place(30.0);
    // the keys work only while the clip holds them, so the tooltips name them only then
    let keys = |k: &'static str| s.focused.then_some(k);
    if button(ui, r, "video.stepBack", Icon::StepBack, "Previous Frame", keys("Left")) {
        requests.push(("video.stepFrame", json!({"delta": -1})));
    }
    let r = place(30.0);
    let (icon, name) = if s.playing { (Icon::Pause, "Pause") } else { (Icon::Play, "Play") };
    if button(ui, r, "video.togglePlay", icon, name, keys("Space")) {
        requests.push(("video.togglePlay", json!({})));
    }
    let r = place(30.0);
    if button(ui, r, "video.stepForward", Icon::StepForward, "Next Frame", keys("Right")) {
        requests.push(("video.stepFrame", json!({"delta": 1})));
    }
    let time_text = format!("{} / {}", format_time(s.current), format_time(s.len()));
    let g = ui.painter().layout_no_wrap(time_text, t.font(12.0), t.text_label);
    let tr = place(g.size().x + 6.0);
    ui.painter().galley(pos2(tr.left() + 3.0, y - g.size().y / 2.0), g, t.text_label);
    register(ui.ctx(), "video:time", tr);
    // the poster button sits at the right end, the track fills what is between
    let poster_btn = Rect::from_center_size(pos2(bar.right() - 8.0 - 15.0, y), btn);
    if button(ui, poster_btn, "video.setPoster", Icon::Filmstrip, "Set Poster Frame", None) {
        requests.push(("video.setPoster", json!({"time": s.clamp(s.current)})));
    }
    let left = x + 8.0;
    let right = (poster_btn.left() - 14.0).max(left);
    let track = Rect::from_min_max(pos2(left, y - 3.0), pos2(right, y + 3.0));
    register(ui.ctx(), "video:track", track);
    let p = ui.painter().clone();
    p.rect_filled(track, 3.0, Color32::from_gray(70));
    // the clip holds the keys: a ring in the accent around the track
    if s.focused {
        let ring = track.expand2(vec2(4.0, 5.0));
        p.rect_stroke(ring, 6.0, Stroke::new(2.0, t.accent), StrokeKind::Outside);
        register(ui.ctx(), "video:focus", ring);
    }
    // a trim handle being dragged: drawn where it is, committed (one undo step) on release
    let preview_id = egui::Id::new("video-trim-preview");
    let preview: Option<(f64, f64)> = ui.ctx().data(|d| d.get_temp(preview_id));
    let (a, b) = preview.unwrap_or_else(|| s.trim());
    let (xa, xb) = (time_x(track, s, a), time_x(track, s, b));
    p.rect_filled(Rect::from_min_max(pos2(xa, track.top()), pos2(xb, track.bottom())), 3.0, Color32::from_gray(150));
    // the scrub area: a click or drag seeks, and gives the clip the keys
    let hit = track.expand2(vec2(0.0, 10.0));
    let scrub = ui.interact(hit, egui::Id::new("video-scrub"), Sense::click_and_drag());
    crate::access::named(&scrub, egui::WidgetType::Slider, crate::i18n::tr("Playhead"));
    if !s.focused && (scrub.clicked() || scrub.drag_started()) {
        requests.push(("video.focus", json!({"on": true})));
    }
    if (scrub.clicked() || scrub.dragged())
        && let Some(pos) = scrub.interact_pointer_pos()
    {
        requests.push(("video.seek", json!({"time": x_time(track, s, pos.x)})));
    }
    // poster marker: a small triangle above the track
    let xp = time_x(track, s, s.poster_time());
    p.add(egui::Shape::convex_polygon(
        vec![pos2(xp - 4.0, track.top() - 9.0), pos2(xp + 4.0, track.top() - 9.0), pos2(xp, track.top() - 3.0)],
        t.accent,
        Stroke::NONE,
    ));
    register(ui.ctx(), "video:poster", Rect::from_center_size(pos2(xp, track.top() - 6.0), vec2(8.0, 6.0)));
    // trim handles (drawn and hit-tested after the scrub area, so they win where they overlap)
    for (key, at, is_in) in [("video:trimIn", xa, true), ("video:trimOut", xb, false)] {
        let hr = Rect::from_center_size(pos2(at, y), vec2(8.0, 20.0));
        register(ui.ctx(), key, hr);
        let resp = ui.interact(hr.expand2(vec2(4.0, 0.0)), egui::Id::new(key), Sense::drag());
        crate::access::named(&resp, egui::WidgetType::Slider, crate::i18n::tr(if is_in { "Trim Start" } else { "Trim End" }));
        let resp = resp.on_hover_text(crate::i18n::tr(if is_in { "Drag to trim the start" } else { "Drag to trim the end" }));
        let color = if resp.hovered() || resp.dragged() { Color32::WHITE } else { Color32::from_rgb(240, 196, 64) };
        p.rect_filled(hr, 2.0, color);
        if resp.dragged()
            && let Some(pos) = resp.interact_pointer_pos()
        {
            // the handles stay at least a frame apart (the engine refuses in ≥ out)
            let gap = if s.fps > 0.0 { 1.0 / s.fps } else { 0.0 };
            let tt = x_time(track, s, pos.x);
            let (ni, no) = if is_in { ((tt.min(b - gap)).max(0.0), b) } else { (a, (tt.max(a + gap)).min(s.len())) };
            ui.ctx().data_mut(|d| d.insert_temp(preview_id, (ni, no)));
        }
        if resp.drag_stopped()
            && let Some((ni, no)) = ui.ctx().data_mut(|d| d.remove_temp::<(f64, f64)>(preview_id))
        {
            // the end at the clip's end is "no trim" (None)
            let out = if (no - s.len()).abs() < 1e-6 { Value::Null } else { json!(no) };
            requests.push(("video.setTrim", json!({"in": ni, "out": out})));
        }
    }
    // the playhead
    let xc = time_x(track, s, s.current);
    p.line_segment([pos2(xc, track.top() - 8.0), pos2(xc, track.bottom() + 8.0)], Stroke::new(2.0, Color32::WHITE));
    register(ui.ctx(), "video:playhead", Rect::from_center_size(pos2(xc, y), vec2(2.0, 22.0)));
    ui.allocate_rect(bar, Sense::hover());
    BarOutput { requests, track }
}

/// Who holds Space and the arrow keys in the loupe: the clip's playback controls, or (by default)
/// the photo's usual commands. Tied to the clip it was given on, so another photo shown takes it
/// back ([`sync_focus`]) and a clip shown again starts without it.
#[derive(Clone, Debug, Default)]
pub struct VideoFocus {
    /// The clip holding the keys.
    pub clip: Option<PhotoId>,
    /// Just given: the next frame takes egui's keyboard focus off whatever widget had it (a
    /// selected slider keeps ↑ / ↓ otherwise), so the last click wins.
    claim: bool,
}

/// The loupe's clip, if a clip is what the loupe shows. Slideshow, Print, Book and Web keep the
/// Detail view of the module they were opened from, and a running slideshow covers the loupe:
/// their keys (Return plays the slideshow, ← / → turn pages) are theirs.
fn loupe_clip(app: &LccApp) -> Option<PhotoId> {
    if app.ui.view != crate::state::ViewMode::Detail || app.ui.module.is_placeholder() || app.ui.slideshow.is_some() {
        return None;
    }
    app.session.active().filter(|id| photo_is_video(app, *id))
}

/// Whether the loupe's clip holds the keys.
pub fn focused(app: &LccApp) -> bool {
    app.video_focus.clip.is_some() && app.video_focus.clip == loupe_clip(app)
}

/// Give the loupe's clip the keys (`on`), or take them back. Giving them with no clip in the loupe
/// is an error.
pub fn set_focus(app: &mut LccApp, on: bool) -> Result<(), String> {
    if !on {
        app.video_focus = VideoFocus::default();
        return Ok(());
    }
    let Some(clip) = loupe_clip(app) else {
        return Err("video.focus: there's no video clip in the loupe".into());
    };
    if app.video_focus.clip != Some(clip) {
        app.video_focus = VideoFocus { clip: Some(clip), claim: true };
    }
    Ok(())
}

/// Once a frame, before the shortcuts: the keys go back when the clip is no longer in the loupe or
/// a press lands outside the frame and the control bar; keys just given take egui's focus off
/// the widget that had it.
pub fn sync_focus(app: &mut LccApp, ctx: &egui::Context) {
    let Some(clip) = app.video_focus.clip else { return };
    if loupe_clip(app) != Some(clip) {
        app.video_focus = VideoFocus::default();
        return;
    }
    // (the canvas and the bar as the last frame drew them; the press is this frame's)
    let bar = app.widgets.iter().find(|(w, _)| w == "video:bar").map(|(_, r)| *r);
    let canvas = app.canvas_rect;
    let outside = ctx.input(|i| {
        i.pointer.any_pressed()
            && i.pointer.press_origin().is_some_and(|q| !canvas.is_some_and(|r| r.contains(q)) && !bar.is_some_and(|r| r.contains(q)))
    });
    if outside {
        app.video_focus = VideoFocus::default();
        return;
    }
    if std::mem::take(&mut app.video_focus.claim)
        && let Some(widget) = ctx.memory(|m| m.focused())
    {
        ctx.memory_mut(|m| m.surrender_focus(widget));
    }
}

/// A click or drag in the frame of a clip in the loupe, where a photo's click would zoom: the
/// first click gives the clip the keys, a click while it holds them does nothing (as in Lightroom
/// Classic), and a drag pans a zoomed frame. `false`: not a clip, the photo's handling applies.
pub fn frame_pointer(app: &mut LccApp, resp: &egui::Response, zoomed: bool, pan: impl FnOnce(&mut LccApp, egui::Vec2)) -> bool {
    if loupe_clip(app).is_none() {
        return false;
    }
    if (resp.clicked() || resp.double_clicked()) && !focused(app) {
        let _ = set_focus(app, true);
    }
    if zoomed && resp.dragged() {
        pan(app, resp.drag_delta());
    }
    true
}

/// The loupe's keys for a clip. Without the clip's focus only Return acts here (it gives the clip
/// the keys, when `enter_free`: no tool panel takes it and no other command has it). With it, Space
/// plays / pauses, ← / → step a frame while paused (and do nothing while playing), ↑ / ↓ do
/// nothing, and Esc or
/// Return gives the keys back. Consumes the keys it uses, so they don't also reach their usual
/// commands. Photos are untouched.
pub fn handle_keys(app: &mut LccApp, ctx: &egui::Context, enter_free: bool) {
    let Some(id) = loupe_clip(app) else { return };
    let none = egui::Modifiers::NONE;
    if !focused(app) {
        if enter_free && ctx.input_mut(|i| i.consume_key(none, egui::Key::Enter)) {
            let _ = set_focus(app, true);
        }
        return;
    }
    let playing = state_of(app, id).is_some_and(|s| s.playing);
    let (release, space, left, right) = ctx.input_mut(|i| {
        let release = i.consume_key(none, egui::Key::Escape) | (enter_free && i.consume_key(none, egui::Key::Enter));
        let space = i.consume_key(none, egui::Key::Space);
        // consumed while playing too: the arrows never change the photo while the clip holds them
        // (↑ / ↓ browse in the loupe, and nudge a selected slider: the clip takes them and does nothing)
        let left = i.consume_key(none, egui::Key::ArrowLeft) && !playing;
        let right = i.consume_key(none, egui::Key::ArrowRight) && !playing;
        let _ = i.consume_key(none, egui::Key::ArrowUp) | i.consume_key(none, egui::Key::ArrowDown);
        (release, space, left, right)
    });
    if release {
        let _ = set_focus(app, false);
        return;
    }
    let mut run = |cmd: &str, params: Value| {
        let result = app.run(cmd, params);
        app.report(ctx, result);
    };
    if space {
        run("video.togglePlay", json!({}));
    }
    if left {
        run("video.stepFrame", json!({"delta": -1}));
    }
    if right {
        run("video.stepFrame", json!({"delta": 1}));
    }
}

/// The clip's UI command: `video.focus` gives the loupe's clip the keys (`{on: true}`), takes them
/// back (`{on: false}`), or switches without `on`; it answers `{on}`.
pub const COMMANDS: &[UiCommand] = &[("video.focus", "Video Playback Keys", None, "")];

/// Runs `video.focus`; `None` for other ids.
pub fn run(app: &mut LccApp, id: &str, p: &Value) -> Option<Result<Value, String>> {
    if id != "video.focus" {
        return None;
    }
    let on = match p.get("on") {
        None | Some(Value::Null) => !focused(app),
        Some(Value::Bool(on)) => *on,
        Some(v) => return Some(Err(format!("video.focus: on must be true or false, not {v}"))),
    };
    Some(set_focus(app, on).map(|()| json!({"on": focused(app)})))
}

/// `video.focus` is enabled with a clip in the loupe.
pub fn enabled(app: &LccApp, id: &str) -> Option<bool> {
    (id == "video.focus").then(|| loupe_clip(app).is_some())
}

/// The grid's video badge: a film icon and the clip's length, at the image's top left.
pub fn grid_badge(ui: &Ui, img: Rect, p: &Photo) {
    if !is_video(p) {
        return;
    }
    let t = Tokens::get(ui.ctx());
    let text = p.duration.map(format_time).unwrap_or_default();
    let g = ui.painter().layout_no_wrap(text, t.semibold(10.5), Color32::WHITE);
    let w = 6.0 + 14.0 + if g.size().x > 0.0 { 4.0 + g.size().x } else { 0.0 } + 6.0;
    let br = Rect::from_min_size(img.left_top() + vec2(6.0, 6.0), vec2(w, 20.0));
    if !img.contains_rect(br) {
        return;
    }
    let painter = ui.painter();
    painter.rect_filled(br, 10.0, Color32::from_black_alpha(165));
    paint(painter, Rect::from_min_size(br.min + vec2(6.0, 3.0), vec2(14.0, 14.0)), Icon::Filmstrip, Color32::WHITE);
    painter.galley(pos2(br.left() + 24.0, br.center().y - g.size().y / 2.0), g, Color32::WHITE);
    register(ui.ctx(), format!("badge:video:{}", p.id.0), br);
}

/// The spoken suffix of a video's grid cell (", video, 1:05").
pub fn spoken_suffix(p: &Photo) -> String {
    if !is_video(p) {
        return String::new();
    }
    match p.duration {
        Some(d) => format!(", {}, {}", crate::i18n::tr("video"), format_time(d)),
        None => format!(", {}", crate::i18n::tr("video")),
    }
}

/// Edit panel sections video can take (global grading, lens corrections and Transform; plan §7).
/// The others are greyed out. One table with the grade itself
/// ([`lcc_pipeline::grade::VIDEO_FIELDS`]), so a section is enabled exactly when its settings reach a clip.
/// A develop control (by spec id, `light.exposure`) counts by its section: the part before the first `.`.
pub fn section_allowed(section: &str) -> bool {
    lcc_pipeline::grade::video_takes_panel(section)
}

/// UI and engine commands that a clip can't take: the Remove, Masking and Red Eye panels,
/// the local-adjustment and Upright tools, and the engine's photo-only commands.
pub fn photo_only(id: &str) -> bool {
    matches!(id, "panel.remove" | "panel.masking" | "panel.redeye" | "tool.brush" | "tool.linear" | "tool.radial" | "tool.guidedUpright")
        || lcc_engine::cmd::photo_only(id)
}

/// `id` is [`photo_only`] and the active photo is a clip.
pub fn blocked(app: &LccApp, id: &str) -> bool {
    photo_only(id) && app.session.active().is_some_and(|a| photo_is_video(app, a))
}

/// Draw `add` greyed out and inert when `blocked`, with the "Not available for video" tooltip.
pub fn video_gate<R>(ui: &mut Ui, blocked: bool, add: impl FnOnce(&mut Ui) -> R) -> R {
    if !blocked {
        return add(ui);
    }
    let r = ui.add_enabled_ui(false, |ui| {
        ui.multiply_opacity(0.45);
        add(ui)
    });
    let _ = r.response.on_hover_text(crate::i18n::tr(NOT_FOR_VIDEO));
    r.inner
}

#[cfg(test)]
#[path = "tests_video_ui.rs"]
mod tests;
