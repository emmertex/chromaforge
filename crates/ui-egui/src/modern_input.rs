//! Touch scrolling for the Modern layout (fork-owned): a finger that swipes scrolls, a tap still
//! taps, and a press and hold still holds.
//!
//! egui gives a press to the widget under it at once, so a swipe that starts on a grid photo or a
//! slider drags that widget instead of scrolling the list it is in. This sits between the window's
//! input and egui (`LccApp::raw_input_hook`) and holds a press back until the finger shows what it
//! means:
//! - it moves past [`SLOP`] up or down (or either way inside a strip of photos or buttons): a
//!   scroll. The movement goes to egui as touch-phase wheel events at the press, so the scroll area
//!   under the finger scrolls and no widget sees a press. The first [`SLOP`] of the move is not
//!   scrolled (the content starts from where the finger had got to, as in Android's lists, instead
//!   of jumping by it). On release it keeps gliding as Android's flings do
//!   ([`crate::modern_fling`]: the speed read over the last 100 ms of the touch, a glide that holds
//!   its speed and then brakes); a new touch stops it.
//! - it moves sideways outside those strips: the press goes through where it started, followed by
//!   the movement (a slider's drag, a text selection).
//! - it lifts without moving: the press and, on the next frame, the release (a tap). Where it
//!   lifted counts as a move: a quick flick's last moves often come only with its lift (egui-winit
//!   releases the button where the pointer last moved, and the lift's own touch is the one that
//!   went furthest), and a lift past [`SLOP`] is a swipe that ends there, never a tap.
//! - it stays put for [`LONG_PRESS`]: the press goes through (press and hold, then drag), except
//!   on a grid of photos, where it waits [`LONG_PRESS_PHOTOS`] and is reported as a long press (it
//!   starts a selection) and only a following move goes through, as a drag of the selection.
//! - it lands on a list that is still scrolling or gliding: it only stops the scroll, in the frame
//!   the touch arrives in (that frame's step of the glide is not taken). The whole gesture is no
//!   tap and no long press (nothing opens or is selected, however long it rests or quickly it
//!   lifts), but a swipe from it scrolls on.
//! - a second finger lands: a pinch. Nothing the first finger did is a press, a tap, a scroll or
//!   a long press any more, and its moves and lift are held back until every finger is up; the
//!   touch events still reach egui, whose multi-touch reads the pinch (the grid's size, Develop's
//!   zoom).
//!
//! Own design.

use egui::{Event, Modifiers, MouseWheelUnit, PointerButton, Pos2, RawInput, TouchId, TouchPhase, Vec2};

use crate::modern_fling::{Glide, Tracker};

/// How far a finger may move and still be a tap or a hold (points): Android's touch slop
/// (`ViewConfiguration.getScaledTouchSlop`, 8 dp; a point is a dp), so a swipe starts where it
/// starts in every other app on the phone, and a flick of 8 to 10 points is not taken for a tap.
pub const SLOP: f32 = 8.0;
/// How long a still finger waits before it is a press and hold (s).
pub const LONG_PRESS: f64 = 0.45;
/// How long a still finger waits on a grid of photos before it is a long press, which selects (s):
/// longer than a press and hold, so a finger resting on the screen does not pick photos.
pub const LONG_PRESS_PHOTOS: f64 = 0.6;
/// Longest frame a glide steps over (s): after a pause it does not jump.
const MAX_DT: f32 = 0.05;

/// What lies under a press.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Region {
    /// A swipe up or down scrolls; sideways goes to the widget.
    Free,
    /// A strip of buttons: any swipe scrolls; a hold goes to the widget.
    Strip,
    /// A grid or strip of photos: any swipe scrolls; a hold is a long press.
    Photos,
}

/// The scroller's state between frames (kept in `ModernUi`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Scroller {
    state: State,
    /// Events for the coming frames, one batch a frame (a tap's release, a scroll's end).
    later: Vec<Vec<Event>>,
    time: Option<f64>,
    /// Where the finger has been, for its speed when it lifts.
    tracker: Tracker,
    /// The fingers on the screen now (touch events seen starting and not yet ended).
    touches: Vec<TouchId>,
    /// The first finger down (the one egui-winit makes the pointer of) and where its last touch was,
    /// its lift included: egui-winit releases the button where the pointer last moved to, not
    /// where the finger lifted.
    finger: Option<(TouchId, Pos2)>,
    /// The time of the frame before this one: a finger is only taken to have rested before it
    /// lifted when a frame went by without a move (see [`Self::release_velocity`]).
    prev_time: Option<f64>,
    /// This frame's scroll is a finger's: a swipe or its glide moved the content, and no mouse
    /// wheel or trackpad scrolled in the same frame ([`Self::finger_scroll`]).
    finger_scroll: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
enum State {
    #[default]
    Idle,
    /// Held back: not yet a tap, a swipe or a hold. `caught`: the finger landed on a scroll that
    /// was still going, and only stops it (no tap, no hold; a swipe still scrolls).
    Pending { origin: Pos2, t0: f64, region: Region, modifiers: Modifiers, caught: bool },
    /// Scrolling with the finger.
    Scrolling { origin: Pos2, last: Pos2 },
    /// Gliding on after the finger lifted: `t` seconds in, `done` of the glide's path already scrolled.
    Fling { at: Pos2, glide: Glide, t: f32, done: Vec2 },
    /// A long press on photos: a move drags (the press goes through then), a release ends it.
    Held { origin: Pos2, modifiers: Modifiers },
    /// The press went to the widgets; everything passes until the release.
    Through,
    /// Two fingers or more: a pinch. The pointer events are held back until the last finger lifts.
    Pinch,
}

/// What a frame's input amounted to.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Outcome {
    /// A long press on photos, where it started.
    pub long_press: Option<Pos2>,
    /// More frames are needed without input (a held press timing, a glide, a delayed release).
    pub busy: bool,
}

/// How long a still finger on `region` waits before it is a long press or a press and hold (s).
fn hold_secs(region: Region) -> f64 {
    if region == Region::Photos { LONG_PRESS_PHOTOS } else { LONG_PRESS }
}

/// A move of `d` from where the finger went down, less the [`SLOP`] it had to cover to start a
/// scroll: the content starts to follow from there (zero inside the slop).
fn beyond_slop(d: Vec2) -> Vec2 {
    let len = d.length();
    if len > SLOP && len.is_finite() { d * ((len - SLOP) / len) } else { Vec2::ZERO }
}

fn press(pos: Pos2, pressed: bool, modifiers: Modifiers) -> Event {
    Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers }
}

