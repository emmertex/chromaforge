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

/// The whole output frame of the plan-level cases: 18000 x 12000 (216 MP, the source's 3:2), whose cap is the minimum.
const HUGE: (usize, usize) = (18_000, 12_000);

/// The plan of a 24 x 16 window in the middle of a `HUGE` export of a 24 x 16 source (a tiny image given the size of a
/// huge export, so nothing big is built). The size comes from the REQUEST, as in a zoomed view of an export: nothing is
/// assigned to the plan afterwards, so every list `plan()` builds is built under the cap `plan()` itself works out.
fn huge_window_plan<'a>(src: &Rgb32f, s: &'a DevelopSettings) -> crate::Plan<'a> {
    let req = crate::RenderRequest {
        exact_size: true,
        window: Some(crate::PixelWindow { x: 9000, y: 6000, w: 24, h: 16 }),
        ..crate::RenderRequest::fit(HUGE.0, HUGE.1)
    };
    let plan = crate::plan(src, &SourceInfo::default(), s, &req);
    assert_eq!(plan.full_size, HUGE, "the request, not the test, sizes the whole frame");
    assert_eq!((plan.w, plan.h), (24, 16), "the window, with nothing around it grown");
    plan
}

fn tiny_src() -> Rgb32f {
    Rgb32f::from_fn(24, 16, |x, _| {
        let v = 0.1 + 0.4 * x as f32 / 24.0;
        [v, v * 0.6, v * 0.3]
    })
}

/// `n` plain masks, the one at `index` (0-based) changed by `edit`.
fn plain_with(n: usize, index: usize, edit: impl FnOnce(&mut Mask)) -> DevelopSettings {
    let mut list: Vec<Mask> = (1..=n as u32).map(mask).collect();
    edit(&mut list[index]);
    doc(list)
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
/// the rest are kept in order, and a cap of 0 keeps none. The cap is the plan's ([`crate::Plan::mask_cap`], the
/// whole output frame's): a frame with room for every mask keeps them all, a huge one only the first.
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
    // the plan's cap, below / at / above it, with hidden and empty masks among the masks
    let src = tiny_src();
    let cap = huge_window_plan(&src, &s).mask_cap();
    assert_eq!(cap, 16, "the cap of a 216 MP frame is the minimum");
    let small_cap = crate::plan(&src, &SourceInfo::default(), &s, &crate::RenderRequest::fit(24, 16)).mask_cap();
    assert!(small_cap >= 6, "a frame with room for every mask keeps them all: {small_cap}");
    assert_eq!(kept(small_cap), [1, 4, 5, 6]);
    let list = |live: usize| {
        let mut l: Vec<Mask> = (1..=live as u32).map(mask).collect();
        l.insert(1, Mask { visible: false, ..mask(100) });
        l.insert(2, Mask { id: 101, ..Default::default() });
        l
    };
    for (live, want) in [(cap - 1, cap - 1), (cap, cap), (cap + 1, cap)] {
        let l = list(live);
        let got = masks::kept_within(&l, cap).map(|m| m.id).collect::<Vec<_>>();
        assert_eq!(got.len(), want, "{live} live masks under the cap {cap}");
        assert!(got.iter().copied().eq(1..=want as u32), "the first live ones in order, the hidden and the empty one passed over: {got:?}");
        assert_eq!(masks::dropped_within(&l, cap), live - want);
    }
}

/// `plan()` builds the Whites / Blacks tone ranges under the cap of the whole output frame, from the request alone:
/// Whites on a mask past it measure nothing, on a mask within it they do (one range per kept mask).
#[test]
fn the_plan_measures_tone_ranges_for_the_kept_masks_only() {
    let src = tiny_src();
    let cap = 16;
    let whites = |m: &mut Mask| m.adjust.whites = 80.0;
    let past = plan_ranges(&src, &plain_with(cap + 1, cap, whites));
    assert_eq!(past, 0, "Whites on the first mask past the cap");
    let at = plan_ranges(&src, &plain_with(cap + 1, cap - 1, whites));
    assert_eq!(at, cap, "Whites on the last kept mask: one range per kept mask");
    let first = plan_ranges(&src, &plain_with(cap + 1, 0, whites));
    assert_eq!(first, cap);
}

