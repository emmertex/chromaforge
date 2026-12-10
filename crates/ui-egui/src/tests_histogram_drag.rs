use std::time::Duration;

use lcc_pipeline::Overlay;
use serde_json::json;

use crate::headless::Headless;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

const CONTROLS: [&str; 5] = ["light.blacks", "light.shadows", "light.exposure", "light.highlights", "light.whites"];

fn edit_panel() -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 1000.0], 1.0);
    let id = h.app.session.visible_cloned()[0].0;
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.set", json!({"view": "detail", "right": "edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    h
}

fn widget(h: &Headless, id: &str) -> Option<egui::Rect> {
    h.app.widgets.iter().rev().find(|(w, _)| w == id).map(|(_, r)| *r)
}

fn rect(h: &Headless, id: &str) -> egui::Rect {
    widget(h, id).unwrap_or_else(|| panic!("no widget {id} on screen"))
}

fn value(h: &Headless, control: &str) -> f64 {
    let id = h.app.session.active().unwrap_or_else(|| panic!("no active photo"));
    let spec = lcc_develop::controls::find(control).unwrap_or_else(|| panic!("no control {control}"));
    lcc_develop::controls::get(&h.app.session.develop_of(id).unwrap_or_default(), control).unwrap_or(spec.default)
}

fn values(h: &Headless) -> Vec<f64> {
    CONTROLS.iter().map(|c| value(h, c)).collect()
}

fn set(h: &mut Headless, control: &str, v: f64) {
    h.app.run("develop.set", json!({"control": control, "value": v})).unwrap_or_else(|e| panic!("develop.set {control}: {e}"));
}

fn after(h: &mut Headless, seconds: f64) {
    let until = h.time() + seconds;
    while h.time() < until {
        h.step();
    }
}

fn drag(h: &mut Headless, fx: f32, dx: f32, shift: bool) {
    let p = json!({"id": "histogram", "fx": fx, "fy": 0.5, "dx": dx, "steps": 8, "shift": shift});
    let r = h.request("ui.dragWidget", p.clone(), T);
    assert_eq!(r["ok"], true, "{p}: {r}");
    h.settle(SETTLE);
}

