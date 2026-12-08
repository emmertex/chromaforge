//! The lens opcodes (`WarpRectilinear`, `WarpRectilinear2`, `FixVignetteRadial`) have two consumers: `lcc_raw`'s own
//! appliers (`apply_list3`, which the DNG tone and colour fits and the merge use) and the develop pipeline's lens
//! (`embedded_lens` here, then `lcc_pipeline::optics`), which draws every visible render. They sit in different crates
//! and cannot import each other below this one, so this is where the agreement is pinned: one list through both, the
//! same source positions and gains (review pass 20261207-99c6).

use lcc_geom::{Orientation, Point};
use lcc_pipeline::optics::{embedded_stage, embedded_vignette_gain, embedded_warp};
use lcc_raster::Rgb32f;
use lcc_raw::opcodes::{OpticalFrame, WR2_LEN, apply_list3, rectilinear_source, rectilinear2_source};
use lcc_raw::{Opcode, RawInfo, Rect};

use crate::files::embedded_lens;

/// A raw whose `OpcodeList3` is `list3` and whose default crop is `crop` (relative to the active area, which is the
/// whole frame), upright.
fn raw_with(size: (usize, usize), list3: &[Opcode], crop: Rect) -> RawInfo {
    let bytes = lcc_merge::synth::bracket_dngs(size.0, size.1, &[0.0]).unwrap().remove(0);
    let mut raw = lcc_raw::decode(&bytes).unwrap();
    raw.crop = crop;
    raw.orientation = Orientation::Normal;
    raw.opcodes.list3 = list3.to_vec();
    raw.into_info()
}

/// The sizes (the active area) and crops the parity runs over: odd and even extents, a crop that keeps the farthest
/// corner, one that loses it, and a small one off the optical centre.
fn cases() -> Vec<((usize, usize), Rect)> {
    vec![
        ((480, 320), Rect::new(0, 0, 480, 320)),
        ((480, 320), Rect::new(10, 6, 452, 304)),
        ((480, 320), Rect::new(100, 60, 201, 127)),
        ((256, 192), Rect::new(3, 5, 241, 181)),
    ]
}

/// Optical centres, relative: the middle, near it, far from it, and one off the image (a lens may be decentred).
const CENTRES: [[f64; 2]; 5] = [[0.5, 0.5], [0.48, 0.53], [0.2, 0.8], [0.9, 0.1], [1.2, -0.1]];

/// `FixVignetteRadial`'s gain is the same number through `apply_list3` (on a flat image of ones, at every sampled pixel
/// of the crop) and through the pipeline's `embedded_vignette_gain` (at the pixel's centre in the cropped image's edge
/// units), for several sizes, crops and centres, and the first of two colour planes. The pipeline's convention (centre
/// `c · (w - 1)` pixel indices, radius the farthest corner of the `(w - 1) × (h - 1)` box) is the one the raw appliers
/// follow.
#[test]
fn the_vignette_gain_is_the_same_through_the_raw_applier_and_the_pipeline() {
    let k = [0.35, -0.05, 0.01, 0.002, -0.001];
    let mut compared = 0;
    for (size, crop) in cases() {
        for centre in CENTRES {
            let op = Opcode::FixVignetteRadial { k, center: centre, header: Default::default() };
            let raw = raw_with(size, std::slice::from_ref(&op), crop);
            let (aw, ah) = (raw.active_area.width, raw.active_area.height);
            let c = raw.crop.clipped(aw, ah);
            let vignette = embedded_lens(&raw).and_then(|l| l.vignette).expect("the vignette reaches the pipeline");
            let mut whole = Rgb32f::filled(aw, ah, [1.0; 3]);
            apply_list3(std::slice::from_ref(&op), &mut whole).unwrap();
            for y in (0..c.height).step_by(7).chain([c.height - 1]) {
                for x in (0..c.width).step_by(5).chain([c.width - 1]) {
                    let raw_gain = f64::from(whole.data[(y + c.y) * aw + x + c.x][0]);
                    let at = Point::new(x as f64 + 0.5, y as f64 + 0.5);
                    let pipeline_gain = embedded_vignette_gain(&vignette, at, c.width as f64, c.height as f64);
                    assert!((raw_gain - pipeline_gain).abs() < 1e-5, "{size:?} {crop:?} {centre:?} ({x}, {y}): {raw_gain} vs {pipeline_gain}");
                    compared += 1;
                }
            }
        }
    }
    assert!(compared > 1000, "{compared}");
}

