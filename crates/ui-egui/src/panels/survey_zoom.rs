//! Zoom in Survey: each photo its own zoom and place, Shift for all of them together.
//!
//! The views are kept by photo while the same group is surveyed, and never saved. Sharp detail is
//! rendered only for zoomed photos, one photo at a time and the active one first: each render of
//! another photo uploads its whole original to the GPU, so several at once take gigabytes.

use std::collections::{BTreeMap, HashMap, HashSet};

use egui::{Rect, Vec2, pos2, vec2};
use lcc_catalog::PhotoId;
use serde_json::{Value, json};

use crate::LccApp;
use crate::module::ModuleId;
use crate::render::PANE_COMPARE;
use crate::state::{Zoom, zoom_step};

/// Rendered around the visible part of a zoomed photo (physical px), so a small pan shows sharp
/// pixels at once and reads no original again.
pub const MARGIN_PX: f32 = 256.0;
/// A decoded original holds this much per pixel (linear RGB floats).
const ORIGINAL_BYTES_PER_PX: u64 = 12;

/// How one photo is shown: its zoom and the point of it at the middle of its cell.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub zoom: Zoom,
    pub pan: (f32, f32),
}

pub const FIT: View = View { zoom: Zoom::Fit, pan: (0.5, 0.5) };

#[derive(Default)]
pub struct SurveyZoom {
    /// The surveyed photos the views belong to, sorted: another set of photos forgets them.
    group: Vec<PhotoId>,
    /// Zoomed photos only; every other photo is at Fit.
    views: HashMap<PhotoId, View>,
    /// Each drawn photo's Fit as a zoom percentage (from the last frame it was drawn).
    fit_pct: HashMap<PhotoId, f32>,
    /// The panes that hold sharp detail, and whose.
    panes: BTreeMap<u8, PhotoId>,
    /// The photo whose detail may be rendered now.
    turn: Option<PhotoId>,
    /// Photos that had their turn and still have nothing sharp (an unreadable original): the others
    /// are not kept waiting for them. Forgotten when any view changes.
    tried: HashSet<PhotoId>,
    /// Zoomed photos whose visible part is sharp.
    ready: HashSet<PhotoId>,
    /// Originals decoded ahead of a zoom.
    pub(crate) ahead: super::survey_ahead::Ahead,
    /// A wheel or pinch zoom is under way this frame.
    pub(crate) gesturing: bool,
    /// Stands in for the system's free memory (tests).
    pub(crate) free_memory: Option<fn() -> Option<u64>>,
}

impl SurveyZoom {
    pub fn view(&self, id: PhotoId) -> View {
        self.views.get(&id).copied().unwrap_or(FIT)
    }

    pub fn zoomed(&self, id: PhotoId) -> bool {
        self.views.contains_key(&id)
    }

    pub fn any_zoomed(&self) -> bool {
        !self.views.is_empty()
    }

    /// The zoomed photos whose visible part is sharp.
    pub fn sharp(&self, id: PhotoId) -> bool {
        self.ready.contains(&id)
    }

    pub fn set(&mut self, id: PhotoId, view: View) {
        let changed = self.view(id) != view;
        if view.zoom == Zoom::Fit {
            self.views.remove(&id);
        } else {
            self.views.insert(id, view);
        }
        if changed {
            self.ready.remove(&id);
            self.tried.clear();
            // the active photo goes first again
            self.turn = None;
        }
    }

    /// `photos` is what Survey shows now: another group, or one photo less, starts over at Fit.
    pub fn sync(&mut self, photos: &[PhotoId]) {
        let mut group = photos.to_vec();
        group.sort();
        if group != self.group {
            self.group = group;
            self.views.clear();
            self.fit_pct.clear();
            self.ready.clear();
            self.tried.clear();
            self.turn = None;
            self.ahead = Default::default();
        }
    }

    /// The photo whose detail may be rendered now.
    pub(crate) fn turn(&self) -> Option<PhotoId> {
        self.turn
    }

    /// The zoomed photos still to be sharpened.
    pub(crate) fn unready(&self) -> impl Iterator<Item = PhotoId> {
        self.views.keys().copied().filter(|id| !self.ready.contains(id) && !self.tried.contains(id))
    }

