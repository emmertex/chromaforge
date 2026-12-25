//! Whole-render tests of Recolor on a mask ([`crate::recolor`]): only the masked main colour
//! changes, Amount 0 changes nothing, and previews and exports agree.

use lcc_develop::{DevelopSettings, Mask, MaskComponent, MaskOp, MaskShape};
use lcc_geom::Point;
use lcc_raster::{Rgb32f, Rgba8};

use crate::{OutputDepth, RenderRequest, SourceInfo, render};

const W: usize = 160;
const H: usize = 80;

/// A red gradient of varying lightness (a "red boot"), the same in every column.
fn scene() -> Rgb32f {
    Rgb32f::from_fn(W, H, |_, y| {
        let v = 0.10 + 0.55 * y as f32 / H as f32;
        [v, v * 0.16, v * 0.12]
    })
}

/// Recolor settings: the area takes purple (`#7a3fb0`-ish) at `amount`.
fn recolor(amount: f64) -> DevelopSettings {
    let mut a = lcc_develop::LocalAdjustments::default();
    (a.recolor, a.recolor_r, a.recolor_g, a.recolor_b) = (amount, 0.48, 0.25, 0.69);
    masked(a, all())
}

fn masked(a: lcc_develop::LocalAdjustments, shape: MaskShape) -> DevelopSettings {
    let mut s = DevelopSettings::default();
    s.masks.push(Mask {
        id: 1,
        adjust: a,
        components: vec![MaskComponent { anchor: None, name: None, op: MaskOp::Add, invert: false, shape }],
        ..Default::default()
    });
    s
}

/// The whole frame.
fn all() -> MaskShape {
    MaskShape::Radial { center: Point::new(0.5, 0.5), rx: 4.0, ry: 4.0, angle: 0.0, feather: 0.0, invert: false }
}

/// A hard mask over the left part (x < 0.45).
fn left() -> MaskShape {
    MaskShape::Linear { start: Point::new(0.45, 0.5), end: Point::new(0.46, 0.5) }
}

fn shot(src: &Rgb32f, s: &DevelopSettings) -> Rgba8 {
    render(src, &SourceInfo::default(), s, &RenderRequest::fit(W, H)).image
}

fn max_diff(a: &Rgba8, b: &Rgba8, cols: std::ops::Range<usize>) -> i32 {
    let mut m = 0;
    for y in 0..H {
        for x in cols.clone() {
            let (p, q) = (a.data[y * W + x], b.data[y * W + x]);
            for k in 0..3 {
                m = m.max((p[k] as i32 - q[k] as i32).abs());
            }
        }
    }
    m
}

#[test]
fn amount_zero_renders_byte_for_byte_as_before() {
    let src = scene();
    let plain = shot(&src, &masked(lcc_develop::LocalAdjustments::default(), all()));
    let off = shot(&src, &recolor(0.0));
    assert_eq!(plain.data, off.data, "Amount 0 is off");
    // and with a colour picked but the amount still 0
    let mut s = recolor(0.0);
    let m = &mut s.masks[0].adjust;
    (m.recolor_from_r, m.recolor_from_g, m.recolor_from_b, m.recolor_range) = (0.2, 0.4, 0.1, 50.0);
    assert_eq!(plain.data, shot(&src, &s).data);
}

#[test]
fn the_masked_area_takes_the_target_and_the_rest_stays() {
    let src = scene();
    let a = {
        let mut a = lcc_develop::LocalAdjustments::default();
        (a.recolor, a.recolor_r, a.recolor_g, a.recolor_b) = (100.0, 0.48, 0.25, 0.69);
        a
    };
    let s = masked(a, left());
    let plain = shot(&src, &masked(lcc_develop::LocalAdjustments::default(), left()));
    let out = shot(&src, &s);
    let inside = max_diff(&plain, &out, 0..W / 2 - 8);
    let outside = max_diff(&plain, &out, W / 2 + 8..W);
    assert!(inside > 20, "the masked area changes: {inside}");
    assert_eq!(outside, 0, "outside the mask nothing moves");
    // the changed pixels are purple: red and blue up, green below both
    let p = out.data[H / 2 * W + 10];
    assert!(p[2] > p[1] && p[0] > p[1], "purple-ish, got {p:?}");
}

#[test]
fn a_preview_and_an_export_agree() {
    let src = scene();
    let s = recolor(100.0);
    let mut req = RenderRequest::fit(320, 160);
    req.depth = OutputDepth::F32Linear;
    let small = render(&src, &SourceInfo::default(), &s, &req);
    let big_req = RenderRequest { depth: OutputDepth::F32Linear, ..RenderRequest::fit(640, 320) };
    let big = render(&src, &SourceInfo::default(), &s, &big_req);
    let (Some(small), Some(big)) = (small.deep.as_ref(), big.deep.as_ref()) else { panic!("deep renders") };
    // the same relative pixel: the same developed colour within a resample tolerance
    for (fx, fy) in [(0.25, 0.3), (0.5, 0.5), (0.75, 0.8)] {
        let at = |d: &crate::DeepImage, w: usize, h: usize| {
            let (x, y) = ((fx * w as f64) as usize, (fy * h as f64) as usize);
            let i = (y * d.width + x) * 3;
            match &d.samples {
                crate::DeepSamples::F32(v) => [v[i], v[i + 1], v[i + 2]],
                _ => [0.0; 3],
            }
        };
        let (p, q) = (at(small, 320, 160), at(big, 640, 320));
        for k in 0..3 {
            assert!((p[k] - q[k]).abs() < 0.04, "({fx},{fy}) ch {k}: {p:?} vs {q:?}");
        }
    }
}

