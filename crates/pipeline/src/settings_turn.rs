//! Following a turn or flip of the photo (Rotate Left / Right, Auto Orient, a sync or paste that
//! changes the orientation) in every store of coordinates the settings keep on the oriented photo.
//!
//! [`turn_stores`] is the one place that lists them; a store that is added to the settings and keeps
//! places of the oriented frame has to be turned here, and the test next to it sets every one to a
//! value no turn leaves alone and checks each against what the render shows:
//!
//! - the crop (rectangle, locked aspect, straighten angle);
//! - the masks ([`crate::mask_space::turn`]);
//! - the spots (target points and the stroke their generated fills were made for, the source offset);
//! - the red-eye corrections (centre, radii, pet-eye catchlight);
//! - Lens Blur's focus point and brush strokes;
//! - Guided Upright's guides, the stored Upright homography (Lightroom's too) and the Transform
//!   sliders, which act along the axes of the oriented image.
//!
//! What is not here keeps no place of the oriented frame: the skin and retouch analyses name the
//! orientation they were made for and are made again, a generated fill's pixels are placed on the
//! EXIF-oriented source ([`crate::genpatch`]), and the output flips come after the orientation.
//!
//! Sources: own design.

use lcc_develop::{BrushStroke, DevelopSettings, Geometry};
use lcc_geom::{Homography, Orientation, Point};

/// A turn or flip of the oriented photo, as the maps its stores need.
struct Turn {
    o: Orientation,
    /// Its linear part (a signed permutation): the image of a vector.
    l: [[f64; 2]; 2],
    /// The width and height trade places.
    swaps: bool,
}

impl Turn {
    fn new(o: Orientation) -> Turn {
        let (_, quarters) = o.to_parts();
        let at = |x, y| o.map(x, y, 1.0, 1.0);
        let (o0, ex, ey) = (at(0.0, 0.0), at(1.0, 0.0), at(0.0, 1.0));
        Turn { o, l: [[ex.0 - o0.0, ey.0 - o0.0], [ex.1 - o0.1, ey.1 - o0.1]], swaps: quarters % 2 == 1 }
    }

    /// A position of the unit square (the oriented photo, normalized).
    fn point(&self, p: Point) -> Point {
        let (x, y) = self.o.map(p.x, p.y, 1.0, 1.0);
        Point::new(x, y)
    }

    /// A displacement (a source offset, a catchlight's place from the pupil, in whatever square-sided
    /// units it is in): the linear part only.
    fn vector(&self, v: Point) -> Point {
        Point::new(self.l[0][0] * v.x + self.l[0][1] * v.y, self.l[1][0] * v.x + self.l[1][1] * v.y)
    }

    fn det(&self) -> f64 {
        self.l[0][0] * self.l[1][1] - self.l[0][1] * self.l[1][0]
    }

    /// `h` (a homography of the oriented photo's normalized coordinates) in the turned photo's.
    fn homography_normalized(&self, h: &Homography) -> Option<Homography> {
        let t0 = self.point(Point::new(0.0, 0.0));
        let [[a, b], [c, d]] = self.l;
        conjugate(h, &Homography([a, b, t0.x, c, d, t0.y, 0.0, 0.0, 1.0]))
    }

    /// `h` (a homography of centred coordinates, `(p − centre) / (long edge / 2)`) in the turned photo's:
    /// the long edge and the centre stay, so only the linear part acts.
    fn homography_centred(&self, h: &Homography) -> Option<Homography> {
        let [[a, b], [c, d]] = self.l;
        conjugate(h, &Homography([a, b, 0.0, c, d, 0.0, 0.0, 0.0, 1.0]))
    }