    /// Give every surveyed photo `view`. With `clamp`, a photo for which that zoom is no more than
    /// its Fit is shown at Fit.
    fn set_all(&mut self, view: View, clamp: bool) {
        for id in self.group.clone() {
            let below_fit = clamp && matches!((view.zoom, self.fit_pct.get(&id)), (Zoom::Percent(p), Some(fit)) if p <= *fit);
            self.set(id, if below_fit { FIT } else { view });
        }
    }

    fn apply(&mut self, id: PhotoId, view: View, all: bool, clamp: bool) {
        if all {
            self.set_all(view, clamp);
        } else {
            self.set(id, view);
        }
    }
}

/// Wheel notches and trackpad points of this frame's scroll, plain or with Shift, and whether Shift
/// was held. The raw events are read: egui turns a Shift scroll sideways, and some mouse drivers do
/// the same themselves.
fn scroll(events: &[egui::Event]) -> (f32, Vec2, bool) {
    let mut notches = 0.0;
    let mut points = Vec2::ZERO;
    let mut shifted = false;
    for e in events {
        let egui::Event::MouseWheel { unit, delta, modifiers, .. } = e else { continue };
        let plain = *modifiers == egui::Modifiers::NONE || *modifiers == egui::Modifiers::SHIFT;
        if !plain || !delta.is_finite() {
            continue;
        }
        shifted |= modifiers.shift;
        match unit {
            egui::MouseWheelUnit::Point => points += *delta,
            egui::MouseWheelUnit::Line | egui::MouseWheelUnit::Page => notches += if delta.y != 0.0 { delta.y } else { delta.x },
        }
    }
    (notches, points, shifted)
}

/// What the pointer does to photo `id`, drawn as `img` in `area`: the wheel and pinch zoom at the
/// pointer, a drag pans, a click on the active photo toggles 100 % and Fit; with Shift, for every
/// photo. Returns whether a wheel or pinch is under way (no new detail is asked for meanwhile).
#[allow(clippy::too_many_arguments)]
pub(crate) fn interact(app: &mut LccApp, ui: &mut egui::Ui, resp: &egui::Response, id: PhotoId, area: Rect, img: Rect, native: [usize; 2]) -> bool {
    let ppp = ui.ctx().pixels_per_point();
    let fit = super::detail::fit_rect(area, img.width() / img.height().max(1.0), Zoom::Fit, native, ppp, (0.5, 0.5));
    let fit_pct = fit.width() * ppp * 100.0 / native[0].max(1) as f32;
    if fit_pct.is_finite() {
        app.survey_zoom.fit_pct.insert(id, fit_pct);
    }
    let shift = ui.input(|i| i.modifiers.shift);
    let view = app.survey_zoom.view(id);

    if resp.clicked()
        && let Some(at) = resp.interact_pointer_pos().filter(|p| img.intersect(area).contains(*p))
    {
        let u = ((at.x - img.left()) / img.width().max(1.0)).clamp(0.0, 1.0);
        let v = ((at.y - img.top()) / img.height().max(1.0)).clamp(0.0, 1.0);
        let next = if view.zoom == Zoom::Fit { View { zoom: Zoom::Percent(100.0), pan: (u, v) } } else { FIT };
        // a plain click on another photo only makes it active (the caller does)
        if shift {
            app.survey_zoom.set_all(next, false);
        } else if app.session.selection.active == Some(id) {
            app.survey_zoom.set(id, next);
        }
        ui.ctx().request_repaint();
        return false;
    }

    if resp.dragged() {
        if view.zoom != Zoom::Fit && resp.drag_delta() != Vec2::ZERO {
            let centre = area.center() - img.min - resp.drag_delta();
            let pan = (centre.x / img.width().max(1.0), centre.y / img.height().max(1.0));
            let pan = super::detail::bounded_pan(area, img.size(), pan);
            app.survey_zoom.apply(id, View { zoom: view.zoom, pan }, shift, true);
            ui.ctx().request_repaint();
        }
        return false;
    }

    if !resp.hovered() {
        return false;
    }
    let (mut factor, mut delta, anchor) =
        ui.input(|i| (i.zoom_delta(), i.translation_delta(), i.multi_touch().map(|t| t.center_pos).or(i.pointer.hover_pos())));
    let (notches, points, shifted) = ui.input(|i| scroll(&i.events));
    let shift = shift || shifted;
    if points != Vec2::ZERO && (shift || delta == Vec2::ZERO) {
        delta = points;
    }
    // Shift held at the last notch: the glide that follows it stays with every photo
    let all_id = egui::Id::new("survey-wheel-all");
    if notches != 0.0 {
        ui.data_mut(|d| d.insert_temp(all_id, shift));
    }
    // (egui turns a Shift scroll into `x`)
    let smooth = ui.input(|i| i.smooth_scroll_delta.x + i.smooth_scroll_delta.y);
    let gliding = super::detail::wheel_glide(ui, notches != 0.0, smooth, &mut factor, &mut delta);
    let all = shift || (gliding && ui.data(|d| d.get_temp::<bool>(all_id)).unwrap_or(false));
    if !factor.is_finite() || factor <= 0.0 || !delta.is_finite() || (factor == 1.0 && delta == Vec2::ZERO) {
        return false;
    }
    let Some(anchor) = anchor.filter(|p| area.contains(*p)) else { return false };
    let (zoom, pan) = super::detail::zoomed_about(area, img, native, ppp, view.zoom, factor, delta, anchor);
    app.survey_zoom.apply(id, View { zoom, pan }, all, true);
    ui.input_mut(|i| i.smooth_scroll_delta = Vec2::ZERO);
    ui.ctx().request_repaint();
    true
}

