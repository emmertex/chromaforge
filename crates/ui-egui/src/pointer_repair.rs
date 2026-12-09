//! Restores mouse-button releases that egui-winit drops.
//!
//! egui-winit forwards a button event only while it knows where the pointer is, and it forgets
//! that when the cursor leaves the window (`CursorLeft` → `PointerGone`). A release that comes
//! after the cursor left, with no move in between, is dropped. Ending a slider drag just past the
//! window's edge is enough. egui then believes the button is still down: the slider stays
//! captured, follows the cursor when it comes back, and takes every later press, so clicks on the
//! photo stop working.
//!
//! [`PointerRepair::repair`] runs over each frame's raw events before egui sees them and puts the
//! release back:
//! - **Back inside:** a pointer that left during a press and comes back inside the window without
//!   having moved outside was released out there (while the button is held the window keeps
//!   receiving moves outside it), so it is released where it left.
//! - **Press while down:** a press of a button egui still believes is down gets its missing
//!   release first.
//!
//! A press an agent or a script made (synthetic input) is never finished as a click by the user's
//! input: a release that isn't the agent's own, made up here or the window's, ends it with the
//! detour [`TouchCancel`] uses, so egui reads no click. Only the agent's events count as its own,
//! not the window's events that share their frame. What
//! only the user may do (allowing a plug-in's permission) refuses a click made in a synthetic
//! frame; without this an agent's press on Allow would become the user's click at their next
//! press or release.
//!
//! A touch the system takes away is different: Android cancels it (`ACTION_CANCEL`, e.g. when
//! gesture navigation recognises its Back swipe from a screen edge, or the notification shade is
//! pulled), and egui-winit turns that into `Touch { phase: Cancel }` and `PointerGone`, with no
//! release. That is not a pointer leaving the window: [`PointerRepair::repair`] forgets the press
//! (a release made up at the next touch would be a click there: it would land on whatever is under
//! the edge then, such as a photo in the grid Back went to, and open it), and [`TouchCancel`],
//! run on the events egui is about to get, ends it at once with a release that is no click.

/// The pointer buttons egui knows (`egui::PointerButton` as an index).
const BUTTONS: usize = egui::NUM_POINTER_BUTTONS;

/// What [`PointerRepair::repair`] remembers between frames.
#[derive(Debug, Default)]
pub struct PointerRepair {
    /// Buttons down as far as egui knows (pressed, no release seen).
    down: [bool; BUTTONS],
    /// Of those, the ones an agent or a script pressed.
    synthetic_down: [bool; BUTTONS],
    /// Where the pointer was last seen.
    last: Option<egui::Pos2>,
    /// Where the pointer left the window while a button was down (`PointerGone`).
    left_at: Option<egui::Pos2>,
    /// The window's area in points (the last one the integration announced).
    screen: Option<egui::Rect>,
}

fn index(b: egui::PointerButton) -> usize {
    match b {
        egui::PointerButton::Primary => 0,
        egui::PointerButton::Secondary => 1,
        egui::PointerButton::Middle => 2,
        egui::PointerButton::Extra1 => 3,
        egui::PointerButton::Extra2 => 4,
    }
}

fn button(i: usize) -> Option<egui::PointerButton> {
    [
        egui::PointerButton::Primary,
        egui::PointerButton::Secondary,
        egui::PointerButton::Middle,
        egui::PointerButton::Extra1,
        egui::PointerButton::Extra2,
    ]
    .get(i)
    .copied()
}

