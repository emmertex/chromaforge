//! The Crop tool's frame, shade and handles stay on the photo while the view zooms or pans, and a press
//! during what is left of a wheel zoom acts on the crop at once.

use std::time::Duration;

use egui::{Pos2, Rect, vec2};
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::state::RightPanel;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(60);

fn run(h: &mut Headless, command: &str, params: Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    h.settle(T);
}

fn open(setup: &[(&str, Value)]) -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.app.ui.tool_overlay = crate::state::ToolOverlay::Always;
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    run(&mut h, "panel.crop", json!({}));
    for (c, p) in setup {
        run(&mut h, c, p.clone());
    }
    h
}

/// The ways the crop tool itself can be set up to move things: as it is, and with the crop box over a
/// still photo where the app has that choice.
fn modes() -> Vec<Vec<(&'static str, Value)>> {
    let mut probe = open(&[]);
    let box_mode = ("view.cropDragMoves", json!({"to": "box"}));
    let has = probe.request("engine.execute", json!({"command": box_mode.0, "params": box_mode.1}), T)["ok"] == true;
    assert!(has, "this branch has the crop box mode");
    if has { vec![vec![], vec![box_mode]] } else { vec![vec![]] }
}

fn cropped() -> (&'static str, Value) {
    ("crop.set", json!({"rect": [0.3, 0.3, 0.7, 0.7]}))
}

fn zoom(percent: f32) -> (&'static str, Value) {
    ("view.navigate", json!({"zoom": {"percent": percent}, "pan": [0.5, 0.5]}))
}

fn handle(h: &Headless, i: usize) -> Option<Pos2> {
    h.app.widgets.iter().find(|(w, _)| *w == format!("cropHandle:{i}")).map(|(_, r)| r.center())
}

fn boxed(h: &Headless) -> Rect {
    Rect::from_points(&[0, 1, 2, 3].map(|i| handle(h, i).expect("the crop box's handles")))
}

fn photo(h: &Headless) -> Rect {
    h.app.image_rect.expect("the photo on screen")
}

fn crop(h: &Headless) -> lcc_geom::CropGeometry {
    let id = h.app.session.active().expect("a photo");
    h.app.session.develop_of(id).expect("the photo").crop.geometry
}

/// Where the box lies on the photo, as shares of the photo's bounds on screen.
fn on_photo(h: &Headless) -> Rect {
    let (p, b) = (photo(h), boxed(h));
    let share = |q: Pos2| egui::pos2((q.x - p.left()) / p.width(), (q.y - p.top()) / p.height());
    Rect::from_min_max(share(b.min), share(b.max))
}

/// The frame, its handles and the shade are drawn this frame, on the photo as this frame draws it.
#[track_caller]
fn assert_drawn(h: &Headless, lies: Rect, what: &str) {
    assert!(handle(h, 0).is_some() && handle(h, 7).is_some(), "{what}: the handles are gone");
    let corners = [0, 1, 2, 3].map(|i| handle(h, i).unwrap());
    let outline = h.view.shapes.iter().any(|s| {
        matches!(&s.shape, egui::Shape::Path(p) if p.closed && p.points.len() == 4 && p.points.iter().zip(corners).all(|(a, b)| a.distance(b) < 0.05))
    });
    assert!(outline, "{what}: the frame is not drawn");
    let p = photo(h);
    let photo_corner = |q: Pos2| (q.x - p.left()).abs() < 0.1 || (q.x - p.right()).abs() < 0.1;
    let shade = h.view.shapes.iter().any(|s| {
        matches!(&s.shape, egui::Shape::Mesh(m) if m.texture_id == egui::TextureId::default()
            && m.vertices.iter().any(|v| photo_corner(v.pos))
            && corners.iter().all(|c| m.vertices.iter().any(|v| v.pos.distance(*c) < 0.05)))
    });
    assert!(shade, "{what}: the shade is not drawn on the photo");
    let now = on_photo(h);
    assert!(
        now.min.distance(lies.min) < 0.004 && now.max.distance(lies.max) < 0.004,
        "{what}: the frame left its place on the photo: {lies:?} → {now:?}"
    );
}

fn button(h: &mut Headless, at: Pos2, b: egui::PointerButton, pressed: bool) {
    h.events.push(egui::Event::PointerButton { pos: at, button: b, pressed, modifiers: Default::default() });
}

fn wheel(h: &mut Headless, unit: egui::MouseWheelUnit, dy: f32, modifiers: egui::Modifiers) {
    h.events.push(egui::Event::MouseWheel { unit, delta: vec2(0.0, dy), modifiers, phase: egui::TouchPhase::Move });
}

