//! The pixels a range mask tests are the pixels its references are measured on (REVIEW r2 #136): the Colour Range and
//! Luminance Range pickers, the Whites / Blacks tone fit and Recolor's mask alphas read the image the render evaluates
//! the masks on, after the camera's local tone map, the noise reduction, Smooth Skin, the Tone Equalizer and Lens Blur
//! (the pickers stopped after the scene-linear stage and the proxies after the white balance).

use std::sync::Arc;

use lcc_develop::{DevelopSettings, LocalAdjustments, Mask, MaskComponent, MaskOp, MaskShape};
use lcc_geom::Point;
use lcc_raster::Rgb32f;

use crate::{MaskView, Overlay, RenderRequest, SourceInfo, render};

/// A raw whose camera local tone map is a constant gain of 4 (+2 EV) everywhere, with the option on.
pub(crate) fn local_tone_scene() -> (SourceInfo, DevelopSettings) {
    use lcc_raw::gaintable::{GainTableMap, SourcePlacement};
    let map = GainTableMap {
        points_v: 1,
        points_h: 1,
        points_n: 1,
        spacing_v: 1.0,
        spacing_h: 1.0,
        origin_v: 0.0,
        origin_h: 0.0,
        weights: [0.0; 5],
        gamma: 1.0,
        gains: vec![4.0],
    };
    let placement = SourcePlacement { rect: [0.0, 0.0, 1.0, 1.0], orientation: lcc_geom::Orientation::Normal, active_size: None, window: None };
    let info = SourceInfo { raw: true, local_tone: Some(Arc::new(crate::local_tone::LocalTone { map, placement })), ..Default::default() };
    let mut s = DevelopSettings::default();
    s.profile.camera_local_tone = true;
    (info, s)
}

/// Settings whose Tone Equalizer lifts everything near middle grey by 2 EV.
fn tone_equalizer() -> DevelopSettings {
    let mut s = DevelopSettings::default();
    s.tone_eq.ev0 = 2.0;
    s.tone_eq.ev1 = 2.0;
    s.tone_eq.ev2 = 2.0;
    s
}

fn one_mask(shape: MaskShape) -> Mask {
    Mask {
        id: 1,
        components: vec![MaskComponent { anchor: None, name: None, op: MaskOp::Add, invert: false, shape }],
        adjust: LocalAdjustments { exposure: 0.0, ..Default::default() },
        ..Default::default()
    }
}

/// The mask's alpha (0..255) at the middle of a render of `src` with `s`.
fn alpha_in_the_middle(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest) -> u8 {
    let overlay = Overlay::Mask { id: 1, view: MaskView::WhiteOnBlack, color: [255, 0, 0], opacity: 100 };
    let img = render(src, info, s, &RenderRequest { overlay, ..*req }).image;
    img.get(img.width / 2, img.height / 2)[0]
}

// Given a stage after the scene-linear stage that moves the tones by 2 EV (the Tone Equalizer, the camera's local tone
// map), a Luminance Range and a Colour Range picked on the photo select the point they were picked at: the pick is of the
// tones the render's masks test, not of the tones before that stage
#[test]
fn the_pickers_read_the_tones_the_masks_test() {
    let src = Rgb32f::from_fn(40, 30, |_, _| [0.12, 0.09, 0.05]);
    let req = RenderRequest::fit(40, 30);
    let at = Point::new(0.5, 0.5);
    let (lt_info, lt_settings) = local_tone_scene();
    let cases: [(&str, SourceInfo, DevelopSettings); 3] = [
        ("nothing after the scene-linear stage", SourceInfo::default(), DevelopSettings::default()),
        ("tone equalizer", SourceInfo::default(), tone_equalizer()),
        ("camera local tone map", lt_info, lt_settings),
    ];
    let mut picked = Vec::new();
    for (name, info, s) in cases {
        // the luminance picked, as a range of its own with no feather
        let pixels = crate::range_area_pixels(&src, &info, &s, &req, [at.x, at.y, at.x, at.y]).expect("the point is on the photo");
        let (lo, hi) = pixels.iter().fold((1.0f64, 0.0f64), |(lo, hi), (_, l)| (lo.min(*l), hi.max(*l)));
        let mut with_mask = s.clone();
        with_mask.masks.push(one_mask(MaskShape::LuminanceRange { lo: lo - 0.01, hi: hi + 0.01, lo_feather: 0.0, hi_feather: 0.0 }));
        assert_eq!(alpha_in_the_middle(&src, &info, &with_mask, &req), 255, "{name}: the luminance range picked on the photo selects the point");
        // and the colour
        let lab = crate::color_range_sample(&src, &info, &s, &req, at).expect("the point is on the photo");
        let mut with_mask = s.clone();
        with_mask.masks.push(one_mask(MaskShape::ColorRange { samples: vec![lab], refine: 0.0, areas: Vec::new() }));
        assert_eq!(alpha_in_the_middle(&src, &info, &with_mask, &req), 255, "{name}: the colour range picked on the photo selects the point");
        picked.push((name, (lo + hi) / 2.0));
    }
    // (the stages are really there: each moves the picked luminance up by about 2 EV of the 12 EV scale)
    let base = picked[0].1;
    for (name, l) in &picked[1..] {
        assert!(l - base > 0.1, "{name}: the picked luminance {l} against {base} without it");
    }
}

