//! A corner of a locked crop, pulled clearly past the diagonal, turns the box between landscape and portrait. Positions
//! here are taken from the fixed (opposite) corner, as multiples of the box's sides when the drag started.

use egui::{Modifiers, Pos2, Vec2, pos2, vec2};
use serde_json::json;

use crate::headless::Headless;
use crate::tests_crop_draw::*;

/// A pull in progress: the corner `i` of the box, taken from the opposite one.
struct Pull {
    fixed: Pos2,
    /// The box's side from the fixed corner, per axis (±1).
    way: Vec2,
    size: Vec2,
    /// The pointer now.
    at: Pos2,
    i: usize,
}

fn corner(h: &Headless, i: usize) -> Pos2 {
    let id = format!("cropHandle:{i}");
    h.app.widgets.iter().find(|(w, _)| *w == id).map(|(_, r)| r.center()).expect("the crop box's handles")
}

fn take(h: &mut Headless, i: usize) -> Pull {
    let (from, fixed) = (corner(h, i), corner(h, (i + 2) % 4));
    let by = from - fixed;
    press(h, from);
    Pull { fixed, way: vec2(by.x.signum(), by.y.signum()), size: vec2(by.x.abs(), by.y.abs()), at: from, i }
}

impl Pull {
    /// The pointer position for a corner `x`, `y` points from the fixed one, towards the box.
    fn pos(&self, x: f32, y: f32) -> Pos2 {
        self.fixed + vec2(self.way.x * x, self.way.y * y)
    }

    fn to(&mut self, h: &mut Headless, x: f32, y: f32) {
        let at = self.pos(x, y);
        move_to(h, self.at, at);
        h.step();
        self.at = at;
    }

    /// Past the short side by a quarter, `degrees` from the longer side.
    fn steep(&mut self, h: &mut Headless, degrees: f32) {
        let tall = self.size.y > self.size.x;
        let short = self.size.x.min(self.size.y) * 1.25;
        let long = short / degrees.to_radians().tan();
        if tall { self.to(h, short, long) } else { self.to(h, long, short) }
    }

    /// Well inside the starting box.
    fn inside(&mut self, h: &mut Headless) {
        self.to(h, self.size.x * 0.8, self.size.y * 0.8);
    }

    /// The fixed corner is where it was (on screen: the photo is still during a corner drag).
    #[track_caller]
    fn fixed_stays(&self, h: &Headless, what: &str) {
        let now = corner(h, (self.i + 2) % 4);
        assert!(now.distance(self.fixed) < 0.75, "{what}: the fixed corner moved {:?} → {now:?}", self.fixed);
    }

    fn end(self, h: &mut Headless) {
        release(h, self.at);
    }
}

fn upright(h: &Headless) -> bool {
    shape(h) < 1.0
}

fn within(h: &Headless) -> bool {
    let d = settings(h);
    let (w, ht) = size(h);
    if d.extend { d.geometry == d.geometry.bounded_extended(w, ht) } else { d.geometry.is_within_image(w, ht) }
}

/// The long side over the short one, and the stored lock is turned as the box is.
#[track_caller]
fn locked_as(h: &Headless, long: f64, portrait: bool, what: &str) {
    let want = if portrait { 1.0 / long } else { long };
    assert!((shape(h) - want).abs() < 0.01, "{what}: shape {} wanted {want}", shape(h));
    let (x, y) = settings(h).aspect.expect("the lock stays closed");
    assert!(x == y || (x < y) == portrait, "{what}: the stored lock {x}:{y}");
    assert!(within(h), "{what}: outside {:?}", settings(h).geometry);
}

const MIDDLE: [f64; 4] = [0.3, 0.3, 0.7, 0.7];

fn boxed_setup(r: &str, portrait: bool) -> Setup {
    let mut s = vec![set(MIDDLE), ratio(r)];
    if portrait {
        s.push(("crop.rotateAspect", json!({})));
    }
    s
}

