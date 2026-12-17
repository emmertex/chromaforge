//! Swiping between photos in the Modern layout's Develop view (fork-owned): a finger that drags the
//! photo sideways takes it along, one to one, with the neighbouring photo coming in beside it, and
//! lifting it past a third of the width, or in a quick flick, moves on to the next photo (a swipe
//! left) or the previous one (a swipe right), which settles into place from where the finger left
//! it. Short of that the photo springs back, and so it does at the first and the last photo.
//!
//! It only listens while nothing else wants the drag: the photo fits the view (a zoomed photo's
//! drag pans it), no tool or card works on the photo, there is no before and after, and one finger
//! only (two are a pinch). A drag that starts mostly up or down is not a swipe. A tap, and a hold
//! that shows the original, are the photo's own (`modern::gestures`) and never get here: a finger
//! that moved less than [`crate::modern_input::SLOP`] is neither.
//!
//! The photo is drawn shifted by [`offset`] (`panels::detail`), which this module animates. It runs
//! from the photo's own drawing, before it reads the offset: run after it (as it was), the photo
//! showed where the finger had been a frame before.
//!
//! Own design.

use egui::{Id, Pos2, Rect, Vec2};

use crate::LccApp;
use crate::modern_input::SLOP;
use crate::state::{BeforeAfter, RightPanel};

/// How far across the photo's width a release must be to move on (share of the width).
pub const COMMIT_SHARE: f32 = 1.0 / 3.0;
/// The space between a photo and its neighbour while they slide (points).
pub const GAP: f32 = 24.0;
/// A release this fast (points a second) moves on even when short of [`COMMIT_SHARE`].
pub const FLICK_SPEED: f32 = 600.0;
/// But only after the finger moved this far (points): a twitch is not a flick.
pub const FLICK_MIN: f32 = 24.0;
/// How quickly a released photo settles: the offset falls by e every 1 / SETTLE seconds.
const SETTLE: f32 = 16.0;
/// The finger's recent path used for its speed (s).
const SPEED_WINDOW: f64 = 0.12;
/// A drag against an end of the library moves the photo this much of the finger's way.
const RESIST: f32 = 0.3;

/// Which way a drag goes, from where it began.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    /// Not yet [`SLOP`] away from where it began.
    Undecided,
    /// Mostly sideways: a swipe.
    Horizontal,
    /// Mostly up or down: not a swipe.
    Vertical,
}

/// The way a drag of `d` (from where the finger went down) goes. Sideways must lead by half
/// again, so a diagonal drag is not mistaken for a swipe.
pub fn axis(d: Vec2) -> Axis {
    if !(d.x.is_finite() && d.y.is_finite()) || d.length() < SLOP {
        Axis::Undecided
    } else if d.x.abs() >= d.y.abs() * 1.5 {
        Axis::Horizontal
    } else {
        Axis::Vertical
    }
}

/// Which photo a swipe moves to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Next,
    Previous,
}

/// What lifting the finger does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Release {
    /// Move on to this photo.
    Go(Step),
    /// Back where it was.
    SpringBack,
}

/// What a lifted finger does: `dx` is how far the photo was dragged (left is negative), `vx` the
/// finger's speed along it (points a second), `width` the photo view's. A swipe left is the next
/// photo; with none that way it springs back.
pub fn release(dx: f32, vx: f32, width: f32, has_previous: bool, has_next: bool) -> Release {
    if !(dx.is_finite() && vx.is_finite() && width.is_finite()) || width <= 0.0 {
        return Release::SpringBack;
    }
    let far = dx.abs() >= width * COMMIT_SHARE;
    let flick = vx.abs() >= FLICK_SPEED && dx.abs() >= FLICK_MIN && vx.signum() == dx.signum();
    if !(far || flick) {
        return Release::SpringBack;
    }
    match (dx < 0.0, has_next, has_previous) {
        (true, true, _) => Release::Go(Step::Next),
        (false, _, true) if dx > 0.0 => Release::Go(Step::Previous),
        _ => Release::SpringBack,
    }
}

/// How far the photo is drawn from where the finger went down: the finger's way, held back where
/// there is no photo to move to, and never more than the view's width.
pub fn follow(dx: f32, width: f32, has_previous: bool, has_next: bool) -> f32 {
    if !(dx.is_finite() && width.is_finite()) {
        return 0.0;
    }
    let blocked = (dx < 0.0 && !has_next) || (dx > 0.0 && !has_previous);
    (if blocked { dx * RESIST } else { dx }).clamp(-width.max(0.0), width.max(0.0))
}