impl PointerRepair {
    /// Puts back the releases egui-winit dropped in `raw` (see the module docs). The last
    /// `synthetic` events of `raw` are an agent's or a script's, the rest the window's.
    pub fn repair(&mut self, raw: &mut egui::RawInput, synthetic: usize) {
        if let Some(r) = raw.screen_rect {
            self.screen = Some(r);
        }
        if !raw.events.iter().any(|e| matches!(e, egui::Event::PointerMoved(_) | egui::Event::PointerButton { .. } | egui::Event::PointerGone)) {
            return;
        }
        let modifiers = egui::Modifiers::NONE;
        let mut out = Vec::with_capacity(raw.events.len() + 1);
        let first_synthetic = raw.events.len().saturating_sub(synthetic);
        for (n, e) in std::mem::take(&mut raw.events).into_iter().enumerate() {
            let synthetic = n >= first_synthetic;
            match e {
                egui::Event::PointerMoved(p) => {
                    if let Some(at) = self.left_at.take() {
                        let inside = self.screen.is_none_or(|r| r.contains(p));
                        if inside {
                            // back without a move outside: the button went up out there
                            self.release_all(at, modifiers, synthetic, &mut out);
                        }
                    }
                    self.last = Some(p);
                    out.push(e);
                }
                egui::Event::PointerGone => {
                    if self.down.iter().any(|d| *d) {
                        self.left_at = self.last;
                    }
                    out.push(e);
                }
                egui::Event::PointerButton { pos, button: b, pressed, modifiers: m } => {
                    let i = index(b);
                    let was_down = self.down.get(i).copied().unwrap_or(false);
                    // the user's input ends an agent's press: no click
                    let unclick = was_down && !synthetic && self.synthetic_down.get(i).copied().unwrap_or(false);
                    if pressed {
                        if was_down {
                            if unclick {
                                detour(pos, &mut out);
                            }
                            out.push(egui::Event::PointerButton { pos, button: b, pressed: false, modifiers: m });
                        }
                        self.left_at = None;
                    } else if unclick {
                        detour(pos, &mut out);
                    }
                    if let Some(d) = self.down.get_mut(i) {
                        *d = pressed;
                    }
                    if let Some(d) = self.synthetic_down.get_mut(i) {
                        *d = pressed && synthetic;
                    }
                    self.last = Some(pos);
                    out.push(e);
                }
                // the system took the touch away (see the module docs): its press ends there, by
                // `TouchCancel`'s release, not later where the next touch comes
                e @ egui::Event::Touch { phase: egui::TouchPhase::Cancel, .. } => {
                    self.down = [false; BUTTONS];
                    self.synthetic_down = [false; BUTTONS];
                    self.left_at = None;
                    out.push(e);
                }
                other => out.push(other),
            }
        }
        raw.events = out;
    }

    fn release_all(&mut self, at: egui::Pos2, modifiers: egui::Modifiers, synthetic: bool, out: &mut Vec<egui::Event>) {
        let unclick = !synthetic && self.down.iter().zip(&self.synthetic_down).any(|(d, s)| *d && *s);
        self.synthetic_down = [false; BUTTONS];
        if unclick {
            detour(at, out);
        } else {
            out.push(egui::Event::PointerMoved(at));
        }
        for (i, d) in self.down.iter_mut().enumerate() {
            if std::mem::take(d)
                && let Some(b) = button(i)
            {
                out.push(egui::Event::PointerButton { pos: at, button: b, pressed: false, modifiers });
            }
        }
    }
}

/// Moves the pointer far off and back to `at`, so the release that follows is no click (see
/// [`TouchCancel`]).
fn detour(at: egui::Pos2, out: &mut Vec<egui::Event>) {
    out.push(egui::Event::PointerMoved(at + egui::vec2(DETOUR, DETOUR)));
    out.push(egui::Event::PointerMoved(at));
}

/// Ends a press whose touch the system cancelled (see the module docs), on the events egui is
/// about to get (after the Modern layout's touch scroller, which holds presses back: only a press
/// egui got needs ending).
///
/// egui 0.36 has no release that is not a click: a release is a click unless the pointer moved
/// more than `max_click_dist` from the press, or the press was held longer than
/// `max_click_duration`. So the release follows a move far off and back again, in the same frame:
/// egui reads it as a press that moved too far to be a click, while every widget sees the pointer
/// where it was (egui takes a frame's last position; a drag ends where it was, without a jump).
#[derive(Debug, Default)]
pub struct TouchCancel {
    /// The primary button is down as far as egui knows.
    down: bool,
    /// Where egui last saw the pointer.
    last: Option<egui::Pos2>,
}

/// How far off the release's detour goes (points): beyond any click distance.
const DETOUR: f32 = 10_000.0;

