//! The masks a render applies are the first `cap` of the visible ones with components ([`masks::kept_within`]), and
//! every per-mask list of the render follows exactly them: a mask past the cap contributes nothing anywhere
//! (REVIEW2-12). The cap is passed in (a small one), so no 24 MP image is built; the end-to-end cases give the
//! whole-frame size of a huge export to a tiny image, as `a_window_keeps_the_masks_its_whole_frame_keeps` does.

use std::sync::Arc;

use lcc_develop::{DevelopSettings, Hsl, LocalAdjustments, Mask, MaskComponent, MaskOp, MaskShape, Mixer, PointColor};
use lcc_geom::Point;
use lcc_raster::Rgb32f;

use crate::local::{Planes, prepare};
use crate::{Quality, SourceInfo, masks};

fn whole_frame() -> MaskShape {
    MaskShape::Radial { center: Point::new(0.5, 0.5), rx: 4.0, ry: 4.0, angle: 0.0, feather: 0.0, invert: false }
}

fn mask(id: u32) -> Mask {
    Mask {
        id,
        components: vec![MaskComponent { anchor: None, name: None, op: MaskOp::Add, invert: false, shape: whole_frame() }],
        ..Default::default()
    }
}

fn doc(masks: Vec<Mask>) -> DevelopSettings {
    DevelopSettings { masks, ..Default::default() }
}

fn ids(list: &[&Mask]) -> Vec<u32> {
    list.iter().map(|m| m.id).collect()
}

fn point_color() -> PointColor {
    PointColor { lum: 0.5, chroma: 0.1, hue: 55.0, hue_shift: 60.0, range: 100.0, ..Default::default() }
}

fn orange_desaturated() -> Mixer {
    Mixer { orange: Hsl { sat: -100.0, ..Default::default() }, ..Default::default() }
}

/// The selector itself: hidden masks and masks without components never count towards the cap, the first `cap` of
/// the rest are kept in order, and a cap of 0 keeps none. `kept` is the same rule at the cap of the whole frame.
#[test]
fn the_kept_masks_are_the_first_live_ones_up_to_the_cap() {
    let mut hidden = mask(2);
    hidden.visible = false;
    let empty = Mask { id: 3, ..Default::default() };
    let s = doc(vec![mask(1), hidden, empty, mask(4), mask(5), mask(6)]);
    let kept = |cap: usize| ids(&masks::kept_within(&s.masks, cap).collect::<Vec<_>>());
    assert_eq!(kept(0), Vec::<u32>::new());
    assert_eq!(kept(1), [1]);
    assert_eq!(kept(2), [1, 4]);
    assert_eq!(kept(4), [1, 4, 5, 6], "at the number of live masks: all of them");
    assert_eq!(kept(5), [1, 4, 5, 6], "above it: no more");
    assert_eq!(masks::dropped_within(&s.masks, 3), 1);
    assert_eq!(masks::dropped_within(&s.masks, 4), 0);
    assert_eq!(masks::dropped_within(&s.masks, 0), 4);
    // the whole frame decides the cap: a frame with room for every mask keeps them all, a huge one only the first
    assert_eq!(ids(&masks::kept(&s, (24, 16))), [1, 4, 5, 6]);
    let many = doc((1..=masks::max_masks(20_000, 20_000) as u32 + 3).map(mask).collect());
    assert_eq!(masks::kept(&many, (20_000, 20_000)).len(), masks::max_masks(20_000, 20_000));
    assert_eq!(ids(&masks::kept(&many, (20_000, 20_000))), (1..=masks::max_masks(20_000, 20_000) as u32).collect::<Vec<_>>());
}