    /// The Transform sliders, in the turned photo's axes. A keystone is a virtual camera turn: the
    /// vertical slider tilts about the photo's horizontal axis and the horizontal one about its vertical
    /// axis, so a turn that swaps the axes swaps them (with the signs the turn gives), and a mirror
    /// reverses the sense of a tilt. Rotate keeps its sense through a turn and reverses through a mirror;
    /// Aspect stretches along the vertical axis, which a swap makes the horizontal one; the offsets are a
    /// displacement (Offset X + moves right, Offset Y + moves up). Both keystone sliders at once do not
    /// commute with a swap (the camera turns in another order): the result then differs, to the second order
    /// of the two tilts, from what the turned photo's sliders can express.
    fn transform(&self, g: &mut Geometry) {
        let [[a, b], [c, d]] = self.l;
        let det = self.det();
        // the sliders as camera tilts about the x axis (beta, Vertical) and the y axis (alpha, Horizontal) as
        // `transform::manual` builds them: a tilt about an axis turns to a tilt about that axis' image, by the same
        // angle with the handedness of the turn
        let (alpha, beta) = (g.horizontal, -g.vertical);
        let (sx, sy) = if self.swaps { (c, b) } else { (a, d) };
        let (new_alpha, new_beta) = if self.swaps { (det * sx * beta, det * sy * alpha) } else { (det * sy * alpha, det * sx * beta) };
        g.horizontal = new_alpha;
        g.vertical = -new_beta;
        g.rotate *= det;
        if self.swaps {
            g.aspect = -g.aspect;
        }
        // the offsets as a displacement of the centred image (x right, y down), turned
        let moved = self.vector(Point::new(g.offset_x, -g.offset_y));
        g.offset_x = moved.x;
        g.offset_y = -moved.y;
    }
}

/// `t · h · t⁻¹`; `None` when `t` has no inverse or the result is not a number.
fn conjugate(h: &Homography, t: &Homography) -> Option<Homography> {
    let r = t.mul(h).mul(&t.inverse()?);
    r.0.iter().all(|v| v.is_finite()).then_some(r)
}

fn turn_strokes(strokes: &mut [BrushStroke], t: &Turn) {
    for p in strokes.iter_mut().flat_map(|s| s.points.iter_mut()) {
        *p = t.point(*p);
    }
}

/// `after` is `before` edited (a paste or sync) so that its orientation is `before`'s turned by `o`: the stores it kept
/// from `before` (equal to `before`'s) follow the turn, the ones the edit brought in are left as they came. The crop,
/// which comes with the orientation, and the masks ([`crate::mask_space::turn`], moved by the caller, whose kept test
/// is per mask) are not looked at.
pub fn follow_kept(before: &DevelopSettings, after: &mut DevelopSettings, o: Orientation) {
    if o == Orientation::Normal {
        return;
    }
    let mut turned = before.clone();
    turn_stores(&mut turned, o);
    if after.spots == before.spots {
        after.spots = turned.spots;
    }
    if after.red_eye == before.red_eye {
        after.red_eye = turned.red_eye;
    }
    if after.lens_blur == before.lens_blur {
        after.lens_blur = turned.lens_blur;
    }
    let (a, b, t) = (&mut after.geometry, &before.geometry, &turned.geometry);
    if a.guides == b.guides {
        a.guides.clone_from(&t.guides);
    }
    if a.upright_transform == b.upright_transform {
        a.upright_transform = t.upright_transform;
    }
    if a.lrc_upright == b.lrc_upright {
        a.lrc_upright = t.lrc_upright;
    }
    // (the sliders go together: a turn mixes them)
    let sliders = |g: &Geometry| [g.vertical, g.horizontal, g.rotate, g.aspect, g.scale, g.offset_x, g.offset_y].map(f64::to_bits);
    if sliders(a) == sliders(b) {
        (a.vertical, a.horizontal, a.rotate, a.aspect, a.scale, a.offset_x, a.offset_y) =
            (t.vertical, t.horizontal, t.rotate, t.aspect, t.scale, t.offset_x, t.offset_y);
    }
}