fn wheel(phase: TouchPhase, delta: Vec2) -> Event {
    Event::MouseWheel { unit: MouseWheelUnit::Point, delta, phase, modifiers: Modifiers::NONE }
}

impl Scroller {
    /// Rewrites this frame's pointer events. `region` says what lies under a press (`None`: give
    /// it straight to the widgets, e.g. the photo in Develop, which has gestures of its own);
    /// `toggle` makes a tap on photos a Ctrl/⌘ tap (selection mode).
    pub fn process(&mut self, raw: &mut RawInput, region: impl Fn(Pos2) -> Option<Region>, toggle: bool) -> Outcome {
        let now = raw.time.unwrap_or_else(|| self.time.map_or(0.0, |t| t + 1.0 / 60.0));
        let dt = self.time.map_or(0.0, |t| (now - t).clamp(0.0, f64::from(MAX_DT)) as f32);
        self.prev_time = self.time;
        self.time = Some(now);
        let mut out: Vec<Event> = if self.later.is_empty() { Vec::new() } else { self.later.remove(0) };
        let mut outcome = Outcome::default();
        // a mouse wheel's or a trackpad's scroll, passed through as it came
        let mut device_scroll = false;
        for e in std::mem::take(&mut raw.events) {
            // a position that is not a number is egui's to refuse, not something to scroll by
            if let Event::PointerMoved(p) | Event::PointerButton { pos: p, .. } = &e
                && !(p.x.is_finite() && p.y.is_finite())
            {
                out.push(e);
                continue;
            }
            match e {
                Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, modifiers } => {
                    let caught = matches!(self.state, State::Fling { .. } | State::Scrolling { .. });
                    if caught {
                        out.push(wheel(TouchPhase::End, Vec2::ZERO));
                    }
                    self.tracker.reset();
                    self.tracker.add(now, pos);
                    match region(pos) {
                        Some(r) => {
                            self.state = State::Pending { origin: pos, t0: now, region: r, modifiers, caught };
                            // hover stays here: the scroll goes to the scroll area under the press
                            out.push(Event::PointerMoved(pos));
                        }
                        None => {
                            self.state = State::Through;
                            out.push(e);
                        }
                    }
                }
                Event::Touch { id, phase, pos, .. } => {
                    match self.finger {
                        Some((f, _)) if f == id && pos.x.is_finite() && pos.y.is_finite() => self.finger = Some((id, pos)),
                        None if phase == TouchPhase::Start && self.touches.is_empty() => self.finger = Some((id, pos)),
                        _ => {}
                    }
                    match phase {
                        TouchPhase::Start => {
                            if !self.touches.contains(&id) {
                                self.touches.push(id);
                            }
                            if self.touches.len() >= 2
                                && matches!(self.state, State::Pending { .. } | State::Scrolling { .. } | State::Fling { .. } | State::Held { .. })
                            {
                                if matches!(self.state, State::Scrolling { .. } | State::Fling { .. }) {
                                    out.push(wheel(TouchPhase::End, Vec2::ZERO));
                                }
                                self.state = State::Pinch;
                            }
                        }
                        // the system took the touch away (Android's `ACTION_CANCEL`, for every
                        // finger at once: its Back swipe from an edge, the notification shade):
                        // the gesture is over and was nothing. egui-winit sends no release, only
                        // `PointerGone`; a press egui already got is ended by
                        // `pointer_repair::TouchCancel`, with no click.
                        TouchPhase::Cancel => self.cancel(&mut out),
                        TouchPhase::End => {
                            self.touches.retain(|t| *t != id);
                            if self.touches.is_empty() && self.finger.is_some_and(|(f, _)| f != id) {
                                self.finger = None;
                            }
                        }
                        TouchPhase::Move => {}
                    }
                    out.push(e);
                }
                Event::PointerMoved(p) => match self.state.clone() {
                    State::Pending { .. } => {
                        self.tracker.add(now, p);
                        self.leave_pending(p, &mut out);
                    }
                    State::Scrolling { origin, last } => {
                        let d = p - last;
                        if d != Vec2::ZERO {
                            out.push(wheel(TouchPhase::Move, d));
                        }
                        self.tracker.add(now, p);
                        self.state = State::Scrolling { origin, last: p };
                    }
                    State::Held { origin, modifiers } => {
                        if (p - origin).length() >= SLOP {
                            out.push(press(origin, true, modifiers));
                            out.push(e);
                            self.state = State::Through;
                        }
                    }
                    State::Fling { .. } | State::Pinch => {}
                    State::Idle | State::Through => out.push(e),
                },
                Event::PointerButton { button: PointerButton::Primary, pressed: false, pos, modifiers } => {
                    // where the finger lifted: its last touch (a sample of its path for the
                    // velocity too, as Android's tracker takes the lift's), else where the button
                    // was let go (egui-winit: where the pointer last moved, already counted)
                    let lift = match self.finger.take() {
                        Some((_, at)) => {
                            if matches!(self.state, State::Pending { .. } | State::Scrolling { .. }) {
                                self.tracker.add(now, at);
                            }
                            at
                        }
                        None => pos,
                    };
                    if matches!(self.state, State::Pending { .. }) {
                        // a lift past the slop is a swipe that ends here, not a tap
                        self.leave_pending(lift, &mut out);
                    }
                    match self.state.clone() {
                        // a finger that caught a scroll and lifted: the scroll stopped, nothing was tapped
                        State::Pending { caught: true, .. } => self.state = State::Idle,
                        State::Pending { origin, region, modifiers: m, .. } => {
                            let m = if toggle && region == Region::Photos { m | Modifiers::COMMAND } else { m };
                            if m != modifiers {
                                out.push(Event::ModifiersChanged(m));
                            }
                            out.push(press(origin, true, m));
                            self.later.push(vec![press(origin, false, m)]);
                            if m != modifiers {
                                self.later.push(vec![Event::ModifiersChanged(modifiers)]);
                            }
                            self.state = State::Idle;
                        }
                        State::Scrolling { origin, .. } => {
                            if let Some(glide) = Glide::new(self.release_velocity(now)) {
                                self.state = State::Fling { at: origin, glide, t: 0.0, done: Vec2::ZERO };
                            } else {
                                self.later.push(vec![wheel(TouchPhase::End, Vec2::ZERO)]);
                                self.state = State::Idle;
                            }
                        }
                        State::Held { .. } => self.state = State::Idle,
                        State::Fling { .. } | State::Pinch => {}
                        State::Idle | State::Through => {
                            out.push(e);
                            self.state = State::Idle;
                        }
                    }
                }
                // the finger lifted: while scrolling or gliding the hover must stay put
                Event::PointerGone
                    if matches!(
                        self.state,
                        State::Scrolling { .. } | State::Fling { .. } | State::Pending { .. } | State::Held { .. } | State::Pinch
                    ) => {}
                // a tap's release waits for the next frame: the finger's lifting goes after it, or
                // egui loses the pointer between the press and the release and sees no click
                Event::PointerGone if !self.later.is_empty() => {
                    if let Some(last) = self.later.last_mut() {
                        last.push(Event::PointerGone);
                    }
                }
                other => {
                    device_scroll |= matches!(other, Event::MouseWheel { .. });
                    out.push(other);
                }
            }
        }
        // the last finger of a pinch lifted (its release came in this frame's events, held back)
        if self.state == State::Pinch && self.touches.is_empty() {
            self.state = State::Idle;
        }
        // the frame's end: velocity, holds and glides
        match self.state.clone() {
            State::Pending { origin, t0, region, modifiers, caught: false } if now - t0 >= hold_secs(region) => {
                if region == Region::Photos {
                    outcome.long_press = Some(origin);
                    self.state = State::Held { origin, modifiers };
                } else {
                    out.push(press(origin, true, modifiers));
                    self.state = State::Through;
                }
            }
            State::Fling { at, glide, t, done } => {
                let t = t + dt;
                // where the glide has got to, less where it was: this frame's step
                let to = glide.offset(t);
                out.push(Event::PointerMoved(at));
                out.push(wheel(TouchPhase::Move, to - done));
                if glide.done(t) {
                    out.push(wheel(TouchPhase::End, Vec2::ZERO));
                    self.state = State::Idle;
                } else {
                    self.state = State::Fling { at, glide, t, done: to };
                }
            }
            _ => {}
        }
        self.finger_scroll = !device_scroll && out.iter().any(|e| matches!(e, Event::MouseWheel { delta, .. } if *delta != Vec2::ZERO));
        raw.events = out;
        outcome.busy = self.busy();
        outcome
    }

    /// The touch was cancelled: nothing of it is left. A scroll stops where it is (no glide); a
    /// press held back never reaches egui (no tap, no hold, no long press). What is queued for the
    /// coming frames stays: it finishes gestures that had already ended (a tap's release, the
    /// modifiers put back), which a press after them must not be left without.
    fn cancel(&mut self, out: &mut Vec<Event>) {
        if matches!(self.state, State::Scrolling { .. } | State::Fling { .. }) {
            out.push(wheel(TouchPhase::End, Vec2::ZERO));
        }
        self.state = State::Idle;
        self.touches.clear();
        self.finger = None;
        self.tracker.reset();
    }

    /// A finger still held back (`Pending`) is at `p`: past the [`SLOP`] it is a scroll (up or
    /// down, any way on a strip or photos, or after it caught a scroll) or a press that goes to the
    /// widgets where it started, followed by the move.
    fn leave_pending(&mut self, p: Pos2, out: &mut Vec<Event>) {
        let State::Pending { origin, region, modifiers, caught, .. } = self.state else { return };
        let d = p - origin;
        // (a position that is not a number never leaves the slop)
        if d.length().partial_cmp(&SLOP).is_none_or(|o| o.is_lt()) {
            return;
        }
        if caught || region != Region::Free || d.y.abs() > d.x.abs() {
            out.push(wheel(TouchPhase::Start, Vec2::ZERO));
            out.push(wheel(TouchPhase::Move, beyond_slop(d)));
            self.state = State::Scrolling { origin, last: p };
        } else {
            out.push(press(origin, true, modifiers));
            out.push(Event::PointerMoved(p));
            self.state = State::Through;
        }
    }

    /// The finger's velocity as it lifts in the frame at `now`. All of a frame's touches carry the
    /// frame's time, so a lift in the frame after the last move, however long that frame took,
    /// says nothing about the finger resting: it rested ([`Tracker`]'s still time) only when a
    /// frame went by without a move. Read at the last move then, as the lift that followed it.
    fn release_velocity(&self, now: f64) -> Vec2 {
        let last = self.tracker.last_time();
        match (last, self.prev_time) {
            // a frame since the last move without one: the time since it counts
            (Some(last), Some(prev)) if prev > last => self.tracker.velocity(now),
            (Some(last), _) => self.tracker.velocity(last),
            (None, _) => Vec2::ZERO,
        }
    }

    /// Whether frames are due without new input (a held press timing, a glide, a delayed
    /// release): the frame asks for the next one, since the host may otherwise wait for input.
    pub fn busy(&self) -> bool {
        !self.later.is_empty() || matches!(self.state, State::Pending { caught: false, .. } | State::Fling { .. })
    }

    /// Scrolling with a finger, or gliding on.
    #[cfg(test)]
    fn scrolling(&self) -> bool {
        matches!(self.state, State::Scrolling { .. } | State::Fling { .. })
    }

    /// The last frame's scroll was a finger's (a swipe, or the glide after one), made by this
    /// scroller: [`scroll_ahead`] may take it. A mouse wheel's or a trackpad's never is.
    pub(crate) fn finger_scroll(&self) -> bool {
        self.finger_scroll
    }
}