fn double_click(h: &mut Headless, fx: f32) {
    let r = h.request("ui.clickWidget", json!({"id": "histogram", "fx": fx, "fy": 0.5, "count": 2}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
}

fn hover(h: &mut Headless, fx: f32) {
    let r = h.request("ui.hoverWidget", json!({"id": "histogram", "fx": fx, "fy": 0.5}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
}

fn dragging_the_exposure_zone_moves_the_exposure_in_one_undo_step(h: &mut Headless) {
    let w = rect(h, "histogram").width();
    let undo = h.app.session.undo.len();
    drag(h, 0.5, w * 0.05, false);

    let exposure = value(h, "light.exposure");
    assert!((exposure - 0.5).abs() <= 0.02, "a twentieth of the plot is a twentieth of the range: {exposure}");
    assert_eq!(h.app.session.undo.len() - undo, 1, "one undo step for the whole drag");
    assert!(h.app.session.interaction.is_none(), "the interaction is closed on the release");
    assert!(h.app.ui.dragging_control.is_none(), "no control is left dragged");
    let mut others = values(h);
    others.remove(2);
    assert_eq!(others, [0.0, 0.0, 0.0, 0.0], "the zones the drag crossed are untouched");

    let r = h.request("engine.execute", json!({"command": "edit.undo"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(value(h, "light.exposure"), 0.0);
}

fn the_zone_locks_at_the_press_however_far_the_drag_travels(h: &mut Headless) {
    let w = rect(h, "histogram").width();
    let undo = h.app.session.undo.len();
    drag(h, 0.5, -w * 0.4, false);
    let exposure = value(h, "light.exposure");
    assert!((exposure + 4.0).abs() <= 0.02, "four tenths of the plot to the left is −4 EV: {exposure}");
    assert_eq!((value(h, "light.shadows"), value(h, "light.blacks")), (0.0, 0.0), "the zones crossed stay untouched");
    assert_eq!(h.app.session.undo.len() - undo, 1, "still one undo step");
}

fn a_drag_lowers_and_clamps_at_the_controls_range(h: &mut Headless) {
    set(h, "light.exposure", 0.0);
    let w = rect(h, "histogram").width();
    drag(h, 0.5, -w * 0.2, false);
    assert!((value(h, "light.exposure") + 2.0).abs() <= 0.02, "{}", value(h, "light.exposure"));

    drag(h, 0.08, w * 0.9, false);
    assert_eq!(value(h, "light.blacks"), 100.0);
    drag(h, 0.92, -w * 2.0, false);
    assert_eq!(value(h, "light.whites"), -100.0);
}

fn shift_drags_a_tenth_as_far(h: &mut Headless) {
    set(h, "light.exposure", 0.0);
    let w = rect(h, "histogram").width();
    drag(h, 0.5, w * 0.1, false);
    let plain = value(h, "light.exposure");
    assert!((plain - 1.0).abs() <= 0.02, "{plain}");
    set(h, "light.exposure", 0.0);
    drag(h, 0.5, w * 0.1, true);
    let fine = value(h, "light.exposure");
    assert!((fine - 0.1).abs() <= 0.02, "a tenth of {plain}: {fine}");
}

fn double_clicking_a_zone_resets_that_control_in_one_undo_step(h: &mut Headless) {
    after(h, 0.7);
    set(h, "light.exposure", 1.25);
    set(h, "light.shadows", 40.0);
    let undo = h.app.session.undo.len();
    double_click(h, 0.5);
    assert_eq!(value(h, "light.exposure"), 0.0, "the Exposure zone is reset");
    assert_eq!(value(h, "light.shadows"), 40.0, "only the zone that was clicked");
    assert_eq!(h.app.session.undo.len() - undo, 1, "one undo step");

    after(h, 0.7);
    double_click(h, 0.25);
    assert_eq!(value(h, "light.shadows"), 0.0);

    assert!(!h.app.ui.show_clipping);
}

fn a_drag_below_the_plot_leaves_the_tones_alone(h: &mut Headless) {
    let w = rect(h, "histogram").width();
    let undo = h.app.session.undo.len();
    let p = json!({"id": "histogram", "fx": 0.5, "fy": 0.97, "dx": w * 0.2, "steps": 6});
    let r = h.request("ui.dragWidget", p.clone(), T);
    assert_eq!(r["ok"], true, "{p}: {r}");
    h.settle(SETTLE);
    assert_eq!(values(h), [0.0; 5], "no zone was dragged");
    assert_eq!(h.app.session.undo.len(), undo, "and nothing was recorded");
    assert!(h.app.session.interaction.is_none(), "no interaction was opened");
}

fn a_drag_starting_on_a_clipping_chevron_changes_no_develop_value(h: &mut Headless) {
    let undo = h.app.session.undo.len();

    let p = json!({"id": "histogram:shadows", "dx": 40.0, "steps": 8});
    let r = h.request("ui.dragWidget", p.clone(), T);
    assert_eq!(r["ok"], true, "{p}: {r}");
    h.settle(SETTLE);
    assert_eq!(values(h), [0.0; 5], "dragging from the shadow chevron moves no tone");
    assert_eq!(h.app.session.undo.len(), undo, "and leaves undo alone");
    assert!(h.app.session.interaction.is_none(), "no interaction was opened");

    let p = json!({"id": "histogram:highlights", "dx": -40.0, "steps": 8});
    let r = h.request("ui.dragWidget", p.clone(), T);
    assert_eq!(r["ok"], true, "{p}: {r}");
    h.settle(SETTLE);
    assert_eq!(values(h), [0.0; 5], "dragging from the highlight chevron moves no tone");
    assert_eq!(h.app.session.undo.len(), undo, "undo remains untouched");
    assert!(h.app.session.interaction.is_none(), "no interaction was opened");
}

fn hovering_a_zone_highlights_it_and_shows_its_name_and_value(h: &mut Headless) {
    let hist = rect(h, "histogram");
    set(h, "light.shadows", 25.0);
    hover(h, 0.25);
    let band = rect(h, "histogram:zone");
    let share = |x: f32| hist.left() + hist.width() * x;
    assert!(band.left() >= share(0.14) && band.right() <= share(0.36), "the Shadows band: {band:?} in {hist:?}");
    assert!(h.painted_text().iter().any(|t| t == "Shadows: +25"), "{:?}", h.painted_text());

    hover(h, 0.5);
    let band = rect(h, "histogram:zone");
    assert!(band.left() >= share(0.34) && band.right() <= share(0.66), "the Exposure band: {band:?}");
    assert!(h.painted_text().iter().any(|t| t == "Exposure: 0.00 EV"), "{:?}", h.painted_text());

    let r = h.request("ui.move", json!({"x": 600.0, "y": 500.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert!(widget(h, "histogram:zone").is_none(), "the highlight is gone");
    assert!(!h.painted_text().iter().any(|t| t.starts_with("Shadows: ")), "{:?}", h.painted_text());
}

#[test]
fn the_zones_drag_reset_and_highlight_and_the_rest_of_the_histogram_moves_no_tone() {
    let mut h = edit_panel();
    a_drag_below_the_plot_leaves_the_tones_alone(&mut h);
    a_drag_starting_on_a_clipping_chevron_changes_no_develop_value(&mut h);
    the_cursor_over_the_histogram_offers_a_sideways_drag(&mut h);
    dragging_the_exposure_zone_moves_the_exposure_in_one_undo_step(&mut h);
    the_zone_locks_at_the_press_however_far_the_drag_travels(&mut h);
    a_drag_lowers_and_clamps_at_the_controls_range(&mut h);
    shift_drags_a_tenth_as_far(&mut h);
    double_clicking_a_zone_resets_that_control_in_one_undo_step(&mut h);
    hovering_a_zone_highlights_it_and_shows_its_name_and_value(&mut h);
}

fn the_cursor_over_the_histogram_offers_a_sideways_drag(h: &mut Headless) {
    hover(h, 0.5);
    assert_eq!(h.last_cursor, egui::CursorIcon::ResizeHorizontal);
    let r = h.request("ui.move", json!({"x": 600.0, "y": 500.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert_ne!(h.last_cursor, egui::CursorIcon::ResizeHorizontal);
}

#[test]
fn a_drag_dispatches_live_and_commits_on_the_release() {
    let mut h = edit_panel();
    let id = h.app.session.active().unwrap_or_else(|| panic!("no active photo"));
    let before = h.app.session.undo.len();
    let hist = rect(&h, "histogram");
    let from = egui::pos2(hist.left() + hist.width() * 0.5, hist.top() + hist.height() * 0.5);
    let to = from + egui::vec2(hist.width() * 0.1, 0.0);
    let m = egui::Modifiers { alt: true, ..Default::default() };

    h.app.synthetic.push(egui::Event::PointerMoved(from));
    h.app.synthetic.push(egui::Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: m });
    for i in 1..=6 {
        h.app.synthetic.push(egui::Event::PointerMoved(from + (to - from) * (i as f32 / 6.0)));
    }
    for _ in 0..12 {
        h.step();
    }
    let exposure = value(&h, "light.exposure");
    assert!(exposure > 0.4, "the exposure followed the drag while it was still going: {exposure}");
    assert!(h.app.session.interaction.is_some(), "the drag holds the interaction open");
    assert_eq!(h.app.session.undo.len(), before, "nothing is committed mid-drag");
    assert_eq!(h.app.ui.dragging_control.as_deref(), Some("light.exposure"), "the drag names the control it moves, as the sliders do");
    let d = (*h.app.session.develop_of(id).unwrap_or_default()).clone();
    assert_eq!(
        crate::panels::detail::view_overlay(&h.app, &d, true),
        Overlay::Clipping(Some(false)),
        "⌥-dragging the Exposure zone shows the highlights threshold, as the slider does"
    );

    h.app.synthetic.push(egui::Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: m });
    h.settle(SETTLE);
    assert!(h.app.session.interaction.is_none(), "the release commits the interaction");
    assert_eq!(h.app.session.undo.len() - before, 1, "the whole drag is one undo step");
    assert!(h.app.ui.dragging_control.is_none(), "and no control is left dragged");
}

/// Press on the Exposure zone and move a tenth of the plot, with no release: the drag is going.
fn press_and_move(h: &mut Headless) -> (egui::Pos2, egui::Pos2) {
    let hist = rect(h, "histogram");
    let from = egui::pos2(hist.left() + hist.width() * 0.5, hist.top() + hist.height() * 0.5);
    let to = from + egui::vec2(hist.width() * 0.1, 0.0);
    h.app.synthetic.push(egui::Event::PointerMoved(from));
    h.app.synthetic.push(egui::Event::PointerButton {
        pos: from,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: Default::default(),
    });
    for i in 1..=6 {
        h.app.synthetic.push(egui::Event::PointerMoved(from + (to - from) * (i as f32 / 6.0)));
    }
    for _ in 0..12 {
        h.step();
    }
    (from, to)
}

/// Switching the histogram to a scope (no zones there) in the middle of a drag closes the drag's
/// interaction: the edit is committed as one undo step, not left open for the next edit.
#[test]
fn switching_to_a_scope_mid_drag_commits_the_drag() {
    let mut h = edit_panel();
    let before = h.app.session.undo.len();
    let (_, to) = press_and_move(&mut h);
    assert!(h.app.session.interaction.is_some(), "the drag is going");
    assert!(value(&h, "light.exposure") > 0.4);
    h.app.run("view.histogram.mode", json!({"mode": "vectorscope"})).unwrap_or_else(|e| panic!("{e}"));
    h.step();
    h.step();
    assert!(h.app.session.interaction.is_none(), "the interaction was closed");
    assert!(h.app.gesture.is_none() && h.app.ui.dragging_control.is_none(), "no drag state is left");
    assert_eq!(h.app.session.undo.len() - before, 1, "the edit was committed as one step");
    // the late release changes nothing
    h.app.synthetic.push(egui::Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.settle(SETTLE);
    assert_eq!(h.app.session.undo.len() - before, 1);
}

/// A drag whose release never reached the histogram (no button is down and no stop was reported) is
/// ended on the next frame: its interaction is committed, not left open.
#[test]
fn a_drag_with_no_button_down_is_ended_and_committed() {
    let mut h = edit_panel();
    let before = h.app.session.undo.len();
    h.app.run("develop.beginInteraction", json!({"label": "Exposure"})).unwrap_or_else(|e| panic!("{e}"));
    h.app.ui.dragging_control = Some("light.exposure".into());
    h.app.gesture = Some(crate::panels::detail::Gesture::HistogramDrag { control: "light.exposure", value: 0.5 });
    set(&mut h, "light.exposure", 0.5);
    assert!(h.app.session.interaction.is_some());
    h.step();
    assert!(h.app.session.interaction.is_none(), "the interaction was closed");
    assert!(h.app.gesture.is_none() && h.app.ui.dragging_control.is_none());
    assert_eq!(h.app.session.undo.len() - before, 1, "and the edit committed as one undo step");
}