/// One definition: the frame the pipeline's `embedded_lens` stores (in pixel-edge units of the cropped image) is
/// `OpticalFrame`'s, for every size, crop and centre.
#[test]
fn the_pipelines_vignette_centre_and_radius_are_the_optical_frames() {
    for (size, crop) in cases() {
        for centre in CENTRES {
            let raw = raw_with(size, &[Opcode::FixVignetteRadial { k: [0.1; 5], center: centre, header: Default::default() }], crop);
            let (aw, ah) = (raw.active_area.width, raw.active_area.height);
            let c = raw.crop.clipped(aw, ah);
            let v = embedded_lens(&raw).and_then(|l| l.vignette).unwrap();
            let frame = OpticalFrame::new(aw, ah, centre);
            // the centre in pixel indices of the whole image, from the pipeline's edge units of the crop
            let (px, py) = (v.center.x * c.width as f64 - 0.5 + c.x as f64, v.center.y * c.height as f64 - 0.5 + c.y as f64);
            assert!((px - frame.centre()[0]).abs() < 1e-9 && (py - frame.centre()[1]).abs() < 1e-9, "{size:?} {crop:?} {centre:?}");
            assert!((v.radius * c.width.max(c.height) as f64 - frame.radius()).abs() < 1e-9, "{size:?} {crop:?} {centre:?}");
        }
    }
}

/// A `WarpRectilinear2` coefficient set: radial terms `kr`, tangential `kt`, valid radii.
fn wr2_set(kr: &[f64], kt: [f64; 2], radii: [f64; 2]) -> [f64; WR2_LEN] {
    let mut k = [0.0; WR2_LEN];
    k[..kr.len()].copy_from_slice(kr);
    (k[15], k[16], k[17], k[18]) = (kt[0], kt[1], radii[0], radii[1]);
    k
}

/// The warp lists the parity runs over: a `WarpRectilinear` with a plane per colour and tangential terms, and with one
/// plane; `WarpRectilinear2` forward and reciprocal, whole and clamped valid radii, with tangential terms; and chains
/// of both kinds in both orders (each opcode warps what the one before made).
fn warp_lists(centre: [f64; 2]) -> Vec<Vec<Opcode>> {
    let wr = |planes: Vec<[f64; 6]>| Opcode::WarpRectilinear { planes, center: centre, header: Default::default() };
    let wr2 = |planes: Vec<[f64; WR2_LEN]>, reciprocal| Opcode::WarpRectilinear2 { planes, center: centre, reciprocal, header: Default::default() };
    let three = vec![
        [0.97, 0.05, -0.012, 0.002, 0.001, -0.0005],
        [0.98, 0.04, -0.010, 0.001, 0.0008, -0.0004],
        [0.99, 0.03, -0.008, 0.0005, 0.0006, -0.0003],
    ];
    let forward = wr2_set(&[0.98, 0.01, 0.04, -0.01, 0.02, 0.0, -0.01], [0.0007, -0.0004], [0.0, 1.0]);
    let clamped = wr2_set(&[1.0, -0.02, 0.05, 0.01], [0.0, 0.0], [0.15, 0.8]);
    let reciprocal = wr2_set(&[1.02, 0.01, -0.03, 0.01], [-0.0006, 0.0003], [0.0, 1.0]);
    vec![
        vec![wr(three.clone())],
        vec![wr(vec![[0.96, 0.06, -0.01, 0.003, 0.0, 0.0]])],
        vec![wr2(vec![forward, clamped, reciprocal], false)],
        vec![wr2(vec![clamped], false)],
        vec![wr2(vec![reciprocal], true)],
        vec![wr(three.clone()), wr2(vec![forward], false)],
        vec![wr2(vec![reciprocal], true), wr(three)],
    ]
}