/// The zoom commands in Survey act on the active photo alone, `view.zoomFitAll` on every photo; the
/// loupe's zoom is left as it is.
pub(crate) fn command(app: &mut LccApp, id: &str) -> Option<Result<Value, String>> {
    if !matches!(id, "view.zoomToggle" | "view.zoomIn" | "view.zoomOut" | "view.zoomFit" | "view.zoom100" | "view.zoomFitAll") {
        return None;
    }
    let photos = super::compare::survey_photos(app);
    app.survey_zoom.sync(&photos);
    if id == "view.zoomFitAll" {
        fit_all(app);
        return Some(Ok(Value::Null));
    }
    let Some(active) = app.session.selection.active.filter(|a| photos.contains(a)) else { return Some(Ok(Value::Null)) };
    let view = app.survey_zoom.view(active);
    let hundred = View { zoom: Zoom::Percent(100.0), pan: view.pan };
    let next = match id {
        "view.zoomFit" => FIT,
        "view.zoom100" => hundred,
        "view.zoomToggle" => {
            let pan = if app.ui.settings.zoom_to_focus { super::detail::focus_pan(app, active) } else { None };
            if view.zoom == Zoom::Fit { View { pan: pan.unwrap_or(view.pan), ..hundred } } else { FIT }
        }
        _ => {
            let fit = app.survey_zoom.fit_pct.get(&active).copied().unwrap_or(0.0);
            let now = match view.zoom {
                Zoom::Percent(p) => p,
                _ => fit,
            };
            match zoom_step(now, id == "view.zoomIn").filter(|p| *p > fit) {
                Some(p) => View { zoom: Zoom::Percent(p), pan: view.pan },
                None => FIT,
            }
        }
    };
    app.survey_zoom.set(active, next);
    Some(Ok(json!({"photo": active.0, "zoom": next.zoom, "pan": next.pan})))
}

/// The bytes photo `id`'s original takes decoded.
pub(crate) fn original_bytes(app: &LccApp, id: PhotoId) -> u64 {
    app.session.catalog.photo(id).map_or(0, |p| u64::from(p.width).saturating_mul(u64::from(p.height)).saturating_mul(ORIGINAL_BYTES_PER_PX))
}

/// What originals may take of the engine's caches (`cache` bytes): four fifths.
pub(crate) fn originals_room(cache: usize) -> u64 {
    (cache as u64 / 5).saturating_mul(4)
}

/// How many full-size originals to keep in Survey: one per surveyed photo, as far as they fit.
pub fn originals(photos: usize, original_bytes: u64, cache: usize) -> usize {
    let fit = originals_room(cache).checked_div(original_bytes).map_or(photos, |n| usize::try_from(n).unwrap_or(photos));
    photos.min(fit).max(1)
}

/// [`originals`] for the surveyed photos.
pub(crate) fn capacity(app: &LccApp) -> usize {
    let largest = app.survey_zoom.group.iter().map(|id| original_bytes(app, *id)).max().unwrap_or(0);
    originals(app.survey_zoom.group.len(), largest, app.session.media.budget())
}