// Given Smooth Skin or the noise reduction or Lens Blur on a flat photo (which they leave alone), the picks are still the
// photo's: the stages after the scene-linear stage run without changing a flat image
#[test]
fn the_pickers_still_read_a_flat_photo_through_the_later_stages() {
    use lcc_develop::SkinSmoothing;
    let src = Rgb32f::from_fn(40, 30, |_, _| [0.12, 0.09, 0.05]);
    let req = RenderRequest::fit(40, 30);
    let at = Point::new(0.5, 0.5);
    let plain = crate::color_range_sample(&src, &SourceInfo::default(), &DevelopSettings::default(), &req, at).expect("on the photo");
    let mut nr = DevelopSettings::default();
    nr.detail.nr_luminance = 50.0;
    nr.detail.nr_color = 50.0;
    let skin = crate::tests_skin::settings(SkinSmoothing { amount: 50.0, ..Default::default() }, 0.1, |_, _| true);
    for (name, s) in [("noise reduction", nr), ("smooth skin", skin)] {
        let got = crate::color_range_sample(&src, &SourceInfo::default(), &s, &req, at).expect("on the photo");
        for k in 0..3 {
            assert!((got[k] - plain[k]).abs() < 0.01, "{name}: {got:?} against {plain:?}");
        }
    }
}

// Given a mask over a patch whose Whites are fitted to its tones, the fit follows a Tone Equalizer or the camera's local
// tone map that moves the patch by 2 EV: the range is measured on the image the mask is rendered on, where it was
// measured before them
#[test]
fn the_whites_range_follows_the_stages_that_move_the_tones() {
    let (w, h) = (240usize, 160usize);
    let mut src = Rgb32f::new(w, h);
    for y in 0..h {
        for x in 0..w {
            let inside = (80..160).contains(&x) && (50..110).contains(&y);
            let v = if inside { 0.18 * 2f32.powf(-0.5 + 0.8 * (x - 80) as f32 / 80.0) } else { 0.04 };
            src.data[y * w + x] = [v, v, v];
        }
    }
    let shape = MaskShape::Radial { center: Point::new(0.5, 0.5), rx: 0.18, ry: 0.2, angle: 0.0, feather: 0.0, invert: false };
    let with_whites = |mut s: DevelopSettings| {
        let mut m = one_mask(shape.clone());
        m.adjust.whites = 100.0;
        s.masks.push(m);
        s
    };
    let range = |info: &SourceInfo, s: &DevelopSettings| {
        let frame = crate::geometry::Frame::new(w, h, s, true);
        let r = crate::mask_tone::ranges(&src, info, s, &frame, None, usize::MAX);
        assert_eq!(r.len(), 1);
        r[0]
    };
    let none = SourceInfo::default();
    let base = range(&none, &with_whites(DevelopSettings::default()));
    let lifted = range(&none, &with_whites(tone_equalizer()));
    assert!(lifted[1] - base[1] > 1.0, "the Tone Equalizer's +2 EV on the patch moves the fitted range up: {base:?} then {lifted:?}");
    let (info, s) = local_tone_scene();
    let mapped = range(&info, &with_whites(s));
    assert!((mapped[1] - base[1] - 2.0).abs() < 0.15, "a +2 EV camera tone map moves it by 2 EV: {base:?} then {mapped:?}");
}

