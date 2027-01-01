//! [`hidden`] on layouts of plain egui widgets.

use crate::widgets::FollowFocus as _;
use egui::{Context, Pos2, Rect, Sense, pos2, vec2};

use super::{Gesture, hidden};

const SCREEN: Rect = Rect { min: Pos2::ZERO, max: pos2(400.0, 400.0) };

/// Two passes of `add` in a 400 pt window (a window or a scroll area settles on the second).
fn laid_out(mut add: impl FnMut(&mut egui::Ui)) -> Context {
    let ctx = Context::default();
    for _ in 0..2 {
        let input = egui::RawInput { screen_rect: Some(SCREEN), ..Default::default() };
        let mut out = ctx.run_ui(input, &mut add);
        out.textures_delta.clear();
    }
    ctx
}

fn at(min: [f32; 2], size: [f32; 2]) -> Rect {
    Rect::from_min_size(pos2(min[0], min[1]), vec2(size[0], size[1]))
}

fn put(ui: &mut egui::Ui, r: Rect, id: &str, sense: Sense) {
    ui.interact(r, egui::Id::new(id), sense);
}

/// A widget at y 90..130 in a scroll area that ends at y 100.
fn scrolled() -> (Context, Rect) {
    let r = at([10.0, 90.0], [100.0, 40.0]);
    let ctx = laid_out(|ui| {
        ui.scope_builder(egui::UiBuilder::new().max_rect(at([0.0, 0.0], [200.0, 100.0])), |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show_following(ui, |ui| {
                put(ui, r, "w", Sense::click_and_drag());
                ui.allocate_space(vec2(10.0, 300.0));
            });
        });
    });
    (ctx, r)
}

#[test]
fn a_point_past_the_edge_of_a_scroll_area_is_hidden_and_one_inside_is_not() {
    let (ctx, r) = scrolled();
    for g in [Gesture::Click, Gesture::Drag, Gesture::Hover] {
        let why = hidden(&ctx, r, pos2(60.0, 120.0), g);
        assert!(why.is_some_and(|w| w.contains("clipped")), "past the edge: {why:?}");
        assert_eq!(hidden(&ctx, r, pos2(60.0, 95.0), g), None, "the part on show");
    }
    // a rectangle registered for a part of the widget, as a slider's track is
    let part = r.shrink2(vec2(10.0, 3.0));
    assert!(hidden(&ctx, part, part.center_bottom(), Gesture::Drag).is_some(), "the part's hidden edge");
}

#[test]
fn a_widget_painted_over_one_edge_takes_the_point_from_it() {
    let (r, footer) = (at([10.0, 50.0], [100.0, 20.0]), at([0.0, 62.0], [200.0, 30.0]));
    let ctx = laid_out(|ui| {
        put(ui, r, "w", Sense::click());
        put(ui, footer, "footer", Sense::click());
    });
    let why = hidden(&ctx, r, pos2(60.0, 66.0), Gesture::Click);
    assert!(why.is_some_and(|w| w.contains("lies over")), "{why:?}");
    assert_eq!(hidden(&ctx, r, pos2(60.0, 55.0), Gesture::Click), None, "above the footer");
    assert_eq!(hidden(&ctx, r, pos2(60.0, 66.0), Gesture::Drag), None, "the footer takes no drag");
}

#[test]
fn a_control_inside_a_widget_or_holding_it_is_a_part_of_it() {
    let (row, inner) = (at([10.0, 50.0], [200.0, 30.0]), at([20.0, 55.0], [40.0, 20.0]));
    let ctx = laid_out(|ui| {
        put(ui, inner, "inner", Sense::click());
        put(ui, row, "row", Sense::click());
        put(ui, inner.translate(vec2(100.0, 0.0)), "button", Sense::click());
    });
    assert_eq!(hidden(&ctx, inner, inner.center(), Gesture::Click), None);
    assert_eq!(hidden(&ctx, row, pos2(140.0, 65.0), Gesture::Click), None);
}