fn pane_of(index: usize) -> u8 {
    PANE_COMPARE.saturating_add(u8::try_from(index).unwrap_or(u8::MAX))
}

/// Free the sharp detail of `pane`.
fn release(app: &mut LccApp, pane: u8) {
    app.renderer.release_pane(pane);
    app.survey_zoom.panes.remove(&pane);
}

/// Before a frame's photos are drawn: free the detail of panes whose photo is at Fit, gone or moved,
/// and decide whose detail may be rendered.
pub(crate) fn begin(app: &mut LccApp, photos: &[PhotoId]) {
    app.survey_zoom.sync(photos);
    app.survey_zoom.gesturing = false;
    let stale: Vec<u8> = app
        .survey_zoom
        .panes
        .iter()
        .filter(|&(&pane, &id)| {
            let now = photos.get(usize::from(pane.saturating_sub(PANE_COMPARE)));
            now != Some(&id) || !app.survey_zoom.zoomed(id)
        })
        .map(|(&pane, _)| pane)
        .collect();
    for pane in stale {
        release(app, pane);
    }

    let z = &app.survey_zoom;
    if z.turn.is_none_or(|id| !z.zoomed(id) || !photos.contains(&id) || soft_hdr(app, id)) {
        let active = app.session.selection.active.filter(|a| photos.contains(a));
        let next = active
            .into_iter()
            .chain(photos.iter().copied())
            .find(|id| z.zoomed(*id) && !z.ready.contains(id) && !z.tried.contains(id) && !soft_hdr(app, *id));
        app.survey_zoom.turn = next;
    }
}

/// Whether photo `id` gets no sharp detail: an HDR edit shown in HDR gets it only while active (each
/// such photo's detail is a large float render of its own).
pub(crate) fn soft_hdr(app: &LccApp, id: PhotoId) -> bool {
    super::detail::hdr_shown(app) && app.session.selection.active != Some(id) && app.session.catalog.photo(id).is_some_and(|p| p.develop.hdr.enabled)
}

/// The photo in cell `index` is zoomed and gets no sharp detail: what it held is freed.
pub(crate) fn set_soft(app: &mut LccApp, index: usize, id: PhotoId) {
    let pane = pane_of(index);
    if app.survey_zoom.panes.get(&pane) == Some(&id) {
        release(app, pane);
    }
    app.survey_zoom.ready.remove(&id);
}

/// Show every surveyed photo whole again.
pub(crate) fn fit_all(app: &mut LccApp) {
    app.survey_zoom.set_all(FIT, false);
}

/// Leaving Survey: the detail is freed, the views stay for coming back.
pub(crate) fn leave(app: &mut LccApp) {
    super::survey_ahead::stop(app);
    let panes: Vec<u8> = app.survey_zoom.panes.keys().copied().collect();
    for pane in panes {
        release(app, pane);
    }
    app.survey_zoom.turn = None;
    app.survey_zoom.ready.clear();
    app.survey_zoom.tried.clear();
}

/// Survey is drawn by the Library and Develop modules only, and not under the Import tab: anywhere
/// else it is left as well, though the view stays Survey.
pub(crate) fn leave_if_hidden(app: &mut LccApp, importing: bool) {
    if importing || !matches!(app.ui.module, ModuleId::Library | ModuleId::Develop) {
        leave(app);
        app.session.media.set_full_capacity(1);
    }
}

/// What the sharp detail of the photo in cell `index` may do this frame.
pub(crate) struct Detail {
    pub pane: u8,
    pub active: bool,
    pub may_render: bool,
}

pub(crate) fn detail(app: &mut LccApp, index: usize, id: PhotoId) -> Option<Detail> {
    if !app.survey_zoom.zoomed(id) {
        return None;
    }
    let pane = pane_of(index);
    app.survey_zoom.panes.insert(pane, id);
    Some(Detail { pane, active: app.session.selection.active == Some(id), may_render: app.survey_zoom.turn == Some(id) })
}