/// The crop tool's view (the whole photo, `apply_crop` off) of a photo cropped to its blue half, with Recolor on a mask
/// over its red half: the area's main colour is measured on the uncropped photo, so the red recolors. It was measured
/// from the cropped render's colours (blue) under the uncropped frame's alphas, so the red half was left alone.
#[test]
fn recolor_in_the_uncropped_view_of_a_cropped_photo_recolors_its_area() {
    let src = Rgb32f::from_fn(W, H, |x, _| if x < W / 2 { [0.5, 0.06, 0.05] } else { [0.05, 0.06, 0.5] });
    let mut a = lcc_develop::LocalAdjustments::default();
    (a.recolor, a.recolor_r, a.recolor_g, a.recolor_b) = (100.0, 0.2, 0.7, 0.2);
    let mut on = masked(a, left());
    on.crop.geometry.rect = lcc_geom::Rect::new(0.5, 0.0, 1.0, 1.0);
    let mut off = on.clone();
    off.masks[0].adjust.recolor = 0.0;
    let req = RenderRequest { apply_crop: false, ..RenderRequest::fit(W, H) };
    let (a, b) = (render(&src, &SourceInfo::default(), &on, &req).image, render(&src, &SourceInfo::default(), &off, &req).image);
    let moved = max_diff(&a, &b, 5..55);
    assert!(moved > 60, "the red half takes the new colour in the uncropped view: moved by up to {moved}");
    // the unmasked half is untouched
    assert!(max_diff(&a, &b, 100..155) <= 2);
}

/// Changing the Colour to Replace of a recolor that is on changes which colour of the area is recolored, at once: the
/// main colour measured for the old one was kept and served for the new one.
#[test]
fn a_new_colour_to_replace_recolors_that_colour() {
    // a red left half and a blue right half, both under the mask
    let src = Rgb32f::from_fn(W, H, |x, _| if x < W / 2 { [0.5, 0.06, 0.05] } else { [0.05, 0.06, 0.5] });
    let plain = shot(&src, &masked(lcc_develop::LocalAdjustments::default(), all()));
    let replacing = |from: [f64; 3]| {
        let mut a = lcc_develop::LocalAdjustments::default();
        (a.recolor, a.recolor_r, a.recolor_g, a.recolor_b) = (100.0, 0.2, 0.7, 0.2);
        (a.recolor_from_r, a.recolor_from_g, a.recolor_from_b) = (from[0], from[1], from[2]);
        shot(&src, &masked(a, all()))
    };
    let (left, right) = (5..W / 2 - 5, W / 2 + 5..W - 5);
    let blue = replacing([0.25, 0.27, 0.74]);
    assert!(max_diff(&plain, &blue, right.clone()) > 60, "the blue changes");
    assert!(max_diff(&plain, &blue, left.clone()) <= 2, "the red stays");
    let red = replacing([0.74, 0.27, 0.25]);
    assert!(max_diff(&plain, &red, left) > 60, "the red changes");
    assert!(max_diff(&plain, &red, right) <= 2, "the blue stays");
}

/// The main colour measured under a mask is the colour the photo shows there (what the eyedropper reads off the plain
/// render): the measurement decoded the render's samples twice and found every colour far too dark.
#[test]
fn the_measured_colour_is_the_colour_the_photo_shows() {
    for (i, lin) in [[0.5, 0.06, 0.05], [0.2, 0.35, 0.6], [0.02, 0.05, 0.03]].into_iter().enumerate() {
        let src = Rgb32f::from_fn(W, H, |_, _| lin);
        let s = recolor(100.0);
        let px = render(&src, &SourceInfo::default(), &masked(Default::default(), all()), &RenderRequest::fit(W, H)).image.data[H / 2 * W + W / 2];
        let shown = crate::recolor::srgb_to_oklab([0, 1, 2].map(|k| f64::from(px[k]) / 255.0));
        let found = crate::plan(&src, &SourceInfo::default(), &s, &RenderRequest::fit(W, H)).recolor;
        let l = found.first().map(|(_, r)| r.l).unwrap_or(f32::NAN);
        assert!((l - shown[0]).abs() < 0.02, "colour {i}: measured lightness {l}, shown {}", shown[0]);
    }
}

/// A flat area recolored at Amount 100 shows the picked colour: with the main colour measured too dark it came out
/// far lighter than the colour picked.
#[test]
fn a_flat_area_takes_the_picked_colour() {
    let src = Rgb32f::from_fn(W, H, |_, _| [0.5, 0.06, 0.05]);
    let out = shot(&src, &recolor(100.0)).data[H / 2 * W + W / 2];
    let target = [0.48, 0.25, 0.69];
    for k in 0..3 {
        assert!((f64::from(out[k]) / 255.0 - target[k]).abs() < 0.05, "channel {k}: {out:?} for {target:?}");
    }
}