// Given the picker's image and the proxy's image of one edit at one size, they hold the same tones: the proxy leaves out
// only what moves no tone it is read for (here: nothing differs but the noise reduction's smoothing of a flat patch)
#[test]
fn the_proxy_and_the_pickers_image_hold_the_same_tones() {
    let src = lcc_scenes::demo_library()[0].render(160, 120);
    let (info, mut s) = local_tone_scene();
    s.tone_eq = tone_equalizer().tone_eq;
    let req = RenderRequest::fit(160, 120);
    let plan = crate::plan(&src, &info, &s, &req);
    let picker = crate::masked_image(&src, &info, &plan, req.quality);
    let proxy = crate::reference_proxy(&src, &info, &s, &plan.whole_frame, plan.w, plan.h);
    assert_eq!((picker.width, picker.height), (proxy.width, proxy.height));
    let ev = |i: &Rgb32f| i.data.iter().map(|p| f64::from(crate::local::log_lum(*p))).sum::<f64>() / i.data.len() as f64;
    let worst =
        picker.data.iter().zip(&proxy.data).map(|(a, b)| (crate::local::log_lum(*a) - crate::local::log_lum(*b)).abs()).fold(0.0f32, f32::max);
    assert!((ev(&picker) - ev(&proxy)).abs() < 0.005, "mean {} EV against {} EV", ev(&picker), ev(&proxy));
    assert!(worst < 0.02, "no pixel is more than a fiftieth of a stop apart: {worst}");
}

// Given a Source plug-in filter (here an invert) and a mask the render evaluates on the filtered image, the Whites / Blacks fit
// and Recolor's measurement read that same image: the plan of the filtered photo is the plan of the photo the filter makes,
// handed over with no filter. (Recolor read the unfiltered photo for its mask alphas, the Whites / Blacks fit the filtered
// one.)
#[test]
fn a_source_filter_is_the_image_the_fit_and_the_recolor_measurement_both_read() {
    use lcc_develop::FilterStage;
    // a bright left half and a dark right half, tinted so that the recolor has a main colour: the filter swaps which is brighter
    let (w, h) = (96usize, 64usize);
    let src = Rgb32f::from_fn(w, h, |x, _| if x < w / 2 { [0.9, 0.6, 0.6] } else { [0.12, 0.2, 0.3] });
    let inverted = Rgb32f::from_fn(w, h, |x, y| src.get(x, y).map(|v| 1.0 - v));
    let mut mask = one_mask(MaskShape::LuminanceRange { lo: 0.58, hi: 1.0, lo_feather: 0.0, hi_feather: 0.0 });
    (mask.adjust.whites, mask.adjust.recolor, mask.adjust.recolor_r, mask.adjust.recolor_g, mask.adjust.recolor_b) = (60.0, 100.0, 0.2, 0.6, 0.3);
    let mut filtered = crate::tests_plugin_filters::with(&[FilterStage::Source], "t.invert");
    filtered.masks.push(mask.clone());
    let plain = DevelopSettings { masks: vec![mask], ..Default::default() };
    let req = RenderRequest::fit(w, h);
    let through_the_filter = crate::plan(&src, &crate::tests_plugin_filters::info(), &filtered, &req);
    let made_by_hand = crate::plan(&inverted, &SourceInfo::default(), &plain, &req);
    // (the mask picks the bright half of what the render shows: the right half after the filter, the left half of the unfiltered photo)
    assert_eq!((through_the_filter.recolor.len(), made_by_hand.recolor.len()), (1, 1), "both plans measure the mask's main colour");
    let (a, b) = (&through_the_filter.recolor[0].1, &made_by_hand.recolor[0].1);
    for (name, x, y) in [("lightness", a.l, b.l), ("chroma", a.c, b.c), ("hue cos", a.h[0], b.h[0]), ("hue sin", a.h[1], b.h[1])] {
        assert!((x - y).abs() < 0.02, "{name}: {x} through the filter, {y} for the photo made by hand");
    }
    assert_eq!(through_the_filter.mask_tone.len(), 1);
    for (k, (x, y)) in through_the_filter.mask_tone[0].iter().zip(&made_by_hand.mask_tone[0]).enumerate() {
        assert!((x - y).abs() < 0.1, "Whites range edge {k}: {x} through the filter, {y} for the photo made by hand");
    }
}