#[test]
fn every_corner_turns_the_box_and_back_from_landscape_and_from_portrait() {
    for mode in MODES {
        for (r, long) in [("original", 0.0), ("4x3", 4.0 / 3.0), ("16x9", 16.0 / 9.0), ("5x4", 1.25)] {
            for start in [false, true] {
                for i in 0..4 {
                    let what = format!("{mode}, {r}, portrait {start}, corner {i}");
                    let mut h = open(mode, &boxed_setup(r, start));
                    let (w, ht) = size(&h);
                    let long = if long > 0.0 { long } else { w / ht };
                    locked_as(&h, long, start, &what);
                    let before = settings(&h);
                    let steps = h.app.session.undo.len();
                    let mut p = take(&mut h, i);
                    // (the angle is from the longer side: 65° turns, 45° is between, 30° turns back)
                    for (degrees, turned) in [(65.0, true), (45.0, true), (30.0, false), (45.0, false), (65.0, true)] {
                        p.steep(&mut h, degrees);
                        locked_as(&h, long, start != turned, &format!("{what}, {degrees}°"));
                        p.fixed_stays(&h, &what);
                    }
                    // back inside the box it started as
                    p.inside(&mut h);
                    locked_as(&h, long, start, &what);
                    assert_eq!(settings(&h).aspect, before.aspect, "{what}: turned back, the lock is as it was");
                    p.steep(&mut h, 65.0);
                    p.end(&mut h);
                    locked_as(&h, long, !start, &what);
                    assert_eq!(h.app.session.undo.len(), steps + 1, "{what}: one undo step");
                    exec(&mut h, "edit.undo", json!({}));
                    h.settle(T);
                    assert_eq!(settings(&h), before, "{what}");
                }
            }
        }
    }
}

#[test]
fn a_square_has_nothing_to_turn() {
    for mode in MODES {
        for i in 0..4 {
            let mut h = open(mode, &boxed_setup("1x1", false));
            let lock = settings(&h).aspect;
            let mut p = take(&mut h, i);
            for degrees in [70.0, 20.0, 70.0] {
                p.steep(&mut h, degrees);
                assert!((shape(&h) - 1.0).abs() < 0.01, "{mode}, {i}: {}", shape(&h));
                assert_eq!(settings(&h).aspect, lock);
            }
            p.end(&mut h);
        }
    }
}

/// How often the box turned while the pointer went through `path` (angle from the longer side, how far past the short
/// side as a multiple of it).
fn turns(h: &mut Headless, p: &mut Pull, path: impl IntoIterator<Item = (f32, f32)>) -> usize {
    let (mut was, mut n) = (upright(h), 0);
    for (degrees, reach) in path {
        let y = p.size.y * reach;
        p.to(h, y / degrees.to_radians().tan(), y);
        n += usize::from(upright(h) != was);
        was = upright(h);
    }
    n
}

#[test]
fn swinging_at_a_limit_does_not_flicker() {
    for mode in MODES {
        let mut h = open(mode, &boxed_setup("3x2", false));
        let mut p = take(&mut h, 2);
        // across the 55° line, then across the 10 % line, then both again once turned
        assert_eq!(turns(&mut h, &mut p, (0..12).map(|k| (if k % 2 == 0 { 53.0 } else { 57.0 }, 1.3))), 1, "{mode}: the angle");
        p.inside(&mut h);
        assert_eq!(turns(&mut h, &mut p, (0..12).map(|k| (70.0, if k % 2 == 0 { 1.07 } else { 1.13 }))), 1, "{mode}: the reach");
        assert_eq!(turns(&mut h, &mut p, (0..12).map(|k| (if k % 2 == 0 { 37.0 } else { 33.0 }, 1.3))), 1, "{mode}: back");
        p.end(&mut h);
    }
}

#[test]
fn a_sideways_pull_never_turns_even_with_a_shaky_hand() {
    // (boxes of different sizes, the last two up against the photo's edges)
    let boxes = [Some(MIDDLE), Some([0.1, 0.1, 0.8, 0.8]), Some([0.4, 0.4, 0.55, 0.55]), Some([0.0, 0.6, 0.4, 1.0]), None];
    for mode in MODES {
        for rect in boxes {
            for r in ["16x9", "5x4"] {
                for start in [false, true] {
                    for i in 0..4 {
                        let what = format!("{mode}, {rect:?}, {r}, portrait {start}, corner {i}");
                        let mut setup: Setup = rect.map(set).into_iter().collect();
                        setup.push(ratio(r));
                        if start {
                            setup.push(("crop.rotateAspect", json!({})));
                        }
                        let mut h = open(mode, &setup);
                        let began = upright(&h);
                        let mut p = take(&mut h, i);
                        // along the longer side, from the corner to the fixed one and out again, ±4 points
                        let tall = p.size.y > p.size.x;
                        for k in 0..=20 {
                            let along = (1.0 - k as f32 / 20.0) * p.size.x.max(p.size.y) + 1.0;
                            let across = p.size.x.min(p.size.y) + if k % 2 == 0 { 4.0 } else { -4.0 };
                            if tall {
                                p.to(&mut h, across, along)
                            } else {
                                p.to(&mut h, along, across)
                            }
                            assert_eq!(upright(&h), began, "{what}, step {k}: shape {}", shape(&h));
                        }
                        p.end(&mut h);
                    }
                }
            }
        }
    }
}