/// What else is going on that takes a drag on the photo.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Busy {
    /// The photo is bigger than the view: a drag pans it.
    pub zoomed: bool,
    /// A tool uses drags: crop, brush, masks, heal, a picker or a card of one.
    pub tool: bool,
    /// A before and after, or the original held.
    pub comparing: bool,
    /// Two fingers or more.
    pub pinch: bool,
}

/// Whether a drag on the photo may be a swipe.
pub fn allowed(b: Busy) -> bool {
    !(b.zoomed || b.tool || b.comparing || b.pinch)
}

/// The finger's speed along x (points a second) over the last [`SPEED_WINDOW`] of `samples`
/// (time, x), oldest first.
pub fn speed(samples: &[(f64, f32)]) -> f32 {
    let Some(&(t1, x1)) = samples.last() else { return 0.0 };
    let (t0, x0) = samples.iter().copied().find(|(t, _)| t1 - t <= SPEED_WINDOW).unwrap_or((t1, x1));
    if t1 - t0 < 1e-3 { 0.0 } else { (x1 - x0) / (t1 - t0) as f32 }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Phase {
    #[default]
    Idle,
    /// Down, not yet known to be a swipe or not.
    Tracking,
    /// A swipe: the photo follows.
    Locked,
    /// Down, and not a swipe (vertical, two fingers): ignored until lifted.
    Ignored,
}

#[derive(Clone, Debug, Default)]
struct Swipe {
    phase: Phase,
    origin: Pos2,
    samples: Vec<(f64, f32)>,
    width: f32,
    has_previous: bool,
    has_next: bool,
    /// Where the photo is drawn, shifted along x.
    shift: f32,
    /// The photos drawn beside it while it is shifted (found when the frame is, see [`neighbour_ids`]).
    beside: (Option<lcc_catalog::PhotoId>, Option<lcc_catalog::PhotoId>),
    time: f64,
}

fn id() -> Id {
    Id::new("modern-swipe")
}

/// How far the photo is drawn shifted sideways (points), for `panels::detail`.
pub fn offset(ctx: &egui::Context) -> f32 {
    ctx.data(|d| d.get_temp::<Swipe>(id())).map_or(0.0, |s| s.shift)
}

/// What takes a drag on the photo now.
fn busy(app: &LccApp, canvas: Rect, pinch: bool) -> Busy {
    let tool_panel = matches!(app.ui.right, RightPanel::Crop | RightPanel::Remove | RightPanel::Masking | RightPanel::RedEye);
    Busy {
        zoomed: app.image_rect.is_some_and(|img| crate::panels::detail::zoomed(img, canvas)),
        tool: tool_panel
            || !app.ui.tool.is_empty()
            || app.ui.modern.group.is_some_and(crate::modern_dock::Group::is_tool)
            || app.gesture.is_some()
            || app.ui.dragging_control.is_some(),
        comparing: app.ui.before_after != BeforeAfter::Off,
        pinch,
    }
}

/// One frame of the swipe: follows the finger, and on its lifting moves to the neighbouring photo
/// or lets the photo spring back. `canvas` is the photo's pane.
pub(crate) fn update(app: &mut LccApp, ui: &egui::Ui, canvas: Rect) {
    let ctx = ui.ctx().clone();
    let mut s = ctx.data(|d| d.get_temp::<Swipe>(id())).unwrap_or_default();
    let (down, pressed, pos, press_at, now, pinch) = ui.input(|i| {
        (i.pointer.primary_down(), i.pointer.primary_pressed(), i.pointer.interact_pos(), i.pointer.press_origin(), i.time, i.multi_touch().is_some())
    });
    // the system took the touch away (its Back swipe, the notification shade): the swipe ends
    // without moving to another photo
    let cancelled = ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Touch { phase: egui::TouchPhase::Cancel, .. })));
    let dt = (now - s.time).clamp(0.0, 0.05) as f32;
    s.time = now;
    if pressed {
        s.phase = Phase::Idle;
        // a press on the photo itself, not on a card or button floating over it
        let on_photo = press_at.is_some_and(|p| canvas.contains(p) && ctx.layer_id_at(p).is_none_or(|l| l == ui.layer_id()));
        // (a finger's only: a mouse's drag on the photo does what it does on Classic)
        if on_photo && !app.ui.modern.mouse() && !pinch && allowed(busy(app, canvas, false)) && app.ui.modern.menu.is_none() && !ctx.any_popup_open()
        {
            let (has_previous, has_next) = neighbours(app);
            s = Swipe { phase: Phase::Tracking, origin: press_at.unwrap_or_default(), width: canvas.width(), has_previous, has_next, ..s };
            s.samples.clear();
        } else if on_photo {
            s.phase = Phase::Ignored;
        }
    }
    match s.phase {
        Phase::Idle => {}
        _ if !down => {
            if s.phase == Phase::Locked && !cancelled {
                let vx = speed(&s.samples);
                let dx = s.shift;
                match release(dx, vx, s.width, s.has_previous, s.has_next) {
                    Release::Go(step) => {
                        let command = if step == Step::Next { "library.next" } else { "library.previous" };
                        if let Err(e) = app.run(command, serde_json::json!({})) {
                            log::warn!("swipe: {command}: {e}");
                        }
                        // the new photo is where its neighbour was drawn beside the old one, and
                        // slides in from there (the old one is drawn beside it, going out)
                        s.shift = dx + if step == Step::Next { 1.0 } else { -1.0 } * (s.width + GAP);
                    }
                    Release::SpringBack => {}
                }
            }
            s.phase = Phase::Idle;
            s.samples.clear();
        }
        _ if pinch => {
            s.phase = Phase::Ignored;
        }
        Phase::Tracking => {
            if let Some(p) = pos {
                match axis(p - s.origin) {
                    Axis::Undecided => {}
                    Axis::Vertical => s.phase = Phase::Ignored,
                    Axis::Horizontal => s.phase = Phase::Locked,
                }
            }
        }
        Phase::Locked => {}
        Phase::Ignored => {}
    }
    if s.phase == Phase::Locked
        && down
        && let Some(p) = pos
    {
        let d = p.x - s.origin.x;
        s.samples.push((now, d));
        if s.samples.len() > 12 {
            s.samples.remove(0);
        }
        s.shift = follow(d, s.width, s.has_previous, s.has_next);
        ctx.request_repaint();
    } else if s.shift != 0.0 {
        // settling: the photo glides to rest
        s.shift *= (-SETTLE * dt).exp();
        if s.shift.abs() < 0.5 || !s.shift.is_finite() {
            s.shift = 0.0;
        }
        ctx.request_repaint();
    }
    // (the neighbours are looked for while the photo is off its place only)
    s.beside = if s.shift != 0.0 { neighbour_ids(app) } else { (None, None) };
    ctx.data_mut(|d| d.insert_temp(id(), s));
}

