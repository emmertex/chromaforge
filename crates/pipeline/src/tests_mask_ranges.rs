//! A mask shape with hand-written numbers far outside any range (a sidecar, a preset) renders as the shape at the end of
//! the range, never as NaN (REVIEW2-31): the shape arrives through `DevelopSettings::from_untrusted_json`, which holds
//! its numbers, and the alpha the renderer gives it is finite and the very alpha of the held shape.

use lcc_develop::{DevelopSettings, Mask, MaskComponent, MaskOp, MaskShape};
use lcc_geom::Point;
use lcc_raster::{Plane, Rgb32f};

use crate::geometry::Frame;

const W: usize = 24;
const H: usize = 16;

/// The alpha of `shape` as a settings document carrying it from outside would give it (`hostile`) or as it stands.
fn alpha(shape: &MaskShape, hostile: bool) -> Plane {
    let mask = Mask {
        id: 1,
        components: vec![MaskComponent { anchor: None, name: None, op: MaskOp::Add, invert: false, shape: shape.clone() }],
        ..Default::default()
    };
    let mut s = DevelopSettings { masks: vec![mask], ..Default::default() };
    if hostile {
        s = DevelopSettings::from_untrusted_json(&s.to_json()).expect("the document reads");
    }
    let img = Rgb32f::from_fn(W, H, |x, y| {
        let v = 0.02 + 0.9 * (x + 2 * y) as f32 / (W + 2 * H) as f32;
        [v, v * 0.7, v * 0.4]
    });
    let log_l = img.map(crate::local::log_lum);
    let frame = Frame::new(W, H, &s, true);
    crate::masks::evaluate_one(&s.masks[0], &frame, W, H, &img, &log_l, 0.0, None)
}

/// `hostile` renders finite, and as `held` (the shape with those numbers at the end of their range).
fn assert_held(name: &str, hostile: MaskShape, held: MaskShape) {
    let got = alpha(&hostile, true);
    assert!(got.data.iter().all(|v| v.is_finite()), "{name}: NaN or infinite alpha");
    let want = alpha(&held, false);
    assert!(want.data.iter().all(|v| v.is_finite()), "{name}: the held shape's alpha");
    assert_eq!(got.data, want.data, "{name}: the alpha of the shape held to its range");
}

#[test]
fn a_luminance_range_with_huge_numbers_is_the_range_at_its_ends() {
    let range = |lo: f64, hi: f64, lf: f64, hf: f64| MaskShape::LuminanceRange { lo, hi, lo_feather: lf, hi_feather: hf };
    assert_held("lo 1e300", range(1e300, 1e300, 0.1, 0.1), range(1.0, 1.0, 0.1, 0.1));
    assert_held("lo -1e300", range(-1e300, 0.8, 0.1, 0.1), range(0.0, 0.8, 0.1, 0.1));
    assert_held("hi 1e300", range(0.2, 1e300, 0.1, 0.1), range(0.2, 1.0, 0.1, 0.1));
    assert_held("feathers 1e300", range(0.3, 0.6, 1e300, 1e300), range(0.3, 0.6, 1.0, 1.0));
    assert_held("feathers -1e300", range(0.3, 0.6, -1e300, -1e300), range(0.3, 0.6, 0.0, 0.0));
    // a range at 1e39 (above f32::MAX: infinite once cast) is the one the review named
    assert_held("lo 1e39", range(1e39, 1e39, 0.1, 0.1), range(1.0, 1.0, 0.1, 0.1));
}

#[test]
fn a_gradient_with_huge_numbers_is_the_gradient_at_its_ends() {
    let linear = |a: f64, b: f64| MaskShape::Linear { start: Point::new(a, a), end: Point::new(b, -b) };
    assert_held("linear 1e300", linear(1e300, 1e300), linear(16.0, 16.0));
    assert_held("linear -1e300", linear(-1e300, 1e300), linear(-16.0, 16.0));
    let radial = |c: f64, r: f64, angle: f64, feather: f64| MaskShape::Radial {
        center: Point::new(c, 0.5),
        rx: r,
        ry: r,
        angle,
        feather,
        invert: false,
    };
    assert_held("radial centre", radial(1e300, 0.4, 0.0, 30.0), radial(16.0, 0.4, 0.0, 30.0));
    assert_held("radial radius", radial(0.5, 1e300, 10.0, 30.0), radial(0.5, 64.0, 10.0, 30.0));
    assert_held("radial feather", radial(0.5, 0.4, 0.0, 1e300), radial(0.5, 0.4, 0.0, 100.0));
    // (a turn more is the same rotation)
    assert_held("radial angle", radial(0.5, 0.4, 370.0, 30.0), radial(0.5, 0.4, 10.0, 30.0));
}

#[test]
fn a_colour_range_with_huge_numbers_is_the_range_at_its_ends() {
    let range = |sample: f64, refine: f64| MaskShape::ColorRange { samples: vec![[sample; 3]], refine, areas: Vec::new() };
    assert_held("samples 1e300", range(1e300, 50.0), range(4.0, 50.0));
    assert_held("samples -1e300", range(-1e300, 50.0), range(-4.0, 50.0));
    assert_held("refine 1e300", range(0.1, 1e300), range(0.1, 100.0));
}
