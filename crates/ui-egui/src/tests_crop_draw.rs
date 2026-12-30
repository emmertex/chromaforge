//! The Crop tool's Alt + drag, which draws a new crop. Everything runs with both settings of "When dragging a crop, move".

use std::time::Duration;

use egui::{Modifiers, PointerButton, Pos2, Rect, Vec2, pos2, vec2};
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::state::RightPanel;
use crate::{LccApp, Services};

pub(crate) const T: Duration = Duration::from_secs(60);
pub(crate) const MODES: [&str; 2] = ["photo", "box"];
const CTRL: Modifiers = Modifiers { ctrl: true, command: true, ..Modifiers::NONE };
/// What AltGr reports on Windows.
const ALT_GR: Modifiers = Modifiers { alt: true, ctrl: true, command: true, ..Modifiers::NONE };

pub(crate) type Setup = Vec<(&'static str, Value)>;

pub(crate) fn exec(h: &mut Headless, command: &str, params: Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
}

/// The Crop tool open on a demo photo (3:2 or close), `setup` run.
pub(crate) fn open(moves: &str, setup: &[(&str, Value)]) -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.app.ui.tool_overlay = crate::state::ToolOverlay::Always;
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    exec(&mut h, "view.cropDragMoves", json!({"to": moves}));
    exec(&mut h, "panel.crop", json!({}));
    for (c, p) in setup {
        exec(&mut h, c, p.clone());
    }
    h.settle(T);
    h
}

pub(crate) fn free() -> (&'static str, Value) {
    ("crop.aspect", json!({"aspect": "free"}))
}

pub(crate) fn ratio(r: &str) -> (&'static str, Value) {
    ("crop.aspect", json!({"aspect": r}))
}

pub(crate) fn set(rect: [f64; 4]) -> (&'static str, Value) {
    ("crop.set", json!({"rect": rect}))
}

pub(crate) fn settings(h: &Headless) -> lcc_develop::Crop {
    let id = h.app.session.active().expect("a photo");
    h.app.session.develop_of(id).expect("the photo").crop
}

pub(crate) fn size(h: &Headless) -> (f64, f64) {
    let id = h.app.session.active().expect("a photo");
    let p = h.app.session.catalog.photo(id).expect("the photo");
    let d = h.app.session.develop_of(id).expect("the photo");
    let (w, ht) = (f64::from(p.width), f64::from(p.height));
    if d.orientation.swaps_axes() { (ht, w) } else { (w, ht) }
}

/// The crop's width over its height, in pixels.
pub(crate) fn shape(h: &Headless) -> f64 {
    let (w, ht) = size(h);
    let r = settings(h).geometry.rect;
    r.width() * w / (r.height() * ht)
}

pub(crate) fn boxed(h: &Headless) -> Rect {
    Rect::from_points(&[0, 1, 2, 3].map(|i| {
        let id = format!("cropHandle:{i}");
        h.app.widgets.iter().find(|(w, _)| *w == id).map(|(_, r)| r.center()).expect("the crop box's handles")
    }))
}

pub(crate) fn photo(h: &Headless) -> Rect {
    h.app.image_rect.expect("the photo on screen")
}

pub(crate) fn middle(h: &Headless) -> Pos2 {
    h.app.canvas_rect.expect("the canvas").center()
}

pub(crate) fn same(a: Rect, b: Rect, within: f32) -> bool {
    a.min.distance(b.min) < within && a.max.distance(b.max) < within
}

pub(crate) fn held(h: &mut Headless, m: Modifiers) {
    h.events.push(egui::Event::ModifiersChanged(m));
}

pub(crate) fn point(h: &mut Headless, at: Pos2) {
    h.events.push(egui::Event::PointerMoved(at));
    h.step();
}

pub(crate) fn button(h: &mut Headless, at: Pos2, pressed: bool) {
    h.events.push(egui::Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Default::default() });
    h.step();
}

pub(crate) fn press(h: &mut Headless, at: Pos2) {
    point(h, at);
    button(h, at, true);
}

pub(crate) fn move_to(h: &mut Headless, from: Pos2, to: Pos2) {
    for k in 1..=4 {
        point(h, from + (to - from) * (k as f32 / 4.0));
    }
}