/// The source position (a pixel index in the whole image) an output pixel of the whole image samples, by the raw
/// crate's own warp functions, the opcodes of `list` applied in list order (so the last one maps the output first).
fn raw_source(list: &[Opcode], active: (usize, usize), ch: usize, (x, y): (f64, f64)) -> (f64, f64) {
    list.iter().rev().fold((x, y), |(x, y), op| match op {
        Opcode::WarpRectilinear { planes, center, .. } => {
            rectilinear_source(&OpticalFrame::new(active.0, active.1, *center), &planes[ch.min(planes.len() - 1)], x, y)
        }
        Opcode::WarpRectilinear2 { planes, center, reciprocal, .. } => {
            rectilinear2_source(&OpticalFrame::new(active.0, active.1, *center), &planes[ch.min(planes.len() - 1)], *reciprocal, x, y)
        }
        _ => (x, y),
    })
}

/// The same position by the pipeline's lens (`embedded_lens`, then `embedded_warp` / `embedded_stage`, the stages last
/// to first as `Warp::corrected_to_source` runs them), for output pixel `(x, y)` of the crop `c`, as a pixel index in
/// the whole image.
fn pipeline_source(lens: &lcc_develop::EmbeddedLens, c: Rect, ch: usize, (x, y): (usize, usize)) -> (f64, f64) {
    let (w, h) = (c.width as f64, c.height as f64);
    let mut p = Point::new(x as f64 + 0.5, y as f64 + 0.5);
    if let Some(wp) = &lens.warp {
        p = embedded_warp(wp, p, ch, w, h);
    }
    for st in lens.stages.iter().rev().flatten() {
        p = embedded_stage(st, p, ch, w, h);
    }
    (p.x - 0.5 + c.x as f64, p.y - 0.5 + c.y as f64)
}

/// The warps' source positions are the same through `lcc_raw`'s `rectilinear_source` / `rectilinear2_source` (what
/// `apply_list3` samples with) and through the pipeline's `embedded_warp` / `embedded_stage`, on every colour plane,
/// to 1e-9 px, for every list of `warp_lists`, size, crop and centre: so the radius normalisation, the centre, the
/// crop's origin, the tangential terms, the valid-radius clamps, `reciprocalRadial`, the order of a chain and the
/// `WarpRectilinear` to `WarpRectilinear2` conversion all agree.
#[test]
fn the_warp_source_positions_are_the_same_through_the_raw_functions_and_the_pipeline() {
    let mut compared = 0;
    for (size, crop) in cases() {
        for centre in CENTRES {
            for list in warp_lists(centre) {
                let raw = raw_with(size, &list, crop);
                let active = (raw.active_area.width, raw.active_area.height);
                let c = raw.crop.clipped(active.0, active.1);
                let lens = embedded_lens(&raw).expect("the warp reaches the pipeline");
                for ch in 0..3 {
                    for y in (0..c.height).step_by(11).chain([c.height - 1]) {
                        for x in (0..c.width).step_by(13).chain([c.width - 1]) {
                            let whole = ((x + c.x) as f64, (y + c.y) as f64);
                            let (rx, ry) = raw_source(&list, active, ch, whole);
                            let (px, py) = pipeline_source(&lens, c, ch, (x, y));
                            assert!(
                                (rx - px).abs() < 1e-9 && (ry - py).abs() < 1e-9,
                                "{size:?} {crop:?} {centre:?} {list:?} ch {ch} ({x}, {y}): {rx},{ry} vs {px},{py}"
                            );
                            compared += 1;
                        }
                    }
                }
            }
        }
    }
    assert!(compared > 20_000, "{compared}");
}

