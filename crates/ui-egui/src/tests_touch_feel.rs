//! Headless tests of how touch feels on a phone's screen: the Modern layout at a Samsung S23's
//! size and density, with input as egui-winit makes it of Android's touches (several touch moves
//! in one frame, the lift in the same frame as the last move, the pointer following the first
//! finger down).

use std::time::Duration;

use egui::{Event, Pos2, TouchPhase, vec2};
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::module::ModuleId;
use crate::state::Zoom;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);
/// A Samsung S23's screen (pixels) and density.
const SCREEN_PX: [f32; 2] = [1080.0, 2340.0];
const PPP: f32 = 2.8125;

fn exec(h: &mut Headless, command: &str, params: Value) -> Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    h.settle(SETTLE);
    r
}

fn rect(h: &Headless, id: &str) -> Option<egui::Rect> {
    h.app.widgets.iter().rev().find(|(w, _)| w == id).map(|(_, r)| *r)
}

/// The demo library's grid in the Modern layout on the phone's screen.
fn library() -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [SCREEN_PX[0] / PPP, SCREEN_PX[1] / PPP], PPP);
    assert_eq!(exec(&mut h, "view.modernLayout", json!({"on": true}))["ok"], true);
    // the phone build's Modern layout
    h.app.ui.modern.phone = true;
    exec(&mut h, "view.squareGrid", json!({}));
    h
}

fn touch(id: u64, phase: TouchPhase, pos: Pos2) -> Event {
    Event::Touch { device_id: egui::TouchDeviceId(0), id: egui::TouchId(id), phase, pos, force: None }
}

fn press(pos: Pos2, pressed: bool) -> Event {
    Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }
}

/// How wide the photo is drawn (points).
fn shown_w(h: &Headless) -> f32 {
    h.app.image_rect.expect("the photo is drawn").width()
}

/// The events egui-winit makes of a phone's touches: every touch as itself, and the first finger
/// down also as the pointer (pressed where it lands, moved with it, released where it last moved
/// to, then gone). A finger that lands while another is the pointer moves no pointer, but once the
/// pointer's finger has lifted, the next finger to move or lift does (with no press).
#[derive(Default)]
struct Winit {
    pointer: Option<u64>,
    at: Option<Pos2>,
}

impl Winit {
    fn touch(&mut self, h: &mut Headless, id: u64, phase: TouchPhase, pos: Pos2) {
        h.events.push(touch(id, phase, pos));
        if self.pointer.is_some_and(|p| p != id) {
            return;
        }
        match phase {
            TouchPhase::Start => {
                self.pointer = Some(id);
                self.at = Some(pos);
                h.events.extend([Event::PointerMoved(pos), press(pos, true)]);
            }
            TouchPhase::Move => {
                self.at = Some(pos);
                h.events.push(Event::PointerMoved(pos));
            }
            TouchPhase::End => {
                self.pointer = None;
                if let Some(at) = self.at.take() {
                    h.events.push(press(at, false));
                }
                h.events.push(Event::PointerGone);
            }
            TouchPhase::Cancel => {
                self.pointer = None;
                self.at = None;
                h.events.push(Event::PointerGone);
            }
        }
    }
}

/// The grid is where the finger is in the frame the finger moves in: with several touch moves a
/// frame, the frame that takes them draws the grid scrolled by all of them (once past the slop),
/// not by part of them, and not a frame later.
#[test]
fn the_grid_moves_with_the_finger_in_the_frame_the_finger_moves() {
    let mut h = library();
    let mut w = Winit::default();
    let grid = rect(&h, "grid:scroll").expect("the grid");
    let start = grid.center() + vec2(0.0, grid.height() * 0.25);
    w.touch(&mut h, 1, TouchPhase::Start, start);
    h.step();
    let mut seen = Vec::new();
    let mut finger = 0.0f32;
    for f in 1..=12 {
        // three touch moves a frame, 4 points each
        for _ in 0..3 {
            finger += 4.0;
            w.touch(&mut h, 1, TouchPhase::Move, start - vec2(0.0, finger));
        }
        let before = h.app.grid_scroll.unwrap_or(0.0);
        h.step();
        let after = h.app.grid_scroll.unwrap_or(0.0);
        seen.push((f, finger, after - before));
    }
    // the first frame past the slop takes what lies beyond it; every frame after, the finger's 12 points
    for (f, finger, moved) in &seen {
        let want = if *finger - 12.0 >= crate::modern_input::SLOP { 12.0 } else { (*finger - crate::modern_input::SLOP).max(0.0) };
        assert!((moved - want).abs() < 0.01, "frame {f}: the grid moved {moved} for the finger's {want}: {seen:?}");
    }
    w.touch(&mut h, 1, TouchPhase::End, start - vec2(0.0, finger));
    h.settle(SETTLE);
    assert_eq!(h.app.ui.module, ModuleId::Library);
}