/// The photos drawn beside the one on screen while it is shifted: the one before it and the one
/// after it in the view's order (none for a selection of several, which steps through itself).
fn neighbour_ids(app: &mut LccApp) -> (Option<lcc_catalog::PhotoId>, Option<lcc_catalog::PhotoId>) {
    let Some(active) = app.session.active() else { return (None, None) };
    if app.session.selection.ids.len() > 1 {
        return (None, None);
    }
    let (_, ids) = app.session.visible_shared();
    let Some(i) = ids.iter().position(|p| *p == active) else { return (None, None) };
    (i.checked_sub(1).and_then(|j| ids.get(j)).copied(), ids.get(i + 1).copied())
}

/// Draws the neighbours of the photo, `shift` points from its place in `area`: each at its own
/// place, a width and a [`GAP`] away on its side, from its grid thumbnail (what is at hand; the
/// photo takes over with its own render when the swipe moves on). Nothing when it is not shifted.
pub(crate) fn draw_neighbours(app: &LccApp, painter: &egui::Painter, area: Rect, shift: f32) {
    if shift == 0.0 || !shift.is_finite() || !area.is_positive() {
        return;
    }
    let (previous, next) = painter.ctx().data(|d| d.get_temp::<Swipe>(id())).map_or((None, None), |s| s.beside);
    let step = area.width() + GAP;
    for (id, dx) in [(previous, shift - step), (next, shift + step)] {
        // (only what shows)
        let Some(tex) = id.filter(|_| dx.abs() < area.width()).and_then(|id| app.renderer.thumb(id)) else { continue };
        let at = crate::panels::detail::fit_texture_rect(area.translate(egui::vec2(dx, 0.0)), tex.size);
        painter.with_clip_rect(area).image(tex.id(), at, Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), egui::Color32::WHITE);
    }
}

/// Whether the photo has one before it and one after it in the view's order (a selection of
/// several photos steps through the selection and wraps).
fn neighbours(app: &mut LccApp) -> (bool, bool) {
    let Some(active) = app.session.active() else { return (false, false) };
    if app.session.selection.ids.len() > 1 {
        return (true, true);
    }
    let (_, ids) = app.session.visible_shared();
    match ids.iter().position(|p| *p == active) {
        Some(i) => (i > 0, i + 1 < ids.len()),
        None => (false, false),
    }
}