/// Pixels this close to the edge of the image are left out of the pixel comparison (px).
const MARGIN: f64 = 45.0;

/// The same, as pixels: `apply_list3` on a linear ramp (which bilinear sampling reproduces exactly) gives, away from
/// the borders, the ramp's value at the position the pipeline's lens samples, on each colour plane.
#[test]
fn apply_list3_samples_where_the_pipeline_samples() {
    let ramp = |c: usize, x: f64, y: f64| ((c as f64 + 1.0) * x + 0.5 * y) * 1e-3;
    let mut compared = 0;
    for (size, crop) in cases() {
        for centre in [[0.5, 0.5], [0.48, 0.53], [0.2, 0.8]] {
            for list in warp_lists(centre) {
                let raw = raw_with(size, &list, crop);
                let (aw, ah) = (raw.active_area.width, raw.active_area.height);
                let c = raw.crop.clipped(aw, ah);
                let lens = embedded_lens(&raw).unwrap();
                let mut img = Rgb32f::from_fn(aw, ah, |x, y| std::array::from_fn(|ch| ramp(ch, x as f64, y as f64) as f32));
                apply_list3(&list, &mut img).unwrap();
                for y in (0..c.height).step_by(9) {
                    for x in (0..c.width).step_by(7) {
                        for ch in 0..3 {
                            // (a position near the border is clamped by the sampler, and in a chain so is what the first
                            // warp reads of the picture the second made: the ramp is not; the warps move a pixel by far less)
                            let (wx, wy) = ((x + c.x) as f64, (y + c.y) as f64);
                            if [wx, wy].iter().zip([aw, ah]).any(|(&v, n)| v < MARGIN || v > n as f64 - 1.0 - MARGIN) {
                                continue;
                            }
                            let (sx, sy) = pipeline_source(&lens, c, ch, (x, y));
                            let got = f64::from(img.data[(y + c.y) * aw + x + c.x][ch]);
                            assert!(
                                (got - ramp(ch, sx, sy)).abs() < 2e-5,
                                "{size:?} {crop:?} {centre:?} {list:?} ch {ch} ({x}, {y}): {got} vs {}",
                                ramp(ch, sx, sy)
                            );
                            compared += 1;
                        }
                    }
                }
            }
        }
    }
    assert!(compared > 5000, "{compared}");
}

// ---------------------------------------------------------------------------------------- vignette with a warp

/// A distortion strong enough that a gain read before or after the warp differs visibly, and a vignette to go with it.
fn strong_warp(centre: [f64; 2]) -> Opcode {
    Opcode::WarpRectilinear { planes: vec![[0.93, 0.12, -0.03, 0.01, 0.0, 0.0]], center: centre, header: Default::default() }
}
fn strong_vignette(centre: [f64; 2]) -> Opcode {
    Opcode::FixVignetteRadial { k: [0.5, -0.1, 0.0, 0.0, 0.0], center: centre, header: Default::default() }
}

