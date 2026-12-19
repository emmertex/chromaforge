//! Moving a mask's coordinates between frames: [`attach`] puts an old mask's coordinates (on the
//! corrected frame) on the photo before the warp ([`lcc_develop::Mask::on_photo`]), and [`turn`]
//! follows a quarter turn or flip of the photo (Rotate Left / Right). Gradients, brush strokes,
//! clicks, colour-range pins and an anchor's box move point by point (a turned anchor's recipe turns
//! inside its box); every stored AI segmentation (Object, Prompt, People, Concept) is resampled.
//! Subject, Sky, Background and Landscape hold no coordinates (their mattes come from the photo),
//! nor do the luminance, depth and colour ranges' numbers. [`remap`] names every shape, so a new
//! one has to say which of those it is.
//!
//! Ported from OneSlips' fork (own design there); see `NOTICE`.

use lcc_develop::{Mask, MaskShape, SegMask, is_color_pin};
use lcc_geom::{Orientation, Point};

use crate::geometry::Frame;
use crate::masks::SegGrid;

/// Put mask `m`, drawn on the corrected (transformed) image of `frame`, on the photo before the
/// warp: it then renders where it did under `frame` and stays on that content whatever lens
/// corrections, Upright or Transform do later. A mask already on the photo is left alone.
///
/// Points move exactly; a gradient's shape (a radial's radii and angle, a linear's direction and
/// width) goes through the warp's local linear part at the gradient, so it covers the same region
/// as long as the warp is close to linear across it (lens and perspective warps are smooth). Where the warp's local
/// linear part is not usable (not finite, or collapsed) a linear gradient's end goes through the warp alone, and a
/// radial keeps its radii and angle and only its centre moves.
pub fn attach(m: &mut Mask, frame: &Frame) {
    if m.on_photo {
        return;
    }
    m.on_photo = true;
    let f = frame.for_mask(true);
    if f.mask_warp().is_none() {
        // without a warp both are the same coordinates
        return;
    }
    let fwd = |p: Point| f.norm_to_mask(p);
    let back = |p: Point| f.mask_to_norm(p);
    let l = f.ow.max(f.oh).max(1e-9);
    let (sx, sy) = (f.ow / l, f.oh / l);
    for c in &mut m.components {
        match &mut c.shape {
            MaskShape::Linear { start, end } => (*start, *end) = attach_linear(*start, *end, &fwd, sx, sy),
            MaskShape::Radial { center, rx, ry, angle, .. } => {
                let mid = *center;
                *center = fwd(mid);
                if let Some(j) = jacobian(&fwd, mid, sx, sy)
                    && let Some((nrx, nry, na)) = attach_ellipse(j, *rx, *ry, *angle)
                {
                    (*rx, *ry, *angle) = (nrx, nry, na);
                }
            }
            _ => {}
        }
    }
    remap(m, &fwd, &back, 0.0, false);
}

/// The local linear part of `f` (normalized → normalized) at `p`, in long-edge units (isotropic;
/// `sx`, `sy` are the frame's sides over its long side): `[a, b, c, d]` takes `(dx, dy)` to
/// `(a dx + b dy, c dx + d dy)`. `None` where `f` isn't finite or collapses.
fn jacobian(f: &dyn Fn(Point) -> Point, p: Point, sx: f64, sy: f64) -> Option<[f64; 4]> {
    const H: f64 = 1e-4;
    let (o, px, py) = (f(p), f(Point::new(p.x + H, p.y)), f(Point::new(p.x, p.y + H)));
    let j = [(px.x - o.x) / H, (py.x - o.x) * sx / (H * sy), (px.y - o.y) * sy / (H * sx), (py.y - o.y) / H];
    let det = j[0] * j[3] - j[1] * j[2];
    (j.iter().all(|v| v.is_finite()) && det.is_finite() && det.abs() > 1e-9).then_some(j)
}

/// A linear gradient from `start` to `end` (normalized, on the corrected frame) on the photo:
/// its start moves through `f`, and its direction and length follow the local linear part, so
/// its bands (lines at right angles to it) land on the same content. The end moves through `f`
/// alone where that part isn't defined.
fn attach_linear(start: Point, end: Point, f: &dyn Fn(Point) -> Point, sx: f64, sy: f64) -> (Point, Point) {
    let (a, plain_end) = (f(start), f(end));
    let mid = Point::new((start.x + end.x) / 2.0, (start.y + end.y) / 2.0);
    let Some([ja, jb, jc, jd]) = jacobian(f, mid, sx, sy) else { return (a, plain_end) };
    // the bands are level sets of (p - start)·d / |d|²: through J they keep that form with the
    // normal J^-T d, and the same |d|² sets the length
    let d = ((end.x - start.x) * sx, (end.y - start.y) * sy);
    let det = ja * jd - jb * jc;
    let n = ((jd * d.0 - jc * d.1) / det, (-jb * d.0 + ja * d.1) / det);
    let (dd, nn) = (d.0 * d.0 + d.1 * d.1, n.0 * n.0 + n.1 * n.1);
    if !(dd.is_finite() && nn.is_finite()) || nn < 1e-18 {
        return (a, plain_end);
    }
    let k = dd / nn;
    let e = Point::new(a.x + n.0 * k / sx, a.y + n.1 * k / sy);
    if e.x.is_finite() && e.y.is_finite() { (a, e) } else { (a, plain_end) }
}

