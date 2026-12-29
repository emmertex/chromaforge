//! Lit surfaces, tracks and the slider handle, drawn as egui meshes on whole pixels. Every function takes
//! a rectangle somebody else allocated and the state somebody else read; nothing here asks the pointer.
//!
//! Cheap by construction: a face is one mesh whatever it is made of, corners use as few segments as the
//! pixels can show, and a track's ribbon has one pair of vertices per colour stop, so a static face costs
//! a handful of vertices a frame.

use egui::{Color32, CornerRadius, Mesh, Painter, Pos2, Rect, Shape, Vec2, pos2, vec2};

use super::style::{Face, State, Style};

fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    a.lerp_to_gamma(b, if t.is_finite() { t.clamp(0.0, 1.0) } else { 0.0 })
}

/// `c` brighter or darker by `gain`, clipped at white.
pub fn gain(c: Color32, gain: f32) -> Color32 {
    let f = |v: u8| (f32::from(v) * gain).clamp(0.0, 255.0) as u8;
    Color32::from_rgba_premultiplied(f(c.r()), f(c.g()), f(c.b()), c.a())
}

/// `v` rounded to a whole pixel.
pub fn snap(p: &Painter, v: f32) -> f32 {
    let px = p.pixels_per_point();
    (v * px).round() / px
}

/// A rounded rectangle filled top to bottom, appended to `mesh`. Its edge fades over one pixel, so a
/// rectangle on whole pixels stays crisp and its corners stay smooth.
pub fn plate_into(mesh: &mut Mesh, px: f32, rect: Rect, radius: CornerRadius, top: Color32, bottom: Color32) {
    if (top.a() == 0 && bottom.a() == 0) || !rect.is_positive() {
        return;
    }
    // a square rectangle on whole pixels is four vertices: no fade, no ring
    let whole = |v: f32| ((v * px) - (v * px).round()).abs() < 1e-3;
    if radius == CornerRadius::ZERO && whole(rect.left()) && whole(rect.right()) && whole(rect.top()) && whole(rect.bottom()) {
        let base = mesh.vertices.len() as u32;
        mesh.colored_vertex(rect.left_top(), top);
        mesh.colored_vertex(rect.right_top(), top);
        mesh.colored_vertex(rect.right_bottom(), bottom);
        mesh.colored_vertex(rect.left_bottom(), bottom);
        mesh.add_triangle(base, base + 1, base + 2);
        mesh.add_triangle(base, base + 2, base + 3);
        return;
    }
    let fade = 0.5 / px;
    let limit = rect.width().min(rect.height()) / 2.0;
    let corners = [
        (rect.left_top(), vec2(1.0, 1.0), radius.nw, 180.0f32),
        (rect.right_top(), vec2(-1.0, 1.0), radius.ne, 270.0),
        (rect.right_bottom(), vec2(-1.0, -1.0), radius.se, 0.0),
        (rect.left_bottom(), vec2(1.0, -1.0), radius.sw, 90.0),
    ];
    let at = |y: f32| mix(top, bottom, (y - rect.top()) / rect.height());
    let base = mesh.vertices.len() as u32;
    mesh.colored_vertex(rect.center(), at(rect.center().y));
    let mut ring = 0u32;
    let mut point = |mesh: &mut Mesh, at_edge: Pos2, normal: Vec2| {
        mesh.colored_vertex(at_edge - normal * fade, at(at_edge.y));
        mesh.colored_vertex(at_edge + normal * fade, Color32::TRANSPARENT);
        ring += 1;
    };
    for (corner, inward, r, start) in corners {
        let r = f32::from(r).min(limit);
        if r <= 0.0 {
            // a square corner, pushed out along both of its sides
            point(mesh, corner, -inward);
            continue;
        }
        let centre = corner + inward * r;
        // as many segments as the pixels can show
        let parts = ((r * px / 3.0).ceil() as u32 + 1).clamp(2, 6);
        for i in 0..=parts {
            let a = (start + 90.0 * i as f32 / parts as f32).to_radians();
            let n = vec2(a.cos(), a.sin());
            point(mesh, centre + n * r, n);
        }
    }
    for i in 0..ring {
        let (a, b) = (base + 1 + 2 * i, base + 1 + 2 * ((i + 1) % ring));
        mesh.add_triangle(base, a, b);
        mesh.add_triangle(a, a + 1, b);
        mesh.add_triangle(b, a + 1, b + 1);
    }
}

/// [`plate_into`] as a shape.
pub fn plate(p: &Painter, rect: Rect, radius: CornerRadius, top: Color32, bottom: Color32) -> Shape {
    let mut mesh = Mesh::default();
    plate_into(&mut mesh, p.pixels_per_point(), rect, radius, top, bottom);
    Shape::mesh(mesh)
}

/// A filled rectangle on whole pixels.
pub fn block(p: &Painter, rect: Rect, c: Color32) -> Shape {
    plate(p, rect, CornerRadius::ZERO, c, c)
}

fn inner(r: CornerRadius) -> CornerRadius {
    let f = |v: u8| v.saturating_sub(1);
    CornerRadius { nw: f(r.nw), ne: f(r.ne), sw: f(r.sw), se: f(r.se) }
}

