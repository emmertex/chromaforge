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

/// The phone's photo viewer on the demo library's first photo.
fn viewer() -> Headless {
    let mut h = library();
    let id = h.app.session.visible_cloned()[0].0;
    exec(&mut h, "library.select", json!({"ids": [id]}));
    exec(&mut h, "module.develop", json!({}));
    exec(&mut h, "view.detail", json!({}));
    h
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

/// Where the photo on screen is drawn: the x (points) its picture's middle is painted at, read from
/// the painted meshes of the photo's own textures (what the screen shows, not where the layout
/// meant it to go), with the texture it was read from.
fn painted_photo_x(h: &Headless) -> Option<(egui::TextureId, f32)> {
    let id = h.app.session.active()?;
    let r = &h.app.renderer;
    let ids: Vec<egui::TextureId> = [r.textures.get(&crate::render::Slot::Main), r.textures.get(&crate::render::Slot::Preview), r.thumb(id)]
        .into_iter()
        .flatten()
        .filter(|t| t.photo == id)
        .map(crate::render::Tex::id)
        .collect();
    let canvas = h.app.canvas_rect?;
    h.view.painted_shapes().iter().find_map(|s| {
        let egui::epaint::Shape::Mesh(m) = s else {
            return None;
        };
        if !ids.contains(&m.texture_id) || m.vertices.len() < 2 {
            return None;
        }
        // (the biggest quad of it on the pane: the photo, not a thumbnail elsewhere)
        let (lo, hi) = m
            .vertices
            .iter()
            .fold((m.vertices[0], m.vertices[0]), |(lo, hi), v| (if v.pos.x < lo.pos.x { *v } else { lo }, if v.pos.x > hi.pos.x { *v } else { hi }));
        if hi.pos.x - lo.pos.x < canvas.width() * 0.3 || (hi.uv.x - lo.uv.x).abs() < 1e-6 {
            return None;
        }
        let x = lo.pos.x + (0.5 - lo.uv.x) * (hi.pos.x - lo.pos.x) / (hi.uv.x - lo.uv.x);
        Some((m.texture_id, x))
    })
}

/// The viewer's swipe keeps the photo under the finger: each frame the photo has moved as far as
/// the finger (once the finger has gone past the slop that tells a swipe from a tap), measured on
/// what is painted, with the phone's batched touch moves.
#[test]
fn the_viewer_swipe_keeps_the_photo_under_the_finger() {
    let mut h = viewer();
    h.settle(SETTLE);
    let canvas = h.app.canvas_rect.expect("the photo's pane");
    let start = canvas.center() + vec2(100.0, 0.0);
    let (tex0, x0) = painted_photo_x(&h).expect("the photo is painted");
    h.events.extend([touch(1, TouchPhase::Start, start), Event::PointerMoved(start), press(start, true)]);
    h.step();
    let mut seen = Vec::new();
    // 150 points left over 10 frames, three touch moves a frame
    for f in 1..=10 {
        let mut to = start;
        for k in 1..=3 {
            to = start - vec2(150.0 * (3 * (f - 1) + k) as f32 / 30.0, 0.0);
            h.events.extend([touch(1, TouchPhase::Move, to), Event::PointerMoved(to)]);
        }
        h.step();
        let (tex, x) = painted_photo_x(&h).expect("the photo is painted");
        if tex == tex0 {
            seen.push((start.x - to.x, x0 - x));
        }
    }
    assert!(seen.len() >= 5, "the same picture is drawn along: {seen:?}");
    for (finger, photo) in seen.iter().filter(|(f, _)| *f >= 2.0 * crate::modern_input::SLOP) {
        assert!((finger - photo).abs() < 1.0, "the photo moved {photo} points for a finger that moved {finger}: {seen:?}");
    }
    let last = *seen.last().unwrap();
    h.events.extend([touch(1, TouchPhase::End, start - vec2(last.0, 0.0)), press(start - vec2(last.0, 0.0), false), Event::PointerGone]);
    h.settle(SETTLE);
}

/// Lifting the fingers of a pinch leaves the zoom where the pinch left it: zooming in or out,
/// whichever finger lifts first, the other moving on a little before it lifts too (as a hand does),
/// with egui-winit's pointer following the first finger down (and the next one once it lifts).
#[test]
fn lifting_the_fingers_of_a_pinch_leaves_the_zoom_where_it_was() {
    for (first_up, from, to) in [(2u64, 30.0, 120.0), (1, 30.0, 120.0), (2, 120.0, 40.0), (1, 120.0, 40.0)] {
        let mut h = viewer();
        if from > to {
            // zoomed in first, so a pinch in has somewhere to go
            h.app.ui.zoom = Zoom::Percent(200.0);
            h.settle(SETTLE);
        }
        let mut w = Winit::default();
        let mid = h.app.canvas_rect.expect("the photo's pane").center();
        let at = |d: f32| (mid - vec2(d / 2.0, 0.0), mid + vec2(d / 2.0, 0.0));
        let (a, b) = at(from);
        w.touch(&mut h, 1, TouchPhase::Start, a);
        h.step();
        w.touch(&mut h, 2, TouchPhase::Start, b);
        h.step();
        // two touch moves a frame
        let (mut pa, mut pb) = (a, b);
        for i in 1..=16 {
            (pa, pb) = at(from + (to - from) * i as f32 / 16.0);
            w.touch(&mut h, 1, TouchPhase::Move, pa);
            w.touch(&mut h, 2, TouchPhase::Move, pb);
            if i % 2 == 0 {
                h.step();
            }
        }
        h.step();
        let pinched = (h.app.ui.zoom, shown_w(&h));
        assert_ne!(pinched.0, Zoom::Fit, "the pinch zoomed");
        let (up, stay) = if first_up == 1 { ((1, pa), (2, pb)) } else { ((2, pb), (1, pa)) };
        // the first finger lifts in the same frame as a last move of both
        w.touch(&mut h, stay.0, TouchPhase::Move, stay.1 + vec2(1.0, 0.5));
        w.touch(&mut h, up.0, TouchPhase::Move, up.1 + vec2(2.0, 1.0));
        w.touch(&mut h, up.0, TouchPhase::End, up.1 + vec2(2.0, 1.0));
        h.step();
        let one = (h.app.ui.zoom, shown_w(&h));
        let mut p = stay.1 + vec2(1.0, 0.5);
        for _ in 0..6 {
            p += vec2(6.0, 3.0);
            w.touch(&mut h, stay.0, TouchPhase::Move, p);
            h.step();
        }
        w.touch(&mut h, stay.0, TouchPhase::End, p);
        h.step();
        h.settle(SETTLE);
        let after = (h.app.ui.zoom, shown_w(&h));
        let what = format!("finger {first_up} first, {from} → {to}: pinched {pinched:?}, one up {one:?}, both up {after:?}");
        assert_eq!(one.0, pinched.0, "{what}");
        assert_eq!(after.0, pinched.0, "{what}");
        assert!((after.1 - pinched.1).abs() < 0.5, "the photo is drawn at the same size: {what}");
        assert_eq!(h.app.ui.module, ModuleId::Develop);
    }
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

/// Android's Back as the app gets it (the predictive-back callback, which the host turns into the
/// Back key).
fn android_back(h: &mut Headless) {
    for pressed in [true, false] {
        h.events.push(Event::Key { key: egui::Key::BrowserBack, physical_key: None, pressed, repeat: false, modifiers: Default::default() });
    }
}

/// What the next touch does after a Back swipe, in the [`back_swipe_then`] test below.
#[derive(Clone, Copy, Debug)]
enum Next {
    /// Swipes up the grid (a scroll).
    Scroll,
    /// Rests a few frames and lifts without moving (a tap).
    Tap,
}

/// The viewer, a Back swipe from the screen's right edge as gesture navigation makes it (the
/// finger's touch reaches the app first: it lands near the edge and moves left a few points; then
/// the system takes it for its Back gesture and cancels it, with no lift; Back comes when the
/// system's gesture ends), then the grid, and a finger back on it `gap` frames after Back. Returns
/// whether a photo opened while the finger was down, and the module and grid scroll after it lifted.
fn back_swipe_then(next: Next, gap: usize) -> (Vec<String>, ModuleId, f32, f32) {
    let mut h = viewer();
    h.settle(SETTLE);
    let mut w = Winit::default();
    let canvas = h.app.canvas_rect.expect("the photo's pane");
    let edge = egui::pos2(h.size.x - 3.0, canvas.center().y);
    w.touch(&mut h, 1, TouchPhase::Start, edge);
    h.step();
    let mut at = edge;
    for _ in 0..3 {
        at -= vec2(2.0, 0.0);
        w.touch(&mut h, 1, TouchPhase::Move, at);
        h.step();
    }
    w.touch(&mut h, 1, TouchPhase::Cancel, at);
    for _ in 0..4 {
        h.step();
    }
    android_back(&mut h);
    h.step();
    for _ in 0..gap {
        h.step();
    }
    assert_eq!(h.app.ui.module, ModuleId::Library, "Back closed the viewer");
    let grid = rect(&h, "grid:scroll").expect("the grid");
    let top = h.app.grid_scroll.unwrap_or(0.0);
    let mut problems = Vec::new();
    let mut check = |h: &Headless, what: &str| {
        if h.app.ui.module != ModuleId::Library {
            problems.push(format!("a photo opened {what}"));
        }
    };
    let start = grid.center() + vec2(-grid.width() * 0.25, grid.height() * 0.2);
    w.touch(&mut h, 2, TouchPhase::Start, start);
    h.step();
    check(&h, "in the frame the finger landed");
    let mut p = start;
    match next {
        Next::Scroll => {
            for f in 0..10 {
                for _ in 0..2 {
                    p -= vec2(0.0, 4.0);
                    w.touch(&mut h, 2, TouchPhase::Move, p);
                }
                h.step();
                check(&h, &format!("{} frames into the swipe", f + 1));
            }
        }
        Next::Tap => {
            for f in 0..3 {
                h.step();
                check(&h, &format!("{} frames into the touch", f + 1));
            }
        }
    }
    w.touch(&mut h, 2, TouchPhase::End, p);
    h.step();
    h.settle(SETTLE);
    let after = h.app.grid_scroll.unwrap_or(0.0);
    (problems, h.app.ui.module, top, after)
}

/// After a Back swipe closed the viewer, a finger put back on the grid at once does what it does
/// on the grid: nothing opens while it is down, a swipe scrolls and opens nothing, and a tap opens
/// the photo it tapped and no other.
#[test]
fn a_touch_on_the_grid_right_after_a_back_swipe_opens_nothing_while_down() {
    for gap in [0usize, 1, 6, 20] {
        let (problems, module, top, after) = back_swipe_then(Next::Scroll, gap);
        assert!(problems.is_empty(), "swipe {gap} frames after Back: {problems:?}");
        assert_eq!(module, ModuleId::Library, "swipe {gap} frames after Back: a swipe opens nothing");
        assert!(after > top + 20.0, "swipe {gap} frames after Back: the swipe scrolled the grid ({top} → {after})");
        let (problems, module, ..) = back_swipe_then(Next::Tap, gap);
        assert!(problems.is_empty(), "tap {gap} frames after Back: {problems:?}");
        assert_eq!(module, ModuleId::Develop, "tap {gap} frames after Back: a tap opens the photo");
    }
}

/// A swipe of the viewer's photo that the system takes away (cancelled, with no lift) leaves the
/// photo where it was: it springs back instead of moving on to the next one, and the next tap on
/// the photo is a tap of its own (nothing pressed is left over).
#[test]
fn a_cancelled_swipe_in_the_viewer_stays_on_the_photo() {
    let mut h = viewer();
    h.settle(SETTLE);
    let photo = h.app.session.active();
    let mut w = Winit::default();
    let canvas = h.app.canvas_rect.expect("the photo's pane");
    let start = canvas.center() + vec2(100.0, 0.0);
    w.touch(&mut h, 1, TouchPhase::Start, start);
    h.step();
    let mut p = start;
    // fast to the left, far enough to move on to the next photo had it lifted
    for _ in 0..6 {
        p -= vec2(30.0, 0.0);
        w.touch(&mut h, 1, TouchPhase::Move, p);
        h.step();
    }
    w.touch(&mut h, 1, TouchPhase::Cancel, p);
    h.step();
    h.settle(SETTLE);
    assert_eq!(h.app.session.active(), photo, "the cancelled swipe moved to another photo");
    assert_eq!(h.app.ui.module, ModuleId::Develop);
    assert!(!h.view.ctx.input(|i| i.pointer.any_down()), "egui is left with the button down");
}

/// A scroll of the grid that the system takes away (the notification shade pulled over it) stops
/// where it is (no glide) and opens nothing; the next touch scrolls on.
#[test]
fn a_cancelled_scroll_of_the_grid_stops_and_opens_nothing() {
    let mut h = library();
    let mut w = Winit::default();
    let grid = rect(&h, "grid:scroll").expect("the grid");
    let start = grid.center() + vec2(0.0, grid.height() * 0.25);
    w.touch(&mut h, 1, TouchPhase::Start, start);
    h.step();
    let mut p = start;
    for _ in 0..8 {
        p -= vec2(0.0, 20.0);
        w.touch(&mut h, 1, TouchPhase::Move, p);
        h.step();
    }
    w.touch(&mut h, 1, TouchPhase::Cancel, p);
    h.step();
    let stopped = h.app.grid_scroll.unwrap_or(0.0);
    assert!(stopped > 20.0, "it scrolled first ({stopped})");
    h.settle(SETTLE);
    assert_eq!(h.app.grid_scroll.unwrap_or(0.0), stopped, "no glide after a cancel");
    assert_eq!(h.app.ui.module, ModuleId::Library);
    // the next touch: a swipe scrolls on, and opens nothing
    w.touch(&mut h, 2, TouchPhase::Start, start);
    h.step();
    assert_eq!(h.app.ui.module, ModuleId::Library, "the next touch's landing opened a photo");
    let mut p = start;
    for _ in 0..6 {
        p -= vec2(0.0, 10.0);
        w.touch(&mut h, 2, TouchPhase::Move, p);
        h.step();
        assert_eq!(h.app.ui.module, ModuleId::Library);
    }
    w.touch(&mut h, 2, TouchPhase::End, p);
    h.settle(SETTLE);
    assert_eq!(h.app.ui.module, ModuleId::Library);
    assert!(h.app.grid_scroll.unwrap_or(0.0) > stopped + 20.0, "the next swipe scrolled on");
}

/// A phone has no zoom memory: a photo zoomed into, Back to the grid, another photo opened: it opens at Fit.
#[test]
fn a_photo_opens_at_fit_after_one_was_zoomed_into() {
    let mut h = viewer();
    h.app.ui.zoom = Zoom::Percent(250.0);
    h.app.ui.pan = (0.2, 0.8);
    h.step();
    android_back(&mut h);
    h.settle(SETTLE);
    assert_eq!(h.app.ui.module, ModuleId::Library, "Back left the viewer");
    let b = h.app.session.visible_cloned()[1].0;
    exec(&mut h, "library.select", json!({"ids": [b]}));
    exec(&mut h, "module.develop", json!({}));
    exec(&mut h, "view.detail", json!({}));
    h.settle(SETTLE);
    assert_eq!(h.app.ui.zoom, Zoom::Fit);
    assert_eq!(h.app.ui.pan, (0.5, 0.5));
}

/// A computer keeps Lock Zoom Position: the zoom and pan go with the photo opened (`track_with` off the phone).
#[test]
fn a_computer_keeps_the_zoom_for_the_next_photo() {
    let mut app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    app.ui.view = crate::state::ViewMode::PhotoGrid;
    crate::view_state::track_with(&mut app, false);
    app.ui.zoom = Zoom::Percent(250.0);
    app.ui.pan = (0.2, 0.8);
    app.ui.view = crate::state::ViewMode::Detail;
    crate::view_state::track_with(&mut app, false);
    assert_eq!((app.ui.zoom, app.ui.pan), (Zoom::Percent(250.0), (0.2, 0.8)));
}
