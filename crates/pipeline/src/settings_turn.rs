//! Following a turn or flip of the photo (Rotate Left / Right, Auto Orient, a sync or paste that
//! changes the orientation) in every store of coordinates the settings keep on the oriented photo.
//!
//! The `stores!` table below is the one place that lists them: every field of `DevelopSettings` has a row, either
//! `none` (it keeps no place of the oriented frame) or the pair of functions that turn it ([`turn_stores`]) and that
//! keep it through a sync or paste ([`follow_kept`]). The table destructures `DevelopSettings` without `..`, so a field
//! added to the settings does not compile until it has a row; `Crop`, `Geometry` and `LensBlur` are destructured the
//! same way in their own functions. The tests iterate the table ([`STORES`]): each field marked as turned must be set to
//! a value a turn changes in the test's settings, each one marked `none` must be left alone by a turn.
//!
//! What is turned:
//!
//! - the crop (rectangle, locked aspect, straighten angle, and the two output flips, which swap when the axes do);
//! - the masks ([`crate::mask_space::turn`]);
//! - the spots (target points and the stroke their generated fills were made for, the source offset);
//! - the red-eye corrections (centre, radii, pet-eye catchlight);
//! - Lens Blur's focus point and brush strokes;
//! - Guided Upright's guides, the stored Upright homography (Lightroom's too) and the Transform sliders, which act
//!   along the axes of the oriented image.
//!
//! What is not (`none` rows): the skin and retouch analyses name the orientation they were made for and are made again,
//! a generated fill's pixels (and the edge fill's rectangle) are placed on the EXIF-oriented source
//! ([`crate::genpatch`]), and the orientation itself is the caller's. A sync's crop (and so its flips) and masks are
//! moved by the caller ([`follow_kept`] does not look at them).
//!
//! Sources: own design.

use lcc_develop::{BrushStroke, Crop, DevelopSettings, Geometry, LensBlur, Mask, RedEye, Spot};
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

/// The crop lives in the oriented frame, so it turns with the image (else it keeps the old width and height and cuts
/// the photo); a locked aspect swaps with the sides, a straighten angle reverses through a mirror. The output flips are
/// applied to the cropped output after the orientation ([`crate::geometry::Frame::out_to_oriented`]), so what the
/// photo showed, turned, is shown by the flip `T F T⁻¹`: a turn that swaps the axes (a quarter turn, a transpose)
/// makes a horizontal flip a vertical one and the other way round, the others (a half turn, a mirror) leave each flip
/// as it is.
fn turn_crop(c: &mut Crop, t: &Turn) {
    let Crop { geometry, aspect, flip_h, flip_v, extend: _ } = c;
    geometry.rect = t.o.map_norm_rect(geometry.rect);
    geometry.angle *= t.det();
    if t.swaps {
        *aspect = aspect.map(|(w, h)| (h, w));
        std::mem::swap(flip_h, flip_v);
    }
}

fn turn_masks(masks: &mut [Mask], t: &Turn) {
    for m in masks {
        crate::mask_space::turn(m, t.o);
    }
}

fn turn_spots(spots: &mut [Spot], t: &Turn) {
    for s in spots {
        s.map_points(|p| t.point(p));
        s.source_offset = s.source_offset.map(|v| t.vector(v));
    }
}

fn turn_red_eye(eyes: &mut [RedEye], t: &Turn) {
    for e in eyes {
        e.center = t.point(e.center);
        if t.swaps {
            std::mem::swap(&mut e.rx, &mut e.ry);
        }
        e.catchlight = e.catchlight.map(|v| t.vector(v));
    }
}

fn turn_lens_blur(l: &mut LensBlur, t: &Turn) {
    let LensBlur { enabled: _, amount: _, focal_distance: _, focal_range: _, focus, focus_size: _, bokeh: _, boost: _, focus_strokes, blur_strokes } =
        l;
    *focus = focus.map(|p| t.point(p));
    turn_strokes(focus_strokes, t);
    turn_strokes(blur_strokes, t);
}