pub(crate) fn release(h: &mut Headless, at: Pos2) {
    button(h, at, false);
    h.settle(T);
    assert!(h.app.gesture.is_none() && h.app.session.interaction.is_none(), "the drag is over");
    assert_eq!(h.app.ui.right, RightPanel::Crop);
}

/// A drag from `from` by `by` with `m` held all along.
pub(crate) fn drag(h: &mut Headless, m: Modifiers, from: Pos2, by: Vec2) {
    held(h, m);
    press(h, from);
    move_to(h, from, from + by);
    release(h, from + by);
    held(h, Modifiers::NONE);
    h.step();
}

/// Alt + drag from `from` by `by`. Returns the box as drawn just before the release; the photo must not have moved.
#[track_caller]
fn draw(h: &mut Headless, from: Pos2, by: Vec2, what: &str) -> Rect {
    held(h, Modifiers::ALT);
    press(h, from);
    // (the press ends a glide, so the photo is still from here)
    let still = photo(h);
    for k in 1..=4 {
        point(h, from + by * (k as f32 / 4.0));
        assert!(same(photo(h), still, 0.05), "{what}: the photo moved during the drag {still:?} → {:?}", photo(h));
    }
    h.step();
    let drawn = boxed(h);
    release(h, from + by);
    held(h, Modifiers::NONE);
    h.step();
    drawn
}

const WAYS: [Vec2; 4] = [vec2(150.0, 90.0), vec2(-150.0, 90.0), vec2(150.0, -90.0), vec2(-150.0, -90.0)];

#[test]
fn with_the_lock_open_the_box_spans_from_the_press_to_the_pointer_in_every_direction() {
    let setups: Vec<(&str, Setup)> = vec![
        ("untouched", vec![free()]),
        ("cropped", vec![free(), set([0.3, 0.3, 0.7, 0.7])]),
        ("straightened", vec![free(), ("crop.straighten", json!({"angle": 8.0}))]),
        ("straightened the other way", vec![free(), set([0.3, 0.3, 0.7, 0.7]), ("crop.straighten", json!({"angle": -20.0}))]),
        ("rotated 90", vec![("photo.rotateLeft", json!({})), free()]),
        ("flipped", vec![("photo.flipHorizontal", json!({})), ("photo.flipVertical", json!({})), free()]),
        ("extend", vec![free(), set([0.3, 0.3, 0.7, 0.7]), ("crop.extend", json!({"on": true}))]),
        ("zoomed", vec![free(), ("view.navigate", json!({"zoom": {"percent": 50.0}}))]),
    ];
    for mode in MODES {
        for (name, setup) in &setups {
            for by in WAYS {
                let what = format!("{mode}, {name}, {by:?}");
                let mut h = open(mode, setup);
                let from = middle(&h) - by * 0.5;
                let drawn = draw(&mut h, from, by, &what);
                let want = Rect::from_two_pos(from, from + by);
                assert!(same(drawn, want, 1.5), "{what}: drawn {drawn:?}, wanted {want:?}");
                assert!(settings(&h).aspect.is_none(), "{what}: the lock stays open");
                if mode == "box" {
                    assert!(same(boxed(&h), drawn, 0.5), "{what}: the box jumped on release {drawn:?} → {:?}", boxed(&h));
                }
            }
        }
    }
}

#[test]
fn a_locked_ratio_is_kept_and_stood_up_or_laid_flat_by_the_drag() {
    for mode in MODES {
        let mut original = 0.0;
        for (name, setup, want) in [
            ("untouched", vec![], None),
            ("1:1", vec![ratio("1x1")], Some(1.0)),
            ("16:9", vec![ratio("16x9")], Some(16.0 / 9.0)),
            ("3:2", vec![ratio("3x2")], Some(1.5)),
        ] {
            for (by, upright) in [(vec2(160.0, 60.0), false), (vec2(-60.0, -160.0), true), (vec2(-160.0, 60.0), false)] {
                let what = format!("{mode}, {name}, {by:?}");
                let mut h = open(mode, &setup);
                let (w, ht) = size(&h);
                original = w / ht;
                let from = middle(&h) - by * 0.5;
                draw(&mut h, from, by, &what);
                let long: f64 = want.unwrap_or(original).max(1.0 / want.unwrap_or(original));
                let expect = if upright { 1.0 / long } else { long };
                assert!((shape(&h) - expect).abs() < 0.01, "{what}: shape {} wanted {expect}", shape(&h));
                let (x, y) = settings(&h).aspect.expect("the lock stays closed");
                assert!(x == y || (x < y) == upright, "{what}: the stored lock {x}:{y} is turned with the box");
            }
        }
        assert!(original > 1.0);
    }
}