/// What a flat image of ones becomes under `list` through `apply_list3`, and the pipeline's own value for the same
/// pixel: its gain at the position its lens samples (`Warp::gain(src)`). Pairs for pixels away from the border.
fn gains_raw_and_pipeline(size: (usize, usize), crop: Rect, list: &[Opcode]) -> Vec<(f64, f64)> {
    let raw = raw_with(size, list, crop);
    let (aw, ah) = (raw.active_area.width, raw.active_area.height);
    let c = raw.crop.clipped(aw, ah);
    let lens = embedded_lens(&raw).unwrap();
    let vignette = lens.vignette.expect("the vignette reaches the pipeline");
    let mut img = Rgb32f::filled(aw, ah, [1.0; 3]);
    apply_list3(list, &mut img).unwrap();
    let mut pairs = Vec::new();
    for y in (0..c.height).step_by(9) {
        for x in (0..c.width).step_by(7) {
            let (wx, wy) = ((x + c.x) as f64, (y + c.y) as f64);
            if [wx, wy].iter().zip([aw, ah]).any(|(&v, n)| v < MARGIN || v > n as f64 - 1.0 - MARGIN) {
                continue;
            }
            for ch in 0..3 {
                let (sx, sy) = pipeline_source(&lens, c, ch, (x, y));
                let src = Point::new(sx - c.x as f64 + 0.5, sy - c.y as f64 + 0.5);
                pairs.push((
                    f64::from(img.data[(y + c.y) * aw + x + c.x][ch]),
                    embedded_vignette_gain(&vignette, src, c.width as f64, c.height as f64),
                ));
            }
        }
    }
    pairs
}

/// The list shape the Fujifilm reader emits (`raf_lens::corrections`: the vignette gain, then the warp; its table is the
/// illumination at the recorded image's radius): `apply_list3`, which acts in list order, gives each pixel the gain at the
/// position the warp samples it from, which is how the pipeline reads a vignette. The two consumers agree on it.
#[test]
fn a_vignette_then_a_warp_gains_the_same_through_the_raw_applier_and_the_pipeline() {
    let mut compared = 0;
    for (size, crop) in cases() {
        for centre in [[0.5, 0.5], [0.48, 0.53]] {
            let list = [strong_vignette(centre), strong_warp(centre)];
            for (raw_gain, pipeline_gain) in gains_raw_and_pipeline(size, crop, &list) {
                // (the raw side interpolates the gain between pixels: second order, far below the gap pinned next)
                assert!((raw_gain - pipeline_gain).abs() < 2e-4, "{size:?} {crop:?} {centre:?}: {raw_gain} vs {pipeline_gain}");
                compared += 1;
            }
        }
    }
    assert!(compared > 3000, "{compared}");
}

/// The radial maps of [`strong_warp`] and [`strong_vignette`] in units of the farthest corner, written out: the warp's source
/// radius for an output radius `r`, and the vignette's gain at a radius.
fn strong_source_radius(r: f64) -> f64 {
    let r2 = r * r;
    r * (0.93 + r2 * (0.12 + r2 * (-0.03 + r2 * 0.01)))
}
fn strong_gain(r: f64) -> f64 {
    let r2 = r * r;
    1.0 + r2 * (0.5 + r2 * -0.1)
}