#[test]
fn where_the_photo_ends_close_by_20_points_past_the_box_are_enough() {
    for mode in MODES {
        // the whole photo: no room for the 10 % on any side; a box with room has to go the full 10 %
        for (rect, at_edge) in [(None, true), (Some([0.15, 0.15, 0.75, 0.75]), false)] {
            for i in 0..4 {
                let what = format!("{mode}, {rect:?}, corner {i}");
                let setup: Setup = rect.map(set).into_iter().chain([ratio("original")]).collect();
                let mut h = open(mode, &setup);
                let mut p = take(&mut h, i);
                let (x, y) = (p.size.x * 0.4, p.size.y);
                assert!(y * 0.1 > 23.0, "{what}: the box is large enough to tell the two apart ({y})");
                p.to(&mut h, x, y + 17.0);
                assert!(!upright(&h), "{what}: 17 points");
                p.to(&mut h, x, y + 23.0);
                assert_eq!(upright(&h), at_edge, "{what}: 23 points");
                p.to(&mut h, x, y * 1.12);
                assert!(upright(&h), "{what}: 12 %");
                assert!(within(&h), "{what}");
                p.fixed_stays(&h, &what);
                p.end(&mut h);
            }
        }
    }
}

#[test]
fn boxes_at_each_edge_of_the_photo_turn_and_stay_inside_at_fit_and_zoomed() {
    let places = [
        [0.0, 0.3, 0.4, 0.7],
        [0.6, 0.3, 1.0, 0.7],
        [0.3, 0.0, 0.7, 0.4],
        [0.3, 0.6, 0.7, 1.0],
        [0.0, 0.0, 0.4, 0.4],
        [0.6, 0.6, 1.0, 1.0],
        [0.0, 0.0, 1.0, 1.0],
    ];
    for mode in MODES {
        for zoom in [1.0, 1.08] {
            for rect in places {
                for i in 0..4 {
                    let what = format!("{mode}, zoom ×{zoom}, {rect:?}, corner {i}");
                    let mut h = open(mode, &[set(rect), ratio("original")]);
                    if zoom > 1.0 {
                        let percent = f64::from(photo(&h).width()) / size(&h).0 * 100.0 * zoom;
                        exec(&mut h, "view.navigate", json!({"zoom": {"percent": percent}}));
                        h.settle(T);
                    }
                    let mut p = take(&mut h, i);
                    p.steep(&mut h, 65.0);
                    assert!(upright(&h), "{what}: shape {}", shape(&h));
                    assert!(within(&h), "{what}: {:?}", settings(&h).geometry);
                    p.fixed_stays(&h, &what);
                    p.end(&mut h);
                }
            }
        }
    }
}

#[test]
fn the_pointer_may_leave_the_photo_and_the_window() {
    for mode in MODES {
        for (i, far) in [(0, pos2(550.0, -900.0)), (1, pos2(700.0, -900.0)), (2, pos2(560.0, 1900.0)), (3, pos2(690.0, 1900.0))] {
            let mut h = open(mode, &boxed_setup("3x2", false));
            let from = corner(&h, i);
            press(&mut h, from);
            move_to(&mut h, from, far);
            h.events.push(egui::Event::PointerGone);
            h.step();
            release(&mut h, far);
            assert!(upright(&h) && within(&h), "{mode}, {i}: {:?}", settings(&h).geometry);
        }
    }
}

#[test]
fn near_the_fixed_corner_and_past_it_the_box_keeps_its_orientation() {
    for mode in MODES {
        for turned in [false, true] {
            let mut h = open(mode, &boxed_setup("3x2", false));
            let mut p = take(&mut h, 2);
            if turned {
                p.steep(&mut h, 65.0);
            }
            let (w, ht) = (p.size.x, p.size.y);
            for (x, y) in [(5.0, 15.0), (15.0, 5.0), (-40.0, ht * 2.0), (w * 2.0, -40.0), (-90.0, -90.0)] {
                // (straight from where it is now, so nothing on the way turns it)
                let at = p.pos(x, y);
                point(&mut h, at);
                p.at = at;
                assert_eq!(upright(&h), turned, "{mode}, {turned}, ({x}, {y})");
            }
            p.end(&mut h);
        }
    }
}