#[test]
fn the_box_turns_only_past_the_delay_and_back_only_past_it_again() {
    let at = |degrees: f32| vec2(degrees.to_radians().cos(), degrees.to_radians().sin()) * 140.0;
    for mode in MODES {
        for start in [false, true] {
            let mut h = open(mode, &[ratio("3x2")]);
            let from = middle(&h) - vec2(50.0, 50.0);
            held(&mut h, Modifiers::ALT);
            press(&mut h, from);
            let steps: [(f32, bool); 7] = if start {
                [(60.0, true), (40.0, true), (37.0, true), (30.0, false), (50.0, false), (53.0, false), (58.0, true)]
            } else {
                [(30.0, false), (50.0, false), (53.0, false), (58.0, true), (40.0, true), (37.0, true), (32.0, false)]
            };
            for (degrees, upright) in steps {
                point(&mut h, from + at(degrees));
                assert_eq!(shape(&h) < 1.0, upright, "{mode}, at {degrees}°: shape {}", shape(&h));
                let (x, y) = settings(&h).aspect.expect("locked");
                assert_eq!(x < y, upright, "{mode}, at {degrees}°: stored {x}:{y}");
            }
            release(&mut h, from + at(steps[6].0));
        }
    }
}

#[test]
fn a_drawn_box_stays_inside_what_the_crop_may_reach() {
    let lens: Setup = vec![
        ("develop.set", json!({"control": "geometry.vertical", "value": 30})),
        ("develop.merge", json!({"settings": {"geometry": {"constrain_crop": true}}})),
    ];
    let straight: Setup = vec![("crop.straighten", json!({"angle": 15.0}))];
    let extend: Setup = vec![("crop.extend", json!({"on": true}))];
    for mode in MODES {
        for (name, setup) in [("plain", vec![]), ("straightened", straight.clone()), ("lens constraint", lens.clone()), ("extend", extend.clone())] {
            for lock in [free(), ratio("3x2")] {
                for by in [vec2(900.0, 600.0), vec2(-900.0, -600.0), vec2(900.0, -20.0), vec2(-20.0, 600.0)] {
                    let mut all = setup.clone();
                    all.push(lock.clone());
                    let what = format!("{mode}, {name}, {by:?}, {}", lock.1);
                    let mut h = open(mode, &all);
                    let from = middle(&h);
                    // (the pointer leaves the photo, and for the long ways the window too)
                    draw(&mut h, from, by, &what);
                    let d = settings(&h);
                    let (w, ht) = size(&h);
                    let g = d.geometry;
                    assert!(g != lcc_geom::CropGeometry { angle: g.angle, ..Default::default() }, "{what}: something was drawn");
                    if name == "extend" {
                        assert_eq!(g, g.bounded_extended(w, ht), "{what}");
                    } else {
                        assert!(g.is_within_image(w, ht), "{what}: {g:?}");
                    }
                }
            }
        }
    }
}

#[test]
fn alt_counts_when_the_drag_starts() {
    for mode in MODES {
        let setup = [free(), set([0.25, 0.25, 0.75, 0.75])];
        let by = vec2(70.0, 45.0);
        // let go of Alt right after the press, or half way: still drawing
        for after in [0, 2] {
            let mut h = open(mode, &setup);
            let from = middle(&h) - by * 0.5;
            held(&mut h, Modifiers::ALT);
            press(&mut h, from);
            for k in 0..after {
                point(&mut h, from + by * (k as f32 / 4.0));
            }
            held(&mut h, Modifiers::NONE);
            move_to(&mut h, from, from + by);
            h.step();
            assert!(same(boxed(&h), Rect::from_two_pos(from, from + by), 1.5), "{mode}, {after}: {:?}", boxed(&h));
            release(&mut h, from + by);
        }
        // Alt pressed during a normal drag changes nothing about it
        let (mut plain, mut late) = (open(mode, &setup), open(mode, &setup));
        for (h, alt) in [(&mut plain, false), (&mut late, true)] {
            let from = middle(h);
            press(h, from);
            if alt {
                held(h, Modifiers::ALT);
            }
            move_to(h, from, from + by);
            release(h, from + by);
        }
        assert_eq!(settings(&late), settings(&plain), "{mode}");
        // Alt let go before the press: a normal drag
        let mut early = open(mode, &setup);
        held(&mut early, Modifiers::ALT);
        early.step();
        held(&mut early, Modifiers::NONE);
        let from = middle(&early);
        press(&mut early, from);
        move_to(&mut early, from, from + by);
        release(&mut early, from + by);
        assert_eq!(settings(&early), settings(&plain), "{mode}");
    }
}