/// Follow the turn or flip `o` of the oriented photo in every store of `d` that keeps coordinates of it
/// (see the module doc). The orientation itself is the caller's: it is `d.orientation.then(o)`.
pub fn turn_stores(d: &mut DevelopSettings, o: Orientation) {
    if o == Orientation::Normal {
        return;
    }
    let t = Turn::new(o);
    // the crop lives in the oriented frame, so it turns with the image (else it keeps the old width and height
    // and cuts the photo); a locked aspect swaps with the sides, a straighten angle reverses through a mirror
    d.crop.geometry.rect = o.map_norm_rect(d.crop.geometry.rect);
    d.crop.geometry.angle *= t.det();
    if t.swaps {
        d.crop.aspect = d.crop.aspect.map(|(w, h)| (h, w));
    }
    for m in &mut d.masks {
        crate::mask_space::turn(m, o);
    }
    for s in &mut d.spots {
        s.map_points(|p| t.point(p));
        s.source_offset = s.source_offset.map(|v| t.vector(v));
    }
    for e in &mut d.red_eye {
        e.center = t.point(e.center);
        if t.swaps {
            std::mem::swap(&mut e.rx, &mut e.ry);
        }
        e.catchlight = e.catchlight.map(|v| t.vector(v));
    }
    d.lens_blur.focus = d.lens_blur.focus.map(|p| t.point(p));
    turn_strokes(&mut d.lens_blur.focus_strokes, &t);
    turn_strokes(&mut d.lens_blur.blur_strokes, &t);
    let g = &mut d.geometry;
    for (a, b) in &mut g.guides {
        (*a, *b) = (t.point(*a), t.point(*b));
    }
    // (a stored homography that cannot be turned is dropped: the analysis is made again)
    g.upright_transform = g.upright_transform.and_then(|h| t.homography_centred(&h));
    g.lrc_upright = g.lrc_upright.and_then(|h| t.homography_normalized(&h));
    t.transform(g);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::Frame;
    use lcc_develop::{GenFill, GenStroke, LensBlur, MaskComponent, MaskOp, MaskShape, RedEye, Spot, SpotMode, Upright};
    use lcc_geom::Rect;

    const SIZE: (usize, usize) = (300, 200);

    /// Where each orientation but Normal takes the point (x, y) of the unit square, worked out by hand
    /// (a mirror, then quarter turns clockwise; the same table as the masks' tests).
    fn places(p: Point) -> [(Orientation, Point); 7] {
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

    /// Where `o` takes `p`, from the hand-worked table.
    fn at(o: Orientation, p: Point) -> Point {
        places(p).into_iter().find(|(k, _)| *k == o).map(|(_, q)| q).expect("an orientation but Normal")
    }

    /// Where `o` takes the displacement `v`, from the same table.
    fn displaced(o: Orientation, v: Point) -> Point {
        let (a, b) = (at(o, Point::new(0.4, 0.4)), at(o, Point::new(0.4 + v.x, 0.4 + v.y)));
        Point::new(b.x - a.x, b.y - a.y)
    }

    /// Whether `o` reverses the sense of rotation (a mirror), from the table: the turn of a unit vector
    /// along x to y.
    fn mirrors(o: Orientation) -> bool {
        let (x, y) = (displaced(o, Point::new(0.1, 0.0)), displaced(o, Point::new(0.0, 0.1)));
        x.x * y.y - x.y * y.x < 0.0
    }

    fn swaps(o: Orientation) -> bool {
        let v = displaced(o, Point::new(0.1, 0.0));
        v.x.abs() < 1e-9
    }

    fn near(a: Point, b: Point, tol: f64) -> bool {
        (a.x - b.x).abs() < tol && (a.y - b.y).abs() < tol
    }

    fn comp(shape: MaskShape) -> MaskComponent {
        MaskComponent { anchor: None, name: None, op: MaskOp::Add, invert: false, shape }
    }

    fn stroke(points: &[Point]) -> BrushStroke {
        BrushStroke { points: points.to_vec(), ..Default::default() }
    }

    /// A homography near the identity in centred coordinates that no turn leaves alone.
    const SKEWED: Homography = Homography([1.0, 0.05, 0.02, 0.03, 0.98, -0.01, 0.1, -0.07, 1.0]);

    /// Settings with every store a turn must follow set to a value no turn leaves alone (nothing on a
    /// centre line or a diagonal, no radii or sliders that agree).
    fn every_store() -> DevelopSettings {
        let mut d = DevelopSettings::default();
        d.crop.geometry.rect = Rect::new(0.1, 0.2, 0.6, 0.9);
        d.crop.geometry.angle = 7.0;
        d.crop.aspect = Some((300, 200));
        d.masks = vec![lcc_develop::Mask {
            id: 1,
            components: vec![comp(MaskShape::Radial { center: Point::new(0.2, 0.3), rx: 0.2, ry: 0.05, angle: 10.0, feather: 50.0, invert: false })],
            ..Default::default()
        }];
        let target = vec![Point::new(0.2, 0.3), Point::new(0.25, 0.4)];
        let mut spot =
            Spot { mode: SpotMode::Generate, points: target.clone(), size: 0.02, source_offset: Some(Point::new(0.1, -0.05)), ..Default::default() };
        spot.generated = Some(GenFill {
            id: "00000000000000a1".into(),
            variants: 1,
            stroke: spot.stroke_key(),
            made_for: Some(GenStroke { points: target, size: 0.02 }),
            scale: 1.0,
            ..Default::default()
        });
        d.spots = vec![spot, Spot { points: vec![Point::new(0.7, 0.9)], ..Default::default() }];
        d.red_eye = vec![RedEye {
            center: Point::new(0.3, 0.6),
            rx: 0.03,
            ry: 0.015,
            pet: true,
            catchlight: Some(Point::new(0.4, -0.3)),
            ..Default::default()
        }];
        d.lens_blur = LensBlur {
            focus: Some(Point::new(0.7, 0.2)),
            focus_strokes: vec![stroke(&[Point::new(0.1, 0.8), Point::new(0.2, 0.7)])],
            blur_strokes: vec![stroke(&[Point::new(0.9, 0.1)])],
            ..Default::default()
        };
        d.geometry.upright = Upright::Full;
        d.geometry.guides = vec![(Point::new(0.1, 0.2), Point::new(0.15, 0.9)), (Point::new(0.3, 0.1), Point::new(0.95, 0.12))];
        d.geometry.upright_transform = Some(SKEWED);
        d.geometry.lrc_upright = Some(Homography([1.0, 0.04, 0.01, -0.02, 1.02, 0.03, 0.05, -0.04, 1.0]));
        d.geometry.vertical = 30.0;
        d.geometry.horizontal = -20.0;
        d.geometry.rotate = 5.0;
        d.geometry.aspect = 12.0;
        d.geometry.scale = 110.0;
        d.geometry.offset_x = 8.0;
        d.geometry.offset_y = -3.0;
        d
    }

    /// Each store of `d`, turned by `o` from `before`, is what the hand-worked maps say, and a locked
    /// aspect and the radii swap with the sides.
    fn assert_follows(before: &DevelopSettings, d: &DevelopSettings, o: Orientation) {
        let what = |s: &str| format!("{o:?}: {s}");
        // the crop
        let r = before.crop.geometry.rect;
        let (a, b) = (at(o, Point::new(r.x0, r.y0)), at(o, Point::new(r.x1, r.y1)));
        let want = Rect::from_points(a, b);
        let got = d.crop.geometry.rect;
        assert!(
            near(Point::new(got.x0, got.y0), Point::new(want.x0, want.y0), 1e-9)
                && near(Point::new(got.x1, got.y1), Point::new(want.x1, want.y1), 1e-9),
            "{}",
            what("crop")
        );
        let want_aspect = if swaps(o) { before.crop.aspect.map(|(w, h)| (h, w)) } else { before.crop.aspect };
        assert_eq!(d.crop.aspect, want_aspect, "{}", what("aspect"));
        let sign = if mirrors(o) { -1.0 } else { 1.0 };
        assert!((d.crop.geometry.angle - sign * before.crop.geometry.angle).abs() < 1e-9, "{}", what("straighten angle"));
        // masks
        let (MaskShape::Radial { center: c0, .. }, MaskShape::Radial { center: c1, .. }) =
            (&before.masks[0].components[0].shape, &d.masks[0].components[0].shape)
        else {
            panic!()
        };
        assert!(near(*c1, at(o, *c0), 1e-9), "{}", what("mask"));
        // spots: points, the stroke a fill was made for (so the fill still shows) and the source offset
        for (s0, s1) in before.spots.iter().zip(&d.spots) {
            for (p0, p1) in s0.points.iter().zip(&s1.points) {
                assert!(near(*p1, at(o, *p0), 1e-9), "{}", what("spot point"));
            }
            assert_eq!(s0.shown_gen().is_some(), s1.shown_gen().is_some(), "{}", what("a shown fill stays shown"));
            assert_eq!(s1.source_offset.map(|v| (v.x, v.y)).is_some(), s0.source_offset.is_some());
            if let (Some(v0), Some(v1)) = (s0.source_offset, s1.source_offset) {
                assert!(near(v1, displaced(o, v0), 1e-9), "{}", what("source offset"));
            }
            if let (Some(g0), Some(g1)) = (&s0.generated, &s1.generated) {
                let (f0, f1) = (g0.made_for.as_ref().unwrap(), g1.made_for.as_ref().unwrap());
                assert!(f0.points.iter().zip(&f1.points).all(|(p0, p1)| near(*p1, at(o, *p0), 1e-9)), "{}", what("the fill's stroke"));
            }
        }
        // red eye
        let (e0, e1) = (before.red_eye[0], d.red_eye[0]);
        assert!(near(e1.center, at(o, e0.center), 1e-9), "{}", what("red-eye centre"));
        let (rx, ry) = if swaps(o) { (e0.ry, e0.rx) } else { (e0.rx, e0.ry) };
        assert!((e1.rx - rx).abs() < 1e-12 && (e1.ry - ry).abs() < 1e-12, "{}", what("red-eye radii"));
        assert!(near(e1.catchlight.unwrap(), displaced(o, e0.catchlight.unwrap()), 1e-9), "{}", what("catchlight"));
        // Lens Blur
        assert!(near(d.lens_blur.focus.unwrap(), at(o, before.lens_blur.focus.unwrap()), 1e-9), "{}", what("focus"));
        for (s0, s1) in before
            .lens_blur
            .focus_strokes
            .iter()
            .chain(&before.lens_blur.blur_strokes)
            .zip(d.lens_blur.focus_strokes.iter().chain(&d.lens_blur.blur_strokes))
        {
            assert!(s0.points.iter().zip(&s1.points).all(|(p0, p1)| near(*p1, at(o, *p0), 1e-9)), "{}", what("brush stroke"));
        }
        // guides
        for ((a0, b0), (a1, b1)) in before.geometry.guides.iter().zip(&d.geometry.guides) {
            assert!(near(*a1, at(o, *a0), 1e-9) && near(*b1, at(o, *b0), 1e-9), "{}", what("guide"));
        }
    }

    /// Every store follows every turn and mirror (the places, radii, aspect and offsets against the
    /// hand-worked maps).
    #[test]
    fn every_store_follows_every_orientation() {
        let before = every_store();
        for (o, _) in places(Point::new(0.0, 0.0)) {
            let mut d = before.clone();
            turn_stores(&mut d, o);
            assert_follows(&before, &d, o);
        }
    }

    /// Rotate Right and Rotate Left, one quarter turn at a time: after each the stores are where the hand-worked
    /// maps put them for the turns so far, and after four they are back (a mirror twice too). A store that a
    /// turn missed would come back "unchanged" without ever following, so each step is checked, not the end alone.
    #[test]
    fn four_quarter_turns_are_the_identity_and_each_follows() {
        let before = every_store();
        for (cw, so_far) in [
            (true, [Orientation::Rotate90, Orientation::Rotate180, Orientation::Rotate270]),
            (false, [Orientation::Rotate270, Orientation::Rotate180, Orientation::Rotate90]),
        ] {
            let mut d = before.clone();
            for o in so_far {
                turn_stores(&mut d, Orientation::Normal.rotated(cw));
                assert_follows(&before, &d, o);
            }
            turn_stores(&mut d, Orientation::Normal.rotated(cw));
            assert_same(&before, &d, if cw { "four turns right" } else { "four turns left" });
        }
        for m in [Orientation::FlipH, Orientation::FlipV, Orientation::Transpose, Orientation::Transverse, Orientation::Rotate180] {
            let mut d = before.clone();
            turn_stores(&mut d, m);
            turn_stores(&mut d, m);
            assert_same(&before, &d, &format!("{m:?} twice"));
        }
    }

    /// `a` and `b` agree to rounding in every number the turn can reach (their JSON, numbers to 1e-9).
    fn assert_same(a: &DevelopSettings, b: &DevelopSettings, what: &str) {
        fn walk(path: &str, a: &serde_json::Value, b: &serde_json::Value, what: &str) {
            use serde_json::Value::*;
            match (a, b) {
                // (a generated fill's stroke key is a hash of the points' bits: it follows them, whatever the rounding;
                // that a fill that showed still shows is checked on its own)
                _ if path.ends_with(".generated.stroke") => {}
                (Number(x), Number(y)) => {
                    let (x, y) = (x.as_f64().unwrap_or(f64::NAN), y.as_f64().unwrap_or(f64::NAN));
                    assert!((x - y).abs() <= 1e-9 * (1.0 + x.abs()), "{what}: {path}: {x} vs {y}");
                }
                (Array(x), Array(y)) => {
                    assert_eq!(x.len(), y.len(), "{what}: {path}");
                    x.iter().zip(y).enumerate().for_each(|(i, (x, y))| walk(&format!("{path}[{i}]"), x, y, what));
                }
                (Object(x), Object(y)) => {
                    assert_eq!(x.keys().collect::<Vec<_>>(), y.keys().collect::<Vec<_>>(), "{what}: {path}");
                    x.iter().for_each(|(k, v)| walk(&format!("{path}.{k}"), v, &y[k], what));
                }
                _ => assert_eq!(a, b, "{what}: {path}"),
            }
        }
        walk("", &serde_json::to_value(a).unwrap(), &serde_json::to_value(b).unwrap(), what);
    }

    /// The settings turned by `o` from `s`, with the orientation the turn gives.
    fn turned(s: &DevelopSettings, o: Orientation) -> DevelopSettings {
        let mut d = s.clone();
        turn_stores(&mut d, o);
        d.orientation = s.orientation.then(o);
        d
    }

    /// A photo's Upright and Transform put the same content where the turned photo's do: a point of the
    /// transformed image, turned, reads the same place of the EXIF-oriented source through the turned
    /// settings as the point did through the old (the render's own mapping, [`Frame::transformed_to_source`]).
    /// Returns the largest difference over a grid of points, in fractions of the source.
    fn drift(s: &DevelopSettings, o: Orientation) -> f64 {
        let (before, after) = (Frame::new(SIZE.0, SIZE.1, s, false), Frame::new(SIZE.0, SIZE.1, &turned(s, o), false));
        let mut worst = 0.0f64;
        for i in 1..6 {
            for j in 1..6 {
                let p = Point::new(0.1 + 0.16 * f64::from(i), 0.1 + 0.16 * f64::from(j));
                let (a, b) = (before.transformed_to_source(p), after.transformed_to_source(at(o, p)));
                worst = worst.max((a.x - b.x).abs()).max((a.y - b.y).abs());
            }
        }
        worst
    }

    fn only(f: impl Fn(&mut Geometry)) -> DevelopSettings {
        let mut s = DevelopSettings::default();
        f(&mut s.geometry);
        s
    }

    #[test]
    fn the_transform_sliders_act_on_the_same_content_after_a_turn() {
        // every slider alone, each way, from two starting orientations
        let sliders: [(&str, fn(&mut Geometry)); 9] = [
            ("vertical", |g| g.vertical = 45.0),
            ("horizontal", |g| g.horizontal = -35.0),
            ("rotate", |g| g.rotate = 9.0),
            ("aspect", |g| g.aspect = 40.0),
            ("scale", |g| g.scale = 130.0),
            ("offset x", |g| g.offset_x = 15.0),
            ("offset y", |g| g.offset_y = -10.0),
            ("vertical negative", |g| g.vertical = -50.0),
            ("horizontal positive", |g| g.horizontal = 40.0),
        ];
        for start in [Orientation::Normal, Orientation::Rotate90, Orientation::FlipH] {
            for (name, set) in sliders {
                let mut s = only(set);
                s.orientation = start;
                for (o, _) in places(Point::new(0.0, 0.0)) {
                    let d = drift(&s, o);
                    assert!(d < 1e-4, "{name}, from {start:?} turned {o:?}: the content moved by {d}");
                }
            }
        }
    }

    /// Both keystone sliders together cannot be turned exactly (the virtual camera's two tilts do not commute with
    /// a swap of the axes): the turned photo's sliders reproduce them to the second order of the tilts, far
    /// closer than leaving them as they were.
    #[test]
    fn both_keystone_sliders_together_turn_to_within_the_second_order() {
        let mut s = only(|g| {
            g.vertical = 25.0;
            g.horizontal = -15.0;
            g.rotate = 4.0;
            g.aspect = 10.0;
            g.offset_x = 6.0;
        });
        s.orientation = Orientation::Normal;
        for (o, _) in places(Point::new(0.0, 0.0)) {
            let kept = {
                // the sliders left as they were, the turn applied to nothing else
                let mut d = s.clone();
                d.orientation = s.orientation.then(o);
                let (before, after) = (Frame::new(SIZE.0, SIZE.1, &s, false), Frame::new(SIZE.0, SIZE.1, &d, false));
                (1..6)
                    .flat_map(|i| (1..6).map(move |j| Point::new(0.1 + 0.16 * f64::from(i), 0.1 + 0.16 * f64::from(j))))
                    .map(|p| {
                        let (a, b) = (before.transformed_to_source(p), after.transformed_to_source(at(o, p)));
                        (a.x - b.x).abs().max((a.y - b.y).abs())
                    })
                    .fold(0.0, f64::max)
            };
            let d = drift(&s, o);
            if swaps(o) {
                assert!(d < 0.01 && d < kept / 5.0, "{o:?}: the content moved by {d}; leaving the sliders as they were moves it by {kept}");
            } else {
                // (a turn that keeps the axes is exact: only the mirror's sign changes)
                assert!(d < 1e-4, "{o:?}: the content moved by {d}");
            }
        }
    }

    #[test]
    fn a_stored_upright_homography_acts_on_the_same_content_after_a_turn() {
        let mut stored = DevelopSettings::default();
        stored.geometry.upright = Upright::Full;
        stored.geometry.upright_transform = Some(SKEWED);
        let mut lrc = DevelopSettings::default();
        lrc.geometry.upright = Upright::Auto;
        lrc.geometry.lrc_upright = Some(Homography([1.0, 0.04, 0.01, -0.02, 1.02, 0.03, 0.05, -0.04, 1.0]));
        for (name, s) in [("stored", &stored), ("Lightroom's", &lrc)] {
            for start in [Orientation::Normal, Orientation::Rotate270] {
                let mut s = s.clone();
                s.orientation = start;
                for (o, _) in places(Point::new(0.0, 0.0)) {
                    let d = drift(&s, o);
                    assert!(d < 1e-4, "{name} Upright, from {start:?} turned {o:?}: the content moved by {d}");
                }
            }
        }
    }

    #[test]
    fn guided_upright_guides_act_on_the_same_content_after_a_turn() {
        let mut s = DevelopSettings::default();
        s.geometry.upright = Upright::Guided;
        s.geometry.guides = vec![
            (Point::new(0.12, 0.15), Point::new(0.2, 0.9)),
            (Point::new(0.85, 0.1), Point::new(0.8, 0.92)),
            (Point::new(0.1, 0.2), Point::new(0.9, 0.12)),
        ];
        assert!(
            Frame::new(SIZE.0, SIZE.1, &s, false).transformed_to_source(Point::new(0.9, 0.1)) != Point::new(0.9, 0.1),
            "the guides correct something"
        );
        for (o, _) in places(Point::new(0.0, 0.0)) {
            let d = drift(&s, o);
            assert!(d < 1e-4, "turned {o:?}: the content moved by {d}");
        }
    }
}