/// What is left of the difference between the consumers for a list that warps first (a foreign DNG's
/// `[WarpRectilinear, FixVignetteRadial]`; review pass 20261207-99c6): the pipeline stores a warp and a vignette separately
/// and reads the vignette at the source position whatever the list order, `apply_list3` (the DNG tone and colour fits)
/// gains the corrected picture, the gain at the position it writes. Which order such a file means is a reading of the DNG
/// specification this repository has no copy of, so neither side is changed.
///
/// This pins the size of that difference, in a form that stays true when the pipeline is changed to keep the list order
/// (the difference is then 0 and nothing here fails; the follow-up is that change, or `docs/fuji-lens-corrections.md`'s
/// statement of it): the two gains differ by no more than the gain's own change between an output radius and the
/// radius the warp samples it from, which the formulas give in closed form. For this lens (source radius 0.93 r + ... r^7
/// in units of the farthest corner, gain 1 + 0.5 r^2 - 0.1 r^4) that change is 0.95 % of gain at its largest inside the
/// frame's border margin (the raw gain is the larger there: the warp pulls the sample inward up to r = 0.76) and 1.8 % at the corners
/// (the pipeline's is the larger there), measured by this test and stated in the doc.
#[test]
fn a_warp_then_a_vignette_differs_from_the_pipeline_by_at_most_the_gain_between_the_output_and_the_source_position() {
    let centre = [0.5, 0.5];
    let (size, crop) = ((480, 320), Rect::new(0, 0, 480, 320));
    // (the raw side interpolates the gain between pixels: second order, as in the RAF-order test)
    const NOISE: f64 = 2e-4;
    let gap = |r: f64| (strong_gain(strong_source_radius(r)) - strong_gain(r)).abs();
    let bound = (0..=1000).map(|i| gap(i as f64 / 1000.0)).fold(0.0, f64::max);
    assert!((bound - gap(1.0)).abs() < 1e-12, "the gap is largest at the corner: {bound} vs {}", gap(1.0));
    assert!((bound - 0.0179).abs() < 5e-5, "the figure the doc states: {bound}");
    let pairs = gains_raw_and_pipeline(size, crop, &[strong_warp(centre), strong_vignette(centre)]);
    assert!(pairs.len() > 1000, "{}", pairs.len());
    let apart = pairs.iter().map(|&(raw, pipeline)| (raw - pipeline).abs()).fold(0.0, f64::max);
    assert!(apart <= bound + NOISE, "the consumers differ by {apart}, more than the {bound} the formulas allow");
    // the pixels the test samples stay inside the border margin: their difference is the interior's, 0.95 %, which the doc
    // states too (and which is far above the interpolation noise, so the test sees a real difference while one exists)
    let interior = (0..=760).map(|i| gap(i as f64 / 1000.0)).fold(0.0, f64::max);
    assert!((interior - 0.0095).abs() < 5e-5, "{interior}");
}

/// A `WarpRectilinear2` set whose evaluation is degenerate, through both consumers, on every crop and plane: the source
/// position is the same one (to 1e-9 px) and always a number. Both consumers evaluate `lcc_raw::opcodes::
/// rectilinear2_offsets`, so a set the raw appliers leave alone is left alone by the pipeline too: `reciprocalRadial` with
/// a radial factor of exactly 0 (no coefficient but the tangential ones; the pipeline used to divide by 0 and sample at
/// infinity or NaN), one that is denormal (its reciprocal overflows), a NaN coefficient, a NaN valid radius (a lone one
/// is skipped by `min`/`max`, both leave the factor undefined) and valid radii in the wrong order (taken in either order).
#[test]
fn a_degenerate_wr2_set_is_evaluated_the_same_in_both_consumers() {
    let tangential = [0.001, -0.0005];
    // (name, set, reciprocal, the pixel stays where it is)
    let cases: Vec<(&str, [f64; WR2_LEN], bool, bool)> = vec![
        ("zero factor, reciprocal", wr2_set(&[], tangential, [0.0, 1.0]), true, true),
        ("denormal factor, reciprocal", wr2_set(&[f64::MIN_POSITIVE / 4.0], tangential, [0.0, 1.0]), true, true),
        ("denormal factor, forward", wr2_set(&[f64::MIN_POSITIVE / 4.0], tangential, [0.0, 1.0]), false, false),
        ("NaN coefficient", wr2_set(&[1.0, f64::NAN], tangential, [0.0, 1.0]), false, true),
        ("NaN coefficient, reciprocal", wr2_set(&[1.0, f64::NAN], tangential, [0.0, 1.0]), true, true),
        ("both valid radii NaN", wr2_set(&[1.02, 0.01], tangential, [f64::NAN, f64::NAN]), false, true),
        ("one valid radius NaN", wr2_set(&[1.02, 0.01, -0.03], tangential, [f64::NAN, 0.8]), false, false),
        ("other valid radius NaN", wr2_set(&[1.02, 0.01, -0.03], tangential, [0.15, f64::NAN]), true, false),
        ("valid radii in the wrong order", wr2_set(&[1.02, 0.01, -0.03], tangential, [0.8, 0.15]), false, false),
    ];
    let (size, crop) = ((480, 320), Rect::new(10, 6, 452, 304));
    for (name, set, reciprocal, stays) in cases {
        for centre in [[0.5, 0.5], [0.48, 0.53], [0.2, 0.8]] {
            let list = [Opcode::WarpRectilinear2 { planes: vec![set], center: centre, reciprocal, header: Default::default() }];
            let raw = raw_with(size, &list, crop);
            let active = (raw.active_area.width, raw.active_area.height);
            let c = raw.crop.clipped(active.0, active.1);
            let lens = embedded_lens(&raw).expect("the stage reaches the pipeline");
            for ch in 0..3 {
                for (x, y) in [(0, 0), (c.width - 1, c.height - 1), (100, 200), (226, 152), (5, 290)] {
                    let whole = ((x + c.x) as f64, (y + c.y) as f64);
                    let (rx, ry) = raw_source(&list, active, ch, whole);
                    let (px, py) = pipeline_source(&lens, c, ch, (x, y));
                    assert!(rx.is_finite() && ry.is_finite() && px.is_finite() && py.is_finite(), "{name}: ({x}, {y}): {rx},{ry} vs {px},{py}");
                    assert!(
                        (rx - px).abs() < 1e-9 && (ry - py).abs() < 1e-9,
                        "{name} {centre:?} ch {ch} ({x}, {y}): raw {rx},{ry} vs pipeline {px},{py}"
                    );
                    if stays {
                        assert!((px - whole.0).abs() < 1e-9 && (py - whole.1).abs() < 1e-9, "{name} stays: pipeline ({x}, {y}): {px}, {py}");
                        assert!((rx - whole.0).abs() < 1e-9 && (ry - whole.1).abs() < 1e-9, "{name} stays: raw ({x}, {y}): {rx}, {ry}");
                    } else {
                        assert!((px - whole.0).abs() > 1e-6 || (py - whole.1).abs() > 1e-6, "{name} does not stay: ({x}, {y})");
                    }
                }
            }
        }
    }
}