fn turn_geometry(g: &mut Geometry, t: &Turn) {
    for (a, b) in &mut g.guides {
        (*a, *b) = (t.point(*a), t.point(*b));
    }
    // (a stored homography that cannot be turned is dropped: the analysis is made again)
    g.upright_transform = g.upright_transform.and_then(|h| t.homography_centred(&h));
    g.lrc_upright = g.lrc_upright.and_then(|h| t.homography_normalized(&h));
    t.transform(g);
}

/// `after` keeps `before`'s value of a store (`before == after`: the edit did not bring one): it follows the turn.
fn keep_if_same<T: PartialEq + Clone>(before: &T, after: &mut T, turned: &T) {
    if after == before {
        after.clone_from(turned);
    }
}

fn keep_geometry(before: &Geometry, after: &mut Geometry, turned: &Geometry) {
    // (every field is named: a new one has to be given a rule here as well as in `turn_geometry`)
    let Geometry {
        upright: _,
        guides,
        upright_transform,
        lrc_upright,
        vertical,
        horizontal,
        rotate,
        aspect,
        scale,
        offset_x,
        offset_y,
        constrain_crop: _,
    } = after;
    keep_if_same(&before.guides, guides, &turned.guides);
    keep_if_same(&before.upright_transform, upright_transform, &turned.upright_transform);
    keep_if_same(&before.lrc_upright, lrc_upright, &turned.lrc_upright);
    // (the sliders go together: a turn mixes them)
    let bits = |v: [f64; 7]| v.map(f64::to_bits);
    if bits([*vertical, *horizontal, *rotate, *aspect, *scale, *offset_x, *offset_y])
        == bits([before.vertical, before.horizontal, before.rotate, before.aspect, before.scale, before.offset_x, before.offset_y])
    {
        (*vertical, *horizontal, *rotate, *aspect, *scale, *offset_x, *offset_y) =
            (turned.vertical, turned.horizontal, turned.rotate, turned.aspect, turned.scale, turned.offset_x, turned.offset_y);
    }
}

/// What a turn does to a field of `DevelopSettings` ([`STORES`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoreRule {
    /// It keeps no place of the oriented frame: a turn leaves it alone.
    Unchanged,
    /// [`turn_stores`] turns it; a sync or paste's caller moves it ([`follow_kept`] does not look at it).
    Caller,
    /// [`turn_stores`] turns it, and [`follow_kept`] turns it where the edit kept the photo's own.
    Followed,
}

/// The table of stores. `field: none` keeps no place of the oriented frame; `field: [turn, keep]` names the function
/// that turns it and the one that keeps it through a sync or paste (`caller`: the caller moves it). It destructures
/// `DevelopSettings` without `..`, as `grade::video_fields!` does: a new field has no rule until it gets a row here, and
/// the crate does not compile until it does.
macro_rules! stores {
    ($( $field:ident : $rule:tt ),* $(,)?) => {
        /// Every `DevelopSettings` field with its rule.
        pub const STORES: &[(&str, StoreRule)] = &[ $( (stringify!($field), stores!(@rule $rule)) ),* ];

        /// Compile-time exhaustiveness: names every field of `DevelopSettings`.
        #[allow(dead_code)]
        fn every_field_has_a_rule(s: &DevelopSettings) {
            let DevelopSettings { $( $field: _ ),* } = s;
        }

        fn turn_each(d: &mut DevelopSettings, t: &Turn) {
            $( stores!(@turn d, t, $field, $rule); )*
        }

        fn keep_each(before: &DevelopSettings, after: &mut DevelopSettings, turned: &DevelopSettings) {
            $( stores!(@keep before, after, turned, $field, $rule); )*
        }
    };
    (@rule none) => { StoreRule::Unchanged };
    (@rule [$turn:path, caller]) => { StoreRule::Caller };
    (@rule [$turn:path, $keep:path]) => { StoreRule::Followed };
    (@turn $d:ident, $t:ident, $f:ident, none) => {};
    (@turn $d:ident, $t:ident, $f:ident, [$turn:path, $keep:tt]) => { $turn(&mut $d.$f, $t) };
    (@keep $b:ident, $a:ident, $u:ident, $f:ident, none) => {};
    (@keep $b:ident, $a:ident, $u:ident, $f:ident, [$turn:path, caller]) => {};
    (@keep $b:ident, $a:ident, $u:ident, $f:ident, [$turn:path, $keep:path]) => { $keep(&$b.$f, &mut $a.$f, &$u.$f) };
}