#[test]
fn an_open_lock_never_turns_and_shift_does_not_change_that() {
    for mode in MODES {
        for shift in [false, true] {
            for i in 0..4 {
                let mut h = open(mode, &[free(), set(MIDDLE)]);
                if shift {
                    held(&mut h, Modifiers::SHIFT);
                }
                let began = shape(&h);
                let mut p = take(&mut h, i);
                p.steep(&mut h, 65.0);
                if shift {
                    assert!((shape(&h) - began).abs() < 0.01, "{mode}, {i}: Shift holds {began}, got {}", shape(&h));
                }
                assert!(settings(&h).aspect.is_none());
                p.end(&mut h);
            }
        }
        // with the lock closed, Shift changes nothing: the box turns
        let mut h = open(mode, &boxed_setup("3x2", false));
        held(&mut h, Modifiers::SHIFT);
        let mut p = take(&mut h, 2);
        p.steep(&mut h, 65.0);
        assert!(upright(&h), "{mode}");
        p.end(&mut h);
    }
}

#[test]
fn the_lock_after_a_turning_pull_is_the_one_x_gives() {
    for r in ["original", "4x3", "16x9", "5x4"] {
        let mut x = open("photo", &boxed_setup(r, false));
        exec(&mut x, "crop.rotateAspect", json!({}));
        x.settle(T);
        let mut h = open("photo", &boxed_setup(r, false));
        let mut p = take(&mut h, 2);
        p.steep(&mut h, 65.0);
        p.end(&mut h);
        assert_eq!(settings(&h).aspect, settings(&x).aspect, "{r}");
        // and X turns it back
        exec(&mut h, "crop.rotateAspect", json!({}));
        h.settle(T);
        assert!(!upright(&h), "{r}");
    }
}

#[test]
fn straightened_rotated_flipped_and_extended_crops_turn_too() {
    let cases: Vec<(&str, Setup)> = vec![
        ("straightened", vec![("crop.straighten", json!({"angle": 8.0}))]),
        ("straightened the other way", vec![("crop.straighten", json!({"angle": -20.0}))]),
        ("rotated 90", vec![("photo.rotateLeft", json!({}))]),
        ("flipped", vec![("photo.flipHorizontal", json!({})), ("photo.flipVertical", json!({}))]),
        ("flipped one way", vec![("photo.flipHorizontal", json!({}))]),
        ("extend", vec![("crop.extend", json!({"on": true}))]),
        (
            "lens constraint",
            vec![
                ("develop.set", json!({"control": "geometry.vertical", "value": 30})),
                ("develop.merge", json!({"settings": {"geometry": {"constrain_crop": true}}})),
            ],
        ),
    ];
    for mode in MODES {
        for (name, before) in &cases {
            for rect in [Some(MIDDLE), None] {
                for i in 0..4 {
                    let what = format!("{mode}, {name}, {rect:?}, corner {i}");
                    let mut setup = before.clone();
                    setup.extend(rect.map(set));
                    setup.push(ratio("original"));
                    let mut h = open(mode, &setup);
                    let began = upright(&h);
                    let mut p = take(&mut h, i);
                    p.steep(&mut h, 65.0);
                    assert_ne!(upright(&h), began, "{what}: shape {}", shape(&h));
                    assert!(within(&h), "{what}: {:?}", settings(&h).geometry);
                    // (under a lens constraint the box is shrunk about its centre, so the fixed corner may creep)
                    if *name != "lens constraint" {
                        p.fixed_stays(&h, &what);
                    }
                    p.inside(&mut h);
                    assert_eq!(upright(&h), began, "{what}: back");
                    p.end(&mut h);
                }
            }
        }
    }
}

#[test]
fn sides_and_moving_never_turn() {
    for mode in MODES {
        let mut h = open(mode, &boxed_setup("3x2", false));
        let lock = settings(&h).aspect;
        let b = boxed(&h);
        for from in [b.center_top(), b.center_bottom(), b.left_center(), b.right_center(), b.center()] {
            for by in [vec2(0.0, 250.0), vec2(250.0, 0.0), vec2(-150.0, 150.0)] {
                drag(&mut h, Modifiers::NONE, from, by);
                assert!(!upright(&h), "{mode}, {from:?}, {by:?}");
                assert_eq!(settings(&h).aspect, lock);
                exec(&mut h, "edit.undo", json!({}));
                h.settle(T);
            }
        }
    }
}