/// What the pipeline keeps of a list longer than its lens has room for, pinned (`apply_list3` applies up to its pass
/// cap of every kind): the first `WarpRectilinear` when there is no `WarpRectilinear2`, the first `FixVignetteRadial`,
/// and the first `WARP_STAGES` stages of a chain. The rest is not drawn.
#[test]
fn the_pipeline_keeps_the_first_of_each_kind_and_the_first_stages_of_a_chain() {
    let (size, crop) = ((480, 320), Rect::new(0, 0, 480, 320));
    let wr = |k0: f64| Opcode::WarpRectilinear { planes: vec![[k0, 0.0, 0.0, 0.0, 0.0, 0.0]], center: [0.5, 0.5], header: Default::default() };
    let vig = |k0: f64| Opcode::FixVignetteRadial { k: [k0, 0.0, 0.0, 0.0, 0.0], center: [0.5, 0.5], header: Default::default() };
    let lens = embedded_lens(&raw_with(size, &[wr(0.9), vig(0.2), wr(0.8), vig(0.3)], crop)).unwrap();
    assert_eq!(lens.warp.map(|w| w.planes[0][0]), Some(0.9));
    assert_eq!(lens.vignette.map(|v| v.k[0]), Some(0.2));
    assert!(!lens.has_stages());
    let wr2 = |k0: f64| {
        let mut set = [0.0; WR2_LEN];
        (set[0], set[18]) = (k0, 1.0);
        Opcode::WarpRectilinear2 { planes: vec![set], center: [0.5, 0.5], reciprocal: false, header: Default::default() }
    };
    let list: Vec<Opcode> = [1.01, 1.02, 1.03, 1.04, 1.05].map(wr2).to_vec();
    let lens = embedded_lens(&raw_with(size, &list, crop)).unwrap();
    let kept: Vec<f64> = lens.stages.iter().flatten().map(|s| s.planes[0][0]).collect();
    assert_eq!(kept, vec![1.01, 1.02, 1.03]);
    assert!(lens.warp.is_none());
}
