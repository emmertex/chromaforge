//! The lens opcodes (`WarpRectilinear`, `WarpRectilinear2`, `FixVignetteRadial`) have two consumers: `lcc_raw`'s own
//! appliers (`apply_list3`, which the DNG tone and colour fits and the merge use) and the develop pipeline's lens
//! (`embedded_lens` here, then `lcc_pipeline::optics`), which draws every visible render. They sit in different crates
//! and cannot import each other below this one, so this is where the agreement is pinned: one list through both, the
//! same source positions and gains (review pass 20261207-99c6).

use lcc_geom::{Orientation, Point};
use lcc_pipeline::optics::embedded_vignette_gain;
use lcc_raster::Rgb32f;
use lcc_raw::opcodes::{OpticalFrame, apply_list3};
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
            let op = Opcode::FixVignetteRadial { k, center: centre };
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
            let raw = raw_with(size, &[Opcode::FixVignetteRadial { k: [0.1; 5], center: centre }], crop);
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
