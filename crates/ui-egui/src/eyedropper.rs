use egui::{Color32, Id, LayerId, Order, Pos2, Rect, Shape, Stroke, pos2, vec2};

pub const REACH: f32 = 22.0;

pub fn show(ctx: &egui::Context, tip: Pos2) {
    if !tip.x.is_finite() || !tip.y.is_finite() {
        return;
    }
    ctx.set_cursor_icon(egui::CursorIcon::None);
    let painter = ctx.layer_painter(LayerId::new(Order::Tooltip, Id::new("eyedropper-pointer")));
    paint(&painter, tip);

    crate::widgets::register(ctx, "cursor:eyedropper", Rect::from_min_max(pos2(tip.x, tip.y - REACH), pos2(tip.x + REACH, tip.y)));
}

pub fn paint(p: &egui::Painter, tip: Pos2) {

    let u = vec2(1.0, -1.0) / std::f32::consts::SQRT_2;
    let v = vec2(u.y, -u.x);
    let at = |along: f32, across: f32| tip + u * along + v * across;

    let band = |a: f32, wa: f32, b: f32, wb: f32| vec![at(a, -wa), at(b, -wb), at(b, wb), at(a, wa)];
    let edge = Stroke::new(1.0, Color32::from_black_alpha(220));
    let halo = Stroke::new(3.0, Color32::from_black_alpha(90));

    let tube = band(0.6, 0.8, 13.0, 2.2);

    let collar = band(13.0, 3.6, 15.5, 3.6);
    let bulb = band(15.5, 2.8, 22.0, 2.8);
    for (shape, fill) in [(&tube, Color32::from_gray(245)), (&bulb, Color32::from_gray(200)), (&collar, Color32::WHITE)] {
        p.add(Shape::closed_line(shape.clone(), halo));
        p.add(Shape::convex_polygon(shape.clone(), fill, edge));
    }

    p.circle(at(22.0, 0.0), 2.8, Color32::from_gray(200), edge);

    p.add(Shape::convex_polygon(band(0.6, 0.8, 6.0, 1.4), Color32::from_gray(90), Stroke::NONE));
    p.circle_filled(tip, 0.9, Color32::BLACK);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_eyedropper_is_drawn_up_and_right_of_its_tip() {
        let ctx = egui::Context::default();
        let tip = pos2(100.0, 200.0);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let p = ui.ctx().layer_painter(LayerId::new(Order::Tooltip, Id::new("t")));
            paint(&p, tip);
        });
        out.textures_delta.clear();
        let mut bounds = Rect::NOTHING;
        for s in &out.shapes {
            bounds = bounds.union(s.shape.visual_bounding_rect());
        }
        assert!(bounds.is_positive(), "something is drawn");
        assert!(bounds.left() >= tip.x - 3.5 && bounds.bottom() <= tip.y + 3.5, "nothing below or left of the tip: {bounds:?}");
        assert!(bounds.right() <= tip.x + REACH + 4.0 && bounds.top() >= tip.y - REACH - 4.0, "within reach: {bounds:?}");
        assert!(bounds.width() > 12.0 && bounds.height() > 12.0, "big enough to see: {bounds:?}");
    }

    #[test]
    fn a_bad_position_draws_nothing() {
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| show(ui.ctx(), pos2(f32::NAN, 3.0)));
        out.textures_delta.clear();
        assert!(out.shapes.is_empty());
        assert_eq!(out.platform_output.cursor_icon, egui::CursorIcon::Default);
    }
}