impl TouchCancel {
    /// Puts the release of a cancelled touch's press into `raw` (see the type's docs).
    pub fn end(&mut self, raw: &mut egui::RawInput) {
        if !raw.events.iter().any(|e| matches!(e, egui::Event::PointerMoved(_) | egui::Event::PointerButton { .. } | egui::Event::Touch { .. })) {
            return;
        }
        let mut out = Vec::with_capacity(raw.events.len());
        for e in std::mem::take(&mut raw.events) {
            match &e {
                egui::Event::PointerMoved(p) if p.is_finite() => self.last = Some(*p),
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, .. } => {
                    self.down = *pressed;
                    if pos.is_finite() {
                        self.last = Some(*pos);
                    }
                }
                egui::Event::Touch { phase: egui::TouchPhase::Cancel, pos, .. } if self.down => {
                    self.down = false;
                    let at = self.last.filter(|p| p.is_finite()).unwrap_or(*pos);
                    detour(at, &mut out);
                    out.push(egui::Event::PointerButton {
                        pos: at,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: egui::Modifiers::NONE,
                    });
                }
                _ => {}
            }
            out.push(e);
        }
        raw.events = out;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, PointerButton, Pos2, Rect, pos2};

    fn press(p: Pos2, pressed: bool) -> Event {
        Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }
    }

    fn frame(r: &mut PointerRepair, events: Vec<Event>) -> Vec<Event> {
        let mut raw = egui::RawInput { screen_rect: Some(Rect::from_min_max(pos2(0.0, 0.0), pos2(800.0, 600.0))), events, ..Default::default() };
        r.repair(&mut raw, 0);
        raw.events
    }

    fn releases(events: &[Event]) -> usize {
        events.iter().filter(|e| matches!(e, Event::PointerButton { pressed: false, .. })).count()
    }

    /// The case egui-winit gets wrong: a drag that ends just past the window's edge.
    #[test]
    fn a_release_lost_outside_the_window_is_restored_when_the_pointer_comes_back() {
        let mut r = PointerRepair::default();
        frame(&mut r, vec![Event::PointerMoved(pos2(700.0, 590.0)), press(pos2(700.0, 590.0), true)]);
        frame(&mut r, vec![Event::PointerMoved(pos2(720.0, 599.0)), Event::PointerGone]);
        // (the release happened outside and was dropped) … the cursor comes back over the photo
        let back = frame(&mut r, vec![Event::PointerMoved(pos2(300.0, 300.0))]);
        assert_eq!(releases(&back), 1, "released: {back:?}");
        assert!(
            matches!(back.get(1), Some(Event::PointerButton { pos, pressed: false, .. }) if *pos == pos2(720.0, 599.0)),
            "where it left, before the move inside: {back:?}"
        );
        // a click on the photo now is a click
        let click = frame(&mut r, vec![press(pos2(300.0, 300.0), true), press(pos2(300.0, 300.0), false)]);
        assert_eq!(click.len(), 2, "{click:?}");
    }

    /// A drag that leaves the window and comes back while the button is held keeps going.
    #[test]
    fn a_drag_held_outside_the_window_is_not_ended() {
        let mut r = PointerRepair::default();
        frame(&mut r, vec![Event::PointerMoved(pos2(700.0, 590.0)), press(pos2(700.0, 590.0), true)]);
        frame(&mut r, vec![Event::PointerGone]);
        // the window keeps getting moves outside it while the button is held (mouse capture)
        let outside = frame(&mut r, vec![Event::PointerMoved(pos2(760.0, 640.0)), Event::PointerMoved(pos2(500.0, 580.0))]);
        assert_eq!(releases(&outside), 0, "{outside:?}");
        let up = frame(&mut r, vec![press(pos2(500.0, 580.0), false)]);
        assert_eq!(releases(&up), 1);
    }

    fn cancel(p: Pos2) -> Event {
        Event::Touch { device_id: egui::TouchDeviceId(0), id: egui::TouchId(1), phase: egui::TouchPhase::Cancel, pos: p, force: None }
    }

    /// A touch the system cancelled is no pointer that left the window: the next touch gets no
    /// made-up release (it would be a click where that touch lands).
    #[test]
    fn a_cancelled_touch_is_not_released_at_the_next_touch() {
        let mut r = PointerRepair::default();
        frame(&mut r, vec![Event::PointerMoved(pos2(795.0, 300.0)), press(pos2(795.0, 300.0), true)]);
        frame(&mut r, vec![Event::PointerMoved(pos2(790.0, 300.0))]);
        frame(&mut r, vec![cancel(pos2(790.0, 300.0)), Event::PointerGone]);
        let next = frame(&mut r, vec![Event::PointerMoved(pos2(200.0, 400.0)), press(pos2(200.0, 400.0), true)]);
        assert_eq!(releases(&next), 0, "{next:?}");
    }

    /// egui's view of a release after the detour [`TouchCancel`] makes: no click, and the pointer
    /// where it was.
    #[test]
    fn a_cancelled_touch_is_released_where_it_was_without_a_click() {
        let ctx = egui::Context::default();
        let mut tc = TouchCancel::default();
        let at = pos2(300.0, 300.0);
        let mut run = |events: Vec<Event>| {
            let mut raw = egui::RawInput { screen_rect: Some(Rect::from_min_max(pos2(0.0, 0.0), pos2(800.0, 600.0))), events, ..Default::default() };
            tc.end(&mut raw);
            let mut seen = (false, false, None, false);
            let mut out = ctx.run_ui(raw, |ui| {
                seen = ui.input(|i| (i.pointer.primary_down(), i.pointer.any_click(), i.pointer.interact_pos(), i.pointer.primary_released()));
            });
            out.textures_delta.clear();
            seen
        };
        run(vec![Event::PointerMoved(at), press(at, true)]);
        run(vec![Event::PointerMoved(at + egui::vec2(-2.0, 0.0))]);
        let (down, click, pos, released) = run(vec![cancel(at), Event::PointerGone]);
        assert!(!down && released, "released");
        assert!(!click, "no click");
        assert_eq!(pos, Some(at + egui::vec2(-2.0, 0.0)), "where the pointer last was");
        // nothing pressed: a cancel changes nothing
        let (down, click, ..) = run(vec![cancel(at), Event::PointerGone]);
        assert!(!down && !click);
    }

    /// An agent's press (synthetic input) is never finished as a click by the user's input:
    /// not by a release made up at the user's next press, nor by a real release, nor by a release
    /// put back when the pointer returns. Only the agent's own release, or the user's own press
    /// and release, make a click.
    #[test]
    fn an_agents_press_is_not_finished_as_a_click_by_the_users_input() {
        let at = pos2(300.0, 300.0);
        // one run of frames through the repair and egui (each with how many of its last events are
        // the agent's): whether each frame made a click
        let clicks = |frames: Vec<(usize, Vec<Event>)>| -> Vec<bool> {
            let ctx = egui::Context::default();
            let mut r = PointerRepair::default();
            frames
                .into_iter()
                .map(|(agents, events)| {
                    let mut raw =
                        egui::RawInput { screen_rect: Some(Rect::from_min_max(pos2(0.0, 0.0), pos2(800.0, 600.0))), events, ..Default::default() };
                    r.repair(&mut raw, agents);
                    let mut click = false;
                    let mut out = ctx.run_ui(raw, |ui| click = ui.input(|i| i.pointer.any_click()));
                    out.textures_delta.clear();
                    click
                })
                .collect()
        };
        let agent_press = (2, vec![Event::PointerMoved(at), press(at, true)]);
        let user_press = (0, vec![Event::PointerMoved(at), press(at, true)]);
        let user_release = (0, vec![press(at, false)]);
        assert_eq!(clicks(vec![agent_press.clone(), user_press.clone()]), [false, false], "the release made up at the user's press");
        assert_eq!(clicks(vec![agent_press.clone(), user_release.clone()]), [false, false], "a real release");
        assert_eq!(
            clicks(vec![agent_press.clone(), (1, vec![press(at, false), Event::PointerMoved(at)])]),
            [false, false],
            "a real release in a frame that also carries the agent's move"
        );
        assert_eq!(
            clicks(vec![agent_press.clone(), (0, vec![Event::PointerGone]), (0, vec![Event::PointerMoved(at)])]),
            [false, false, false],
            "the release put back as the pointer comes back"
        );
        // the agent's own click is a click (what only the user may do refuses it elsewhere), and so is the user's
        assert_eq!(clicks(vec![agent_press.clone(), (1, vec![press(at, false)])]), [false, true]);
        assert_eq!(clicks(vec![user_press.clone(), user_release.clone()]), [false, true]);
        // the user's press in a frame that also carries an agent's move is the user's
        let shared = (1, vec![Event::PointerMoved(at), press(at, true), Event::PointerMoved(at)]);
        assert_eq!(clicks(vec![shared, user_release.clone()]), [false, true], "the user's click, sharing a frame with the agent");
        // after the agent's press is ended, the user's own click at the same spot is one
        assert_eq!(clicks(vec![agent_press, user_press, user_release]), [false, false, true]);
    }

    /// Whatever went missing, a new press first ends the stale one.
    #[test]
    fn a_press_while_egui_thinks_the_button_is_down_is_preceded_by_a_release() {
        let mut r = PointerRepair::default();
        frame(&mut r, vec![press(pos2(10.0, 10.0), true)]);
        let again = frame(&mut r, vec![press(pos2(50.0, 50.0), true)]);
        assert_eq!(again.len(), 2);
        assert!(matches!(again.first(), Some(Event::PointerButton { pressed: false, .. })));
        // an ordinary click passes through untouched
        let mut r = PointerRepair::default();
        let click = frame(&mut r, vec![Event::PointerMoved(pos2(5.0, 5.0)), press(pos2(5.0, 5.0), true), press(pos2(5.0, 5.0), false)]);
        assert_eq!(click.len(), 3);
        // leaving and coming back with no button down changes nothing
        frame(&mut r, vec![Event::PointerGone]);
        assert_eq!(frame(&mut r, vec![Event::PointerMoved(pos2(9.0, 9.0))]).len(), 1);
    }
}