/// Local Point Color and local Color Mixers: one entry per kept mask, so the lists line up with the evaluated planes
/// and the first masks' adjustments survive; a mask past the cap switches nothing on.
#[test]
fn local_point_color_and_mixers_follow_the_kept_masks() {
    let mut a = mask(1);
    a.point_colors = vec![point_color()];
    a.mixer = orange_desaturated();
    let b = mask(2);
    let mut c = mask(3);
    c.point_colors = vec![point_color()];
    c.mixer = orange_desaturated();
    let s = doc(vec![a, b, c]);
    let points = crate::colorops::mask_point_ks(&s, 2);
    assert_eq!(points.len(), 2, "one list per kept mask");
    assert_eq!((points[0].len(), points[1].len()), (1, 0));
    let mixers = crate::colorops::mask_mixer_ks(&s, 2);
    assert_eq!(mixers.len(), 2);
    assert!(mixers[0].is_some() && mixers[1].is_none());
    // all three kept: the third's counts too
    assert_eq!(crate::colorops::mask_point_ks(&s, 3).len(), 3);
    // only the mask past the cap carries any: nothing is switched on
    let mut only_third = s.clone();
    only_third.masks[0].point_colors.clear();
    only_third.masks[0].mixer = Mixer::default();
    assert!(crate::colorops::mask_point_ks(&only_third, 2).is_empty());
    assert!(crate::colorops::mask_mixer_ks(&only_third, 2).is_empty());
    assert_eq!(crate::colorops::mask_point_ks(&only_third, 3).len(), 3);
}

/// Whites / Blacks tone ranges: one per kept mask; a mask past the cap with Whites measures nothing.
#[test]
fn tone_ranges_follow_the_kept_masks() {
    let (w, h) = (48usize, 32usize);
    let src = Rgb32f::from_fn(w, h, |x, _| {
        let v = 0.05 + 0.5 * x as f32 / w as f32;
        [v, v, v]
    });
    let whites = |id: u32, on: bool| Mask { adjust: LocalAdjustments { whites: if on { 80.0 } else { 0.0 }, ..Default::default() }, ..mask(id) };
    let ranges = |s: &DevelopSettings, cap: usize| {
        let frame = crate::geometry::Frame::new(w, h, s, true);
        crate::mask_tone::ranges(&src, &SourceInfo::default(), s, &frame, None, cap)
    };
    let first = doc(vec![whites(1, true), whites(2, false), whites(3, false)]);
    let r = ranges(&first, 2);
    assert_eq!(r.len(), 2, "one range per kept mask");
    assert_ne!(r[0], crate::finish::DEFAULT_MASK_TONE, "the first mask's own range survives the cap");
    assert_eq!(r[1], crate::finish::DEFAULT_MASK_TONE, "a mask without Whites keeps the default");
    let third = doc(vec![whites(1, false), whites(2, false), whites(3, true)]);
    assert!(ranges(&third, 2).is_empty(), "Whites on a mask past the cap measure nothing");
    assert_eq!(ranges(&third, 3).len(), 3);
}

/// A mask past the cap does not switch on Lens Blur (nor its reach or cache key), nor the Clarity / Texture / Dehaze
/// base planes.
#[test]
fn a_mask_past_the_cap_switches_nothing_on() {
    let plain = mask(1);
    let blurring = Mask { adjust: LocalAdjustments { lens_blur: 60.0, clarity: 50.0, noise: 40.0, dehaze: 30.0, ..Default::default() }, ..mask(2) };
    let s = doc(vec![plain, blurring]);
    assert!(!crate::lens_blur::masks_blur(&s, 1) && !crate::lens_blur::renders(&s, None, 1));
    assert!(crate::lens_blur::key(&s, None, 1).is_none());
    assert_eq!(crate::lens_blur::reach(&s, 100.0, 1), 0.0);
    assert!(crate::lens_blur::masks_blur(&s, 2) && crate::lens_blur::renders(&s, None, 2));
    assert!(crate::lens_blur::key(&s, None, 2).is_some());
    assert!(crate::lens_blur::reach(&s, 100.0, 2) > 0.0);
    let sig = |cap: usize| crate::local::plane_sigmas(&s, 1000.0, 1000.0, Quality::Full, cap);
    let past = sig(1);
    assert!(past.clarity.is_none() && past.dark.is_none() && past.chroma.is_none() && past.texture.is_none(), "{past:?}");
    let within = sig(2);
    assert!(within.clarity.is_some() && within.dark.is_some() && within.chroma.is_some() && within.texture.is_some(), "{within:?}");
    // Lens Blur on a mask past the cap leaves the picture alone
    let (w, h) = (24usize, 16usize);
    let src = Rgb32f::from_fn(w, h, |x, _| [if x % 2 == 0 { 0.8 } else { 0.1 }; 3]);
    let frame = crate::geometry::Frame::new(w, h, &s, true);
    let mut blurred = src.clone();
    crate::lens_blur::blur_masks(&mut blurred, &s, &frame, 100.0, None, 1);
    assert_eq!(blurred.data, src.data, "past the cap: untouched");
    crate::lens_blur::blur_masks(&mut blurred, &s, &frame, 100.0, None, 2);
    assert_ne!(blurred.data, src.data, "within the cap: blurred (the test would otherwise prove nothing)");
}