/// An ellipse of radii `rx`, `ry` (long-edge units) turned by `angle` degrees, through the linear
/// map `j` (long-edge units): the radii and angle of the ellipse it becomes, `rx` staying the
/// radius along the image of the old `rx` axis. `None` when the result isn't usable.
fn attach_ellipse(j: [f64; 4], rx: f64, ry: f64, angle: f64) -> Option<(f64, f64, f64)> {
    let (s, c) = angle.to_radians().sin_cos();
    // M = J · R(angle) · diag(rx, ry): its columns are the images of the two semi-axes
    let m = [(j[0] * c + j[1] * s) * rx, (j[1] * c - j[0] * s) * ry, (j[2] * c + j[3] * s) * rx, (j[3] * c - j[2] * s) * ry];
    // the new ellipse's axes: eigenvectors of M Mᵀ, its radii the square roots of the eigenvalues
    let (p, q, r) = (m[0] * m[0] + m[1] * m[1], m[0] * m[2] + m[1] * m[3], m[2] * m[2] + m[3] * m[3]);
    let (half, det) = ((p + r) / 2.0, p * r - q * q);
    let root = (half * half - det).max(0.0).sqrt();
    let (l1, l2) = (half + root, (half - root).max(0.0));
    let v1 = if q.abs() > 1e-15 * (p.abs() + r.abs()) {
        let (x, y) = (q, l1 - p);
        let n = x.hypot(y);
        (x / n, y / n)
    } else if p >= r {
        (1.0, 0.0)
    } else {
        (0.0, 1.0)
    };
    let v2 = (-v1.1, v1.0);
    // the old rx axis, mapped
    let a = (m[0], m[2]);
    let along1 = (a.0 * v1.0 + a.1 * v1.1).abs() >= (a.0 * v2.0 + a.1 * v2.1).abs();
    let (axis, nrx, nry) = if along1 { (v1, l1.sqrt(), l2.sqrt()) } else { (v2, l2.sqrt(), l1.sqrt()) };
    // (pointing the way the old axis went)
    let axis = if axis.0 * a.0 + axis.1 * a.1 < 0.0 { (-axis.0, -axis.1) } else { axis };
    let na = axis.1.atan2(axis.0).to_degrees();
    (nrx.is_finite() && nry.is_finite() && na.is_finite() && nrx > 0.0 && nry > 0.0).then_some((nrx, nry, na))
}

/// Follow `turn` (the change of the user orientation, e.g. a quarter turn clockwise): mask
/// coordinates are on the oriented photo, so they turn with it. Radial angles turn by the same
/// quarter turns; sizes (long-edge units) don't change.
pub fn turn(m: &mut Mask, turn: Orientation) {
    if turn == Orientation::Normal {
        return;
    }
    let fwd = |p: Point| {
        let (x, y) = turn.map(p.x, p.y, 1.0, 1.0);
        Point::new(x, y)
    };
    let inv = turn.inverse();
    let back = |p: Point| {
        let (x, y) = inv.map(p.x, p.y, 1.0, 1.0);
        Point::new(x, y)
    };
    let (flip, quarters) = turn.to_parts();
    if flip {
        // a radial's angle is clockwise on screen: a mirror negates it first
        for c in &mut m.components {
            if let MaskShape::Radial { angle, .. } = &mut c.shape {
                *angle = -*angle;
            }
        }
    }
    remap(m, &fwd, &back, 90.0 * f64::from(quarters), true);
    for a in m.components.iter_mut().filter_map(|c| c.anchor.as_mut()) {
        turn_recipe(&mut a.shape, flip, quarters, &fwd);
    }
}

/// An anchored gradient's recipe (`Anchor::shape`: the gradient in 0..1 of the selection's box)
/// followed with the box: the box turns with the photo ([`remap`] moves its `bounds`), so the
/// recipe turns inside it by the same quarter turns and mirror, in the unit square. A radial's
/// radii are fractions of the box's sides (long-edge units once placed), so a quarter turn that
/// swaps the box's width and height swaps them too, and the ellipse keeps its axes' angle.
fn turn_recipe(shape: &mut MaskShape, flip: bool, quarters: u8, fwd: &dyn Fn(Point) -> Point) {
    match shape {
        MaskShape::Linear { start, end } => {
            *start = fwd(*start);
            *end = fwd(*end);
        }
        MaskShape::Radial { center, rx, ry, angle, .. } => {
            *center = fwd(*center);
            if flip {
                *angle = -*angle;
            }
            if quarters % 2 == 1 {
                std::mem::swap(rx, ry);
            }
        }
        // (only gradients are placed through a box; every other shape is named, so a new one does not compile until it
        // says whether its recipe holds coordinates of the box)
        MaskShape::Brush { .. }
        | MaskShape::Path { .. }
        | MaskShape::ColorRange { .. }
        | MaskShape::LuminanceRange { .. }
        | MaskShape::DepthRange { .. }
        | MaskShape::Subject
        | MaskShape::Sky
        | MaskShape::Background
        | MaskShape::Landscape { .. }
        | MaskShape::Object { .. }
        | MaskShape::Prompt { .. }
        | MaskShape::People { .. }
        | MaskShape::Concept { .. } => {}
    }
}