/// After the renders of photo `id` were asked for: whether its visible part is sharp. Its
/// turn ends when it is, or when nothing of it is on the way (`waiting`) (an unreadable original must not keep
/// the others waiting).
pub(crate) fn set_ready(app: &mut LccApp, id: PhotoId, ready: bool, waiting: bool) {
    let z = &mut app.survey_zoom;
    if ready {
        z.ready.insert(id);
        z.tried.remove(&id);
    } else {
        z.ready.remove(&id);
    }
    if z.turn == Some(id) && (ready || !waiting) {
        if !ready {
            z.tried.insert(id);
        }
        z.turn = None;
    }
}

/// After a frame of Survey has asked for its pictures: see that the frames that take them up are
/// drawn, with no input. The renderer's poll asks only for what was out when the frame began.
pub(crate) fn wake(app: &LccApp, ctx: &egui::Context) {
    app.renderer.keep_polling(ctx);
    // a turn just ended with photos still waiting: the next frame picks the next one
    if app.survey_zoom.turn.is_none() && app.survey_zoom.unready().any(|id| !soft_hdr(app, id)) {
        ctx.request_repaint();
    }
}

/// The part of a cell detail is rendered for: the cell and a margin around it.
pub(crate) fn with_margin(area: Rect, ppp: f32) -> Rect {
    let m = MARGIN_PX / ppp.max(0.1);
    Rect::from_min_max(pos2(area.left(), area.top()) - vec2(m, m), pos2(area.right(), area.bottom()) + vec2(m, m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn originals_are_held_to_the_cache() {
        let mp45 = 8256 * 5504 * 12;
        // 8 GB budget, 4 GB cache: six 45 MP originals, however many are surveyed; a bigger budget, more
        assert_eq!(originals(12, mp45, 4 << 30), 6);
        assert_eq!(originals(12, mp45, 8 << 30), 12);
        assert_eq!(originals(4, mp45, 4 << 30), 4);
        // 2 GB budget, 1 GB cache: one
        assert_eq!(originals(4, mp45, 1 << 30), 1);
        // nothing zoomed, unknown size, absurd size
        assert_eq!(originals(0, 0, 4 << 30), 1);
        assert_eq!(originals(3, 0, 4 << 30), 3);
        assert_eq!(originals(3, u64::MAX, usize::MAX), 1);
    }

    #[test]
    fn another_group_forgets_the_views() {
        let (a, b, c) = (PhotoId(1), PhotoId(2), PhotoId(3));
        let mut z = SurveyZoom::default();
        z.sync(&[a, b, c]);
        let view = View { zoom: Zoom::Percent(100.0), pan: (0.2, 0.3) };
        z.set(a, view);
        // the same photos in another order are the same group
        z.sync(&[c, b, a]);
        assert_eq!(z.view(a), view);
        // one photo less
        z.sync(&[a, b]);
        assert_eq!(z.view(a), FIT);
    }

    #[test]
    fn all_at_once_stops_at_each_photos_fit() {
        let (a, b) = (PhotoId(1), PhotoId(2));
        let mut z = SurveyZoom::default();
        z.sync(&[a, b]);
        z.fit_pct.insert(a, 5.0);
        z.fit_pct.insert(b, 40.0);
        let view = View { zoom: Zoom::Percent(25.0), pan: (0.5, 0.5) };
        z.set_all(view, true);
        assert_eq!((z.view(a), z.view(b)), (view, FIT));
        // a Shift+click asks for 100 % whatever the Fit
        z.set_all(view, false);
        assert_eq!((z.view(a), z.view(b)), (view, view));
    }

    #[test]
    fn scroll_reads_plain_and_shift_events_either_way_round() {
        let wheel = |unit, x, y, modifiers| egui::Event::MouseWheel { unit, delta: vec2(x, y), phase: egui::TouchPhase::Move, modifiers };
        let line = egui::MouseWheelUnit::Line;
        let (none, shift) = (egui::Modifiers::NONE, egui::Modifiers::SHIFT);
        assert_eq!(scroll(&[wheel(line, 0.0, 1.0, shift)]).0, 1.0);
        assert_eq!(scroll(&[wheel(line, -2.0, 0.0, shift)]).0, -2.0);
        assert_eq!(scroll(&[wheel(line, 0.0, 1.0, egui::Modifiers::CTRL)]).0, 0.0);
        assert_eq!(scroll(&[wheel(line, 0.0, f32::NAN, none)]).0, 0.0);
        assert_eq!(scroll(&[wheel(egui::MouseWheelUnit::Point, 3.0, 4.0, none)]).1, vec2(3.0, 4.0));
    }
}