#[test]
fn alt_draws_from_a_handle_from_inside_and_from_outside_the_box() {
    for mode in MODES {
        for place in ["corner", "side", "inside", "outside"] {
            let mut h = open(mode, &[free(), set([0.3, 0.3, 0.7, 0.7])]);
            let b = boxed(&h);
            let from = match place {
                "corner" => b.left_top(),
                "side" => b.center_top(),
                "inside" => b.center(),
                _ => b.left_top() - vec2(30.0, 30.0),
            };
            let by = vec2(80.0, 60.0);
            let angle = settings(&h).geometry.angle;
            let drawn = draw(&mut h, from, by, place);
            assert!(same(drawn, Rect::from_two_pos(from, from + by), 1.5), "{mode}, {place}: {drawn:?}");
            assert_eq!(settings(&h).geometry.angle, angle, "{mode}, {place}: nothing was straightened");
        }
    }
}

#[test]
fn an_alt_click_or_a_tiny_movement_changes_nothing() {
    for mode in MODES {
        for setup in [vec![], vec![set([0.3, 0.3, 0.7, 0.7]), free()]] {
            for by in [vec2(0.0, 0.0), vec2(3.0, 2.0), vec2(-4.0, 0.0)] {
                for frames in [0, 90] {
                    let what = format!("{mode}, {by:?}, held {frames} frames");
                    let mut h = open(mode, &setup);
                    let (crop, steps, view) = (settings(&h), h.app.session.undo.len(), photo(&h));
                    held(&mut h, Modifiers::ALT);
                    let from = middle(&h);
                    press(&mut h, from);
                    // (held long enough, egui calls even a still pointer a drag)
                    for _ in 0..frames {
                        h.step();
                    }
                    point(&mut h, from + by);
                    release(&mut h, from + by);
                    assert_eq!(settings(&h), crop, "{what}");
                    assert_eq!(h.app.session.undo.len(), steps, "{what}: no undo step");
                    assert!(same(photo(&h), view, 0.05), "{what}");
                }
            }
        }
    }
}

#[test]
fn one_undo_brings_the_crop_its_ratio_and_its_lock_back() {
    for mode in MODES {
        for setup in [vec![], vec![ratio("16x9")], vec![free(), set([0.2, 0.3, 0.6, 0.9])]] {
            let mut h = open(mode, &setup);
            let (crop, steps) = (settings(&h), h.app.session.undo.len());
            let from = middle(&h);
            // portrait, which turns a locked ratio over
            drag(&mut h, Modifiers::ALT, from, vec2(50.0, 140.0));
            assert_ne!(settings(&h), crop);
            assert_eq!(h.app.session.undo.len(), steps + 1, "{mode}: one undo step");
            exec(&mut h, "edit.undo", json!({}));
            h.settle(T);
            assert_eq!(settings(&h), crop, "{mode}");
        }
    }
}

#[test]
fn a_drawing_started_during_a_wheel_glide_takes_at_once() {
    for mode in MODES {
        for wait in [0, 3] {
            let mut h = open(mode, &[free(), ("view.navigate", json!({"zoom": {"percent": 20.0}}))]);
            let at = middle(&h);
            point(&mut h, at);
            h.events.push(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: vec2(0.0, 1.0),
                modifiers: Modifiers::NONE,
                phase: egui::TouchPhase::Move,
            });
            for _ in 0..=wait {
                h.step();
            }
            let by = vec2(90.0, 60.0);
            let drawn = draw(&mut h, at, by, &format!("{mode}, {wait}"));
            assert!(same(drawn, Rect::from_two_pos(at, at + by), 1.5), "{mode}, {wait}: {drawn:?}");
        }
    }
}