/// Move every place `m` stores: `fwd` maps an old point to the new frame, `back` a new point to
/// the old one (for resampling segmentations); radial angles change by `delta` degrees. With
/// `gradients` false, linear and radial gradients are left to the caller.
///
/// Every shape is named: a new one does not compile until it says whether it holds coordinates.
fn remap(m: &mut Mask, fwd: &dyn Fn(Point) -> Point, back: &dyn Fn(Point) -> Point, delta: f64, gradients: bool) {
    for c in &mut m.components {
        if let Some(a) = &mut c.anchor
            && let Some(b) = a.bounds
        {
            a.bounds = Some(map_rect(b, fwd));
        }
        match &mut c.shape {
            MaskShape::Linear { start, end } if gradients => {
                *start = fwd(*start);
                *end = fwd(*end);
            }
            MaskShape::Radial { center, angle, .. } if gradients => {
                *center = fwd(*center);
                if delta != 0.0 && angle.is_finite() {
                    // (kept within −180..180°)
                    *angle = (*angle + delta + 180.0).rem_euclid(360.0) - 180.0;
                }
            }
            MaskShape::Linear { .. } | MaskShape::Radial { .. } => {}
            MaskShape::Brush { strokes } => remap_strokes(strokes, fwd),
            MaskShape::Path { nodes, .. } => remap_path(nodes, fwd),
            MaskShape::Object { hint, exclude, seg, detail, .. } => {
                remap_points(hint, fwd);
                remap_points(exclude, fwd);
                remap_segs(seg, detail, fwd, back);
            }
            MaskShape::Prompt { seg, detail, .. } => remap_segs(seg, detail, fwd, back),
            // the selections the people and concept models computed on this photo
            MaskShape::People { seg, .. } | MaskShape::Concept { seg, .. } => remap_segs(seg, &mut [], fwd, back),
            MaskShape::ColorRange { areas, .. } => remap_pins(areas, fwd),
            // mattes from the photo, tones and depths: no place of their own
            MaskShape::Subject
            | MaskShape::Sky
            | MaskShape::Background
            | MaskShape::Landscape { .. }
            | MaskShape::LuminanceRange { .. }
            | MaskShape::DepthRange { .. } => {}
        }
    }
}

/// A brush's stroke points on the new frame.
fn remap_strokes(strokes: &mut [lcc_develop::BrushStroke], fwd: &dyn Fn(Point) -> Point) {
    for s in strokes {
        remap_points(&mut s.points, fwd);
    }
}

/// A path's anchors on the new frame, each handle's end moved with them (so a mirror or a turn bends its curves the
/// same way on the photo).
fn remap_path(nodes: &mut [lcc_develop::PathNode], fwd: &dyn Fn(Point) -> Point) {
    for n in nodes {
        let (i, o) = (n.in_handle(), n.out_handle());
        let at = fwd(n.at);
        let rel = |p: Point| {
            if p == n.at {
                return Point::new(0.0, 0.0);
            }
            let q = fwd(p);
            Point::new(q.x - at.x, q.y - at.y)
        };
        (n.h_in, n.h_out) = (rel(i), rel(o));
        n.at = at;
    }
}

/// Clicks (an Object's include / exclude points) on the new frame.
fn remap_points(points: &mut [Point], fwd: &dyn Fn(Point) -> Point) {
    points.iter_mut().for_each(|p| *p = fwd(*p));
}

/// A colour range's pins on the new frame: each place a sample was picked (a click stays a point,
/// an area its box). A sample with no place on the photo (the one picked before pins existed) has
/// no pin to move.
fn remap_pins(areas: &mut [[f64; 4]], fwd: &dyn Fn(Point) -> Point) {
    for a in areas.iter_mut().filter(|a| is_color_pin(a)) {
        *a = map_rect(*a, fwd);
    }
}

/// A stored selection and its zoomed-in passes, resampled onto the new frame. Where a pass's new
/// box reaches past what it covered, it takes the whole-photo selection there (what the render
/// showed), not a copy of its own edge.
fn remap_segs(seg: &mut Option<SegMask>, detail: &mut [SegMask], fwd: &dyn Fn(Point) -> Point, back: &dyn Fn(Point) -> Point) {
    let coarse = seg.as_ref().and_then(SegGrid::new);
    for d in detail.iter_mut() {
        if let Some(m) = moved(d, fwd, back, coarse.as_ref()) {
            *d = m;
        }
    }
    if let Some(s) = seg.as_ref()
        && let Some(m) = moved(s, fwd, back, None)
    {
        *seg = Some(m);
    }
}

/// Points along each edge of a box [`map_rect`] maps: a lens warp bends an edge between its ends,
/// most where it crosses the centre lines.
const RECT_EDGE_SAMPLES: usize = 16;

/// The box around `r` mapped by `f` (points along its edges), inside 0..1.
fn map_rect(r: [f64; 4], f: &dyn Fn(Point) -> Point) -> [f64; 4] {
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for i in 0..=RECT_EDGE_SAMPLES {
        let t = i as f64 / RECT_EDGE_SAMPLES as f64;
        let (x, y) = (r[0] + t * (r[2] - r[0]), r[1] + t * (r[3] - r[1]));
        for q in [(x, r[1]), (x, r[3]), (r[0], y), (r[2], y)] {
            let p = f(Point::new(q.0, q.1));
            if p.x.is_finite() && p.y.is_finite() {
                (x0, y0, x1, y1) = (x0.min(p.x), y0.min(p.y), x1.max(p.x), y1.max(p.y));
            }
        }
    }
    if x0 > x1 || y0 > y1 {
        return r;
    }
    [x0.clamp(0.0, 1.0), y0.clamp(0.0, 1.0), x1.clamp(0.0, 1.0), y1.clamp(0.0, 1.0)]
}