/// A finger's scroll, applied before the content is laid out (only for a finger's:
/// [`Scroller::finger_scroll`]; a mouse wheel or trackpad is left to egui's scroll area, as on Classic).
///
/// egui's scroll area takes the frame's scroll delta *after* its content is built, so the rows it
/// draws are where the previous frame left them and the finger's move shows a frame later (8 ms
/// at 120 Hz, on top of the frame the display holds). This takes the delta out of egui's input and
/// returns the offset to start the area from this frame (`area`: the scroll area's id, `rect`: where
/// it is, `content`: its content's height). `None`: no scroll over `rect` this frame (the delta is
/// left to egui, which the area takes as before).
pub fn scroll_ahead(ctx: &egui::Context, layer: egui::LayerId, area: egui::Id, rect: egui::Rect, content: f32) -> Option<f32> {
    // only when the area is what the finger is on: not under a page, window or menu laid over it (Settings over the
    // grid), whose own scroll this would take
    let at = ctx.input(|i| i.pointer.latest_pos());
    let over = at.is_some_and(|p| rect.contains(p) && ctx.layer_id_at(p).is_none_or(|l| l == layer));
    let delta = ctx.input(|i| i.smooth_scroll_delta.y);
    if delta == 0.0 || !delta.is_finite() || !over || !content.is_finite() {
        return None;
    }
    let state = egui::scroll_area::State::load(ctx, area)?;
    ctx.input_mut(|i| i.smooth_scroll_delta.y = 0.0);
    Some(ahead_offset(state.offset.y, delta, content, rect.height()))
}