fn face_into(mesh: &mut Mesh, px: f32, rect: Rect, radius: CornerRadius, f: &Face) {
    let line = 1.0;
    let block = |mesh: &mut Mesh, r: Rect, c: Color32| plate_into(mesh, px, r, CornerRadius::ZERO, c, c);
    if f.under.a() > 0 {
        let r = Rect::from_min_max(
            pos2(rect.left() + f32::from(radius.sw), rect.bottom()),
            pos2(rect.right() - f32::from(radius.se), rect.bottom() + line),
        );
        block(mesh, r, f.under);
    }
    let (body, r) = if f.edge.a() > 0 {
        plate_into(mesh, px, rect, radius, f.edge, f.edge);
        (rect.shrink(line), inner(radius))
    } else {
        (rect, radius)
    };
    plate_into(mesh, px, body, r, f.top, f.bottom);
    if f.lit.a() > 0 {
        let top = Rect::from_min_max(pos2(body.left() + f32::from(r.nw), body.top()), pos2(body.right() - f32::from(r.ne), body.top() + line));
        block(mesh, top, f.lit);
    }
    if f.shade.a() > 0 {
        let low = Rect::from_min_max(pos2(body.left() + f32::from(r.sw), body.bottom() - line), pos2(body.right() - f32::from(r.se), body.bottom()));
        block(mesh, low, f.shade);
    }
}

/// A [`Face`]: outline, fill, the lit and shaded lines inside it and the shadow or lip under it, as one mesh.
pub fn face(p: &Painter, rect: Rect, radius: CornerRadius, f: &Face) -> Shape {
    let mut mesh = Mesh::default();
    face_into(&mut mesh, p.pixels_per_point(), rect, radius, f);
    Shape::mesh(mesh)
}

/// A line cut into the surface: the rule, and its lip below.
pub fn rule(p: &Painter, s: &Style, x0: f32, x1: f32, y: f32) {
    let y = snap(p, y);
    let mut mesh = Mesh::default();
    let px = p.pixels_per_point();
    plate_into(&mut mesh, px, Rect::from_min_max(pos2(x0, y), pos2(x1, y + s.grid.line)), CornerRadius::ZERO, s.rule, s.rule);
    if s.rule_lip.a() > 0 {
        plate_into(
            &mut mesh,
            px,
            Rect::from_min_max(pos2(x0, y + s.grid.line), pos2(x1, y + 2.0 * s.grid.line)),
            CornerRadius::ZERO,
            s.rule_lip,
            s.rule_lip,
        );
    }
    p.add(Shape::mesh(mesh));
}

/// The colour `t` (0 to 1) of the way through evenly spaced `stops`.
pub fn stop_at(stops: &[Color32], t: f32) -> Color32 {
    let Some(last) = stops.len().checked_sub(1) else { return Color32::TRANSPARENT };
    let at = t.clamp(0.0, 1.0) * last as f32;
    let i = (at.floor() as usize).min(last);
    let a = stops.get(i).copied().unwrap_or_default();
    let b = stops.get(i + 1).copied().unwrap_or(a);
    mix(a, b, at - i as f32)
}

/// The part of a track between `from` and `to` (shares of its width), at `bright`: one pair of vertices
/// at each end and at each colour stop between, which the GPU blends exactly as a finer ribbon would.
fn ribbon(rect: Rect, stops: &[Color32], from: f32, to: f32, bright: f32) -> Shape {
    let last = stops.len().saturating_sub(1);
    let mut at = vec![from];
    if last > 0 {
        for i in 1..last {
            let t = i as f32 / last as f32;
            if t > from && t < to {
                at.push(t);
            }
        }
    }
    at.push(to);
    let mut mesh = Mesh::default();
    for (i, t) in at.iter().enumerate() {
        let x = rect.left() + rect.width() * t;
        let c = gain(stop_at(stops, *t), bright);
        mesh.colored_vertex(pos2(x, rect.top()), c);
        mesh.colored_vertex(pos2(x, rect.bottom()), c);
        if i > 0 {
            let k = 2 * i as u32;
            mesh.add_triangle(k - 2, k - 1, k);
            mesh.add_triangle(k - 1, k, k + 1);
        }
    }
    Shape::mesh(mesh)
}

/// A slider's track: its colour, and the lit span from `rest` (the control's default) to `at`.
/// Shares are of the track's width. A track that is off is quieter.
pub fn track(p: &Painter, s: &Style, rect: Rect, stops: &[Color32], rest: Option<f32>, at: f32, enabled: bool) {
    let dim = if enabled { s.track_rest } else { s.track_rest * 0.6 };
    p.add(ribbon(rect, stops, 0.0, 1.0, if rest.is_none() && enabled { 1.0 } else { dim }));
    let strong = |c: Color32| c.r().max(c.g()).max(c.b()) - c.r().min(c.g()).min(c.b()) > 24;
    // where a coloured track is still nearly grey (Tint near its middle), its trail is lit as a grey one
    let lit = if strong(stop_at(stops, at)) { s.track_lit_colour } else { s.track_lit };
    if let Some(rest) = rest
        && enabled
        && (lit - s.track_rest).abs() > f32::EPSILON
        && (rest - at).abs() > f32::EPSILON
    {
        // the lit span fills its groove, so it is wider as well as brighter
        p.add(ribbon(rect.expand2(vec2(0.0, s.lit_grow)), stops, rest.min(at), rest.max(at), lit));
    }
}