/// Segmentation `s` resampled onto the new frame: a grid of the same side over the mapped box
/// (the whole image for a whole-image one), each cell taking the old logit at its centre mapped
/// back. A cell whose centre maps back outside what `s` covered takes `outside`'s logit there
/// (for a zoomed-in pass: the whole-photo selection), else selects nothing. `None` when the data
/// is damaged (it is kept as it is).
fn moved(s: &SegMask, fwd: &dyn Fn(Point) -> Point, back: &dyn Fn(Point) -> Point, outside: Option<&SegGrid>) -> Option<SegMask> {
    let old = SegGrid::new(s)?;
    // (`SegGrid::new` above already refused a side past the stored selection's own cap)
    let side = usize::try_from(s.side).ok().filter(|v| *v >= 1)?;
    let rect = s.rect.map(|r| map_rect(r, fwd)).filter(|b| b[2] > b[0] && b[3] > b[1]);
    let b = rect.unwrap_or([0.0, 0.0, 1.0, 1.0]);
    let logits: Vec<f32> = (0..side * side)
        .map(|i| {
            let (x, y) = ((i % side) as f64 + 0.5, (i / side) as f64 + 0.5);
            let n = Point::new(b[0] + x / side as f64 * (b[2] - b[0]), b[1] + y / side as f64 * (b[3] - b[1]));
            let o = back(n);
            if old.contains(o) { old.logit(o) } else { outside.map_or(-16.0, |g| g.logit(o)) }
        })
        .collect();
    Some(match rect {
        Some(r) => SegMask::from_logits_in(side, &logits, r),
        None => SegMask::from_logits(side, &logits),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lcc_develop::{BrushStroke, DevelopSettings, MaskComponent, MaskOp};

    fn comp(shape: MaskShape) -> MaskComponent {
        MaskComponent { anchor: None, name: None, op: MaskOp::Add, invert: false, shape }
    }

    fn seg_at(p: Point) -> SegMask {
        const SIDE: usize = 32;
        let l: Vec<f32> = (0..SIDE * SIDE)
            .map(|i| {
                let (x, y) = (((i % SIDE) as f64 + 0.5) / SIDE as f64, ((i / SIDE) as f64 + 0.5) / SIDE as f64);
                if (x - p.x).hypot(y - p.y) < 0.08 { 8.0 } else { -8.0 }
            })
            .collect();
        SegMask::from_logits(SIDE, &l)
    }

    /// The centre of the cells above 0.
    fn centre_of(s: &SegMask) -> Point {
        let g = SegGrid::new(s).unwrap();
        let side = s.side as usize;
        let (mut sx, mut sy, mut n) = (0.0, 0.0, 0.0);
        for i in 0..side * side {
            let p = Point::new(((i % side) as f64 + 0.5) / side as f64, ((i / side) as f64 + 0.5) / side as f64);
            if g.logit(p) > 0.0 {
                (sx, sy, n) = (sx + p.x, sy + p.y, n + 1.0);
            }
        }
        Point::new(sx / n, sy / n)
    }

    #[test]
    fn a_quarter_turn_turns_every_place_a_mask_keeps() {
        let p = Point::new(0.2, 0.3);
        let mut m = Mask {
            components: vec![
                comp(MaskShape::Radial { center: p, rx: 0.1, ry: 0.05, angle: 10.0, feather: 50.0, invert: false }),
                comp(MaskShape::Brush { strokes: vec![BrushStroke { points: vec![p], ..Default::default() }] }),
                comp(MaskShape::Prompt { text: "x".into(), seg: Some(seg_at(p)), detail: vec![], edge: 0.0 }),
            ],
            ..Default::default()
        };
        turn(&mut m, Orientation::Rotate90);
        // a quarter turn clockwise: (x, y) → (1 − y, x)
        let want = Point::new(0.7, 0.2);
        let MaskShape::Radial { center, angle, .. } = &m.components[0].shape else { panic!() };
        assert!((center.x - want.x).abs() < 1e-9 && (center.y - want.y).abs() < 1e-9, "{center:?}");
        assert_eq!(*angle, 100.0);
        let MaskShape::Brush { strokes } = &m.components[1].shape else { panic!() };
        assert!((strokes[0].points[0].x - want.x).abs() < 1e-9);
        let MaskShape::Prompt { seg: Some(s), .. } = &m.components[2].shape else { panic!() };
        let c = centre_of(s);
        assert!((c.x - want.x).abs() < 0.04 && (c.y - want.y).abs() < 0.04, "{c:?}");
        // and back
        turn(&mut m, Orientation::Rotate270);
        let MaskShape::Radial { center, angle, .. } = &m.components[0].shape else { panic!() };
        assert!((center.x - p.x).abs() < 1e-9 && (center.y - p.y).abs() < 1e-9 && *angle == 10.0);
    }

    #[test]
    fn attaching_an_old_mask_keeps_where_it_renders() {
        let mut s = DevelopSettings::default();
        s.geometry.vertical = 30.0;
        s.geometry.rotate = 5.0;
        let frame = Frame::new(300, 200, &s, false);
        let p = Point::new(0.3, 0.4);
        let mut m = Mask {
            components: vec![
                comp(MaskShape::Linear { start: p, end: Point::new(0.6, 0.4) }),
                comp(MaskShape::Prompt { text: "x".into(), seg: Some(seg_at(p)), detail: vec![], edge: 0.0 }),
            ],
            on_photo: false,
            ..Default::default()
        };
        attach(&mut m, &frame);
        assert!(m.on_photo);
        let on = frame.for_mask(true);
        let MaskShape::Linear { start, .. } = &m.components[0].shape else { panic!() };
        let back = on.mask_to_norm(*start);
        assert!((back.x - p.x).abs() < 1e-6 && (back.y - p.y).abs() < 1e-6, "{back:?}");
        assert!((start.x - p.x).hypot(start.y - p.y) > 0.005, "the warp moved it on the photo: {start:?}");
        let MaskShape::Prompt { seg: Some(sg), .. } = &m.components[1].shape else { panic!() };
        let c = on.mask_to_norm(centre_of(sg));
        assert!((c.x - p.x).abs() < 0.04 && (c.y - p.y).abs() < 0.04, "{c:?}");
        // attaching again changes nothing
        let before = m.clone();
        attach(&mut m, &frame);
        assert_eq!(m, before);
    }

    #[test]
    fn hostile_segmentations_and_points_never_panic() {
        let mut s = DevelopSettings::default();
        s.geometry.vertical = 80.0;
        let frame = Frame::new(300, 200, &s, false);
        let bad = Point::new(f64::NAN, 1e300);
        let mut m = Mask {
            components: vec![
                comp(MaskShape::Linear { start: bad, end: bad }),
                comp(MaskShape::Radial { center: bad, rx: 0.1, ry: 0.1, angle: f64::INFINITY, feather: 0.0, invert: false }),
                comp(MaskShape::Prompt {
                    text: "x".into(),
                    seg: Some(SegMask { side: 9999, ..seg_at(Point::new(0.5, 0.5)) }),
                    detail: vec![],
                    edge: 0.0,
                }),
            ],
            on_photo: false,
            ..Default::default()
        };
        attach(&mut m, &frame);
        turn(&mut m, Orientation::Rotate90);
    }

    fn mask(shape: MaskShape) -> Mask {
        Mask { components: vec![comp(shape)], ..Default::default() }
    }

    /// A Transform and lens warp strong enough to bend shapes across a gradient.
    fn warped() -> DevelopSettings {
        let mut s = DevelopSettings::default();
        s.geometry.vertical = 40.0;
        s.geometry.horizontal = -25.0;
        s.geometry.rotate = 8.0;
        s.optics.distortion = 60.0;
        s
    }

    /// The mean and largest difference between mask `a` and `b` rendered under `s`.
    fn alpha_diff(a: &Mask, b: &Mask, s: &DevelopSettings) -> (f32, f32) {
        alpha_diff_in(a, b, s, (300, 200))
    }

    /// [`alpha_diff`] on a photo of `size` (width, height) pixels.
    fn alpha_diff_in(a: &Mask, b: &Mask, s: &DevelopSettings, size: (usize, usize)) -> (f32, f32) {
        let frame = Frame::new(size.0, size.1, s, true);
        let (w, h) = frame.fit(size.0, size.1);
        let img = lcc_raster::Rgb32f::new(w, h);
        let log_l = lcc_raster::Plane::new(w, h);
        let pa = crate::masks::evaluate_one(a, &frame, w, h, &img, &log_l, 0.0, None);
        let pb = crate::masks::evaluate_one(b, &frame, w, h, &img, &log_l, 0.0, None);
        let d: Vec<f32> = pa.data.iter().zip(&pb.data).map(|(x, y)| (x - y).abs()).collect();
        (d.iter().sum::<f32>() / d.len().max(1) as f32, d.iter().copied().fold(0.0, f32::max))
    }

    /// An old gradient keeps its region when it goes onto the photo: its shape goes through the
    /// warp's local linear part, not only its centre or ends (review of upstream #3550).
    #[test]
    fn attaching_an_old_gradient_keeps_its_region() {
        let s = warped();
        let frame = Frame::new(300, 200, &s, false);
        for shape in [
            MaskShape::Radial { center: Point::new(0.3, 0.35), rx: 0.18, ry: 0.07, angle: 30.0, feather: 30.0, invert: false },
            MaskShape::Linear { start: Point::new(0.2, 0.25), end: Point::new(0.45, 0.6) },
        ] {
            let mut old = mask(shape.clone());
            old.on_photo = false;
            let mut on = old.clone();
            attach(&mut on, &frame);
            // what moving the points alone would give
            let mut naive = old.clone();
            naive.on_photo = true;
            remap(&mut naive, &|p| frame.for_mask(true).norm_to_mask(p), &|p| frame.for_mask(true).mask_to_norm(p), 0.0, true);
            let (mean, max) = alpha_diff(&old, &on, &s);
            let (naive_mean, naive_max) = alpha_diff(&old, &naive, &s);
            // (the warp isn't linear across the whole gradient: a little is left at its far edge)
            assert!(mean < 0.01, "{shape:?}: mean {mean}, max {max}");
            assert!(naive_mean > 1.5 * mean && naive_max > 2.0 * max, "{shape:?}: points alone {naive_mean} / {naive_max} vs {mean} / {max}");
        }
    }

    /// Where a zoomed-in pass's new box reaches past what it covered (a turned box's corners), it
    /// takes the whole-photo selection (review of upstream #3550).
    #[test]
    fn a_moved_detail_pass_takes_the_whole_selection_past_its_own_area() {
        const SIDE: usize = 16;
        let mut s = DevelopSettings::default();
        s.geometry.rotate = 20.0;
        let frame = Frame::new(300, 200, &s, false);
        for whole in [8.0f32, -8.0] {
            let detail = SegMask::from_logits_in(SIDE, &[8.0; SIDE * SIDE], [0.4, 0.4, 0.6, 0.6]);
            let coarse = SegMask::from_logits(SIDE, &[whole; SIDE * SIDE]);
            let mut m =
                mask(MaskShape::Object { hint: vec![Point::new(0.5, 0.5)], exclude: Vec::new(), seg: Some(coarse), detail: vec![detail], edge: 0.0 });
            m.on_photo = false;
            attach(&mut m, &frame);
            let MaskShape::Object { detail, .. } = &m.components[0].shape else { panic!() };
            let g = SegGrid::new(&detail[0]).unwrap();
            let b = detail[0].bounds().unwrap();
            // a corner of the new box is outside the turned patch: the whole-photo selection's sign
            let inset = |t: f64| Point::new(b[0] + t * (b[2] - b[0]), b[1] + t * (b[3] - b[1]));
            let corner = g.logit(inset(0.03));
            assert!((corner > 0.0) == (whole > 0.0), "whole {whole}: corner {corner}");
            assert!(g.logit(inset(0.5)) > 0.0, "whole {whole}: the patch itself stays selected");
        }
    }

    /// The box around a mapped rectangle holds the whole bent edge, also off the centre lines
    /// (review of upstream #3550).
    #[test]
    fn a_mapped_box_holds_its_bent_edges() {
        let mut s = DevelopSettings::default();
        s.optics.distortion = -80.0;
        let f = Frame::new(300, 200, &s, false).for_mask(true).into_owned();
        let fwd = |p: Point| f.norm_to_mask(p);
        let r = [0.2, 0.1, 0.9, 0.4];
        let b = map_rect(r, &fwd);
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for i in 0..=2000 {
            let t = i as f64 / 2000.0;
            let (x, y) = (r[0] + t * (r[2] - r[0]), r[1] + t * (r[3] - r[1]));
            for q in [(x, r[1]), (x, r[3]), (r[0], y), (r[2], y)] {
                let p = fwd(Point::new(q.0, q.1));
                (x0, y0, x1, y1) = (x0.min(p.x), y0.min(p.y), x1.max(p.x), y1.max(p.y));
            }
        }
        let want = [x0.clamp(0.0, 1.0), y0.clamp(0.0, 1.0), x1.clamp(0.0, 1.0), y1.clamp(0.0, 1.0)];
        for k in 0..4 {
            assert!((b[k] - want[k]).abs() < 5e-4, "{b:?} vs {want:?}");
        }
    }

    /// Every orientation but Normal, with where it takes the point (x, y) of the unit square, worked
    /// out by hand (the EXIF orientations: a mirror, then quarter turns clockwise).
    fn turns_with_places(p: Point) -> [(Orientation, Point); 7] {
        let (x, y) = (p.x, p.y);
        [
            (Orientation::FlipH, Point::new(1.0 - x, y)),
            (Orientation::Rotate180, Point::new(1.0 - x, 1.0 - y)),
            (Orientation::FlipV, Point::new(x, 1.0 - y)),
            (Orientation::Transpose, Point::new(y, x)),
            (Orientation::Rotate90, Point::new(1.0 - y, x)),
            (Orientation::Transverse, Point::new(1.0 - y, 1.0 - x)),
            (Orientation::Rotate270, Point::new(y, 1.0 - x)),
        ]
    }

    fn near(a: Point, b: Point, tol: f64) -> bool {
        (a.x - b.x).abs() < tol && (a.y - b.y).abs() < tol
    }

    /// A mask with one component of every shape that stores a selection or a place, each at `p`
    /// (the shapes with none: a gradient's numbers are checked by the other tests).
    fn mask_with_every_stored_place(p: Point) -> Mask {
        Mask {
            components: vec![
                comp(MaskShape::Object { hint: vec![p], exclude: vec![p], seg: Some(seg_at(p)), detail: vec![], edge: 0.0 }),
                comp(MaskShape::Prompt { text: "x".into(), seg: Some(seg_at(p)), detail: vec![], edge: 0.0 }),
                comp(MaskShape::People { person: 1, parts: vec!["Hair".into()], who: None, seg: Some(seg_at(p)) }),
                comp(MaskShape::Concept { name: "dress".into(), seg: Some(seg_at(p)) }),
                comp(MaskShape::ColorRange {
                    samples: vec![[0.5, 0.1, 0.1]; 3],
                    refine: 50.0,
                    // a click, an area, and the place of a sample picked before pins existed
                    areas: vec![[p.x, p.y, p.x, p.y], [p.x, p.y, p.x + 0.1, p.y + 0.2], lcc_develop::UNKNOWN_COLOR_AREA],
                }),
            ],
            ..Default::default()
        }
    }

    /// Each stored selection's matte and each pin is checked at `want` (within the grid's step).
    fn assert_stored_places_at(m: &Mask, want: Point, what: &str) {
        let seg_of = |c: usize| match &m.components[c].shape {
            MaskShape::Object { seg, .. } | MaskShape::Prompt { seg, .. } | MaskShape::People { seg, .. } | MaskShape::Concept { seg, .. } => {
                seg.clone().unwrap()
            }
            other => panic!("{other:?}"),
        };
        for (c, name) in [(0, "Object"), (1, "Prompt"), (2, "People"), (3, "Concept")] {
            let got = centre_of(&seg_of(c));
            assert!(near(got, want, 0.04), "{what}: the {name} matte is at {got:?}, not {want:?}");
        }
        let MaskShape::Object { hint, exclude, .. } = &m.components[0].shape else { panic!() };
        assert!(near(hint[0], want, 1e-9) && near(exclude[0], want, 1e-9), "{what}: the Object clicks are at {hint:?} / {exclude:?}, not {want:?}");
        let MaskShape::ColorRange { areas, .. } = &m.components[4].shape else { panic!() };
        assert!(near(Point::new(areas[0][0], areas[0][1]), want, 1e-9), "{what}: the pin of a click is at {:?}, not {want:?}", areas[0]);
        assert_eq!(areas[0][0], areas[0][2], "{what}: a click stays a point");
        assert_eq!(areas[0][1], areas[0][3], "{what}: a click stays a point");
        assert_eq!(areas[2], lcc_develop::UNKNOWN_COLOR_AREA, "{what}: a sample with no place keeps none");
    }

    /// Rotate Left / Right, a mirror or a sync's orientation change follows into every stored
    /// selection and pin (review: People, Concept and Colour Range pins were left in the old
    /// orientation), checked with a place that is on neither diagonal nor centre line.
    #[test]
    fn every_stored_selection_and_pin_turns_with_the_photo() {
        let p = Point::new(0.2, 0.3);
        for (o, want) in turns_with_places(p) {
            let mut m = mask_with_every_stored_place(p);
            turn(&mut m, o);
            assert_stored_places_at(&m, want, &format!("{o:?}"));
            // an area's pin is the box of what it was
            let MaskShape::ColorRange { areas, .. } = &m.components[4].shape else { panic!() };
            let (a, b) = (turns_with_places(Point::new(p.x, p.y)), turns_with_places(Point::new(p.x + 0.1, p.y + 0.2)));
            let (u, v) = (a.iter().find(|t| t.0 == o).unwrap().1, b.iter().find(|t| t.0 == o).unwrap().1);
            let want_box = [u.x.min(v.x), u.y.min(v.y), u.x.max(v.x), u.y.max(v.y)];
            assert!((0..4).all(|k| (areas[1][k] - want_box[k]).abs() < 1e-9), "{o:?}: {:?} vs {want_box:?}", areas[1]);
        }
    }

    /// The same under `attach`: a stored People / Concept matte and a pin stay on the content they
    /// were on when the mask goes onto the photo.
    #[test]
    fn attaching_moves_every_stored_selection_and_pin() {
        let s = warped();
        let frame = Frame::new(300, 200, &s, false);
        let p = Point::new(0.15, 0.8);
        let mut m = mask_with_every_stored_place(p);
        m.on_photo = false;
        attach(&mut m, &frame);
        let on = frame.for_mask(true);
        // each place, put back through the warp, is where it was drawn
        let back = |q: Point| on.mask_to_norm(q);
        for (c, name) in [(0, "Object"), (1, "Prompt"), (2, "People"), (3, "Concept")] {
            let (MaskShape::Object { seg, .. } | MaskShape::Prompt { seg, .. } | MaskShape::People { seg, .. } | MaskShape::Concept { seg, .. }) =
                &m.components[c].shape
            else {
                panic!()
            };
            let at = back(centre_of(seg.as_ref().unwrap()));
            assert!(near(at, p, 0.04), "the {name} matte is at {at:?}, not {p:?}");
        }
        let MaskShape::ColorRange { areas, .. } = &m.components[4].shape else { panic!() };
        let pin = back(Point::new(areas[0][0], areas[0][1]));
        assert!(near(pin, p, 1e-6), "the pin is at {pin:?}, not {p:?}");
        // (the warp moves it by more than the matte check's tolerance, so a matte left where it was fails)
        assert!((areas[0][0] - p.x).hypot(areas[0][1] - p.y) > 0.06, "the warp moved it on the photo: {:?}", areas[0]);
        assert_eq!(areas[2], lcc_develop::UNKNOWN_COLOR_AREA);
    }

    /// An Object's include and exclude clicks turn with the photo (review of the tests: nothing
    /// pinned them), the one a click's place is read from.
    #[test]
    fn object_clicks_turn_with_the_photo() {
        let (inc, exc) = (Point::new(0.2, 0.3), Point::new(0.6, 0.1));
        let mut m = mask(MaskShape::Object { hint: vec![inc], exclude: vec![exc], seg: None, detail: vec![], edge: 0.0 });
        turn(&mut m, Orientation::Rotate90);
        let MaskShape::Object { hint, exclude, .. } = &m.components[0].shape else { panic!() };
        // a quarter turn clockwise: (x, y) → (1 − y, x)
        assert!(near(hint[0], Point::new(0.7, 0.2), 1e-9), "{hint:?}");
        assert!(near(exclude[0], Point::new(0.9, 0.6), 1e-9), "{exclude:?}");
    }

    /// A mirror negates a radial's angle (it is clockwise on screen), and every orientation leaves
    /// the ellipse's long axis where the turned photo has it; turning back restores it (review of
    /// the tests: only the two quarter turns were exercised).
    #[test]
    fn a_radials_angle_follows_every_orientation() {
        let (p, angle) = (Point::new(0.2, 0.3), 10.0f64);
        for (o, want) in turns_with_places(p) {
            let mut m = mask(MaskShape::Radial { center: p, rx: 0.2, ry: 0.05, angle, feather: 50.0, invert: false });
            turn(&mut m, o);
            let MaskShape::Radial { center, angle: got, .. } = &m.components[0].shape else { panic!() };
            assert!(near(*center, want, 1e-9), "{o:?}: {center:?} vs {want:?}");
            // the long axis' direction (clockwise on screen, y down) carried through the orientation's
            // own linear part: where the point (1, 0) and (0, 0) go
            let (a, b) = (o.map(1.0, 0.0, 1.0, 1.0), o.map(0.0, 0.0, 1.0, 1.0));
            let (lx, ly) = (a.0 - b.0, a.1 - b.1);
            let (s, c) = angle.to_radians().sin_cos();
            let want_dir = (lx * c + (o.map(0.0, 1.0, 1.0, 1.0).0 - b.0) * s, ly * c + (o.map(0.0, 1.0, 1.0, 1.0).1 - b.1) * s);
            let want_deg = want_dir.1.atan2(want_dir.0).to_degrees();
            // (an ellipse looks the same turned half a turn)
            let diff = (got - want_deg).rem_euclid(180.0);
            assert!(diff < 1e-9 || 180.0 - diff < 1e-9, "{o:?}: angle {got}, the axis points {want_deg}");
            assert!((-180.0..=180.0).contains(got), "{o:?}: {got}");
            turn(&mut m, o.inverse());
            let MaskShape::Radial { center, angle: back, .. } = &m.components[0].shape else { panic!() };
            assert!(near(*center, p, 1e-9) && (back - angle).abs() < 1e-9, "{o:?} and back: {center:?} {back}");
        }
    }

    /// A gradient anchored to a selection's box turns inside it with the box: the gradient placed
    /// from the turned recipe is the placed one turned, in every orientation (the recipe was left
    /// unturned, so a copy to another photo, or a recompute that moved the box, put it back in the
    /// old orientation).
    #[test]
    fn an_anchored_gradient_and_its_box_turn_together() {
        use lcc_develop::recipe::{Anchor, AnchorTo};
        let s = DevelopSettings::default();
        let bounds = [0.15, 0.2, 0.55, 0.9];
        let shapes = [
            MaskShape::Radial { center: Point::new(0.3, 0.6), rx: 0.5, ry: 0.15, angle: 20.0, feather: 40.0, invert: false },
            MaskShape::Linear { start: Point::new(0.1, 0.8), end: Point::new(0.35, 0.2) },
        ];
        for recipe in shapes {
            for (o, _) in turns_with_places(Point::new(0.0, 0.0)) {
                let (w, h) = (300usize, 200usize);
                let (_, quarters) = o.to_parts();
                let (nw, nh) = if quarters % 2 == 1 { (h, w) } else { (w, h) };
                let anchor = Anchor { to: AnchorTo::Subject, shape: recipe.clone(), bounds: Some(bounds) };
                let placed = anchor.placed(w as f64 / h as f64).unwrap();
                // the placed gradient turned alone: the reference
                let mut want = mask(placed);
                turn(&mut want, o);
                // the anchored component turned (box and recipe), then placed on the turned photo
                let mut m = mask(recipe.clone());
                m.components[0].anchor = Some(anchor);
                turn(&mut m, o);
                let a = m.components[0].anchor.clone().unwrap();
                let turned_box = a.bounds.unwrap();
                assert!(turned_box.iter().all(|v| (0.0..=1.0).contains(v)), "{o:?}: {turned_box:?}");
                let got = mask(a.placed(nw as f64 / nh as f64).unwrap());
                let (mean, max) = alpha_diff_in(&want, &got, &s, (nw, nh));
                assert!(mean < 1e-4 && max < 1e-2, "{o:?} {recipe:?}: the recipe placed from the turned box differs: mean {mean}, max {max}");
                // and the box itself is the old one turned
                let (u, v) = (o.map(bounds[0], bounds[1], 1.0, 1.0), o.map(bounds[2], bounds[3], 1.0, 1.0));
                let want_box = [u.0.min(v.0), u.1.min(v.1), u.0.max(v.0), u.1.max(v.1)];
                assert!((0..4).all(|k| (turned_box[k] - want_box[k]).abs() < 1e-9), "{o:?}: {turned_box:?} vs {want_box:?}");
            }
        }
    }

    /// Where a resampled selection reaches past what it covered and there is no whole-photo
    /// selection to take, it selects nothing (a strongly negative logit, not the half-selected 0).
    #[test]
    fn past_what_a_grid_covered_nothing_is_selected() {
        const SIDE: usize = 16;
        let (cx, cy) = (0.5f64, 0.5f64);
        let turn20 = 20f64.to_radians();
        let rot = |p: Point, a: f64| {
            let (s, c) = a.sin_cos();
            Point::new(cx + (p.x - cx) * c - (p.y - cy) * s, cy + (p.x - cx) * s + (p.y - cy) * c)
        };
        let (fwd, back) = (|p: Point| rot(p, turn20), |p: Point| rot(p, -turn20));
        let patch = SegMask::from_logits_in(SIDE, &[8.0; SIDE * SIDE], [0.4, 0.4, 0.6, 0.6]);
        let moved = moved(&patch, &fwd, &back, None).unwrap();
        let g = SegGrid::new(&moved).unwrap();
        let b = moved.bounds().unwrap();
        let inset = |t: f64| Point::new(b[0] + t * (b[2] - b[0]), b[1] + t * (b[3] - b[1]));
        // the new box's corner is outside the turned patch
        assert!(g.logit(inset(0.02)) < -4.0, "the corner: {}", g.logit(inset(0.02)));
        assert!(g.logit(inset(0.5)) > 4.0, "the patch itself stays selected");
    }
}