fn hover(h: &mut Headless, at: Pos2) {
    h.events.push(egui::Event::PointerMoved(at));
    h.step();
}

fn middle_of_canvas(h: &Headless) -> Pos2 {
    h.app.canvas_rect.expect("the canvas").center()
}

#[derive(Clone, Copy, Debug)]
enum Input {
    Wheel,
    Touchpad,
    Pinch,
    CtrlWheel,
}

fn send(h: &mut Headless, input: Input) {
    match input {
        Input::Wheel => wheel(h, egui::MouseWheelUnit::Line, 1.0, Default::default()),
        Input::Touchpad => wheel(h, egui::MouseWheelUnit::Point, 40.0, Default::default()),
        Input::Pinch => h.events.push(egui::Event::Zoom(1.2)),
        Input::CtrlWheel => wheel(h, egui::MouseWheelUnit::Line, 1.0, egui::Modifiers { ctrl: true, command: true, ..Default::default() }),
    }
}

fn setups() -> Vec<(&'static str, Vec<(&'static str, Value)>)> {
    vec![
        ("plain", vec![cropped(), zoom(25.0)]),
        ("straightened", vec![cropped(), ("crop.straighten", json!({"angle": 8.0})), zoom(25.0)]),
        ("rotated 90", vec![("photo.rotateLeft", json!({})), cropped(), zoom(25.0)]),
        ("flipped", vec![("photo.flipHorizontal", json!({})), ("photo.flipVertical", json!({})), cropped(), zoom(25.0)]),
        ("extend", vec![cropped(), ("crop.extend", json!({"on": true})), zoom(25.0)]),
    ]
}

#[test]
fn the_frame_stays_on_the_photo_while_the_view_zooms_or_scrolls() {
    for mode in modes() {
        for (name, setup) in setups() {
            for input in [Input::Wheel, Input::Touchpad, Input::Pinch, Input::CtrlWheel] {
                let mut h = open(&[mode.clone(), setup.clone()].concat());
                let at = middle_of_canvas(&h);
                hover(&mut h, at);
                let (lies, start, before) = (on_photo(&h), photo(&h), crop(&h));
                send(&mut h, input);
                let mut moved = false;
                for frame in 0..24 {
                    h.step();
                    moved |= photo(&h) != start;
                    assert_drawn(&h, lies, &format!("{name}, {input:?}, frame {frame}, mode {}", mode.len()));
                }
                assert!(moved, "{name}: {input:?} moves the view");
                assert_eq!(crop(&h), before);
            }
        }
    }
}

#[test]
fn the_frame_stays_on_the_photo_through_a_middle_drag_which_never_changes_the_crop() {
    for mode in modes() {
        for (name, setup) in setups() {
            for from in ["inside", "corner", "side", "outside"] {
                // (a zoom at which every place a drag starts from is on the view, also of a portrait photo)
                let mut h = open(&[mode.clone(), setup.clone(), vec![zoom(20.0)]].concat());
                assert!(h.app.canvas_rect.is_some_and(|c| c.contains(boxed(&h).right_bottom())), "{name}: the box is on the view");
                let b = boxed(&h);
                let at = match from {
                    "inside" => b.center(),
                    "corner" => b.right_bottom(),
                    "side" => b.left_center(),
                    _ => b.right_center() + vec2(30.0, 0.0),
                };
                hover(&mut h, at);
                let (lies, start, before) = (on_photo(&h), photo(&h), crop(&h));
                button(&mut h, at, egui::PointerButton::Middle, true);
                h.step();
                for k in 1..=6 {
                    h.events.push(egui::Event::PointerMoved(at - vec2(12.0, 9.0) * k as f32));
                    h.step();
                    assert_drawn(&h, lies, &format!("{name}, {from}, dragging {k}"));
                }
                // held still, and released
                for k in 0..3 {
                    h.step();
                    assert_drawn(&h, lies, &format!("{name}, {from}, held {k}"));
                }
                button(&mut h, at - vec2(72.0, 54.0), egui::PointerButton::Middle, false);
                for k in 0..3 {
                    h.step();
                    assert_drawn(&h, lies, &format!("{name}, {from}, released {k}"));
                }
                h.settle(T);
                assert_ne!(photo(&h), start, "{name}, {from}: the view panned");
                assert_eq!(crop(&h), before, "{name}, {from}: the crop is left alone");
                assert_eq!(h.app.ui.right, RightPanel::Crop);
            }
        }
    }
}