/// What a handle is told about its slider.
#[derive(Clone, Copy, Debug)]
pub struct Grip {
    pub state: State,
    /// The value is no longer the default.
    pub moved: bool,
}

/// The Bold wheel at `x` on a row centred at `y`: a ribbed wheel with one broad light rib at the value,
/// resting darker while the value is the default and answering the pointer as the other parts do.
pub fn thumb(p: &Painter, s: &Style, x: f32, y: f32, grip: Grip) {
    let [w, h] = s.wheel;
    let line = s.grid.line;
    let px = p.pixels_per_point();
    let snap = |v: f32| (v * px).round() / px;
    let r = Rect::from_min_size(pos2(snap(x - w / 2.0), snap(y - h / 2.0)), vec2(w, h));
    let mut f = *s.cap.at(grip.state);
    if grip.state == State::Normal && !grip.moved {
        for c in [&mut f.top, &mut f.bottom, &mut f.lit] {
            *c = if c.a() > 0 { gain(*c, s.cap_rest) } else { *c };
        }
    }
    let dark = if f.edge.a() > 0 { f.edge } else { gain(f.bottom, 0.2) };
    let body = if f.edge.a() > 0 { r.shrink(line) } else { r };
    let mid = r.center();
    let column = |dx: f32, w: f32| Rect::from_min_max(pos2(mid.x + dx - w / 2.0, body.top()), pos2(mid.x + dx + w / 2.0, body.bottom()));
    let toned = Face { top: gain(f.top, 0.6), bottom: gain(f.bottom, 0.6), lit: if f.lit.a() > 0 { gain(f.lit, 0.6) } else { f.lit }, ..f };
    let mut mesh = Mesh::default();
    face_into(&mut mesh, px, r, CornerRadius::same(2), &toned);
    for dx in [-2.0, 2.0] {
        plate_into(&mut mesh, px, column(dx * line, line), CornerRadius::ZERO, dark, dark);
    }
    plate_into(&mut mesh, px, column(0.0, 3.0 * line), CornerRadius::ZERO, gain(f.top, 1.25), gain(f.bottom, 1.25));
    p.add(Shape::mesh(mesh));
}

/// The soft shadow a floating window or menu throws.
pub fn shadow(p: &Painter, rect: Rect, radius: u8, color: Color32) {
    p.add(shadow_shape(rect, radius, color));
}

pub fn shadow_shape(rect: Rect, radius: u8, color: Color32) -> Shape {
    egui::epaint::Shadow { offset: [0, 4], blur: 16, spread: 0, color }.as_shape(rect, CornerRadius::same(radius)).into()
}

/// A clipping triangle pointing at its end of the histogram.
pub fn clip_mark(p: &Painter, centre: Pos2, side: f32, to_left: bool, color: Color32) {
    let d = if to_left { -1.0 } else { 1.0 };
    let half = side / 2.0;
    let mut v = vec![centre + vec2(d * half, 0.0), centre + vec2(-d * half, d * half), centre + vec2(-d * half, -d * half)];
    if to_left {
        v.swap(1, 2);
    }
    p.add(Shape::convex_polygon(v, color, egui::Stroke::NONE));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A ribbon has a pair of vertices at each end and at each colour stop between, never more.
    #[test]
    fn a_ribbon_costs_one_pair_of_vertices_per_stop() {
        let stops = [Color32::RED, Color32::GREEN, Color32::BLUE];
        let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(100.0, 2.0));
        let Shape::Mesh(m) = ribbon(rect, &stops, 0.0, 1.0, 1.0) else { return };
        assert_eq!(m.vertices.len(), 6);
        let Shape::Mesh(m) = ribbon(rect, &stops, 0.6, 0.9, 1.0) else { return };
        assert_eq!(m.vertices.len(), 4, "a span inside one stop pair needs only its ends");
    }

    /// Hostile input never panics: an empty or inverted rectangle draws nothing, no stops draw no colour.
    #[test]
    fn hostile_input_draws_nothing() {
        let ctx = egui::Context::default();
        let p = Painter::new(ctx.clone(), egui::LayerId::background(), Rect::EVERYTHING);
        let nothing = Rect::from_min_max(pos2(5.0, 5.0), pos2(1.0, 1.0));
        let Shape::Mesh(m) = plate(&p, nothing, CornerRadius::same(3), Color32::WHITE, Color32::BLACK) else { return };
        assert!(m.is_empty() || m.vertices.is_empty());
        assert_eq!(stop_at(&[], 0.5), Color32::TRANSPARENT);
        assert_eq!(stop_at(&[Color32::RED], f32::NAN), Color32::RED);
    }
}