/// A quick flick up the grid, as a phone sends it (egui-winit's events for Android's): the finger
/// lands; two moves a frame, still inside the slop when the last of them comes; and the lift in
/// that same frame, whose own touch is well past the slop (the finger was speeding up: Android
/// sends the lift's sample at once, the moves a frame at a time). egui-winit releases the button
/// where the pointer last moved to: only the lift's touch tells how far the finger went.
#[test]
fn a_quick_flick_of_the_grid_scrolls_and_glides_on_and_opens_nothing() {
    let mut h = library();
    let selected = h.app.session.selection.ids.clone();
    let grid = rect(&h, "grid:scroll").expect("the grid");
    let start = grid.center();
    let top = h.app.grid_scroll.unwrap_or(0.0);
    h.events.extend([touch(1, TouchPhase::Start, start), Event::PointerMoved(start), press(start, true)]);
    h.step();
    let moves = |h: &mut Headless, ds: &[f32]| {
        for d in ds {
            let p = start - vec2(0.0, *d);
            h.events.extend([touch(1, TouchPhase::Move, p), Event::PointerMoved(p)]);
        }
    };
    moves(&mut h, &[2.0, 4.0]);
    h.step();
    moves(&mut h, &[5.5, 7.0]);
    let up = start - vec2(0.0, 26.0);
    h.events.extend([touch(1, TouchPhase::End, up), press(start - vec2(0.0, 7.0), false), Event::PointerGone]);
    h.step();
    let lifted = h.app.grid_scroll.unwrap_or(0.0);
    for _ in 0..30 {
        h.step();
    }
    let glided = h.app.grid_scroll.unwrap_or(0.0);
    h.settle(SETTLE);
    assert_eq!(h.app.ui.module, ModuleId::Library, "a flick opens no photo");
    assert_eq!(h.app.session.selection.ids, selected, "and picks none");
    assert!(lifted > top, "the flick scrolled the grid ({top} → {lifted})");
    assert!(glided > lifted + 10.0, "and it glides on after the lift ({lifted} → {glided})");
}

/// Settings laid over the grid takes the finger's drag: the grid behind it doesn't move (the
/// grid's scroll-ahead takes a scroll over its rectangle only when nothing covers it there).
#[test]
fn a_drag_on_settings_over_the_grid_leaves_the_grid_alone() {
    let mut h = library();
    let mut w = Winit::default();
    let grid = rect(&h, "grid:scroll").expect("the grid");
    h.app.ui.dialog = Some(crate::state::Dialog::Settings { tab: "general".into() });
    h.settle(SETTLE);
    let top = h.app.grid_scroll.unwrap_or(0.0);
    let start = grid.center() + vec2(0.0, grid.height() * 0.25);
    w.touch(&mut h, 1, TouchPhase::Start, start);
    h.step();
    let mut finger = 0.0f32;
    for _ in 0..12 {
        for _ in 0..3 {
            finger += 4.0;
            w.touch(&mut h, 1, TouchPhase::Move, start - vec2(0.0, finger));
        }
        h.step();
    }
    w.touch(&mut h, 1, TouchPhase::End, start - vec2(0.0, finger));
    h.settle(SETTLE);
    assert_eq!(h.app.grid_scroll.unwrap_or(0.0), top, "the grid behind Settings moved");
    assert!(matches!(h.app.ui.dialog, Some(crate::state::Dialog::Settings { .. })), "Settings is still open");
}