stores! {
    version: none,
    process: none,
    profile: none,
    treatment: none,
    wb: none,
    light: none,
    hdr: none,
    curve: none,
    color: none,
    mixer: none,
    point_colors: none,
    bw_mix: none,
    grading: none,
    primaries: none,
    levels: none,
    tone_eq: none,
    hsl_curves: none,
    effects: none,
    vignette: none,
    glow: none,
    grain: none,
    detail: none,
    optics: none,
    geometry: [turn_geometry, keep_geometry],
    crop: [turn_crop, caller],
    // the orientation itself is the caller's: it is `d.orientation.then(o)`
    orientation: none,
    masks: [turn_masks, caller],
    spots: [turn_spots, keep_if_same],
    red_eye: [turn_red_eye, keep_if_same],
    lens_blur: [turn_lens_blur, keep_if_same],
    enhance: none,
    calibration: none,
    skin: none,
    // (the analyses name the orientation they were made for and are made again)
    skin_analysis: none,
    retouch: none,
    retouch_analysis: none,
    sensor: none,
    film_dust: none,
    disabled_sections: none,
    plugin_filters: none,
    // (the fill's rectangle is of the EXIF-oriented source)
    edge_fill: none,
}

/// `after` is `before` edited (a paste or sync) so that its orientation is `before`'s turned by `o`: the stores it kept
/// from `before` (equal to `before`'s) follow the turn, the ones the edit brought in are left as they came. The crop
/// (with its flips), which comes with the orientation, and the masks ([`crate::mask_space::turn`], moved by the caller,
/// whose kept test is per mask) are not looked at.
pub fn follow_kept(before: &DevelopSettings, after: &mut DevelopSettings, o: Orientation) {
    if o == Orientation::Normal {
        return;
    }
    let mut turned = before.clone();
    turn_stores(&mut turned, o);
    keep_each(before, after, &turned);
}