// Given a stage of the render the pickers did not get, the pickers read another image than the masks do. Every control moved
// at once, in each of the contexts that arm a family of them, then: the image the render evaluates its masks on and the
// pickers' image are the same pixels. (A stage added to the render and not to the chain they share fails here.)
#[test]
fn the_pickers_image_is_the_image_the_render_evaluates_the_masks_on() {
    use crate::tests_dead_controls::{contexts, farthest, scene};
    use lcc_develop::controls::{self, CONTROLS};
    let src = scene();
    let req = RenderRequest::fit(96, 64);
    for c in contexts() {
        // (the context as armed, and every control moved to the far end of its range, which also puts out what was armed)
        let mut moved = c.s.clone();
        for spec in CONTROLS {
            let to = farthest(spec, &moved);
            controls::set(&mut moved, spec.id, to);
        }
        for (how, s) in [("as armed", &c.s), ("every control moved", &moved)] {
            let _ = render(&src, &c.info, s, &req);
            let rendered = crate::MASKED_IMAGE.with(|m| m.borrow_mut().take()).expect("the render stored the image its masks are evaluated on");
            let plan = crate::plan(&src, &c.info, s, &req);
            let picked = crate::masked_image(&src, &c.info, &plan, req.quality);
            assert_eq!((picked.width, picked.height), (rendered.width, rendered.height), "{} {how}", c.name);
            let same = picked.data.iter().zip(&rendered.data).all(|(p, q)| p.iter().zip(q).all(|(a, b)| a.to_bits() == b.to_bits()));
            assert!(same, "{} {how}: the pickers' image is not the image the masks are evaluated on", c.name);
        }
    }
}

// Given any control moved, the proxy the Whites / Blacks fit and Recolor measure on changes only if its key (with the frame
// and the white balance, which the callers key too) changes: the key is a list of what the proxy reads, kept beside it.
#[test]
fn every_control_that_changes_the_reference_proxy_changes_its_key() {
    use crate::tests_dead_controls::{contexts, farthest, scene};
    use lcc_develop::controls::{self, CONTROLS};
    let src = scene();
    let (lt_info, lt_s) = local_tone_scene();
    let mut all = contexts();
    all.push(crate::tests_dead_controls::Context { name: "camera local tone map", s: lt_s, info: lt_info });
    all.push(crate::tests_dead_controls::Context {
        name: "a Source filter",
        s: crate::tests_plugin_filters::with(&[lcc_develop::FilterStage::Source], "t.invert"),
        info: crate::tests_plugin_filters::info(),
    });
    let observe = |info: &SourceInfo, s: &DevelopSettings| {
        let frame = crate::frame_for(&src, info, s, true);
        let proxy = crate::reference_proxy(&src, info, s, &frame, 96, 64);
        let bits: Vec<u32> = proxy.data.iter().flatten().map(|v| v.to_bits()).collect();
        let (t, tint) = crate::local::effective_wb(info, s);
        let key = crate::hash_of((
            format!("{frame:?}"),
            [t, tint, info.as_shot_temp, info.as_shot_tint].map(f64::to_bits),
            crate::reference_proxy_key(info, s),
        ));
        (key, bits)
    };
    let mut stale = Vec::new();
    // the settings that are not controls: the Source filter and the camera's local tone map, on and off
    let (filtered_info, filtered) =
        (crate::tests_plugin_filters::info(), crate::tests_plugin_filters::with(&[lcc_develop::FilterStage::Source], "t.invert"));
    let (on, off) = (observe(&filtered_info, &filtered), observe(&filtered_info, &DevelopSettings::default()));
    assert!(on.1 != off.1, "the fixture's filter changes the proxy");
    assert!(on.0 != off.0, "the Source filter changes the proxy and not its key");
    let (lt_info, lt_on) = local_tone_scene();
    let (on, off) = (observe(&lt_info, &lt_on), observe(&lt_info, &DevelopSettings::default()));
    assert!(on.1 != off.1, "the fixture's tone map changes the proxy");
    assert!(on.0 != off.0, "the camera's local tone map changes the proxy and not its key");
    for c in &all {
        let before = observe(&c.info, &c.s);
        for spec in CONTROLS {
            let mut s = c.s.clone();
            if !controls::set(&mut s, spec.id, farthest(spec, &c.s)) || s == c.s {
                continue;
            }
            let after = observe(&c.info, &s);
            if after.1 != before.1 && after.0 == before.0 {
                stale.push(format!("{} in `{}`", spec.id, c.name));
            }
        }
    }
    assert!(stale.is_empty(), "these controls change the proxy and not its key: {stale:?}");
}