#[test]
fn a_drag_that_leaves_the_window_still_ends() {
    for mode in MODES {
        let mut h = open(mode, &[free()]);
        let from = middle(&h);
        held(&mut h, Modifiers::ALT);
        press(&mut h, from);
        move_to(&mut h, from, pos2(1500.0, -200.0));
        h.events.push(egui::Event::PointerGone);
        h.step();
        release(&mut h, pos2(1500.0, -200.0));
        let g = settings(&h).geometry;
        assert!(g.rect.x1 > 0.99 && g.rect.y0 < 0.01, "{mode}: {g:?}");
    }
}

#[test]
fn the_crosshair_follows_alt_without_the_pointer_moving() {
    for mode in MODES {
        let mut h = open(mode, &[set([0.3, 0.3, 0.7, 0.7])]);
        let b = boxed(&h);
        for at in [b.center(), b.left_top(), b.center_top(), b.left_top() - vec2(30.0, 30.0)] {
            point(&mut h, at);
            h.step();
            let plain = h.last_cursor;
            assert_ne!(plain, egui::CursorIcon::Crosshair);
            held(&mut h, Modifiers::ALT);
            h.step();
            assert_eq!(h.last_cursor, egui::CursorIcon::Crosshair, "{mode} {at:?}");
            held(&mut h, Modifiers::NONE);
            h.step();
            assert_eq!(h.last_cursor, plain, "{mode} {at:?}");
        }
        // during a normal drag Alt does not promise a drawing
        let from = b.center();
        press(&mut h, from);
        move_to(&mut h, from, from + vec2(40.0, 0.0));
        held(&mut h, Modifiers::ALT);
        h.step();
        assert_ne!(h.last_cursor, egui::CursorIcon::Crosshair, "{mode}");
        release(&mut h, from + vec2(40.0, 0.0));
    }
}

#[test]
fn ctrl_and_altgr_still_draw_a_straighten_line() {
    for mode in MODES {
        let by = vec2(160.0, 20.0);
        let run = |m: Modifiers| {
            let mut h = open(mode, &[set([0.3, 0.3, 0.7, 0.7])]);
            let from = middle(&h);
            drag(&mut h, m, from, by);
            settings(&h).geometry.angle
        };
        let ctrl = run(CTRL);
        assert!(ctrl.abs() > 1.0, "{mode}: {ctrl}");
        assert!((run(ALT_GR) - ctrl).abs() < 0.01, "{mode}");
    }
}

#[test]
fn a_touch_with_alt_held_drags_as_ever() {
    for mode in MODES {
        let run = |m: Modifiers| {
            let mut h = open(mode, &[free(), set([0.3, 0.3, 0.7, 0.7])]);
            let from = middle(&h);
            let touch = |phase, pos| egui::Event::Touch { device_id: egui::TouchDeviceId(0), id: egui::TouchId(1), phase, pos, force: None };
            held(&mut h, m);
            point(&mut h, from);
            h.events.push(touch(egui::TouchPhase::Start, from));
            button(&mut h, from, true);
            let to = from + vec2(60.0, 40.0);
            move_to(&mut h, from, to);
            h.events.push(touch(egui::TouchPhase::End, to));
            release(&mut h, to);
            settings(&h)
        };
        assert_eq!(run(Modifiers::ALT), run(Modifiers::NONE), "{mode}");
    }
}

#[test]
fn alt_leaves_the_keyboard_focus_alone() {
    let mut h = open("photo", &[]);
    let before = h.view.ctx.memory(|m| m.focused());
    let key = |pressed| egui::Event::Key { key: egui::Key::AltLeft, physical_key: None, pressed, repeat: false, modifiers: Modifiers::ALT };
    held(&mut h, Modifiers::ALT);
    h.events.push(key(true));
    h.step();
    h.events.push(key(false));
    held(&mut h, Modifiers::NONE);
    h.step();
    h.step();
    assert_eq!(h.view.ctx.memory(|m| m.focused()), before);
    let from = middle(&h);
    drag(&mut h, Modifiers::ALT, from, vec2(80.0, 60.0));
    assert_eq!(h.view.ctx.memory(|m| m.focused()), before);
}
