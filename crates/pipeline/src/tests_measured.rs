//! The kept measurements over mask planes (the masks' Whites / Blacks ranges, the Recolor main colours): served again
//! for the same edit and the very same mattes, measured again for other ones.

use std::sync::Arc;

use lcc_develop::{DevelopSettings, LocalAdjustments, Mask, MaskComponent, MaskOp, MaskShape};
use lcc_raster::{Image, Rgb32f};

use crate::SourceInfo;
use crate::geometry::Frame;
use crate::masks::{MatteKind, Mattes};

const W: usize = 96;
const H: usize = 64;

/// A sky matte over the left or the right half: the same size either way.
fn half(left: bool) -> Mattes {
    let mut m = Mattes::default();
    let data = (0..W * H).map(|i| if (i % W < W / 2) == left { 255 } else { 0 }).collect();
    m.push(MatteKind::Sky, Image { width: W, height: H, data });
    m
}

/// A bright red left half and a dim blue right half (`seed` keeps one test's source apart from another's).
fn scene(seed: f32) -> Rgb32f {
    Rgb32f::from_fn(W, H, |x, _| if x < W / 2 { [0.6, 0.08 + seed, 0.06] } else { [0.02, 0.03 + seed, 0.09] })
}

/// One Sky mask (drawn from the matte) with `adjust`.
fn sky(adjust: LocalAdjustments) -> DevelopSettings {
    let mut s = DevelopSettings::default();
    s.masks.push(Mask {
        id: 1,
        adjust,
        components: vec![MaskComponent { anchor: None, name: None, op: MaskOp::Add, invert: false, shape: MaskShape::Sky }],
        ..Default::default()
    });
    s
}

#[test]
fn whites_ranges_are_kept_for_the_same_mattes_however_they_are_wrapped() {
    let (src, info) = (scene(0.001), SourceInfo::default());
    let s = sky(LocalAdjustments { whites: 50.0, ..Default::default() });
    let frame = Frame::new(W, H, &s, false);
    let ranges = |m: &Mattes| crate::mask_tone::ranges(&src, &info, &s, &frame, Some(m), usize::MAX);
    let measures = || crate::mask_tone::MEASURES.with(std::cell::Cell::get);

    let mut held = Box::new(half(true));
    let before = measures();
    let left = ranges(&held);
    assert_eq!(measures(), before + 1);
    // another wrapper round the same planes (what every render's plan makes), at another address
    let again = Box::new((*held).clone());
    assert_eq!(ranges(&again), left);
    assert_eq!(measures(), before + 1, "the same planes are not measured again");
    // other planes of the same size, at the same address
    *held = half(false);
    let right = ranges(&held);
    assert_eq!(measures(), before + 2, "other planes are measured");
    assert!((left[0][1] - right[0][1]).abs() > 1.0, "the dim half has its own range: {left:?} {right:?}");
}

/// A render cut short at its cancel may have measured a picture without all its filters: nothing of it is kept.
#[test]
fn a_range_measured_by_a_cut_render_is_not_kept() {
    let (src, info) = (scene(0.003), SourceInfo::default());
    let s = sky(LocalAdjustments { whites: 50.0, ..Default::default() });
    let frame = Frame::new(W, H, &s, false);
    let mattes = half(true);
    let ranges = || crate::mask_tone::ranges(&src, &info, &s, &frame, Some(&mattes), usize::MAX);
    let measures = || crate::mask_tone::MEASURES.with(std::cell::Cell::get);
    let before = measures();
    let (_, cut) = crate::with_cancel(None, || {
        crate::note_cut();
        ranges()
    });
    assert!(cut);
    assert_eq!(measures(), before + 1);
    ranges();
    assert_eq!(measures(), before + 2, "the next render measures again");
    ranges();
    assert_eq!(measures(), before + 2, "a whole render's measurement is kept");
}

#[test]
fn recolor_colours_are_kept_for_the_same_mattes_however_they_are_wrapped() {
    let (src, info) = (scene(0.002), SourceInfo::default());
    let s = sky(LocalAdjustments { recolor: 100.0, recolor_g: 0.7, ..Default::default() });
    let frame = Frame::new(W, H, &s, false);
    let references = |m: &Mattes| crate::recolor::measure::references(&src, &info, &s, &frame, Some(m), usize::MAX, false);
    let measures = || crate::recolor::measure::MEASURED.with(std::cell::Cell::get);

    let mut held = Box::new(half(true));
    let before = measures();
    let red = references(&held);
    assert_eq!(measures(), before + 1);
    let again = Box::new((*held).clone());
    assert_eq!(references(&again), red);
    assert_eq!(measures(), before + 1, "the same planes are not measured again");
    *held = half(false);
    let blue = references(&held);
    assert_eq!(measures(), before + 2, "other planes are measured");
    assert!(red[0].1.h[0] > 0.5 && blue[0].1.h[1] < -0.5, "red then blue: {red:?} {blue:?}");
}