fn plan_ranges(src: &Rgb32f, s: &DevelopSettings) -> usize {
    huge_window_plan(src, s).mask_tone.len()
}

/// `plan()` measures the Recolor references of the kept masks only.
#[test]
fn the_plan_measures_recolor_for_the_kept_masks_only() {
    let src = tiny_src();
    let cap = 16;
    let recolor = |m: &mut Mask| m.adjust.recolor = 100.0;
    let refs = |index: usize| huge_window_plan(&src, &plain_with(cap + 1, index, recolor)).recolor.iter().map(|r| r.0).collect::<Vec<_>>();
    assert!(refs(cap).is_empty(), "Recolor on the first mask past the cap");
    assert_eq!(refs(cap - 1), [cap as u32], "Recolor on the last kept mask");
}

/// Lens Blur on a mask past the cap neither grows the window the plan reads (`lens_blur::reach`) nor changes the
/// cache key of the blurred image; on a kept mask it does both.
#[test]
fn the_plan_grows_and_keys_for_lens_blur_on_the_kept_masks_only() {
    let src = tiny_src();
    let cap = 16;
    let blur = |m: &mut Mask| m.adjust.lens_blur = 20.0;
    let plan_of = |s: &DevelopSettings| {
        let p = huge_window_plan_grown(&src, s);
        (p.w, p.h, p.lin_key)
    };
    let (w0, h0, key0) = plan_of(&plain_with(cap + 1, cap, |_| {}));
    let (w1, h1, key1) = plan_of(&plain_with(cap + 1, cap, blur));
    assert_eq!((w1, h1, key1), (w0, h0, key0), "past the cap: the plan is the one of a document without the blur");
    let (w2, h2, key2) = plan_of(&plain_with(cap + 1, cap - 1, blur));
    assert!(w2 > w0 && h2 > h0, "within the cap the window grows by the blur's reach: {w2} x {h2} vs {w0} x {h0}");
    assert_ne!(key2, key0, "and the key of the blurred image follows the mask");
}

/// A windowed render measures the frame's airlight for a mask that dehazes, and only for one the render applies: not
/// for a hidden one, nor one past the cap.
#[test]
fn the_plan_measures_the_airlight_for_dehaze_on_the_kept_masks_only() {
    let src = tiny_src();
    let cap = 16;
    let dehaze = |m: &mut Mask| m.adjust.dehaze = 40.0;
    let air = |s: &DevelopSettings| huge_window_plan_grown(&src, s).fixed_air.is_some();
    assert!(air(&plain_with(cap + 1, cap - 1, dehaze)), "on the last kept mask");
    assert!(!air(&plain_with(cap + 1, cap, dehaze)), "on the first mask past the cap");
    assert!(
        !air(&plain_with(cap + 1, 3, |m| {
            dehaze(m);
            m.visible = false;
        })),
        "on a hidden mask"
    );
}

/// A brush mask over the dab budget fails a render only when the render draws it: one past the cap is never drawn.
#[test]
fn the_brush_budget_is_checked_for_the_kept_masks_only() {
    use lcc_develop::BrushStroke;
    let src = tiny_src();
    let zigzag: Vec<Point> = (0..600).map(|i| Point::new(if i % 2 == 0 { 0.0 } else { 1.0 }, 0.5)).collect();
    let stroke = BrushStroke { points: zigzag, size: 0.0005, feather: 0.0, flow: 100.0, density: 100.0, ..Default::default() };
    let brush = |m: &mut Mask| m.components[0].shape = MaskShape::Brush { strokes: vec![stroke.clone()] };
    let req = crate::RenderRequest { exact_size: true, ..crate::RenderRequest::fit(HUGE.0, HUGE.1) };
    let check = |s: &DevelopSettings| crate::check_brush_budget(&src, &SourceInfo::default(), s, &req);
    let cap = 16;
    assert!(check(&plain_with(cap + 1, 0, brush)).is_err(), "the brush mask is kept: its strokes are over the budget");
    assert!(check(&plain_with(cap + 1, cap - 1, brush)).is_err(), "the last kept mask");
    assert_eq!(check(&plain_with(cap + 1, cap, brush)), Ok(()), "the first mask past the cap is never drawn");
}