#[cfg(test)]
mod tests {
    use egui::vec2;

    use super::*;

    #[test]
    fn a_drag_past_a_third_of_the_width_moves_on_and_a_short_one_springs_back() {
        let w = 400.0;
        assert_eq!(release(-134.0, 0.0, w, true, true), Release::Go(Step::Next), "left: the next photo");
        assert_eq!(release(134.0, 0.0, w, true, true), Release::Go(Step::Previous), "right: the previous one");
        assert_eq!(release(-132.0, 0.0, w, true, true), Release::SpringBack);
        assert_eq!(release(132.0, 0.0, w, true, true), Release::SpringBack);
        assert_eq!(release(0.0, 0.0, w, true, true), Release::SpringBack);
    }

    #[test]
    fn a_quick_flick_moves_on_from_a_short_drag_but_only_the_way_it_went() {
        let w = 400.0;
        assert_eq!(release(-40.0, -900.0, w, true, true), Release::Go(Step::Next));
        assert_eq!(release(40.0, 900.0, w, true, true), Release::Go(Step::Previous));
        // slow, or a twitch, or a flick back against the drag
        assert_eq!(release(-40.0, -300.0, w, true, true), Release::SpringBack);
        assert_eq!(release(-10.0, -2000.0, w, true, true), Release::SpringBack);
        assert_eq!(release(-40.0, 900.0, w, true, true), Release::SpringBack);
    }

    #[test]
    fn at_the_first_and_last_photo_it_springs_back() {
        assert_eq!(release(-300.0, -900.0, 400.0, true, false), Release::SpringBack, "no next photo");
        assert_eq!(release(300.0, 900.0, 400.0, false, true), Release::SpringBack, "no previous photo");
        assert_eq!(release(-300.0, 0.0, 400.0, false, true), Release::Go(Step::Next));
        // and the drag towards the missing photo is held back
        assert!(follow(-200.0, 400.0, true, false).abs() < 100.0);
        assert_eq!(follow(-200.0, 400.0, true, true), -200.0);
        assert_eq!(follow(900.0, 400.0, true, true), 400.0, "never past the view");
    }

    #[test]
    fn nonsense_never_moves_on() {
        for v in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(release(v, 0.0, 400.0, true, true), Release::SpringBack);
            assert_eq!(release(-300.0, v, 400.0, true, true), Release::SpringBack);
            assert_eq!(release(-300.0, -900.0, v, true, true), Release::SpringBack);
            assert_eq!(follow(v, 400.0, true, true), 0.0);
        }
        assert_eq!(release(-300.0, -900.0, 0.0, true, true), Release::SpringBack);
    }

    #[test]
    fn a_mostly_vertical_drag_is_not_a_swipe() {
        assert_eq!(axis(vec2(3.0, 4.0)), Axis::Undecided, "inside the slop");
        assert_eq!(axis(vec2(-30.0, 4.0)), Axis::Horizontal);
        assert_eq!(axis(vec2(30.0, -10.0)), Axis::Horizontal);
        assert_eq!(axis(vec2(5.0, 40.0)), Axis::Vertical);
        assert_eq!(axis(vec2(30.0, 30.0)), Axis::Vertical, "a diagonal is not a swipe");
        assert_eq!(axis(vec2(f32::NAN, 40.0)), Axis::Undecided);
    }

    #[test]
    fn a_zoomed_photo_a_tool_a_comparison_or_a_pinch_take_the_drag() {
        assert!(allowed(Busy::default()));
        for b in [
            Busy { zoomed: true, ..Busy::default() },
            Busy { tool: true, ..Busy::default() },
            Busy { comparing: true, ..Busy::default() },
            Busy { pinch: true, ..Busy::default() },
        ] {
            assert!(!allowed(b), "{b:?}");
        }
    }

    #[test]
    fn the_fingers_speed_is_read_over_its_recent_path() {
        assert_eq!(speed(&[]), 0.0);
        assert_eq!(speed(&[(1.0, 5.0)]), 0.0);
        // 100 points in 0.1 s
        let s = [(0.0, 0.0), (0.05, 40.0), (0.1, 100.0)];
        assert!((speed(&s) - 1000.0).abs() < 1.0, "{}", speed(&s));
        // an old slow part is left out: only the last 0.12 s counts
        let s = [(0.0, 0.0), (1.0, 10.0), (1.1, 110.0)];
        assert!((speed(&s) - 1000.0).abs() < 1.0, "{}", speed(&s));
    }
}