/// The Recolor references measure the kept masks only.
#[test]
fn recolor_references_are_measured_for_the_kept_masks_only() {
    let src = Rgb32f::filled(16, 16, [0.5, 0.2, 0.1]);
    let recolor = Mask { adjust: LocalAdjustments { recolor: 100.0, ..Default::default() }, ..mask(2) };
    let s = doc(vec![mask(1), recolor]);
    let frame = crate::geometry::Frame::new(16, 16, &s, true);
    let refs = |cap: usize| crate::recolor::measure::references(&src, &SourceInfo::default(), &s, &frame, None, cap);
    assert!(refs(1).is_empty(), "the Recolor mask is past the cap");
    assert_eq!(refs(2).iter().map(|r| r.0).collect::<Vec<_>>(), [2]);
}

/// A document over the cap, end to end (a tiny image given the size of a huge export): the first mask's local Color
/// Mixer is still applied (the old lists, built over every visible mask, no longer lined up with the kept masks and
/// were thrown away whole), the all-masks overlay lists exactly the kept masks, and the plan says how many were left out.
#[test]
fn a_document_over_the_cap_keeps_the_adjustments_of_its_kept_masks() {
    let (w, h) = (24usize, 16usize);
    let full = (20_000usize, 20_000usize);
    let cap = masks::max_masks(full.0, full.1);
    let n = cap + 4;
    let src = Rgb32f::from_fn(w, h, |_, y| {
        let v = 0.1 + 0.4 * y as f32 / h as f32;
        [v, v * 0.55, v * 0.2]
    });
    let info = SourceInfo::default();
    let build = |mixer: Mixer| {
        let mut list: Vec<Mask> = (1..=n as u32).map(mask).collect();
        list[0].mixer = mixer;
        doc(list)
    };
    let req = crate::RenderRequest::fit(w, h);
    let shot = |s: &DevelopSettings| {
        let mut plan = crate::plan(&src, &info, s, &req);
        plan.full_size = full;
        assert_eq!(plan.mask_cap(), cap);
        let frame = plan.frame.clone();
        let prep = prepare(Arc::new(src.clone()), s, &frame, plan.px_per_long, Quality::Full, &mut Planes::default(), None, full);
        assert_eq!(prep.masks.len(), cap);
        let none = crate::plugin_filters::Stack::empty();
        let mut warnings = Vec::new();
        let post = crate::finish::Post { stack: &none, frame: Default::default(), warnings: std::cell::RefCell::new(&mut warnings) };
        let out = crate::finish::finish(&prep, s, &frame, &info, crate::OutputSpace::Srgb, None, None, &post);
        let overlay =
            crate::overlay_alphas_all(crate::Overlay::AllMasks { view: Default::default(), color: [255, 0, 0], opacity: 128 }, &plan, &prep);
        (out, overlay, crate::plan_warnings(&plan))
    };
    let (neutral, ..) = shot(&build(Mixer::default()));
    let (mixed, overlay, warnings) = shot(&build(orange_desaturated()));
    let spread = |img: &lcc_raster::Rgba8| {
        let p = img.get(w / 2, h / 2);
        i32::from(p[0]) - i32::from(p[2])
    };
    assert!(spread(&mixed) < spread(&neutral) - 20, "the first mask's mixer is applied: {} vs {}", spread(&mixed), spread(&neutral));
    assert_eq!(overlay.map(|o| o.len()), Some(cap), "the overlay shows the masks that are applied");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains(&format!("4 of the {n}")), "{}", warnings[0]);
}