/// Follow the turn or flip `o` of the oriented photo in every store of `d` that keeps coordinates of it
/// (see the module doc). The orientation itself is the caller's: it is `d.orientation.then(o)`.
pub fn turn_stores(d: &mut DevelopSettings, o: Orientation) {
    if o == Orientation::Normal {
        return;
    }
    turn_each(d, &Turn::new(o));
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
        // (one flip only: a turn that swaps the axes then changes which one is set)
        d.crop.flip_h = true;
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
        let want_flips = if swaps(o) { (before.crop.flip_v, before.crop.flip_h) } else { (before.crop.flip_h, before.crop.flip_v) };
        assert_eq!((d.crop.flip_h, d.crop.flip_v), want_flips, "{}", what("flips"));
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

    fn json_of(d: &DevelopSettings) -> serde_json::Value {
        serde_json::to_value(d).unwrap()
    }

    /// The table lists exactly the fields of the settings, the ones it marks as turned are set to something a turn
    /// moves in `every_store()`, and the ones it marks as left alone are. A new field is a compile error in the table
    /// until it has a row; a row that says "turned" for a field the test does not set fails here.
    #[test]
    fn the_table_of_stores_matches_what_a_turn_does() {
        let (before, default) = (every_store(), json_of(&DevelopSettings::default()));
        let (jb, mut turned) = (json_of(&before), before.clone());
        turn_stores(&mut turned, Orientation::Rotate90);
        let jt = json_of(&turned);
        let get = |v: &serde_json::Value, f: &str| v.get(f).cloned().unwrap_or(serde_json::Value::Null);
        let names: Vec<&str> = STORES.iter().map(|(f, _)| *f).collect();
        for key in default.as_object().unwrap().keys() {
            assert!(names.contains(&key.as_str()), "{key} is a setting without a row in the table of stores");
        }
        for (field, rule) in STORES {
            match rule {
                StoreRule::Unchanged => {
                    assert_eq!(get(&jb, field), get(&jt, field), "{field}: a turn changed a store the table says it leaves alone")
                }
                StoreRule::Caller | StoreRule::Followed => {
                    assert_ne!(get(&jb, field), get(&default, field), "{field}: every_store() leaves it at its default: add a value");
                    assert_ne!(get(&jb, field), get(&jt, field), "{field}: the table says a turn moves it and a turn left it alone");
                }
            }
        }
    }

    /// `d` with the store `field` set to something an edit could bring in (not what `every_store()` holds).
    fn bring(d: &mut DevelopSettings, field: &str) {
        match field {
            "spots" => d.spots = vec![Spot { points: vec![Point::new(0.9, 0.9)], ..Default::default() }],
            "red_eye" => d.red_eye = vec![RedEye { center: Point::new(0.8, 0.1), ..Default::default() }],
            "lens_blur" => d.lens_blur.focus = Some(Point::new(0.05, 0.95)),
            "geometry" => {
                d.geometry.guides = vec![(Point::new(0.9, 0.9), Point::new(0.8, 0.1))];
                d.geometry.upright_transform = Some(Homography([1.0, 0.02, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]));
                d.geometry.lrc_upright = Some(Homography([1.0, 0.0, 0.0, 0.01, 1.0, 0.0, 0.0, 0.0, 1.0]));
                d.geometry.vertical = -12.0;
            }
            other => panic!("{other}: the table says a sync's kept copy follows the turn: say what an edit brings in for it here"),
        }
    }

    /// A sync or paste that turns the photo ([`follow_kept`]): for every store the table says follows, the photo's own
    /// kept copy is what the turn makes of it, and a copy the edit brought is left as it came.
    #[test]
    fn follow_kept_turns_every_followed_store_that_was_kept_and_none_that_was_brought() {
        let before = every_store();
        for (o, _) in places(Point::new(0.0, 0.0)) {
            let mut turned = before.clone();
            turn_stores(&mut turned, o);
            let mut kept = before.clone();
            kept.orientation = before.orientation.then(o);
            follow_kept(&before, &mut kept, o);
            let (jk, jt) = (json_of(&kept), json_of(&turned));
            for (field, _) in STORES.iter().filter(|(_, r)| *r == StoreRule::Followed) {
                assert_eq!(jk[field], jt[field], "{o:?}: kept {field} did not follow the turn");
            }
            // what the caller moves (the crop with its flips, the masks) is not looked at
            for field in ["crop", "masks"] {
                assert_eq!(jk[field], json_of(&before)[field], "{o:?}: follow_kept moved {field}");
            }
            for (field, _) in STORES.iter().filter(|(_, r)| *r == StoreRule::Followed) {
                let mut brought = before.clone();
                bring(&mut brought, field);
                let mut after = brought.clone();
                follow_kept(&before, &mut after, o);
                assert_eq!(json_of(&after)[field], json_of(&brought)[field], "{o:?}: {field} the edit brought was turned");
            }
        }
    }

    /// Each of the stored Upright's parts is kept or brought on its own: the guides, the stored homography, Lightroom's,
    /// and the Transform sliders (which go together).
    #[test]
    fn follow_kept_decides_each_part_of_the_geometry_on_its_own() {
        let before = every_store();
        let o = Orientation::Rotate90;
        let mut turned = before.clone();
        turn_stores(&mut turned, o);
        let brought = {
            let mut b = before.clone();
            bring(&mut b, "geometry");
            b.geometry
        };
        let parts: [(&str, fn(&mut Geometry, &Geometry)); 4] = [
            ("guides", |a, b| a.guides.clone_from(&b.guides)),
            ("stored Upright", |a, b| a.upright_transform = b.upright_transform),
            ("Lightroom's Upright", |a, b| a.lrc_upright = b.lrc_upright),
            ("Transform sliders", |a, b| a.vertical = b.vertical),
        ];
        for (name, take) in parts {
            // this part brought in, the others kept
            let mut after = before.clone();
            take(&mut after.geometry, &brought);
            follow_kept(&before, &mut after, o);
            let (g, t, b) = (&after.geometry, &turned.geometry, &brought);
            let is = |part: &str| part == name;
            let pick = |part: &str, kept: bool, a: serde_json::Value, from_t: serde_json::Value, from_b: serde_json::Value| {
                let want = if kept { from_t } else { from_b };
                assert_eq!(a, want, "{name} brought in: the {part} should be {}", if kept { "turned" } else { "left as brought" });
            };
            let v = |x: &Option<Homography>| serde_json::to_value(x).unwrap();
            pick(
                "guides",
                !is("guides"),
                serde_json::to_value(&g.guides).unwrap(),
                serde_json::to_value(&t.guides).unwrap(),
                serde_json::to_value(&b.guides).unwrap(),
            );
            pick("stored Upright", !is("stored Upright"), v(&g.upright_transform), v(&t.upright_transform), v(&b.upright_transform));
            pick("Lightroom's Upright", !is("Lightroom's Upright"), v(&g.lrc_upright), v(&t.lrc_upright), v(&b.lrc_upright));
            let sl = |g: &Geometry| serde_json::json!([g.vertical, g.horizontal, g.rotate, g.aspect, g.scale, g.offset_x, g.offset_y]);
            pick("Transform sliders", !is("Transform sliders"), sl(g), sl(t), sl(b));
        }
    }

    /// The numbers of an image of position-coded colour: red grows to the right, green downward.
    fn coded() -> lcc_raster::Rgb32f {
        lcc_raster::Rgb32f::from_fn(160, 120, |x, y| [0.1 + 0.8 * x as f32 / 160.0, 0.1 + 0.8 * y as f32 / 120.0, 0.4])
    }

    /// Rotate (and every other turn or mirror): the render of the turned settings is the picture the old settings
    /// rendered, turned: each pixel of the old render is found where the turn takes it, for a crop with a straighten
    /// angle, each of the four flip combinations, and photos already turned or mirrored. (A flip that did not swap with
    /// the axes showed the photo mirrored the wrong way after a quarter turn.)
    #[test]
    fn a_turned_photo_renders_what_it_rendered_turned_whatever_its_flips() {
        use crate::{RenderRequest, SourceInfo, render};
        let src = coded();
        let req = |(w, h): (usize, usize)| RenderRequest { exact_size: true, ..RenderRequest::fit(w, h) };
        for start in [Orientation::Normal, Orientation::Rotate90, Orientation::FlipH] {
            for (fh, fv) in [(false, false), (true, false), (false, true), (true, true)] {
                let mut s = DevelopSettings { orientation: start, ..Default::default() };
                s.crop.geometry.rect = Rect::new(0.1, 0.15, 0.7, 0.9);
                s.crop.geometry.angle = 3.0;
                (s.crop.flip_h, s.crop.flip_v) = (fh, fv);
                let old = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(64, 64)).image;
                let (w, h) = (old.width, old.height);
                for (o, _) in places(Point::new(0.0, 0.0)) {
                    let d = turned(&s, o);
                    let size = if swaps(o) { (h, w) } else { (w, h) };
                    let new = render(&src, &SourceInfo::default(), &d, &req(size)).image;
                    assert_eq!((new.width, new.height), size, "{start:?} flips {fh} {fv} turned {o:?}: the size");
                    let mut worst = 0u8;
                    for y in 3..h - 3 {
                        for x in 3..w - 3 {
                            let (nx, ny) = o.map(x as f64 + 0.5, y as f64 + 0.5, w as f64, h as f64);
                            let (a, b) = (old.data[y * w + x], new.data[(ny.floor() as usize) * new.width + nx.floor() as usize]);
                            worst = worst.max((0..3).map(|c| a[c].abs_diff(b[c])).max().unwrap_or(0));
                        }
                    }
                    assert!(worst < 12, "{start:?} flips {fh} {fv} turned {o:?}: the render is not the old one turned (off by {worst})");
                }
            }
        }
    }
}