/// [`huge_window_plan`] without the check that the window is not grown (Lens Blur grows it).
fn huge_window_plan_grown<'a>(src: &Rgb32f, s: &'a DevelopSettings) -> crate::Plan<'a> {
    let req = crate::RenderRequest {
        exact_size: true,
        window: Some(crate::PixelWindow { x: 9000, y: 6000, w: 24, h: 16 }),
        ..crate::RenderRequest::fit(HUGE.0, HUGE.1)
    };
    crate::plan(src, &SourceInfo::default(), s, &req)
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
    let refs = |cap: usize| crate::recolor::measure::references(&src, &SourceInfo::default(), &s, &frame, None, cap, false);
    assert!(refs(1).is_empty(), "the Recolor mask is past the cap");
    assert_eq!(refs(2).iter().map(|r| r.0).collect::<Vec<_>>(), [2]);
}

/// A document over the cap, end to end (a tiny image given the size of a huge export): the first mask's local Color
/// Mixer is still applied (the old lists, built over every visible mask, no longer lined up with the kept masks and
/// were thrown away whole), the all-masks overlay lists exactly the kept masks, and the plan says how many were left out.
#[test]
fn a_document_over_the_cap_keeps_the_adjustments_of_its_kept_masks() {
    let (w, h) = (24usize, 16usize);
    let full = HUGE;
    let cap = 16;
    let n = cap + 4;
    let src = Rgb32f::from_fn(w, h, |_, y| {
        let v = 0.1 + 0.4 * y as f32 / h as f32;
        [v, v * 0.55, v * 0.2]
    });
    let info = SourceInfo::default();
    let build = |mixer: Mixer| {
        let mut list: Vec<Mask> = (1..=n as u32).map(mask).collect();
        list[0].mixer = mixer;
        // Whites and Recolor on the masks past the cap: the plan's lists, fed to the render below, hold nothing of them
        for m in &mut list[cap..] {
            m.adjust.whites = 80.0;
            m.adjust.recolor = 100.0;
        }
        doc(list)
    };
    let shot = |s: &DevelopSettings| {
        // the plan of a window of a huge export, from the request alone (no field assigned afterwards)
        let plan = huge_window_plan(&src, s);
        assert_eq!(plan.mask_cap(), cap);
        let frame = plan.frame.clone();
        let mut prep = prepare(Arc::new(src.clone()), s, &frame, plan.px_per_long, Quality::Full, &mut Planes::default(), None, full);
        assert_eq!(prep.masks.len(), cap);
        // (what `render_impl` copies from the plan)
        assert!(plan.mask_tone.is_empty() && plan.recolor.is_empty(), "nothing past the cap is measured");
        prep.mask_tone = plan.mask_tone.clone();
        prep.recolor = plan.recolor.clone();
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

/// The Recolor measurement is keyed on what the cap changes (which masks are measured), not on the cap: one edit asked for
/// at output sizes whose caps all keep every mask measures once; where the cap decides which Recolor masks are measured,
/// each outcome is its own entry, shared by every cap giving it.
#[test]
fn the_recolor_measurement_is_shared_by_caps_that_keep_the_same_masks() {
    use crate::recolor::measure::{MEASURED, references};
    let src = Rgb32f::from_fn(16, 16, |x, y| [0.2 + 0.01 * x as f32, 0.3, 0.1 + 0.01 * y as f32]);
    // (a distinct exposure per document: the measurement cache is shared by every test of the process)
    let with_exposure = |mut s: DevelopSettings, ev: f64| {
        s.light.exposure = ev;
        s
    };
    let measure = |s: &DevelopSettings, cap: usize| {
        let frame = crate::geometry::Frame::new(16, 16, s, true);
        references(&src, &SourceInfo::default(), s, &frame, None, cap, false)
    };
    let measured = |f: &dyn Fn()| {
        let before = MEASURED.with(|n| n.get());
        f();
        MEASURED.with(|n| n.get()) - before
    };
    let ids = |r: Vec<(u32, crate::recolor::Reference)>| r.into_iter().map(|r| r.0).collect::<Vec<_>>();
    // one Recolor mask among 5, which every cap from 5 up keeps (700: a preview, 44: 24 MP): one measurement
    let few = with_exposure(plain_with(5, 0, |m| m.adjust.recolor = 100.0), 0.0123);
    assert_eq!(measured(&|| drop((measure(&few, 700), measure(&few, 44), measure(&few, 5)))), 1);
    assert_eq!(ids(measure(&few, 5)), [1]);
    // a cap that keeps none of the Recolor masks measures nothing and makes no entry
    let late = with_exposure(plain_with(6, 4, |m| m.adjust.recolor = 100.0), 0.0456);
    assert_eq!(measured(&|| assert!(measure(&late, 4).is_empty())), 0);
    // Recolor on the 2nd and 5th of 6 masks: caps 2-4 measure the 2nd only, caps 5 and up both
    let mut both = with_exposure(plain_with(6, 1, |m| m.adjust.recolor = 100.0), 0.0789);
    both.masks[4].adjust.recolor = 100.0;
    assert_eq!(measured(&|| assert_eq!(ids(measure(&both, 3)), [2])), 1);
    assert_eq!(measured(&|| assert_eq!(ids(measure(&both, 2)), [2])), 0, "cap 2 keeps the same one mask measured as cap 3");
    assert_eq!(measured(&|| assert_eq!(ids(measure(&both, 6)), [2, 5])), 1, "a cap keeping both masks is another entry");
    assert_eq!(measured(&|| assert_eq!(ids(measure(&both, 5)), [2, 5])), 0, "cap 5 keeps both as cap 6 does");
}

/// Colours measured on a picture that had no memory for one of its spots are not kept as the edit's.
#[test]
fn a_recolor_measurement_without_a_spot_is_not_kept() {
    use crate::recolor::measure::{MEASURED, references};
    let src = Rgb32f::from_fn(64, 64, |x, y| [0.2 + 0.001 * x as f32, 0.3, 0.1 + 0.001 * y as f32]);
    let mut s = plain_with(1, 0, |m| m.adjust.recolor = 100.0);
    s.light.exposure = 0.0654;
    s.spots = vec![lcc_develop::Spot {
        points: vec![lcc_geom::Point::new(0.5, 0.5)],
        size: 0.1,
        source_offset: Some(lcc_geom::Point::new(0.2, 0.0)),
        ..Default::default()
    }];
    let frame = crate::geometry::Frame::new(64, 64, &s, true);
    let measure = || drop(references(&src, &SourceInfo::default(), &s, &frame, None, 10, false));
    let measured = || {
        let before = MEASURED.with(|n| n.get());
        measure();
        measure();
        MEASURED.with(|n| n.get()) - before
    };
    crate::spot_memory::limit_for_test(Some(1));
    let without = measured();
    crate::spot_memory::limit_for_test(None);
    assert_eq!(without, 2, "measured anew each time");
    assert_eq!(measured(), 1, "with room, measured once and kept");
}

/// The same through `plan()`: one edit planned at two output sizes (a preview and an export) measures once.
#[test]
fn the_plan_measures_recolor_once_for_every_output_size() {
    use crate::recolor::measure::MEASURED;
    let src = Rgb32f::from_fn(16, 16, |x, y| [0.2 + 0.01 * x as f32, 0.3, 0.1 + 0.01 * y as f32]);
    let mut s = plain_with(5, 0, |m| m.adjust.recolor = 100.0);
    s.light.exposure = 0.0321;
    let before = MEASURED.with(|n| n.get());
    let sizes = [(16, 16), (8, 8), (4, 4)];
    let recolors: Vec<usize> =
        sizes.iter().map(|&(w, h)| crate::plan(&src, &SourceInfo::default(), &s, &crate::RenderRequest::fit(w, h)).recolor.len()).collect();
    assert_eq!(recolors, [1, 1, 1], "every size gets the numbers");
    assert_eq!(MEASURED.with(|n| n.get()) - before, 1, "one measurement for the three output sizes");
}