/// The offset after the content moved by `delta` (positive: down the page), kept inside the content.
fn ahead_offset(offset: f32, delta: f32, content: f32, view: f32) -> f32 {
    (offset - delta).clamp(0.0, (content - view).max(0.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(s: &mut Scroller, t: f64, events: Vec<Event>, region: Option<Region>) -> (Vec<Event>, Outcome) {
        let mut raw = RawInput { time: Some(t), events, ..Default::default() };
        let o = s.process(&mut raw, |_| region, false);
        (raw.events, o)
    }

    fn pressed(events: &[Event]) -> bool {
        events.iter().any(|e| matches!(e, Event::PointerButton { pressed: true, .. }))
    }

    fn wheel_y(events: &[Event]) -> f32 {
        events.iter().map(|e| if let Event::MouseWheel { delta, .. } = e { delta.y } else { 0.0 }).sum()
    }

    #[test]
    fn a_scroll_ahead_stays_inside_the_content() {
        assert_eq!(ahead_offset(100.0, -30.0, 1000.0, 400.0), 130.0, "the finger moves up: the content goes down");
        assert_eq!(ahead_offset(10.0, 30.0, 1000.0, 400.0), 0.0, "not above the top");
        assert_eq!(ahead_offset(590.0, -30.0, 1000.0, 400.0), 600.0, "not below the end");
        assert_eq!(ahead_offset(5.0, -30.0, 100.0, 400.0), 0.0, "content shorter than the view");
    }

    /// Only the scroller's own scrolls (a finger's swipe, its glide) are a finger's: a mouse wheel's or a
    /// trackpad's passes through and is not, nor is a mouse's drag (its press goes straight through).
    #[test]
    fn only_a_fingers_scroll_is_taken_ahead() {
        let mut s = Scroller::default();
        let a = Pos2::new(100.0, 400.0);
        let pad = |dy: f32| wheel(TouchPhase::Move, Vec2::new(0.0, dy));
        let (e, _) = frame(&mut s, 0.0, vec![Event::PointerMoved(a), pad(-6.0)], None);
        assert!(wheel_y(&e) == -6.0 && !s.finger_scroll(), "a trackpad's scroll passes through, no finger's");
        // a mouse's drag: its press goes to the widgets (`region` None), nothing scrolls
        frame(&mut s, 1.0 / 60.0, vec![press(a, true, Modifiers::NONE)], None);
        let (e, _) = frame(&mut s, 2.0 / 60.0, vec![Event::PointerMoved(a - Vec2::new(0.0, 60.0))], None);
        assert!(wheel_y(&e) == 0.0 && !s.finger_scroll(), "a mouse's drag");
        frame(&mut s, 3.0 / 60.0, vec![press(a, false, Modifiers::NONE)], None);
        // a finger's swipe is
        frame(&mut s, 4.0 / 60.0, vec![press(a, true, Modifiers::NONE)], Some(Region::Free));
        let (e, _) = frame(&mut s, 5.0 / 60.0, vec![Event::PointerMoved(a - Vec2::new(0.0, 60.0))], Some(Region::Free));
        assert!(wheel_y(&e) < 0.0 && s.finger_scroll(), "a finger's swipe");
        let (_, _) = frame(&mut s, 6.0 / 60.0, vec![], Some(Region::Free));
        assert!(!s.finger_scroll(), "a frame without a move scrolls nothing");
    }

    #[test]
    fn a_vertical_swipe_scrolls_and_glides_without_pressing_anything() {
        let mut s = Scroller::default();
        let a = Pos2::new(100.0, 400.0);
        let (e, _) = frame(&mut s, 0.0, vec![press(a, true, Modifiers::NONE)], Some(Region::Free));
        assert!(!pressed(&e), "held back");
        let mut scrolled = 0.0;
        for i in 1..=6 {
            let (e, _) = frame(&mut s, f64::from(i) / 60.0, vec![Event::PointerMoved(a - Vec2::new(0.0, 30.0 * i as f32))], Some(Region::Free));
            assert!(!pressed(&e));
            scrolled += wheel_y(&e);
        }
        assert!((scrolled + 180.0 - SLOP).abs() < 1e-3, "the content follows the finger, less the slop ({scrolled})");
        let (e, o) = frame(&mut s, 7.0 / 60.0, vec![press(a, false, Modifiers::NONE)], Some(Region::Free));
        assert!(!e.iter().any(|e| matches!(e, Event::PointerButton { .. })), "no release either");
        assert!(o.busy && s.scrolling(), "a fast swipe glides on");
        let mut glide = 0.0;
        for i in 8..400 {
            let (e, _) = frame(&mut s, f64::from(i) / 60.0, vec![], None);
            glide += wheel_y(&e);
            if !s.scrolling() {
                break;
            }
        }
        assert!(glide < -10.0 && !s.scrolling(), "it glides the same way, then stops ({glide})");
    }

    #[test]
    fn a_swipe_scrolls_from_where_it_passed_the_slop() {
        let mut s = Scroller::default();
        let a = Pos2::new(100.0, 400.0);
        frame(&mut s, 0.0, vec![press(a, true, Modifiers::NONE)], Some(Region::Free));
        // 4 points: still a tap or a hold
        let (e, _) = frame(&mut s, 0.01, vec![Event::PointerMoved(a - Vec2::new(0.0, 4.0))], Some(Region::Free));
        assert_eq!(wheel_y(&e), 0.0);
        // past the slop in one frame: only what lies beyond it scrolls, so the content does not jump
        let (e, _) = frame(&mut s, 0.02, vec![Event::PointerMoved(a - Vec2::new(0.0, 30.0))], Some(Region::Free));
        assert!((wheel_y(&e) + (30.0 - SLOP)).abs() < 1e-3, "{}", wheel_y(&e));
        // and from then on the finger's own steps
        let (e, _) = frame(&mut s, 0.03, vec![Event::PointerMoved(a - Vec2::new(0.0, 36.0))], Some(Region::Free));
        assert!((wheel_y(&e) + 6.0).abs() < 1e-3);
        assert_eq!(beyond_slop(Vec2::new(3.0, 4.0)), Vec2::ZERO);
        assert!((beyond_slop(Vec2::new(0.0, -SLOP * 3.0)).y + SLOP * 2.0).abs() < 1e-4);
        assert_eq!(beyond_slop(Vec2::new(f32::NAN, 0.0)), Vec2::ZERO);
    }

    /// A finger swipes at `speed` points a second (up the screen) for `frames` frames of `dt` and
    /// lifts at once (the release in the last frame). Returns the scroller and the lift's time.
    fn swipe_up(speed: f32, frames: u32, dt: f64) -> (Scroller, f64) {
        let mut s = Scroller::default();
        let a = Pos2::new(100.0, 900.0);
        frame(&mut s, 0.0, vec![press(a, true, Modifiers::NONE)], Some(Region::Photos));
        let mut t = 0.0;
        for i in 1..=frames {
            t = f64::from(i) * dt;
            frame(&mut s, t, vec![Event::PointerMoved(a - Vec2::new(0.0, speed * t as f32))], Some(Region::Photos));
        }
        frame(&mut s, t + dt, vec![press(a, false, Modifiers::NONE)], Some(Region::Photos));
        (s, t + dt)
    }

    /// The scroll the glide gives frame by frame (points; up the screen is negative) until it ends.
    fn glide_steps(s: &mut Scroller, from: f64, dt: f64) -> Vec<f32> {
        let mut steps = Vec::new();
        let mut t = from;
        while s.scrolling() && steps.len() < 2000 {
            t += dt;
            let (e, _) = frame(s, t, vec![], None);
            steps.push(wheel_y(&e));
        }
        steps
    }

    #[test]
    fn a_flick_glides_as_far_as_android_would_and_holds_its_speed_before_it_brakes() {
        // 2400 points a second, at 120 Hz
        let (mut s, t) = swipe_up(2400.0, 10, 1.0 / 120.0);
        assert!(s.scrolling(), "it glides on");
        let steps = glide_steps(&mut s, t, 1.0 / 120.0);
        let total: f32 = steps.iter().sum();
        let want = crate::modern_fling::Glide::new(Vec2::new(0.0, -2400.0)).map_or(0.0, |g| g.distance());
        assert!((total.abs() - want).abs() < want * 0.03, "{total} against {want}");
        assert!(steps.iter().all(|y| *y <= 0.0), "the same way all along");
        let n = steps.len();
        let sum = |r: std::ops::Range<usize>| -> f32 { steps.get(r).map_or(0.0, |s| s.iter().map(|y| y.abs()).sum()) };
        let (first, middle, last) = (sum(0..n / 5), sum(2 * n / 5..3 * n / 5), sum(4 * n / 5..n));
        assert!(first > middle && middle > 3.0 * last, "it slows down and brakes: {first} {middle} {last}");
        assert!(!s.busy(), "and it ends");
    }

    #[test]
    fn a_finger_that_rested_before_lifting_leaves_the_list_still() {
        let (mut s, t) = swipe_up(2400.0, 6, 1.0 / 60.0);
        assert!(s.scrolling());
        let mut s2 = Scroller::default();
        let a = Pos2::new(100.0, 900.0);
        frame(&mut s2, 0.0, vec![press(a, true, Modifiers::NONE)], Some(Region::Photos));
        for i in 1..=6 {
            frame(&mut s2, f64::from(i) / 60.0, vec![Event::PointerMoved(a - Vec2::new(0.0, 40.0 * i as f32))], Some(Region::Photos));
        }
        // frames go by with no movement, then it lifts
        for i in 7..12 {
            frame(&mut s2, f64::from(i) / 60.0, vec![], Some(Region::Photos));
        }
        let (e, _) = frame(&mut s2, 12.0 / 60.0, vec![press(a, false, Modifiers::NONE)], Some(Region::Photos));
        assert!(!s2.scrolling(), "it rested 100 ms: no glide");
        let (e2, _) = frame(&mut s2, 13.0 / 60.0, vec![], Some(Region::Photos));
        assert!(e.iter().chain(&e2).any(|e| matches!(e, Event::MouseWheel { phase: TouchPhase::End, .. })), "the scroll ends");
        assert!(!pressed(&e) && !pressed(&e2), "and nothing is tapped");
        let _ = (&mut s, t);
    }

    #[test]
    fn frames_without_a_move_do_not_slow_the_measured_flick() {
        // the same 1800 points a second: a move in every frame, and in every other frame
        let glide = |every: u32| {
            let mut s = Scroller::default();
            let a = Pos2::new(100.0, 900.0);
            frame(&mut s, 0.0, vec![press(a, true, Modifiers::NONE)], Some(Region::Photos));
            let mut last = 0.0;
            for i in 1..=12u32 {
                let t = f64::from(i) / 120.0;
                if i % every == 0 {
                    frame(&mut s, t, vec![Event::PointerMoved(a - Vec2::new(0.0, 1800.0 * t as f32))], Some(Region::Photos));
                    last = t;
                } else {
                    frame(&mut s, t, vec![], Some(Region::Photos));
                }
            }
            // lifts in the frame after the last move
            frame(&mut s, last + 1.0 / 120.0, vec![press(a, false, Modifiers::NONE)], Some(Region::Photos));
            let steps = glide_steps(&mut s, last + 1.0 / 120.0, 1.0 / 120.0);
            steps.iter().sum::<f32>().abs()
        };
        let (every, other) = (glide(1), glide(2));
        assert!(every > 300.0 && (every - other).abs() < every * 0.08, "{every} against {other}");
    }

    /// A finger lands on a glide in the middle of it: that very frame stops the scroll.
    #[test]
    fn a_finger_that_lands_on_a_glide_stops_it_in_that_frame() {
        let (mut s, t) = swipe_up(2400.0, 10, 1.0 / 120.0);
        // a few frames of glide
        let mut t = t;
        let mut moving = 0.0;
        for _ in 0..12 {
            t += 1.0 / 120.0;
            moving += wheel_y(&frame(&mut s, t, vec![], None).0);
        }
        assert!(moving < -50.0 && s.scrolling(), "it is gliding ({moving})");
        let a = Pos2::new(60.0, 500.0);
        t += 1.0 / 120.0;
        let (e, o) = frame(&mut s, t, vec![press(a, true, Modifiers::NONE)], Some(Region::Photos));
        assert_eq!(wheel_y(&e), 0.0, "no step of the glide in the frame the finger lands in: {e:?}");
        assert!(matches!(e.first(), Some(Event::MouseWheel { phase: TouchPhase::End, .. })), "the stop comes first: {e:?}");
        assert!(!s.scrolling() && !o.busy, "nothing goes on");
        // and none of it comes back, however the finger rests
        let mut later = 0.0;
        for _ in 0..20 {
            t += 1.0 / 120.0;
            let (e, o) = frame(&mut s, t, vec![], Some(Region::Photos));
            later += wheel_y(&e);
            assert!(!pressed(&e) && o.long_press.is_none());
        }
        assert_eq!(later, 0.0);
        // lifting it, quickly or after a rest, is not a tap
        t += 1.0 / 120.0;
        let (e, _) = frame(&mut s, t, vec![press(a, false, Modifiers::NONE), Event::PointerGone], Some(Region::Photos));
        assert!(!pressed(&e));
        let (e, _) = frame(&mut s, t + 0.01, vec![], Some(Region::Photos));
        assert!(!e.iter().any(|e| matches!(e, Event::PointerButton { .. })), "{e:?}");
    }

    /// A quick flick as egui-winit gives it: the moves of the last frame still inside the slop, and
    /// the lift in that frame, its touch well past it (the release itself is where the pointer
    /// last moved to). A swipe that glides on, not a tap.
    #[test]
    fn a_flick_whose_lift_is_past_the_slop_scrolls_and_glides_instead_of_tapping() {
        let mut s = Scroller::default();
        let a = Pos2::new(100.0, 600.0);
        let at = |d: f32| a - Vec2::new(0.0, d);
        frame(&mut s, 0.0, vec![touch(1, TouchPhase::Start, a), press(a, true, Modifiers::NONE)], Some(Region::Photos));
        let (e, _) = frame(
            &mut s,
            1.0 / 120.0,
            vec![
                touch(1, TouchPhase::Move, at(3.0)),
                Event::PointerMoved(at(3.0)),
                touch(1, TouchPhase::Move, at(6.0)),
                Event::PointerMoved(at(6.0)),
            ],
            Some(Region::Photos),
        );
        assert!(!pressed(&e) && wheel_y(&e) == 0.0, "inside the slop: nothing yet");
        let (e, o) = frame(
            &mut s,
            2.0 / 120.0,
            vec![touch(1, TouchPhase::End, at(30.0)), press(at(6.0), false, Modifiers::NONE), Event::PointerGone],
            Some(Region::Photos),
        );
        assert!(!pressed(&e), "no tap: {e:?}");
        let first = e.iter().find_map(|e| if let Event::MouseWheel { phase: TouchPhase::Move, delta, .. } = e { Some(delta.y) } else { None });
        assert_eq!(first, Some(-(30.0 - SLOP)), "it scrolls as far as the lift went, less the slop: {e:?}");
        assert!(o.busy && s.scrolling(), "and glides on");
        let (e, _) = frame(&mut s, 3.0 / 120.0, vec![], Some(Region::Photos));
        assert!(!e.iter().any(|e| matches!(e, Event::PointerButton { .. })), "no release comes later either: {e:?}");
        assert!(wheel_y(&e) < 0.0, "the glide goes the flick's way");
        // a tap whose lift stays inside the slop still taps
        let mut s = Scroller::default();
        frame(&mut s, 0.0, vec![touch(2, TouchPhase::Start, a), press(a, true, Modifiers::NONE)], Some(Region::Photos));
        let (e, _) = frame(
            &mut s,
            0.05,
            vec![touch(2, TouchPhase::End, at(SLOP - 1.0)), press(a, false, Modifiers::NONE), Event::PointerGone],
            Some(Region::Photos),
        );
        assert!(pressed(&e), "a tap");
    }

    /// Frames that each take longer than the time a finger must rest to stop a glide (a busy
    /// phone): a lift in the frame after the last move still glides; one after a frame with no
    /// move is a finger that rested.
    #[test]
    fn slow_frames_do_not_stop_a_flick_from_gliding() {
        let dt = 0.05;
        let (s, _) = swipe_up(2400.0, 6, dt);
        assert!(s.scrolling(), "lifted in the frame after the last move: it glides");
        let mut s = Scroller::default();
        let a = Pos2::new(100.0, 900.0);
        frame(&mut s, 0.0, vec![press(a, true, Modifiers::NONE)], Some(Region::Photos));
        for i in 1..=6 {
            frame(&mut s, f64::from(i) * dt, vec![Event::PointerMoved(a - Vec2::new(0.0, 100.0 * i as f32))], Some(Region::Photos));
        }
        frame(&mut s, 7.0 * dt, vec![], Some(Region::Photos));
        frame(&mut s, 8.0 * dt, vec![press(a, false, Modifiers::NONE)], Some(Region::Photos));
        assert!(!s.scrolling(), "a frame went by without a move: it rested, no glide");
    }

    #[test]
    fn a_tap_is_a_press_then_a_release_and_sideways_goes_to_the_widget() {
        let mut s = Scroller::default();
        let a = Pos2::new(50.0, 50.0);
        frame(&mut s, 0.0, vec![press(a, true, Modifiers::NONE)], Some(Region::Free));
        let (e, _) = frame(&mut s, 0.05, vec![press(a, false, Modifiers::NONE)], Some(Region::Free));
        assert!(pressed(&e));
        let (e, _) = frame(&mut s, 0.07, vec![], Some(Region::Free));
        assert!(e.iter().any(|e| matches!(e, Event::PointerButton { pressed: false, .. })), "released next frame");
        // sideways on a slider: the press goes through where it started
        frame(&mut s, 1.0, vec![press(a, true, Modifiers::NONE)], Some(Region::Free));
        let (e, _) = frame(&mut s, 1.02, vec![Event::PointerMoved(a + Vec2::new(30.0, 2.0))], Some(Region::Free));
        assert!(matches!(e.first(), Some(Event::PointerButton { pos, pressed: true, .. }) if *pos == a), "{e:?}");
        assert_eq!(wheel_y(&e), 0.0);
    }

    #[test]
    fn a_hold_on_photos_is_a_long_press_and_elsewhere_a_press() {
        let mut s = Scroller::default();
        let a = Pos2::new(10.0, 10.0);
        frame(&mut s, 0.0, vec![press(a, true, Modifiers::NONE)], Some(Region::Photos));
        let (_, o) = frame(&mut s, LONG_PRESS_PHOTOS - 0.05, vec![], Some(Region::Photos));
        assert!(o.long_press.is_none(), "not yet: photos wait {LONG_PRESS_PHOTOS} s");
        let (e, o) = frame(&mut s, LONG_PRESS_PHOTOS + 0.01, vec![], Some(Region::Photos));
        assert_eq!(o.long_press, Some(a));
        assert!(!pressed(&e), "a long press on photos selects; nothing is pressed");
        let (e, _) = frame(&mut s, 1.0, vec![Event::PointerMoved(a + Vec2::new(40.0, 0.0))], Some(Region::Photos));
        assert!(pressed(&e), "moving after it drags the selection");
        let mut s = Scroller::default();
        frame(&mut s, 0.0, vec![press(a, true, Modifiers::NONE)], Some(Region::Strip));
        let (e, o) = frame(&mut s, LONG_PRESS + 0.01, vec![], Some(Region::Strip));
        assert!(o.long_press.is_none() && pressed(&e), "a hold elsewhere is a press and hold");
    }

    #[test]
    fn a_quick_tap_keeps_the_pointer_until_its_release() {
        // Android: the press in one frame; the release and the finger's lifting in the next
        let mut s = Scroller::default();
        let a = Pos2::new(80.0, 40.0);
        frame(&mut s, 0.0, vec![press(a, true, Modifiers::NONE)], Some(Region::Free));
        let (e, o) = frame(&mut s, 0.01, vec![press(a, false, Modifiers::NONE), Event::PointerGone], Some(Region::Free));
        assert!(pressed(&e) && o.busy, "the press now, the release later");
        assert!(!e.iter().any(|e| matches!(e, Event::PointerGone)), "the pointer stays for the release");
        let (e, _) = frame(&mut s, 0.02, vec![], Some(Region::Free));
        let release = e.iter().position(|e| matches!(e, Event::PointerButton { pressed: false, .. }));
        let gone = e.iter().position(|e| matches!(e, Event::PointerGone));
        assert!(matches!((release, gone), (Some(r), Some(g)) if r < g), "the release, then the lifting: {e:?}");
    }

    fn touch(id: u64, phase: TouchPhase, pos: Pos2) -> Event {
        Event::Touch { device_id: egui::TouchDeviceId(0), id: TouchId(id), phase, pos, force: None }
    }

    fn pointer_events(events: &[Event]) -> usize {
        events.iter().filter(|e| matches!(e, Event::PointerButton { .. } | Event::PointerMoved(_) | Event::MouseWheel { .. })).count()
    }

    #[test]
    fn a_second_finger_makes_a_pinch_that_neither_scrolls_taps_nor_selects() {
        let mut s = Scroller::default();
        let a = Pos2::new(100.0, 300.0);
        let b = Pos2::new(180.0, 300.0);
        frame(&mut s, 0.0, vec![touch(1, TouchPhase::Start, a), press(a, true, Modifiers::NONE)], Some(Region::Photos));
        let (e, _) = frame(&mut s, 0.02, vec![touch(2, TouchPhase::Start, b)], Some(Region::Photos));
        assert!(e.iter().any(|e| matches!(e, Event::Touch { .. })), "egui still sees the touches (its multi-touch reads the pinch)");
        // the fingers move well past the slop, one and then both
        let mut seen = Vec::new();
        for i in 1..=8 {
            let d = 12.0 * i as f32;
            let (e, _) = frame(
                &mut s,
                0.02 + f64::from(i) / 60.0,
                vec![
                    touch(1, TouchPhase::Move, a - Vec2::new(d, 0.0)),
                    Event::PointerMoved(a - Vec2::new(d, 0.0)),
                    touch(2, TouchPhase::Move, b + Vec2::new(d, 0.0)),
                ],
                Some(Region::Photos),
            );
            seen.extend(e);
        }
        assert_eq!(pointer_events(&seen), 0, "no press, scroll or move reaches egui: {seen:?}");
        // held past a long press: still nothing is selected
        let (e, o) = frame(&mut s, 3.0, vec![], Some(Region::Photos));
        assert!(o.long_press.is_none() && pointer_events(&e) == 0 && !o.busy);
        // the lifts: no tap, no fling
        let (e, o) = frame(
            &mut s,
            3.02,
            vec![touch(2, TouchPhase::End, b), touch(1, TouchPhase::End, a), press(a, false, Modifiers::NONE), Event::PointerGone],
            Some(Region::Photos),
        );
        assert_eq!(pointer_events(&e), 0, "{e:?}");
        assert!(!s.scrolling() && !o.busy);
        // and the next single touch is a fresh gesture again
        frame(&mut s, 4.0, vec![touch(3, TouchPhase::Start, a), press(a, true, Modifiers::NONE)], Some(Region::Photos));
        let (_, o) = frame(&mut s, 4.0 + LONG_PRESS_PHOTOS + 0.2, vec![], Some(Region::Photos));
        assert_eq!(o.long_press, Some(a));
    }

    #[test]
    fn a_pinch_that_lands_on_a_scrolling_grid_stops_the_scroll() {
        let mut s = Scroller::default();
        let a = Pos2::new(100.0, 400.0);
        frame(&mut s, 0.0, vec![touch(1, TouchPhase::Start, a), press(a, true, Modifiers::NONE)], Some(Region::Photos));
        for i in 1..=4 {
            frame(&mut s, f64::from(i) / 60.0, vec![Event::PointerMoved(a - Vec2::new(0.0, 40.0 * i as f32))], Some(Region::Photos));
        }
        assert!(s.scrolling());
        let (e, _) = frame(&mut s, 0.1, vec![touch(2, TouchPhase::Start, Pos2::new(200.0, 300.0))], Some(Region::Photos));
        assert!(e.iter().any(|e| matches!(e, Event::MouseWheel { phase: TouchPhase::End, .. })), "the scroll ends: {e:?}");
        let (e, _) = frame(&mut s, 0.12, vec![Event::PointerMoved(a - Vec2::new(0.0, 300.0))], Some(Region::Photos));
        assert_eq!(wheel_y(&e), 0.0, "and no more of it");
    }

    /// Flings the list by a finger and lets go: the glide goes on (`s` is gliding after).
    fn start_glide(s: &mut Scroller, region: Region) -> f64 {
        let a = Pos2::new(100.0, 600.0);
        frame(s, 0.0, vec![press(a, true, Modifiers::NONE)], Some(region));
        for i in 1..=6 {
            frame(s, f64::from(i) / 60.0, vec![Event::PointerMoved(a - Vec2::new(0.0, 40.0 * i as f32))], Some(region));
        }
        frame(s, 7.0 / 60.0, vec![press(a, false, Modifiers::NONE)], Some(region));
        assert!(s.scrolling(), "gliding");
        7.0 / 60.0
    }

    #[test]
    fn a_finger_that_catches_a_glide_only_stops_it() {
        let a = Pos2::new(60.0, 300.0);
        // held long enough to be a long press: it is not, and nothing is pressed
        let mut s = Scroller::default();
        let t = start_glide(&mut s, Region::Photos);
        let (e, _) = frame(&mut s, t + 0.05, vec![press(a, true, Modifiers::NONE)], Some(Region::Photos));
        assert!(e.iter().any(|e| matches!(e, Event::MouseWheel { phase: TouchPhase::End, .. })), "the glide stops");
        assert!(!pressed(&e) && !s.scrolling());
        let (e, o) = frame(&mut s, t + 3.0, vec![], Some(Region::Photos));
        assert!(o.long_press.is_none() && !pressed(&e) && !o.busy, "no long press, however long it rests");
        let (e, _) = frame(&mut s, t + 3.1, vec![press(a, false, Modifiers::NONE), Event::PointerGone], Some(Region::Photos));
        assert!(!pressed(&e), "and lifting it is no tap: {e:?}");
        let (e, _) = frame(&mut s, t + 3.2, vec![], Some(Region::Photos));
        assert!(!e.iter().any(|e| matches!(e, Event::PointerButton { .. })), "not even the release of one: {e:?}");
        // a tap on a catch that came and went is a tap again for the next touch
        frame(&mut s, t + 4.0, vec![press(a, true, Modifiers::NONE)], Some(Region::Photos));
        let (e, _) = frame(&mut s, t + 4.05, vec![press(a, false, Modifiers::NONE)], Some(Region::Photos));
        assert!(pressed(&e), "the next quick touch taps");
        // a quick tap that catches: no tap either
        let mut s = Scroller::default();
        let t = start_glide(&mut s, Region::Photos);
        frame(&mut s, t + 0.02, vec![press(a, true, Modifiers::NONE)], Some(Region::Photos));
        let (e, _) = frame(&mut s, t + 0.06, vec![press(a, false, Modifiers::NONE)], Some(Region::Photos));
        assert!(!pressed(&e), "a quick touch on a glide opens nothing");
    }

    #[test]
    fn a_finger_that_catches_a_glide_and_swipes_scrolls_on() {
        let mut s = Scroller::default();
        let t = start_glide(&mut s, Region::Photos);
        let a = Pos2::new(60.0, 300.0);
        frame(&mut s, t + 0.02, vec![press(a, true, Modifiers::NONE)], Some(Region::Photos));
        // sideways in a region that would hand a sideways move to a widget: still a scroll
        let (e, _) = frame(&mut s, t + 0.04, vec![Event::PointerMoved(a + Vec2::new(40.0, 5.0))], Some(Region::Free));
        assert!(!pressed(&e) && e.iter().any(|e| matches!(e, Event::MouseWheel { phase: TouchPhase::Move, .. })), "{e:?}");
        assert!(s.scrolling());
    }

    #[test]
    fn a_long_press_on_photos_waits_longer_than_a_press_and_hold_elsewhere() {
        assert!(hold_secs(Region::Photos) > hold_secs(Region::Strip), "longer than a press and hold, so a resting finger does not pick photos");
        assert_eq!(hold_secs(Region::Photos), LONG_PRESS_PHOTOS);
        assert_eq!(hold_secs(Region::Strip), LONG_PRESS);
        let a = Pos2::new(10.0, 10.0);
        let mut s = Scroller::default();
        frame(&mut s, 0.0, vec![press(a, true, Modifiers::NONE)], Some(Region::Strip));
        let (e, _) = frame(&mut s, LONG_PRESS + 0.01, vec![], Some(Region::Strip));
        assert!(pressed(&e), "a strip still holds after {LONG_PRESS} s");
        // a finger that moves past the slop before the long press is a scroll, not a selection
        let mut s = Scroller::default();
        frame(&mut s, 0.0, vec![press(a, true, Modifiers::NONE)], Some(Region::Photos));
        frame(&mut s, 0.3, vec![Event::PointerMoved(a + Vec2::new(0.0, 12.0))], Some(Region::Photos));
        let (_, o) = frame(&mut s, 1.0, vec![], Some(Region::Photos));
        assert!(o.long_press.is_none() && s.scrolling());
    }

    /// A touch the system cancels (egui-winit: the touch's cancel and `PointerGone`, no release)
    /// leaves nothing behind, whatever it was doing: no tap, hold or long press comes of it later,
    /// a scroll stops without gliding, and the next touch starts afresh.
    #[test]
    fn a_cancelled_touch_leaves_nothing_behind() {
        let a = Pos2::new(100.0, 400.0);
        let cancel = |p: Pos2| vec![touch(1, TouchPhase::Cancel, p), Event::PointerGone];
        let down = |p: Pos2| vec![touch(1, TouchPhase::Start, p), Event::PointerMoved(p), press(p, true, Modifiers::NONE)];
        // held back (still a tap or a hold), then scrolling, then passed through to a widget
        for moves in [vec![], vec![Event::PointerMoved(a - Vec2::new(0.0, 40.0))], vec![Event::PointerMoved(a + Vec2::new(30.0, 0.0))]] {
            for region in [Region::Photos, Region::Free] {
                let mut s = Scroller::default();
                frame(&mut s, 0.0, down(a), Some(region));
                frame(&mut s, 0.02, moves.clone(), Some(region));
                let was_scrolling = s.scrolling();
                let (e, o) = frame(&mut s, 0.04, cancel(a), Some(region));
                assert!(!pressed(&e), "{region:?} {moves:?}: {e:?}");
                assert!(!e.iter().any(|e| matches!(e, Event::PointerButton { pressed: false, .. })), "egui-winit's events, no release made up here");
                if was_scrolling {
                    assert!(e.iter().any(|e| matches!(e, Event::MouseWheel { phase: TouchPhase::End, .. })), "the scroll ends: {e:?}");
                }
                assert!(e.contains(&Event::PointerGone), "the pointer goes: {e:?}");
                assert_eq!(s.state, State::Idle, "{region:?} {moves:?}");
                assert!(s.finger.is_none() && s.touches.is_empty() && !s.busy(), "{s:?}");
                // long after: no hold, no long press, no glide
                let (e, o2) = frame(&mut s, 2.0, vec![], Some(region));
                assert!(e.is_empty() && o.long_press.is_none() && o2.long_press.is_none(), "{e:?}");
                // the next touch is a tap of its own, where it lands
                let b = Pos2::new(200.0, 600.0);
                frame(&mut s, 2.1, down(b), Some(region));
                let (e, _) =
                    frame(&mut s, 2.15, vec![touch(1, TouchPhase::End, b), press(b, false, Modifiers::NONE), Event::PointerGone], Some(region));
                assert!(e.iter().any(|e| matches!(e, Event::PointerButton { pressed: true, pos, .. } if *pos == b)), "{e:?}");
            }
        }
    }

    #[test]
    fn hostile_input_never_panics() {
        let mut s = Scroller::default();
        let weird = [f32::NAN, f32::INFINITY, -f32::INFINITY, 1e30, -1e30, 0.0];
        let mut t = 0.0;
        for x in weird {
            for y in weird {
                let p = Pos2::new(x, y);
                for e in [press(p, true, Modifiers::NONE), Event::PointerMoved(p), press(p, false, Modifiers::NONE), Event::PointerGone] {
                    t += 0.01;
                    frame(&mut s, t, vec![e], Some(Region::Photos));
                }
            }
        }
        // time running backwards, or no time at all
        frame(&mut s, -5.0, vec![], None);
        let mut raw = RawInput::default();
        s.process(&mut raw, |_| None, true);
    }
}