/// New automatic selections (another `Arc`, as after a model was installed) are measured again.
#[test]
fn new_automatic_selections_are_measured_again() {
    let (src, info) = (scene(0.003), SourceInfo::default());
    let s = sky(LocalAdjustments { whites: 50.0, ..Default::default() });
    let frame = Frame::new(W, H, &s, false);
    let auto = |v: f32| {
        let p = lcc_raster::Plane { width: W, height: H, data: (0..W * H).map(|i| if (i % W < W / 2) == (v > 0.0) { 1.0 } else { 0.0 }).collect() };
        let none = lcc_raster::Plane::new(0, 0);
        let a = crate::auto_mask::AutoMasks {
            sky: p,
            subject: none.clone(),
            water: none.clone(),
            vegetation: none,
            person: None,
            terrain: Vec::new(),
            depth: None,
        };
        let mut m = Mattes::default();
        m.auto = Some(Arc::new(a));
        m
    };
    let measures = || crate::mask_tone::MEASURES.with(std::cell::Cell::get);
    let before = measures();
    let first = crate::mask_tone::ranges(&src, &info, &s, &frame, Some(&auto(1.0)), usize::MAX);
    let second = crate::mask_tone::ranges(&src, &info, &s, &frame, Some(&auto(-1.0)), usize::MAX);
    assert_eq!(measures(), before + 2);
    assert_ne!(first, second);
}

/// Everything a mask's alpha depends on is in the key, field by field: Refine Edges 1 with Feather 50 is not Refine
/// Edges 15 with Feather 0 (run together both read "150"), and nor is the same mask placed on the photo.
#[test]
fn whites_ranges_tell_apart_mask_fields_that_read_alike_run_together() {
    let (src, info) = (scene(0.004), SourceInfo::default());
    let mut s = sky(LocalAdjustments { whites: 50.0, ..Default::default() });
    let frame = Frame::new(W, H, &s, false);
    let m = half(true);
    let ranges = |s: &DevelopSettings| crate::mask_tone::ranges(&src, &info, s, &frame, Some(&m), usize::MAX);
    let measures = || crate::mask_tone::MEASURES.with(std::cell::Cell::get);
    let before = measures();
    (s.masks[0].refine, s.masks[0].feather) = (1.0, 50.0);
    ranges(&s);
    (s.masks[0].refine, s.masks[0].feather) = (15.0, 0.0);
    ranges(&s);
    assert_eq!(measures(), before + 2, "Refine Edges and Feather");
    s.masks[0].on_photo = !s.masks[0].on_photo;
    ranges(&s);
    assert_eq!(measures(), before + 3, "placed on the photo");
}

/// A measurement made while this thread's render was cut short is not kept: its picture lacked what was cut.
#[test]
fn a_recolor_measured_in_a_cut_render_is_measured_again() {
    let (src, info) = (scene(0.005), SourceInfo::default());
    let s = sky(LocalAdjustments { recolor: 100.0, recolor_g: 0.7, ..Default::default() });
    let frame = Frame::new(W, H, &s, false);
    let m = half(true);
    let references = || crate::recolor::measure::references(&src, &info, &s, &frame, Some(&m), usize::MAX, false);
    let measures = || crate::recolor::measure::MEASURED.with(std::cell::Cell::get);
    let before = measures();
    let flag = Arc::new(std::sync::atomic::AtomicBool::new(true));
    crate::with_cancel(Some(flag), || {
        crate::note_cut();
        references()
    });
    references();
    assert_eq!(measures(), before + 2, "the cut measurement was not kept");
    references();
    assert_eq!(measures(), before + 2, "the whole one is");
}

/// A slider drag (draft renders) is measured cheaper than the render at rest: once for a mask the preview-sized pass
/// sees, however small, where a full render takes the finer pass too. A full measurement serves a draft; a draft's
/// never serves a full render.
#[test]
fn a_drag_is_measured_without_the_finer_pass() {
    let src = Rgb32f::from_fn(768, 512, |x, _| if x < 384 { [0.6, 0.086, 0.06] } else { [0.02, 0.036, 0.09] });
    let info = SourceInfo::default();
    let mut s = sky(LocalAdjustments { recolor: 100.0, recolor_g: 0.7, ..Default::default() });
    // a small dot: under SMALL_WEIGHT on the preview-sized pass, over MIN_WEIGHT
    s.masks[0].components[0].shape =
        MaskShape::Radial { center: lcc_geom::Point::new(0.25, 0.5), rx: 0.008, ry: 0.008, angle: 0.0, feather: 0.0, invert: false };
    let frame = Frame::new(768, 512, &s, false);
    let references = |s: &DevelopSettings, draft: bool| crate::recolor::measure::references(&src, &info, s, &frame, None, usize::MAX, draft);
    let passes = || crate::recolor::measure::PASSES.with(std::cell::Cell::get);
    let before = passes();
    s.light.exposure = 0.1;
    let dragged = references(&s, true);
    assert_eq!((dragged.len(), passes()), (1, before + 1), "one pass for a drag");
    assert_eq!(references(&s, true), dragged);
    assert_eq!(passes(), before + 1, "kept for drafts");
    let rest = references(&s, false);
    assert_eq!(passes(), before + 3, "at rest: the preview-sized pass and the finer one");
    assert!((rest[0].1.l - dragged[0].1.l).abs() < 0.02, "the same colour: {rest:?} {dragged:?}");
    assert_eq!(references(&s, true), rest);
    assert_eq!(passes(), before + 3, "the full measurement serves a draft");
}