#[test]
fn a_drag_started_during_a_glide_stops_it_and_takes_the_crop_at_once() {
    for mode in modes() {
        for input in [Input::Wheel, Input::Touchpad, Input::CtrlWheel] {
            for wait in [0, 2, 6] {
                let what = format!("{input:?}, {wait} frames on, mode {}", mode.len());
                let mut h = open(&[mode.clone(), vec![cropped(), zoom(12.5)]].concat());
                let at = middle_of_canvas(&h);
                hover(&mut h, at);
                send(&mut h, input);
                h.step();
                for _ in 0..wait {
                    h.step();
                }
                let (from, seen, before) = (boxed(&h).center(), photo(&h), crop(&h));
                hover(&mut h, from);
                let seen_at_press = photo(&h);
                assert!(seen_at_press != seen || wait > 0, "{what}: the view is still gliding");
                button(&mut h, from, egui::PointerButton::Primary, true);
                h.step();
                assert_eq!(photo(&h).size(), seen_at_press.size(), "{what}: the press stops the glide where it is");
                for k in 1..=8 {
                    h.events.push(egui::Event::PointerMoved(from + vec2(9.0 * k as f32, 0.0)));
                    h.step();
                    assert_eq!(photo(&h).size(), seen_at_press.size(), "{what}: and it stays stopped");
                }
                assert!(h.app.gesture.is_some(), "{what}: the drag began");
                assert_ne!(crop(&h), before, "{what}: and moves the crop");
                button(&mut h, from + vec2(72.0, 0.0), egui::PointerButton::Primary, false);
                h.settle(T);
                assert!(h.app.gesture.is_none() && h.app.session.interaction.is_none(), "{what}: and ends");
                assert_eq!(photo(&h).size(), seen_at_press.size(), "{what}: the rest of the glide is gone");
            }
        }
    }
}

fn click(h: &mut Headless, at: Pos2) {
    button(h, at, egui::PointerButton::Primary, true);
    h.step();
    button(h, at, egui::PointerButton::Primary, false);
    h.step();
}

#[test]
fn a_click_and_a_double_click_during_a_glide_are_not_lost() {
    for mode in modes() {
        let mut h = open(&[mode.clone(), vec![cropped(), zoom(12.5)]].concat());
        let at = middle_of_canvas(&h);
        hover(&mut h, at);
        send(&mut h, Input::Wheel);
        h.step();
        let (from, before) = (boxed(&h).center(), crop(&h));
        hover(&mut h, from);
        click(&mut h, from);
        assert_eq!((crop(&h), h.app.ui.right), (before, RightPanel::Crop), "a click changes nothing");
        h.settle(T);

        let mut h = open(&[mode.clone(), vec![cropped(), zoom(12.5)]].concat());
        hover(&mut h, at);
        send(&mut h, Input::Wheel);
        h.step();
        let from = boxed(&h).center();
        hover(&mut h, from);
        click(&mut h, from);
        click(&mut h, from);
        h.settle(T);
        assert_ne!(h.app.ui.right, RightPanel::Crop, "a double-click inside the box applies the crop");
    }
}

/// A new notch while a button is held zooms as before, and a press with the Crop tool closed leaves
/// the glide running.
#[test]
fn only_the_glide_left_over_at_a_press_in_the_crop_tool_is_stopped() {
    for mode in modes() {
        let mut h = open(&[mode.clone(), vec![cropped(), zoom(12.5)]].concat());
        let at = middle_of_canvas(&h);
        hover(&mut h, at);
        button(&mut h, at, egui::PointerButton::Primary, true);
        h.step();
        let was = photo(&h).size();
        send(&mut h, Input::Wheel);
        for _ in 0..24 {
            h.step();
        }
        assert!(photo(&h).width() > was.x + 5.0, "a notch with the button held zooms: {was:?} → {:?}", photo(&h).size());
        button(&mut h, at, egui::PointerButton::Primary, false);
        h.settle(T);

        let sizes = |press: bool| {
            let mut h = open(&[mode.clone(), vec![zoom(12.5)]].concat());
            run(&mut h, "panel.crop", json!({}));
            assert_ne!(h.app.ui.right, RightPanel::Crop);
            hover(&mut h, at);
            send(&mut h, Input::Wheel);
            h.step();
            if press {
                button(&mut h, at, egui::PointerButton::Primary, true);
            }
            h.step();
            h.step();
            h.step();
            photo(&h).size()
        };
        assert!((sizes(true) - sizes(false)).length() < 0.5, "outside the Crop tool a press leaves the zoom as it was");
    }
}