#[test]
fn a_window_over_a_widget_takes_the_press_as_it_would_a_real_one() {
    let under = at([10.0, 50.0], [100.0, 20.0]);
    let ctx = laid_out(|ui| {
        put(ui, under, "under", Sense::click());
        egui::Window::new("w").fixed_pos(pos2(0.0, 0.0)).show(ui.ctx(), |ui| {
            ui.allocate_space(vec2(200.0, 100.0));
        });
    });
    assert_eq!(hidden(&ctx, under, under.center(), Gesture::Click), None);
}

/// A part registered inside a window (a slider's track) is judged by the widget holding it there.
#[test]
fn a_part_of_a_widget_in_a_window_is_judged_in_that_window() {
    let (whole, footer) = (at([20.0, 60.0], [100.0, 24.0]), at([10.0, 72.0], [150.0, 30.0]));
    let ctx = laid_out(|ui| {
        egui::Window::new("w").title_bar(false).fixed_pos(pos2(0.0, 0.0)).show(ui.ctx(), |ui| {
            ui.allocate_space(vec2(200.0, 150.0));
            put(ui, whole, "whole", Sense::click());
            put(ui, footer, "footer", Sense::click());
        });
    });
    let part = whole.shrink2(vec2(5.0, 3.0));
    let why = hidden(&ctx, part, pos2(70.0, 76.0), Gesture::Click);
    assert!(why.is_some_and(|w| w.contains("lies over")), "{why:?}");
    assert_eq!(hidden(&ctx, part, pos2(70.0, 66.0), Gesture::Click), None);
}

/// Paint inside a window, over a widget below that is cut by its own scroll area there: the
/// widget below says nothing about it.
#[test]
fn paint_in_a_window_is_not_judged_by_a_widget_below() {
    let painted = at([20.0, 110.0], [40.0, 10.0]);
    let ctx = laid_out(|ui| {
        ui.scope_builder(egui::UiBuilder::new().max_rect(at([0.0, 0.0], [200.0, 100.0])), |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show_following(ui, |ui| {
                put(ui, at([10.0, 80.0], [100.0, 60.0]), "below", Sense::click());
                ui.allocate_space(vec2(10.0, 300.0));
            });
        });
        egui::Window::new("w").fixed_pos(pos2(0.0, 0.0)).show(ui.ctx(), |ui| {
            ui.allocate_space(vec2(200.0, 150.0));
        });
    });
    assert_eq!(hidden(&ctx, painted, painted.center(), Gesture::Click), None);
}

#[test]
fn a_rectangle_with_no_widget_behind_it_is_left_alone() {
    let ctx = laid_out(|ui| {
        ui.allocate_space(vec2(10.0, 10.0));
    });
    let painted = at([100.0, 100.0], [50.0, 50.0]);
    assert_eq!(hidden(&ctx, painted, painted.center(), Gesture::Click), None);
}

#[test]
fn hostile_rectangles_and_points_are_answered_without_a_panic() {
    let (ctx, r) = scrolled();
    let inverted = Rect::from_min_max(r.max, r.min);
    let nan = at([f32::NAN, 90.0], [100.0, 40.0]);
    for bad in [Rect::NOTHING, Rect::EVERYTHING, Rect::ZERO, inverted, nan] {
        assert!(hidden(&ctx, bad, pos2(60.0, 95.0), Gesture::Click).is_some(), "{bad:?}");
    }
    for p in [pos2(f32::NAN, 95.0), pos2(f32::INFINITY, 95.0), pos2(1e6, -1e6)] {
        assert!(hidden(&ctx, r, p, Gesture::Drag).is_some(), "{p:?}");
    }
    // wholly scrolled away: nothing of it is shown
    let gone = at([10.0, 200.0], [100.0, 40.0]);
    let ctx = laid_out(|ui| {
        ui.scope_builder(egui::UiBuilder::new().max_rect(at([0.0, 0.0], [200.0, 100.0])), |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show_following(ui, |ui| put(ui, gone, "gone", Sense::click()));
        });
    });
    assert!(hidden(&ctx, gone, gone.center(), Gesture::Click).is_some());
}
