//! Region rendering (issue #323): a window of the virtual full-size output is rendered on its own
//! and must match the same pixels of the full render, so zoomed views can be sharp at any zoom
//! without materializing the whole frame.

use lcc_develop::{DevelopSettings, controls};
use lcc_geom::{Orientation, Rect};
use lcc_raster::{Rgb32f, Rgba8};

use crate::{PixelWindow, RenderRequest, SourceInfo, render};

const W: usize = 960;
const H: usize = 640;
/// Context rendered around the pixels a caller keeps (spatial filters read their neighbours).
const HALO: usize = 64;

fn scene() -> Rgb32f {
    lcc_scenes::demo_library()[0].render(480, 320)
}

fn full(s: &DevelopSettings) -> Rgba8 {
    render(&scene(), &SourceInfo::default(), s, &RenderRequest::fit(W, H)).image
}

fn window(s: &DevelopSettings, win: PixelWindow) -> Rgba8 {
    let req = RenderRequest { window: Some(win), ..RenderRequest::fit(W, H) };
    render(&scene(), &SourceInfo::default(), s, &req).image
}

/// Largest per-channel difference and mean absolute difference between `win` (rendered for
/// `at`, kept `HALO` px in from its edges) and the same pixels of `full`.
fn compare(full: &Rgba8, win: &Rgba8, at: PixelWindow) -> (u8, f64) {
    compare_inset(full, win, at, HALO)
}

/// [`compare`] keeping `inset` px in from the window's edges.
fn compare_inset(full: &Rgba8, win: &Rgba8, at: PixelWindow, inset: usize) -> (u8, f64) {
    let (mut max, mut sum, mut n) = (0u8, 0f64, 0f64);
    for y in inset..at.h - inset {
        for x in inset..at.w - inset {
            let (a, b) = (full.get(at.x + x, at.y + y), win.get(x, y));
            for k in 0..3 {
                let d = a[k].abs_diff(b[k]);
                max = max.max(d);
                sum += d as f64;
                n += 1.0;
            }
        }
    }
    (max, sum / n)
}

fn check(name: &str, s: &DevelopSettings, win: PixelWindow, max_ok: u8, mean_ok: f64) {
    let (f, w) = (full(s), window(s, win));
    assert_eq!((w.width, w.height), (win.w, win.h), "{name}: the window's own size");
    let (max, mean) = compare(&f, &w, win);
    assert!(max <= max_ok && mean <= mean_ok, "{name}: max {max} (≤ {max_ok}), mean {mean:.3} (≤ {mean_ok})");
}

const MID: PixelWindow = PixelWindow { x: 300, y: 180, w: 400, h: 300 };

// Given the window is the whole output, then it is the full render, byte for byte
#[test]
fn the_whole_frame_as_a_window_is_the_full_render() {
    let s = DevelopSettings::default();
    let f = full(&s);
    let w = window(&s, PixelWindow { x: 0, y: 0, w: f.width, h: f.height });
    assert_eq!(f.data, w.data);
}

// Given default settings, a window in the middle matches the full render, and so does one at a
// corner (edges of the frame are not special)
#[test]
fn windows_in_the_middle_and_at_the_corners_match() {
    let s = DevelopSettings::default();
    check("default", &s, MID, 1, 0.1);
    for (x, y) in [(0, 0), (W - 400, H - 300)] {
        check("corner", &s, PixelWindow { x, y, w: 400, h: 300 }, 1, 0.1);
    }
}

// Given crop, straighten and flip, the window still lands on the same pixels
#[test]
fn a_cropped_straightened_flipped_view_matches() {
    let mut s = DevelopSettings::default();
    s.crop.geometry.rect = Rect { x0: 0.1, y0: 0.15, x1: 0.85, y1: 0.9 };
    s.crop.geometry.angle = 4.0;
    s.crop.flip_h = true;
    check("crop+angle+flipH", &s, MID, 3, 0.3);
    s.crop.flip_h = false;
    s.crop.flip_v = true;
    check("crop+angle+flipV", &s, MID, 3, 0.3);
}

// Given a rotated photo, the same
#[test]
fn rotated_and_mirrored_orientations_match() {
    for o in [Orientation::Rotate90, Orientation::Rotate270, Orientation::FlipH, Orientation::Transpose] {
        let s = DevelopSettings { orientation: o, ..Default::default() };
        let f = full(&s);
        let win = PixelWindow { x: f.width / 4, y: f.height / 4, w: f.width / 2, h: f.height / 2 };
        check(&format!("{o:?}"), &s, win, 3, 0.3);
    }
}

// Given a post-crop vignette, the window shows the vignette of the whole frame, not its own
#[test]
fn the_vignette_belongs_to_the_frame_not_the_window() {
    let mut s = DevelopSettings::default();
    controls::set(&mut s, "vignette.amount", -90.0);
    controls::set(&mut s, "vignette.midpoint", 10.0);
    // the vignette is really there: the corner is much darker than without it
    let (with, without) = (full(&s), full(&DevelopSettings::default()));
    let corner = |i: &Rgba8| i.get(W - 20, H - 20)[1] as i32;
    assert!(corner(&without) - corner(&with) > 30, "{} vs {}", corner(&without), corner(&with));
    // …and a window over that corner shows it, at the same place
    check("vignette", &s, PixelWindow { x: W - 400, y: H - 300, w: 400, h: 300 }, 2, 0.2);
    check("vignette middle", &s, MID, 2, 0.2);
}

// Given spatial adjustments, the window agrees away from its halo
#[test]
fn spatial_adjustments_agree_inside_the_halo() {
    for (id, v) in
        [("effects.clarity", 70.0), ("effects.dehaze", 40.0), ("detail.sharpenAmount", 80.0), ("light.shadows", 60.0), ("effects.texture", 60.0)]
    {
        let mut s = DevelopSettings::default();
        controls::set(&mut s, id, v);
        check(id, &s, MID, 6, 0.8);
    }
}

// Given a huge virtual frame (48000 px: an 800 % zoom), only the window is rendered
#[test]
fn a_window_of_a_huge_frame_is_cheap() {
    let req = RenderRequest { window: Some(PixelWindow { x: 20_000, y: 12_000, w: 256, h: 192 }), ..RenderRequest::fit(48_000, 32_000) };
    let r = render(&scene(), &SourceInfo::default(), &DevelopSettings::default(), &req);
    assert_eq!((r.image.width, r.image.height), (256, 192));
}

// Hostile windows (from UI state) are clamped into the frame, never a panic or a huge buffer
#[test]
fn windows_outside_or_degenerate_are_clamped() {
    let s = DevelopSettings::default();
    for win in [
        PixelWindow { x: W + 500, y: 5, w: 100, h: 100 },
        PixelWindow { x: 0, y: 0, w: 0, h: 0 },
        PixelWindow { x: usize::MAX, y: usize::MAX, w: usize::MAX, h: usize::MAX },
        PixelWindow { x: 900, y: 600, w: 5000, h: 5000 },
    ] {
        let r = window(&s, win);
        assert!(r.width >= 1 && r.height >= 1 && r.width <= W && r.height <= H, "{win:?}: {}×{}", r.width, r.height);
    }
}

/// A model's segmentation on a `side²` grid: an ellipse in the middle of the photo.
fn middle_seg(side: usize) -> lcc_develop::SegMask {
    let logits: Vec<f32> = (0..side * side)
        .map(|i| {
            let (x, y) = (((i % side) as f32 + 0.5) / side as f32, ((i / side) as f32 + 0.5) / side as f32);
            let r = (((x - 0.5) / 0.3).powi(2) + ((y - 0.5) / 0.25).powi(2)).sqrt();
            (12.0 * (1.0 - r) * 4.0).clamp(-12.0, 12.0)
        })
        .collect();
    lcc_develop::SegMask::from_logits(side, &logits)
}

/// A textured, noisy source: what noise reduction and edge refinement act on.
fn noisy_scene() -> Rgb32f {
    let base = scene();
    Rgb32f::from_fn(base.width, base.height, |x, y| {
        let mut v = (x as u32).wrapping_mul(0x8da6_b343) ^ (y as u32).wrapping_mul(0xd816_3841);
        v ^= v >> 13;
        v = v.wrapping_mul(0x5bd1_e995);
        v ^= v >> 15;
        let n = 1.0 + 0.25 * ((v & 0xffff) as f32 / 32768.0 - 1.0);
        base.data[y * base.width + x].map(|c| c * n)
    })
}

fn check_noisy(name: &str, s: &DevelopSettings, win: PixelWindow, max_ok: u8, mean_ok: f64) {
    let src = noisy_scene();
    let f = render(&src, &SourceInfo::default(), s, &RenderRequest::fit(W, H)).image;
    let w = render(&src, &SourceInfo::default(), s, &RenderRequest { window: Some(win), ..RenderRequest::fit(W, H) }).image;
    let (max, mean) = compare(&f, &w, win);
    assert!(max <= max_ok && mean <= mean_ok, "{name}: max {max} (≤ {max_ok}), mean {mean:.3} (≤ {mean_ok})");
}

// Given noise reduction, its strength follows the whole frame's size, not the window's
#[test]
fn noise_reduction_does_not_depend_on_the_window() {
    for (id, v) in [("detail.nrLuminance", 80.0), ("detail.nrColor", 80.0)] {
        let mut s = DevelopSettings::default();
        controls::set(&mut s, id, v);
        check_noisy(id, &s, MID, 3, 0.15);
    }
}

// Given a mask with Refine Edges, the refinement width follows the whole frame's size
#[test]
fn mask_edge_refinement_does_not_depend_on_the_window() {
    use lcc_develop::{LocalAdjustments, Mask, MaskComponent, MaskOp, MaskShape};
    use lcc_geom::Point;
    let shape = MaskShape::Linear { start: Point::new(0.45, 0.5), end: Point::new(0.55, 0.5) };
    let mut s = DevelopSettings::default();
    s.masks.push(Mask {
        id: 1,
        components: vec![MaskComponent { anchor: None, name: None, op: MaskOp::Add, invert: false, shape }],
        adjust: LocalAdjustments { exposure: 1.5, ..Default::default() },
        refine: 100.0,
        ..Default::default()
    });
    check_noisy("refine", &s, MID, 3, 0.2);
}

// Given a mask overlay (the Masking panel's view of the selected mask), a window of it matches the
// same pixels of the whole render with that overlay, for every view and for drawn, AI and
// refined shapes: the zoomed loupe can show the overlay as a window (issue #547)
#[test]
fn a_mask_overlay_window_matches_the_whole_render() {
    use crate::{MaskView, Overlay};
    use lcc_develop::{LocalAdjustments, Mask, MaskComponent, MaskOp, MaskShape};
    use lcc_geom::Point;
    let shapes = [
        ("radial", MaskShape::Radial { center: Point::new(0.5, 0.5), rx: 0.2, ry: 0.15, angle: 20.0, feather: 50.0, invert: false }, 0.0),
        ("linear refined", MaskShape::Linear { start: Point::new(0.45, 0.5), end: Point::new(0.55, 0.5) }, 100.0),
        ("sky", MaskShape::Sky, 0.0),
        // a model's grid, enlarged along the photo's edges
        ("prompt", MaskShape::Prompt { text: "middle".into(), seg: Some(middle_seg(32)), detail: vec![], edge: 0.0 }, 0.0),
    ];
    for (name, shape, refine) in shapes {
        let mut s = DevelopSettings::default();
        s.masks.push(Mask {
            id: 3,
            components: vec![MaskComponent { anchor: None, name: None, op: MaskOp::Add, invert: false, shape }],
            adjust: LocalAdjustments { exposure: 1.0, ..Default::default() },
            refine,
            ..Default::default()
        });
        // every view of one shape; the views share the mask, so the other shapes show one
        let views: &[MaskView] =
            if name == "radial" { &[MaskView::Color, MaskView::WhiteOnBlack, MaskView::ImageOnBlack] } else { &[MaskView::Color] };
        for &view in views {
            let overlay = Overlay::Mask { id: 3, view, color: [255, 0, 0], opacity: 70 };
            let f = render(&noisy_scene(), &SourceInfo::default(), &s, &RenderRequest { overlay, ..RenderRequest::fit(W, H) }).image;
            let w =
                render(&noisy_scene(), &SourceInfo::default(), &s, &RenderRequest { overlay, window: Some(MID), ..RenderRequest::fit(W, H) }).image;
            let (max, mean) = compare(&f, &w, MID);
            // (refine edges differs by a rounding step, as in `mask_edge_refinement_does_not_depend_on_the_window`)
            assert!(max <= 3 && mean <= 0.25, "{name} {view:?}: max {max} (≤ 3), mean {mean:.3} (≤ 0.25)");
        }
    }
}

// Given the Show All Masks view (issue #1712), a window of it matches the same pixels of the
// whole render with that overlay: the union is composed from the same mask alphas, so the zoomed
// loupe can show it as a window like a single mask's overlay (issue #547)
#[test]
fn an_all_masks_overlay_window_matches_the_whole_render() {
    use crate::{MaskView, Overlay};
    use lcc_develop::{LocalAdjustments, Mask, MaskComponent, MaskOp, MaskShape};
    use lcc_geom::Point;
    let shapes = [
        (3, MaskShape::Radial { center: Point::new(0.45, 0.5), rx: 0.2, ry: 0.15, angle: 20.0, feather: 50.0, invert: false }, 0.0),
        (4, MaskShape::Linear { start: Point::new(0.4, 0.55), end: Point::new(0.6, 0.5) }, 100.0),
    ];
    let mut s = DevelopSettings::default();
    for (id, shape, refine) in shapes {
        s.masks.push(Mask {
            id,
            components: vec![MaskComponent { anchor: None, name: None, op: MaskOp::Add, invert: false, shape }],
            adjust: LocalAdjustments { exposure: 1.0, ..Default::default() },
            refine,
            ..Default::default()
        });
    }
    for view in [MaskView::Color, MaskView::ImageOnBlack] {
        let overlay = Overlay::AllMasks { view, color: [255, 0, 0], opacity: 70 };
        let f = render(&noisy_scene(), &SourceInfo::default(), &s, &RenderRequest { overlay, ..RenderRequest::fit(W, H) }).image;
        let w = render(&noisy_scene(), &SourceInfo::default(), &s, &RenderRequest { overlay, window: Some(MID), ..RenderRequest::fit(W, H) }).image;
        let (max, mean) = compare(&f, &w, MID);
        // (refine edges differs by a rounding step, as in `mask_edge_refinement_does_not_depend_on_the_window`)
        assert!(max <= 3 && mean <= 0.25, "{view:?}: max {max} (≤ 3), mean {mean:.3} (≤ 0.25)");
    }
}

// ---- Deep zoom: the wide stages' kernels are far wider than any margin -------------------------

/// Hard-edged blocks of very different brightness at several scales: the wide stages' edge-aware
/// filters and the dark channel have something to be wrong about.
fn blocks() -> Rgb32f {
    Rgb32f::from_fn(600, 400, |x, y| {
        let cell = |size: usize, k: usize| ((x / size * 7 + y / size * 13 + k) % 5) as f32 / 4.0;
        let l = 0.02 + 0.5 * cell(97, 1) + 0.25 * cell(31, 2) + 0.1 * cell(11, 3);
        [l * 1.1, l, l * 0.8]
    })
}

const BIG_W: usize = 7680;
const BIG_H: usize = 5120;

/// A window of a 7680 × 5120 frame against the same pixels of the whole render. The wide stages
/// (dehaze, clarity, highlights/shadows base) have kernels wider than any margin a window can hold, so they are taken from the
/// whole frame at reduced size.
fn check_big(name: &str, s: &DevelopSettings, max_ok: u8, mean_ok: f64) {
    let src = blocks();
    let f = render(&src, &SourceInfo::default(), s, &RenderRequest::fit(BIG_W, BIG_H)).image;
    let win = PixelWindow { x: 3000, y: 1800, w: 512, h: 384 };
    let w = render(&src, &SourceInfo::default(), s, &RenderRequest { window: Some(win), ..RenderRequest::fit(BIG_W, BIG_H) }).image;
    let (max, mean) = compare(&f, &w, win);
    assert!(max <= max_ok && mean <= mean_ok, "{name}: max {max} (≤ {max_ok}), mean {mean:.3} (≤ {mean_ok})");
}

#[test]
fn dehaze_at_depth_matches_the_whole_render() {
    let mut s = DevelopSettings::default();
    controls::set(&mut s, "effects.dehaze", 60.0);
    check_big("dehaze", &s, 6, 0.6);
}

#[test]
fn clarity_at_depth_matches_the_whole_render() {
    let mut s = DevelopSettings::default();
    controls::set(&mut s, "effects.clarity", 80.0);
    check_big("clarity", &s, 6, 0.6);
}

#[test]
fn highlights_and_shadows_at_depth_match_the_whole_render() {
    let mut s = DevelopSettings::default();
    controls::set(&mut s, "light.shadows", 80.0);
    controls::set(&mut s, "light.highlights", -80.0);
    check_big("shadows+highlights", &s, 6, 0.6);
}

// ---- Spot removal reads outside the spot -------------------------------------------------------

/// Like [`check`], over every pixel of the window (a spot at its edge must be right too).
fn check_whole(name: &str, s: &DevelopSettings, win: PixelWindow, max_ok: u8, mean_ok: f64) {
    let (f, w) = (full(s), window(s, win));
    let (max, mean) = compare_inset(&f, &w, win, 0);
    assert_eq!((w.width, w.height), (win.w, win.h), "{name}: the window's own size");
    assert!(max <= max_ok && mean <= mean_ok, "{name}: max {max} (≤ {max_ok}), mean {mean:.3} (≤ {mean_ok})");
}

fn with_spot(mode: lcc_develop::SpotMode, at: (f64, f64), offset: Option<(f64, f64)>) -> DevelopSettings {
    use lcc_develop::Spot;
    use lcc_geom::Point;
    let mut s = DevelopSettings::default();
    s.spots.push(Spot {
        mode,
        points: vec![Point::new(at.0, at.1)],
        size: 0.04,
        feather: 30.0,
        opacity: 100.0,
        source_offset: offset.map(|(x, y)| Point::new(x, y)),
        generated: None,
        auto: None,
        selection: None,
    });
    s
}

// Given a spot whose source patch lies outside the window, the window still shows it healed
#[test]
fn a_spot_with_its_source_outside_the_window_matches_the_whole_render() {
    use lcc_develop::SpotMode;
    // the target is at x ≈ 0.36 of the frame; its source is 0.12 of the width to the right
    for mode in [SpotMode::Clone, SpotMode::Heal] {
        let s = with_spot(mode, (0.40, 0.5), Some((0.12, 0.05)));
        // a window that holds the target (x ≈ 384) but not the source (x ≈ 499..)
        check_whole(&format!("{mode:?}"), &s, PixelWindow { x: 250, y: 200, w: 200, h: 200 }, 1, 0.1);
    }
}

// Given a Remove spot with no source (rebuilt from its surroundings), the window shows the whole render's fill:
// a window used to give it a picked source, turning the fill into a heal that the whole render and an export never show
#[test]
fn a_remove_spot_without_a_source_is_filled_in_the_window_as_in_the_whole_render() {
    use lcc_develop::SpotMode;
    let s = with_spot(SpotMode::Remove, (0.40, 0.5), None);
    let win = PixelWindow { x: 250, y: 200, w: 260, h: 200 };
    let (f, w) = (full(&s), window(&s, win));
    let (max, mean) = compare_inset(&f, &w, win, 0);
    // (the fill reads the same surroundings in both, so it agrees as closely as a clone's does)
    assert!(max <= 8 && mean <= 0.5, "remove without a source: max {max}, mean {mean:.3}");
    // and the fill differs from the heal a picked source would make, so the test can tell them apart
    let healed = window(&with_spot(SpotMode::Heal, (0.40, 0.5), None), win);
    let (hmax, _) = compare_inset(&f, &healed, win, 0);
    assert!(hmax > max, "a heal (max {hmax}) must be further from the fill than the window's render (max {max})");
}

// Given a Fill or Generate spot (carrying a stored source offset, as one switched from a Heal does) whose work box
// reaches into the requested window from outside it, the window shows the whole render's fill: the box the fill is
// solved in, and so what it picks, is the one the whole frame lays out
#[test]
fn a_fill_whose_box_reaches_the_window_edge_matches_the_whole_render() {
    use lcc_develop::SpotMode;
    // the spot is at x = 384 (radius 38.4): its hole spans x 340..428 and its box x 263..505; the window asked for
    // starts inside the hole, so the box reaches in from the left only through the growth
    let win = PixelWindow { x: 400, y: 220, w: 240, h: 200 };
    for mode in [SpotMode::Fill, SpotMode::Generate] {
        for offset in [None, Some((0.12, 0.05))] {
            let s = with_spot(mode, (0.40, 0.5), offset);
            let (f, w) = (full(&s), window(&s, win));
            let (max, mean) = compare_inset(&f, &w, win, 0);
            assert!(max <= 1 && mean <= 0.05, "{mode:?} with offset {offset:?}: max {max}, mean {mean:.4}");
        }
    }
}

// Given a Clone or Heal spot without a stored source, the whole render, an export and a window choose the same one:
// it used to be chosen from the whole frame's pixels (at output size, as earlier spots left them) when the whole frame
// was drawn and from a small render of the original when a window was, so a zoomed view and the export of one edit
// could differ
#[test]
fn a_clone_or_heal_without_a_source_picks_it_the_same_way_in_a_window_and_the_whole_render() {
    use lcc_develop::SpotMode;
    let mut checked = 0;
    for mode in [SpotMode::Heal, SpotMode::Clone] {
        for at in [(0.30, 0.40), (0.50, 0.50), (0.72, 0.60), (0.45, 0.25)] {
            let s = with_spot(mode, at, None);
            let (cx, cy) = ((at.0 * W as f64) as usize, (at.1 * H as f64) as usize);
            let win = PixelWindow { x: cx - 110, y: cy - 90, w: 220, h: 180 };
            check_whole(&format!("{mode:?} at {at:?}"), &s, win, 1, 0.1);
            checked += 1;
        }
    }
    assert_eq!(checked, 8);
    // and the picked source is in the settings the render uses, whatever the request: the same offset with and without a window
    let s = with_spot(SpotMode::Heal, (0.5, 0.5), None);
    let src = scene();
    let offset = |window: Option<PixelWindow>| {
        let p = crate::plan(&src, &SourceInfo::default(), &s, &RenderRequest { window, ..RenderRequest::fit(W, H) });
        p.settings.spots[0].source_offset
    };
    let (whole, windowed) = (offset(None), offset(Some(MID)));
    assert!(whole.is_some(), "the whole render picks a source too");
    assert_eq!(whole, windowed);
}

// Given an Even Out (Flat) spot, which reads no source, the plan neither picks one for it nor keeps it from the whole
// render's settings (the dust finder makes most of its spots Flat, and a loupe pan used to score 48 candidates for each)
#[test]
fn an_even_out_spot_is_not_given_a_source() {
    use lcc_develop::SpotMode;
    let src = scene();
    for window in [None, Some(MID)] {
        for (mode, picks) in
            [(SpotMode::Flat, false), (SpotMode::Fill, false), (SpotMode::Remove, false), (SpotMode::Heal, true), (SpotMode::Clone, true)]
        {
            let s = with_spot(mode, (0.5, 0.5), None);
            let p = crate::plan(&src, &SourceInfo::default(), &s, &RenderRequest { window, ..RenderRequest::fit(W, H) });
            assert_eq!(p.settings.spots[0].source_offset.is_some(), picks, "{mode:?}, window {window:?}");
        }
    }
}

// Given a 16-bit or HDR window, the effects that read beyond it grow the window as they do at 8 bits: a spot whose
// source lies outside the window used to be cut at the edge, because only 8-bit windows were grown
#[test]
fn a_deep_window_grows_for_a_spots_source_as_an_8_bit_one_does() {
    use crate::OutputDepth;
    use lcc_develop::SpotMode;
    let s = with_spot(SpotMode::Clone, (0.40, 0.5), Some((0.12, 0.05)));
    let win = PixelWindow { x: 250, y: 200, w: 200, h: 200 };
    for depth in [OutputDepth::U16, OutputDepth::F32Hdr] {
        let req = RenderRequest { depth, ..RenderRequest::fit(W, H) };
        let f = render(&scene(), &SourceInfo::default(), &s, &req).image;
        let w = render(&scene(), &SourceInfo::default(), &s, &RenderRequest { window: Some(win), ..req }).image;
        assert_eq!((w.width, w.height), (win.w, win.h), "{depth:?}: the window's own size");
        let (max, mean) = compare_inset(&f, &w, win, 0);
        assert!(max <= 1 && mean <= 0.1, "{depth:?}: max {max} (<= 1), mean {mean:.3} (<= 0.1)");
    }
}

// Given a 16-bit or HDR window, Smooth Skin, the Tone Equalizer and Lens Blur (a mask's) read beyond it as they do at 8
// bits: the rendered window is grown by each one's reach at every depth (the deep path cuts it back as well), where it was
// grown at 8 bits only. The reach of each is checked to be what grows it, so a fixture that stopped growing anything
// would not pass for the right reason.
#[test]
fn a_deep_window_grows_for_skin_the_tone_equalizer_and_lens_blur_as_an_8_bit_one_does() {
    use crate::{OutputDepth, plan};
    use lcc_develop::{LocalAdjustments, Mask, MaskComponent, MaskOp, MaskShape, SkinSmoothing};
    let win = PixelWindow { x: 380, y: 240, w: 200, h: 160 };
    let ppl = crate::geometry::Frame::new(480, 320, &DevelopSettings::default(), true).px_per_long(W);
    let mut tone = DevelopSettings::default();
    tone.tone_eq.ev3 = 1.0;
    let skin = crate::tests_skin::settings(SkinSmoothing { amount: 50.0, ..Default::default() }, 0.1, |_, _| true);
    let blur = DevelopSettings {
        masks: vec![Mask {
            id: 1,
            components: vec![MaskComponent {
                anchor: None,
                name: None,
                op: MaskOp::Add,
                invert: false,
                shape: MaskShape::Radial { center: lcc_geom::Point::new(0.5, 0.5), rx: 0.3, ry: 0.3, angle: 0.0, feather: 20.0, invert: false },
            }],
            adjust: LocalAdjustments { lens_blur: 60.0, ..Default::default() },
            ..Default::default()
        }],
        ..Default::default()
    };
    let cases: [(&str, DevelopSettings, f64); 3] = [
        ("tone equalizer", tone.clone(), crate::tone_eq::reach(&tone, ppl)),
        ("smooth skin", skin.clone(), crate::skin::reach(&skin, ppl)),
        ("lens blur", blur.clone(), crate::lens_blur::reach(&blur, ppl, usize::MAX)),
    ];
    let src = scene();
    let at = |s: &DevelopSettings, depth: OutputDepth| {
        let p = plan(&src, &SourceInfo::default(), s, &RenderRequest { depth, window: Some(win), ..RenderRequest::fit(W, H) });
        (p.w, p.h)
    };
    for (name, s, reach) in cases {
        assert!(reach >= 4.0, "{name}: the fixture reads {reach} px around a pixel");
        let narrow = at(&DevelopSettings::default(), OutputDepth::U8);
        assert_eq!(narrow, (win.w, win.h), "a window with no such effect is not grown");
        let grown = at(&s, OutputDepth::U8);
        assert!(grown.0 > win.w && grown.1 > win.h, "{name}: the 8-bit window is grown ({grown:?})");
        for depth in [OutputDepth::U16, OutputDepth::F32Hdr] {
            assert_eq!(at(&s, depth), grown, "{name}: the {depth:?} window is grown as the 8-bit one is");
        }
    }
}

// Given a spot just outside the window whose feathered edge reaches in, the window shows it
#[test]
fn a_spot_overlapping_the_window_edge_matches_the_whole_render() {
    let s = with_spot(lcc_develop::SpotMode::Heal, (0.30, 0.5), Some((-0.1, 0.0)));
    check_whole("edge", &s, PixelWindow { x: 300, y: 200, w: 240, h: 240 }, 1, 0.1);
}

// Given a spot with an automatic source, two windows over the same spot choose the same source
#[test]
fn an_automatic_spot_source_does_not_depend_on_the_window() {
    let s = with_spot(lcc_develop::SpotMode::Heal, (0.5, 0.5), None);
    // windows so tight that the candidate sources can't all be inside them
    let (a, b) = (PixelWindow { x: 430, y: 280, w: 110, h: 90 }, PixelWindow { x: 450, y: 290, w: 110, h: 90 });
    let (ia, ib) = (window(&s, a), window(&s, b));
    let (mut max, mut n) = (0u8, 0);
    for y in 0..80 {
        for x in 0..90 {
            let (p, q) = (ia.get(x + 20, y + 10), ib.get(x, y));
            for k in 0..3 {
                max = max.max(p[k].abs_diff(q[k]));
                n += 1;
            }
        }
    }
    assert!(n > 0 && max <= 2, "overlapping windows disagree by up to {max}");
}

// Given Auto Mask strokes that run in and out of the window, the window shows the whole render's mask
#[test]
fn auto_mask_strokes_match_the_whole_render() {
    use lcc_develop::{BrushStroke, LocalAdjustments, Mask, MaskComponent, MaskOp, MaskShape};
    use lcc_geom::Point;
    let st = |pts: &[(f64, f64)], auto_mask, erase| BrushStroke {
        points: pts.iter().map(|p| Point::new(p.0, p.1)).collect(),
        size: 0.06,
        feather: 40.0,
        flow: 80.0,
        auto_mask,
        erase,
        ..Default::default()
    };
    let strokes = vec![st(&[(0.2, 0.55), (0.5, 0.6), (0.8, 0.5)], true, false), st(&[(0.5, 0.58)], true, true)];
    let s = DevelopSettings {
        masks: vec![Mask {
            components: vec![MaskComponent { anchor: None, name: None, op: MaskOp::Add, invert: false, shape: MaskShape::Brush { strokes } }],
            adjust: LocalAdjustments { exposure: 1.0, saturation: -50.0, ..Default::default() },
            ..Default::default()
        }],
        ..Default::default()
    };
    check_noisy("auto mask", &s, PixelWindow { x: 400, y: 300, w: 300, h: 250 }, 2, 0.1);
}

// Given a Sky or Subject mask without a stored segmentation, a window selects what the whole
// frame does: the photo is analysed whole (crate::auto_mask), not the window's pixels
#[test]
fn automatic_ai_masks_do_not_depend_on_the_window() {
    use lcc_develop::{Mask, MaskComponent, MaskOp, MaskShape};
    for shape in [MaskShape::Sky, MaskShape::Subject] {
        let mut s = DevelopSettings::default();
        let mut m = Mask {
            components: vec![MaskComponent { anchor: None, name: None, op: MaskOp::Add, invert: false, shape: shape.clone() }],
            ..Default::default()
        };
        m.adjust.exposure = -2.0;
        s.masks.push(m);
        check(&format!("{shape:?}"), &s, PixelWindow { x: 100, y: 0, w: 400, h: 300 }, 1, 0.05);
    }
}

// Given the joint colour NR (process V8), a window is filtered with the whole frame's noise model: a
// quiet part of the frame does not make a window of its noisy part (or the other way round) smooth
// differently
#[test]
fn joint_colour_nr_measures_the_noise_of_the_whole_frame() {
    let mut s = DevelopSettings { process: lcc_develop::Process::V8.version(), ..Default::default() };
    s.detail.nr_color = 25.0;
    s.detail.nr_color_smoothness = 0.0;
    // a frame that is one noise tile, and one of many tiles (`nrc_joint::tiles`)
    for (w, h, win) in [(768, 128, PixelWindow { x: 640, y: 32, w: 64, h: 64 }), (1664, 1536, PixelWindow { x: 1400, y: 700, w: 128, h: 128 })] {
        let src = crate::tests::colour_noise_scene(w, h, w * 2 / 3);
        let req = RenderRequest::fit(w, h);
        let f = render(&src, &SourceInfo::default(), &s, &req).image;
        let part = render(&src, &SourceInfo::default(), &s, &RenderRequest { window: Some(win), ..req }).image;
        let (max, mean) = compare_inset(&f, &part, win, 0);
        assert!(max <= 1 && mean <= 0.02, "{w}×{h}: max {max}, mean {mean:.3}");
    }
}

// Given a 16-bit or float render of a window with the joint colour NR, then its edges are the whole
// render's too: the window is grown by the filter's reach and cut back
#[test]
fn a_deep_window_with_colour_noise_reduction_matches_the_whole_render() {
    use crate::OutputDepth;
    let (w, h, win) = (768, 128, PixelWindow { x: 600, y: 32, w: 96, h: 64 });
    let src = crate::tests::colour_noise_scene(w, h, w * 2 / 3);
    let mut s = DevelopSettings { process: lcc_develop::Process::V8.version(), ..Default::default() };
    s.detail.nr_color = 25.0;
    s.detail.nr_color_smoothness = 0.0;
    for depth in [OutputDepth::U16, OutputDepth::F32Linear] {
        let req = RenderRequest { depth, ..RenderRequest::fit(w, h) };
        let deep = |req: &RenderRequest| render(&src, &SourceInfo::default(), &s, req).deep.map(|d| d.to_rgba8());
        let (Some(f), Some(part)) = (deep(&req), deep(&RenderRequest { window: Some(win), ..req })) else {
            panic!("{depth:?}: no deep image");
        };
        assert_eq!((part.width, part.height), (win.w, win.h), "{depth:?}: the window's own size");
        let (max, mean) = compare_inset(&f, &part, win, 0);
        assert!(max <= 1 && mean <= 0.01, "{depth:?}: max {max}, mean {mean:.3}");
    }
}

/// The margin the loupe's windows carry around what they show at this size (`region::margin_for`:
/// 4.5 % of the long edge).
const OVERLAY_INSET: usize = W * 45 / 1000;

/// [`check`] for a diagnostic overlay, with the photo as a raw (Visualize HDR needs one), keeping the
/// loupe's margin in from the window's edges.
fn check_overlay(name: &str, s: &DevelopSettings, overlay: crate::Overlay, win: PixelWindow, max_ok: u8, mean_ok: f64) {
    let info = SourceInfo { raw: true, ..Default::default() };
    let full_req = RenderRequest { overlay, ..RenderRequest::fit(W, H) };
    let f = render(&scene(), &info, s, &full_req).image;
    let w = render(&scene(), &info, s, &RenderRequest { window: Some(win), ..full_req }).image;
    assert_eq!((w.width, w.height), (win.w, win.h), "{name}: the window's own size");
    assert_ne!(f.data, render(&scene(), &info, s, &RenderRequest::fit(W, H)).image.data, "{name}: the overlay draws something");
    let (max, mean) = compare_inset(&f, &w, win, OVERLAY_INSET);
    assert!(max <= max_ok && mean <= mean_ok, "{name}: max {max} (≤ {max_ok}), mean {mean:.3} (≤ {mean_ok})");
}

// Given a diagnostic overlay (Visualize Spots, a Point Color range, Visualize HDR), a window shows
// the same pixels as the whole-frame render, so the loupe can draw them as a zoom window
#[test]
fn diagnostic_overlays_in_a_window_match_the_full_render() {
    use crate::Overlay;
    let mut spots = DevelopSettings::default();
    spots.detail.sharpen_amount = 60.0;
    // a binary threshold: a pixel at the threshold may flip on a one-level difference underneath
    check_overlay("spots", &spots, Overlay::Spots(70), MID, 255, 0.05);
    check_overlay("spots at a corner", &spots, Overlay::Spots(70), PixelWindow { x: W - 400, y: H - 300, w: 400, h: 300 }, 255, 0.05);
    let mut pc = DevelopSettings::default();
    pc.point_colors.push(lcc_develop::PointColor { lum: 0.6, chroma: 0.08, hue: 60.0, hue_shift: 40.0, ..Default::default() });
    check_overlay("point colour range", &pc, Overlay::PointColorRange(0), MID, 1, 0.1);
    let mut hdr = DevelopSettings::default();
    hdr.hdr.enabled = true;
    hdr.hdr.max_ev = 3.0;
    hdr.light.exposure = 1.5;
    check_overlay("hdr range", &hdr, Overlay::HdrRange, MID, 1, 0.1);
    // a Sharpening view comes from the render's own band, so the window shows what the full render does
    let mut sharp = DevelopSettings::default();
    sharp.detail.sharpen_amount = 80.0;
    sharp.detail.sharpen_masking = 60.0;
    check_overlay("sharpen masking", &sharp, Overlay::Sharpen(crate::SharpenView::Masking), MID, 2, 0.2);
    check_overlay("sharpen radius", &sharp, Overlay::Sharpen(crate::SharpenView::Radius), MID, 2, 0.2);
}
// Given a mask with Whites and Blacks, whose tone range is fitted to the tones under it (decision of
// 2026-10-17), a window matches the whole render: the range comes from the whole frame, not the window
#[test]
fn a_mask_s_adaptive_whites_and_blacks_do_not_depend_on_the_window() {
    use lcc_develop::{LocalAdjustments, Mask, MaskComponent, MaskOp, MaskShape};
    use lcc_geom::Point;
    let shape = MaskShape::Radial { center: Point::new(0.4, 0.45), rx: 0.3, ry: 0.25, angle: 0.0, feather: 40.0, invert: false };
    let mut s = DevelopSettings::default();
    s.masks.push(Mask {
        id: 1,
        components: vec![MaskComponent { anchor: None, name: None, op: MaskOp::Add, invert: false, shape }],
        adjust: LocalAdjustments { whites: 80.0, blacks: -60.0, ..Default::default() },
        ..Default::default()
    });
    check("adaptive whites / blacks", &s, MID, 1, 0.05);
    let corner = PixelWindow { x: 0, y: 0, w: 320, h: 240 };
    check("adaptive whites / blacks, corner", &s, corner, 1, 0.05);
}

// Given a mask over a bright subject only, its Whites reach the subject's own brightest tones: they
// change it more than the same Whites did on the fixed range, which was full only near clipping
#[test]
fn a_bright_subject_s_whites_reach_its_own_highlights() {
    use lcc_develop::{LocalAdjustments, Mask, MaskComponent, MaskOp, MaskShape};
    use lcc_geom::Point;
    // a mid-grey frame with a bright patch (+0.5 .. +1.3 EV over middle grey) in the middle
    let (w, h) = (240usize, 160usize);
    let mut src = Rgb32f::new(w, h);
    for y in 0..h {
        for x in 0..w {
            let inside = (80..160).contains(&x) && (50..110).contains(&y);
            let v = if inside { 0.18 * 2f32.powf(0.5 + 0.8 * (x - 80) as f32 / 80.0) } else { 0.12 };
            src.data[y * w + x] = [v, v, v];
        }
    }
    let shape = MaskShape::Radial { center: Point::new(0.5, 0.5), rx: 0.18, ry: 0.2, angle: 0.0, feather: 0.0, invert: false };
    let mask = |whites: f64| Mask {
        id: 1,
        components: vec![MaskComponent { anchor: None, name: None, op: MaskOp::Add, invert: false, shape: shape.clone() }],
        adjust: LocalAdjustments { whites, ..Default::default() },
        ..Default::default()
    };
    let mut s = DevelopSettings::default();
    s.masks.push(mask(100.0));
    let frame = crate::geometry::Frame::new(w, h, &s, true);
    let r = crate::mask_tone::ranges(&src, &SourceInfo::default(), &s, &frame, None, usize::MAX);
    assert_eq!(r.len(), 1);
    let [w_lo, w_hi, ..] = r[0];
    assert!(w_hi < crate::finish::DEFAULT_MASK_TONE[1] - 0.8, "full at the patch's brightest, not near clipping: {w_hi}");
    assert!(w_lo < w_hi, "{w_lo} {w_hi}");
    // and the render: the patch's brightest pixels move clearly
    let req = RenderRequest::fit(w, h);
    let before = render(&src, &SourceInfo::default(), &DevelopSettings::default(), &req).image;
    let after = render(&src, &SourceInfo::default(), &s, &req).image;
    let (x, y) = (150, 80);
    let (b, a) = (before.get(x, y)[1], after.get(x, y)[1]);
    assert!(a > b.saturating_add(12), "Whites +100 brightens the patch's highlights: {b} → {a}");
}

// ---- A spot in the ring an effect after the spots reads -----------------------------------------

/// A Clone spot (radius 2 % of the long edge) whose work box lies wholly left of `win`, `gap` px from it, and whose
/// source is 0.2 of the width further left, with `s` as the rest of the edit; the spot's box is checked to be where it
/// is said to be (so the fixture says what it means).
fn with_spot_left_of(s: DevelopSettings, win: PixelWindow, gap: f64) -> DevelopSettings {
    with_spot_left_of_in(s, win, gap, (W, H), (480, 320))
}

/// [`with_spot_left_of`] for an output of `out` pixels of a source of `src` pixels.
fn with_spot_left_of_in(mut s: DevelopSettings, win: PixelWindow, gap: f64, out: (usize, usize), src: (usize, usize)) -> DevelopSettings {
    use lcc_develop::{Spot, SpotMode};
    use lcc_geom::Point;
    let (ow, oh) = out;
    let frame = crate::geometry::Frame::new(src.0, src.1, &s, true);
    let ppl = frame.px_per_long(ow);
    let at = |cx: f64| Spot {
        mode: SpotMode::Clone,
        points: vec![Point::new(cx, 0.5)],
        size: 0.02,
        feather: 30.0,
        opacity: 100.0,
        source_offset: Some(Point::new(-0.2, 0.05)),
        generated: None,
        auto: None,
        selection: None,
    };
    let first = crate::spots::spot_reads(&at(0.3), &frame, ow, oh, ppl).map(|(t, _)| t.x1).unwrap_or(0.0);
    // (the box's right edge moves with the centre one for one)
    let cx = 0.3 + (win.x as f64 - gap - first) / ow as f64;
    let sp = at(cx);
    let (target, _) = crate::spots::spot_reads(&sp, &frame, ow, oh, ppl).expect("a spot on the frame has a layout");
    assert!(
        target.x1 <= win.x as f64 - gap + 1.0 && target.x1 >= win.x as f64 - gap - 1.0,
        "the spot's box ends {gap} px left of the window: {target:?}"
    );
    s.spots.push(sp);
    s
}

/// The plan of `win` of `src` rendered at `out` holds the whole of the spot of [`with_spot_left_of_in`] (its box and its
/// source) though only the ring an effect reads touches it.
fn assert_the_window_holds_the_spot(name: &str, s: &DevelopSettings, src: &Rgb32f, out: (usize, usize), win: PixelWindow) {
    let req = RenderRequest { window: Some(win), ..RenderRequest::fit(out.0, out.1) };
    let p = crate::plan(src, &SourceInfo::default(), s, &req);
    let Some(keep) = p.keep else { panic!("{name}: the window is grown") };
    let (x0, y0) = ((win.x - keep.x) as f64, (win.y - keep.y) as f64);
    let (x1, y1) = (x0 + p.w as f64, y0 + p.h as f64);
    let frame = crate::geometry::Frame::new(src.width, src.height, s, true);
    let Some((target, source)) = crate::spots::spot_reads(&s.spots[0], &frame, out.0, out.1, frame.px_per_long(out.0)) else {
        panic!("{name}: the spot has a layout")
    };
    for (what, r) in [("box", target), ("source", source)] {
        let r = r.intersect(&Rect::new(0.0, 0.0, out.0 as f64, out.1 as f64));
        assert!(x0 <= r.x0 && y0 <= r.y0 && x1 >= r.x1 && y1 >= r.y1, "{name}: the window ({x0}, {y0})..({x1}, {y1}) holds the spot's {what} {r:?}");
    }
}

// Given a Clone spot that touches only the ring an effect AFTER the spots reads around the window (not the window itself),
// the window is grown to hold the spot and its source: the effect takes the spot-applied pixels of its whole ring. The
// spots were looked for in the window BEFORE those effects grew it, so a spot in the ring was cut at the grown window's
// edge and read its source clamped there (and lens blur's pixels at the window's edge differed from the whole render's).
#[test]
fn a_spot_in_the_ring_an_effect_reads_is_held_whole_by_the_window() {
    use lcc_develop::{LocalAdjustments, Mask, MaskComponent, MaskOp, MaskShape};
    let win = PixelWindow { x: 400, y: 200, w: 300, h: 240 };
    let ppl = |s: &DevelopSettings| crate::geometry::Frame::new(480, 320, s, true).px_per_long(W);
    // the Tone Equalizer (a smoothed mask)
    let mut tone = DevelopSettings::default();
    for (i, v) in [(1, 2.0), (2, -2.0), (3, 2.0), (4, -2.0), (5, 2.0)] {
        controls::set(&mut tone, &format!("toneEq.ev{i}"), v);
    }
    let reach = crate::tone_eq::reach(&tone, ppl(&tone));
    assert!(reach >= 40.0, "the fixture's Tone Equalizer reads {reach} px around a pixel");
    // (the spot ends 20 px left of the window: in the ring, short of the window)
    let s = with_spot_left_of(tone, win, 20.0);
    assert_the_window_holds_the_spot("tone equalizer", &s, &scene(), (W, H), win);
    // a mask's Lens Blur (gathers at full weight)
    let blur = DevelopSettings {
        masks: vec![Mask {
            id: 1,
            components: vec![MaskComponent {
                anchor: None,
                name: None,
                op: MaskOp::Add,
                invert: false,
                shape: MaskShape::Radial { center: lcc_geom::Point::new(0.5, 0.5), rx: 0.5, ry: 0.5, angle: 0.0, feather: 0.0, invert: false },
            }],
            adjust: LocalAdjustments { lens_blur: 100.0, ..Default::default() },
            ..Default::default()
        }],
        ..Default::default()
    };
    let reach = crate::lens_blur::reach(&blur, ppl(&blur), usize::MAX);
    assert!(reach >= 20.0, "the fixture's blur reads {reach} px around a pixel");
    let s = with_spot_left_of(blur, win, reach / 2.0);
    assert_the_window_holds_the_spot("lens blur", &s, &scene(), (W, H), win);
    // the joint colour NR (process V8: a chain of neighbours across its scales)
    let (w, h, small) = (768usize, 128usize, PixelWindow { x: 600, y: 32, w: 96, h: 64 });
    let mut nr = DevelopSettings { process: lcc_develop::Process::V8.version(), ..Default::default() };
    nr.detail.nr_color = 25.0;
    nr.detail.nr_color_smoothness = 0.0;
    let reach = crate::joint_nr_reach(&nr, 1.0);
    assert!(reach >= 8.0, "the fixture's colour NR reads {reach} px around a pixel");
    let s = with_spot_left_of_in(nr, small, reach / 2.0, (w, h), (w, h));
    assert_the_window_holds_the_spot("colour NR", &s, &crate::tests::colour_noise_scene(w, h, w * 2 / 3), (w, h), small);
}

// Given the same spot at the Tone Equalizer's ring, the window shows the whole render's pixels at its edge (the
// equalizer's guided filter alone differs from the whole render by up to 3 levels there (4 from process V15, whose sharper
// resample moves a few of the filter's input pixels by a level), a mean of 0.014: the spot adds nothing to it)
#[test]
fn a_spot_in_the_tone_equalizer_s_ring_leaves_the_window_as_close_to_the_whole_render() {
    let win = PixelWindow { x: 400, y: 200, w: 300, h: 240 };
    let mut tone = DevelopSettings::default();
    for (i, v) in [(1, 2.0), (2, -2.0), (3, 2.0), (4, -2.0), (5, 2.0)] {
        controls::set(&mut tone, &format!("toneEq.ev{i}"), v);
    }
    check_whole("spot in the tone equalizer's ring", &with_spot_left_of(tone, win, 20.0), win, 4, 0.05);
}

// ---- The whole frame's colour noise model is the frame's -----------------------------------------

fn v8_colour_nr() -> DevelopSettings {
    let mut s = DevelopSettings { process: lcc_develop::Process::V8.version(), ..Default::default() };
    s.detail.nr_color = 25.0;
    s.detail.nr_color_smoothness = 0.0;
    s
}

fn clone_spot(at: (f64, f64)) -> lcc_develop::Spot {
    lcc_develop::Spot {
        mode: lcc_develop::SpotMode::Clone,
        points: vec![lcc_geom::Point::new(at.0, at.1)],
        size: 0.02,
        feather: 30.0,
        opacity: 100.0,
        source_offset: Some(lcc_geom::Point::new(0.1, 0.05)),
        generated: None,
        auto: None,
        selection: None,
    }
}

// Given the joint colour NR, the key of the whole frame's noise model is what the model is measured from (the frame, the
// white balance, the camera's local tone map and the luminance NR) and nothing else: not the window, and not the spots
// (the tiles it is measured on leave the retouching out). A window used to carry its own geometry into the key, so every
// pan of the loupe and every spot edit measured the noise again.
#[test]
fn the_colour_noise_key_is_what_the_model_is_measured_from() {
    let (w, h) = (1664usize, 1536usize);
    let src = crate::tests::colour_noise_scene(w, h, w * 2 / 3);
    let req = RenderRequest::fit(w, h);
    let key =
        |s: &DevelopSettings, window: Option<PixelWindow>| crate::plan(&src, &SourceInfo::default(), s, &RenderRequest { window, ..req }).noise_key;
    let nr = v8_colour_nr();
    let whole = key(&nr, None);
    for win in [PixelWindow { x: 1400, y: 700, w: 128, h: 128 }, PixelWindow { x: 100, y: 50, w: 300, h: 200 }] {
        assert_eq!(key(&nr, Some(win)), whole, "a window of the frame shares the frame's model: {win:?}");
    }
    // the retouching is not in the tiles: a spot, and a spot moved
    let mut spotted = nr.clone();
    spotted.spots.push(clone_spot((0.5, 0.5)));
    assert_eq!(key(&spotted, None), whole, "a spot");
    spotted.spots[0].points[0] = lcc_geom::Point::new(0.3, 0.6);
    assert_eq!(key(&spotted, Some(PixelWindow { x: 1400, y: 700, w: 128, h: 128 })), whole, "a spot moved, seen through a window");
    // what is measured is in the key
    let differs = |name: &str, f: &dyn Fn(&mut DevelopSettings)| {
        let mut s = nr.clone();
        f(&mut s);
        assert_ne!(key(&s, None), whole, "{name}");
    };
    differs("luminance NR", &|s| s.detail.nr_luminance = 30.0);
    // (whether there is a model at all: the joint colour NR runs, or the colour NR is off or an older process's)
    differs("colour NR off", &|s| s.detail.nr_color = 0.0);
    differs("an older process", &|s| s.process = lcc_develop::Process::V7.version());
    // (the detail slider matters once there is luminance NR to make detailed or not)
    let mut lum = nr.clone();
    lum.detail.nr_luminance = 30.0;
    let mut lum_detail = lum.clone();
    lum_detail.detail.nr_detail = 80.0;
    assert_ne!(key(&lum_detail, None), key(&lum, None), "luminance NR detail");
    assert_eq!(
        key(&nr, None),
        {
            let mut s = nr.clone();
            s.detail.nr_detail = 80.0;
            key(&s, None)
        },
        "with no luminance NR the detail slider reads nothing the model is measured from"
    );
    differs("white balance", &|s| {
        s.wb.mode = lcc_develop::WbMode::Custom;
        s.wb.temp = 3200.0;
    });
    differs("the frame (crop)", &|s| s.crop.geometry.rect = Rect { x0: 0.1, y0: 0.1, x1: 0.9, y1: 0.9 });
    differs("the frame (flip)", &|s| s.crop.flip_h = true);
    // the camera's local tone map is applied to the tiles when the source has one and the option is on
    let (lt_info, lt_on) = crate::tests_mask_reference::local_tone_scene();
    let tone_key = |camera_local_tone: bool, window: Option<PixelWindow>| {
        let mut s = nr.clone();
        s.profile.camera_local_tone = camera_local_tone;
        crate::plan(&src, &lt_info, &s, &RenderRequest { window, ..req }).noise_key
    };
    assert!(lt_on.profile.camera_local_tone, "the fixture arms the option");
    assert_ne!(tone_key(true, None), tone_key(false, None), "the camera's local tone map, switched on or off");
    // (a source without a tone map has no such switch: the option alone changes nothing the tiles see)
    let without = |camera_local_tone: bool| {
        let mut s = nr.clone();
        s.profile.camera_local_tone = camera_local_tone;
        key(&s, None)
    };
    assert_eq!(without(true), without(false), "no tone map to apply");
}

// Given a view that renders one source at two output sizes (a loupe zoomed past 100 %), the two sizes do not share a
// colour noise model: the tiles are resampled to the output's size, and the detail scale is at its ceiling of 1 for both,
// so the size itself is what tells them apart.
#[test]
fn one_source_at_two_output_sizes_does_not_share_a_noise_model() {
    use crate::{StageCache, render_cached};
    use std::sync::Arc;
    let (w, h) = (768usize, 128usize);
    let src = Arc::new(crate::tests::colour_noise_scene(w, h, w * 2 / 3));
    let info = SourceInfo::default();
    let s = v8_colour_nr();
    let at = |k: usize| RenderRequest { window: Some(PixelWindow { x: 600 * k, y: 32 * k, w: 96, h: 64 }), ..RenderRequest::fit(w * k, h * k) };
    let (one, two) = (crate::plan(&src, &info, &s, &at(1)), crate::plan(&src, &info, &s, &at(2)));
    assert_eq!((one.detail_scale, two.detail_scale), (1.0, 1.0), "both sizes are at the original's or past it");
    assert_ne!(one.noise_key, two.noise_key, "the output's size is part of what the tiles are");
    let model = |p: &crate::Plan<'_>| format!("{:?}", crate::colour_noise(&src, &info, p).expect("a windowed render has a model"));
    assert_ne!(model(&one), model(&two), "and the two sizes do measure different noise (else this test pins nothing)");
    // through one cache, the second size is rendered as it is on its own
    let cache = StageCache::default();
    let _ = render_cached(&src, &info, &s, &at(1), &cache);
    let shared = render_cached(&src, &info, &s, &at(2), &cache).image;
    let fresh = render(&src, &info, &s, &at(2)).image;
    assert!(shared.data == fresh.data, "a window of the bigger size, after the smaller one, through the shared cache is the fresh render");
}

// Given a Source plug-in filter switched on in a view whose windows already measured the noise, the cached model (measured
// on the unfiltered tiles, which the tiles cannot take filters into) is not reused: with the filters the noise is measured
// on the rendered pixels (`colour_noise` is `None`).
#[test]
fn a_source_filter_switched_on_does_not_reuse_the_noise_model_measured_without_it() {
    use crate::{StageCache, render_cached};
    use lcc_develop::FilterStage;
    use std::sync::Arc;
    let (w, h) = (768usize, 128usize);
    let src = Arc::new(crate::tests::colour_noise_scene(w, h, w * 2 / 3));
    let info = crate::tests_plugin_filters::info();
    let plain = v8_colour_nr();
    let mut filtered = crate::tests_plugin_filters::with(&[FilterStage::Source], "t.invert");
    (filtered.process, filtered.detail) = (plain.process, plain.detail);
    let req = RenderRequest { window: Some(PixelWindow { x: 600, y: 32, w: 96, h: 64 }), ..RenderRequest::fit(w, h) };
    let (a, b) = (crate::plan(&src, &info, &plain, &req), crate::plan(&src, &info, &filtered, &req));
    assert!(crate::colour_noise(&src, &info, &a).is_some(), "without the filter the frame has a model");
    assert!(crate::colour_noise(&src, &info, &b).is_none(), "with it the tiles cannot be measured");
    assert_ne!(a.noise_key, b.noise_key, "the filter is part of what the model is measured from");
    let cache = StageCache::default();
    let _ = render_cached(&src, &info, &plain, &req, &cache);
    let shared = render_cached(&src, &info, &filtered, &req, &cache).image;
    let fresh = render(&src, &info, &filtered, &req).image;
    assert!(shared.data == fresh.data, "the filtered render through the shared cache is the fresh render");
}

// Every control, against the model itself: whatever setting changes the whole frame's noise model changes its key. The key
// is a list of what `colour_noise` reads, kept beside it; this is what stops a stage added to the function and not to the
// list (a stale model reused, as for the Source filters and the output size before).
#[test]
fn every_control_that_changes_the_colour_noise_model_changes_its_key() {
    use lcc_develop::{FilterStage, controls::CONTROLS};
    let (w, h) = (768usize, 128usize);
    let src = crate::tests::colour_noise_scene(w, h, w * 2 / 3);
    let req = RenderRequest { window: Some(PixelWindow { x: 600, y: 32, w: 96, h: 64 }), ..RenderRequest::fit(w, h) };
    let (lt_info, lt_on) = crate::tests_mask_reference::local_tone_scene();
    let mut with_lt = v8_colour_nr();
    with_lt.profile.camera_local_tone = lt_on.profile.camera_local_tone;
    let mut filtered = crate::tests_plugin_filters::with(&[FilterStage::Source], "t.invert");
    (filtered.process, filtered.detail) = (with_lt.process, with_lt.detail);
    let contexts = [
        ("process 8 with colour NR", SourceInfo::default(), v8_colour_nr()),
        ("with the camera's local tone map", lt_info, with_lt),
        ("with a Source filter", crate::tests_plugin_filters::info(), filtered),
    ];
    let observe = |info: &SourceInfo, s: &DevelopSettings| {
        let p = crate::plan(&src, info, s, &req);
        (p.noise_key, crate::colour_noise(&src, info, &p).map(|n| format!("{n:?}")))
    };
    let mut stale = Vec::new();
    for (name, info, base) in &contexts {
        let before = observe(info, base);
        let mut moved = 0;
        for spec in CONTROLS {
            let cur = controls::get(base, spec.id).unwrap_or(spec.default);
            let to = if (spec.max - cur).abs() >= (spec.min - cur).abs() { spec.max } else { spec.min };
            let mut s = base.clone();
            if !controls::set(&mut s, spec.id, to) || s == *base {
                continue;
            }
            let after = observe(info, &s);
            if after.1 != before.1 {
                moved += 1;
                if after.0 == before.0 {
                    stale.push(format!("{} in `{name}`", spec.id));
                }
            }
        }
        assert!(moved > 0 || *name == "with a Source filter", "`{name}`: no control moved the model, so the sweep checks nothing");
    }
    assert!(stale.is_empty(), "these controls change the noise model and not its key: {stale:?}");
}

// Given a frame of many noise tiles, a window of it and the whole frame measure the same noise model, a spot or no spot
#[test]
fn a_window_measures_the_noise_of_the_whole_frame() {
    let (w, h) = (1664usize, 1536usize);
    let src = crate::tests::colour_noise_scene(w, h, w * 2 / 3);
    let info = SourceInfo::default();
    let req = RenderRequest::fit(w, h);
    let nr = v8_colour_nr();
    let mut spotted = nr.clone();
    spotted.spots.push(clone_spot((0.45, 0.5)));
    let model = |s: &DevelopSettings, window: Option<PixelWindow>| {
        let p = crate::plan(&src, &info, s, &RenderRequest { window, ..req });
        let n = crate::colour_noise(&src, &info, &p).expect("a frame of many tiles has a model");
        format!("{n:?}")
    };
    let whole = model(&nr, None);
    assert_eq!(model(&nr, Some(PixelWindow { x: 1400, y: 700, w: 128, h: 128 })), whole);
    assert_eq!(model(&nr, Some(PixelWindow { x: 100, y: 50, w: 300, h: 200 })), whole);
    assert_eq!(model(&spotted, Some(PixelWindow { x: 300, y: 600, w: 300, h: 200 })), whole, "a spot is not measured");
}

// Given the windows of one view rendered through a stage cache, the whole frame's noise model is measured once: the next
// window finds it in the view's cache, and so does the same window after a spot is moved (neither changes what is measured)
#[test]
fn the_windows_of_a_view_share_one_colour_noise_measurement() {
    use crate::{StageCache, render_cached};
    use std::sync::Arc;
    let (w, h) = (768usize, 128usize);
    let src = Arc::new(crate::tests::colour_noise_scene(w, h, w * 2 / 3));
    let info = SourceInfo::default();
    let req = RenderRequest::fit(w, h);
    let cache = StageCache::default();
    let mut s = v8_colour_nr();
    let runs = || crate::COLOUR_NOISE_RUNS.with(std::cell::Cell::get);
    let at = |x: usize| RenderRequest { window: Some(PixelWindow { x, y: 32, w: 96, h: 64 }), ..req };
    let before = runs();
    let first = render_cached(&src, &info, &s, &at(600), &cache).image;
    assert_eq!(runs() - before, 1, "the first window measures the frame");
    // another window of the view
    let _ = render_cached(&src, &info, &s, &at(300), &cache);
    assert_eq!(runs() - before, 1, "the next window does not");
    // a spot, placed and moved, in the first window: its pixels change, the measurement is not redone
    s.spots.push(clone_spot((0.42, 0.5)));
    let spotted = render_cached(&src, &info, &s, &at(300), &cache).image;
    s.spots[0].points[0] = lcc_geom::Point::new(0.45, 0.5);
    let moved = render_cached(&src, &info, &s, &at(300), &cache).image;
    assert!(spotted.data != moved.data, "the spot moved");
    assert_eq!(runs() - before, 1, "a spot edit does not measure the noise again");
    // the shared model is the one a fresh render measures: the window renders as without the cache
    let fresh = render(&src, &info, &v8_colour_nr(), &at(600)).image;
    assert!(first.data == fresh.data, "a window rendered through the shared cache is the fresh render");
}

// Given the Visualize Spots view, a window of it is the whole render's view up to its very edge: the view blurs the finished
// picture and thresholds the high-pass, so the window is grown by the blur's reach and cut back. It was only right about
// three sigmas (1.8 % of the long edge) in from the window's edge, which the loupe's margin happened to cover; a window
// without that margin (another caller, a smaller margin) drew an edge band and tile seams.
#[test]
fn the_spots_view_of_a_window_is_the_whole_renders_to_the_window_edge() {
    use crate::Overlay;
    let info = SourceInfo { raw: true, ..Default::default() };
    let mut s = DevelopSettings::default();
    s.detail.sharpen_amount = 60.0;
    let overlay = Overlay::Spots(70);
    let req = RenderRequest { overlay, ..RenderRequest::fit(W, H) };
    let f = render(&noisy_scene(), &info, &s, &req).image;
    assert!(f.data.iter().any(|p| p[0] == 255) && f.data.iter().any(|p| p[0] == 0), "the view draws both black and white");
    for win in [MID, PixelWindow { x: 0, y: 0, w: 320, h: 240 }, PixelWindow { x: W - 300, y: H - 200, w: 300, h: 200 }] {
        let part = render(&noisy_scene(), &info, &s, &RenderRequest { window: Some(win), ..req }).image;
        assert_eq!((part.width, part.height), (win.w, win.h));
        // (a binary threshold: a pixel at it may flip on a one-level difference underneath, but not a band of them)
        let (_, mean) = compare_inset(&f, &part, win, 0);
        assert!(mean <= 0.05, "{win:?}: mean {mean:.3} (≤ 0.05) over the whole window");
    }
    // the reach is what grows it: three boxes of a Gaussian of 0.6 % of the long edge, and no other overlay's
    let ppl = crate::geometry::Frame::new(480, 320, &s, true).px_per_long(W);
    assert!(crate::visualize::reach(overlay, ppl) >= 3.0 * 0.006 * ppl * 0.9, "the view reads about three sigma around a pixel");
    assert_eq!(crate::visualize::reach(Overlay::None, ppl), 0.0);
}

// ---- Window-vs-whole parity of the geometry, the repair stages and the generated patches ----------
//
// Every case renders a window of the output and the whole output of one edit and compares them over every pixel of the
// window (inset 0): the claim is "the window shows the whole render's pixels", to the resample's own rounding, whatever
// warps, flips and repairs sit between the source and the output. The pre-existing tests above run the default
// source and a crop; a warp (lens, perspective, Upright, CA, flat field), an extended crop, a flip beside a spot, red-eye,
// dust spot or generated patch, and defringe had none.

/// One edit of one source to compare: the source, what is known about it, the settings and the output size it fits.
struct Case {
    name: &'static str,
    src: Rgb32f,
    info: SourceInfo,
    s: DevelopSettings,
    out: (usize, usize),
}

/// The windows every case is cut at: one away from every edge, one at the frame's origin and one at its far corner.
fn windows_of(out: (usize, usize)) -> [PixelWindow; 3] {
    let (w, h) = out;
    [
        PixelWindow { x: w * 3 / 10, y: h * 28 / 100, w: w * 40 / 100, h: h * 45 / 100 },
        PixelWindow { x: 0, y: 0, w: w / 3, h: h / 3 },
        PixelWindow { x: w - w / 3, y: h - h / 3, w: w / 3, h: h / 3 },
    ]
}

/// The worst difference and the mean difference between `case`'s windows and the same pixels of its whole render, and the
/// number of pixels compared (to say the comparison saw something).
fn window_against_whole(case: &Case) -> (u8, f64) {
    let req = RenderRequest::fit(case.out.0, case.out.1);
    let whole = render(&case.src, &case.info, &case.s, &req).image;
    // (a crop or a turn of another shape than the frame fits the output box by one side)
    let (fits_w, fits_h) = (whole.width + 1 >= case.out.0, whole.height + 1 >= case.out.1);
    assert!(
        whole.width <= case.out.0 && whole.height <= case.out.1 && (fits_w || fits_h),
        "{}: {}x{} in {:?}",
        case.name,
        whole.width,
        whole.height,
        case.out
    );
    let shown = (whole.width, whole.height);
    // (the edit is really there: the whole render is not the plain one)
    let plain =
        render(&case.src, &SourceInfo { generated: case.info.generated.clone(), ..Default::default() }, &DevelopSettings::default(), &req).image;
    assert!(whole.data != plain.data, "{}: the edit changes the picture", case.name);
    let (mut worst, mut sum) = (0u8, 0.0);
    let wins = windows_of(shown);
    for win in wins {
        let part = render(&case.src, &case.info, &case.s, &RenderRequest { window: Some(win), ..req }).image;
        assert_eq!((part.width, part.height), (win.w, win.h), "{}: the window's own size", case.name);
        let (max, mean) = compare_inset(&whole, &part, win, 0);
        worst = worst.max(max);
        sum += mean;
    }
    (worst, sum / wins.len() as f64)
}

/// Every case is judged to `max_ok` levels at worst and `mean_ok` on average over its windows.
fn assert_windows_match(cases: Vec<Case>, max_ok: u8, mean_ok: f64) {
    for case in cases {
        let (max, mean) = window_against_whole(&case);
        eprintln!("PARITY {}: max {max}, mean {mean:.4}", case.name);
        assert!(max <= max_ok && mean <= mean_ok, "{}: max {max} (≤ {max_ok}), mean {mean:.4} (≤ {mean_ok})", case.name);
    }
}

fn demo_case(name: &'static str, edit: impl FnOnce(&mut DevelopSettings, &mut SourceInfo)) -> Case {
    let (mut s, mut info) = (DevelopSettings::default(), SourceInfo::default());
    edit(&mut s, &mut info);
    Case { name, src: scene(), info, s, out: (W, H) }
}

/// A lens that bends the picture (barrel, a little off centre) and darkens its corners.
pub(crate) fn embedded_lens() -> lcc_develop::EmbeddedLens {
    lcc_develop::EmbeddedLens {
        warp: Some(lcc_develop::EmbeddedWarp {
            planes: [[1.0, 0.03, 0.0, 0.0, 0.001, 0.002]; 3],
            center: lcc_geom::Point::new(0.48, 0.52),
            radius: 0.6,
        }),
        vignette: Some(lcc_develop::EmbeddedVignette { k: [0.3, 0.1, 0.0, 0.0, 0.0], center: lcc_geom::Point::new(0.5, 0.5), radius: 0.6 }),
        stages: Default::default(),
        on_by_default: false,
    }
}

// Given a lens or perspective warp, a window is the whole render's pixels: manual distortion and vignetting, a lens profile
// (the file's own correction), a manual keystone with a stored Upright transform, and lateral CA (manual, and estimated
// from the photo)
#[test]
fn warped_windows_match_the_whole_render() {
    let upright = lcc_geom::Homography([0.99, -0.03, 0.0, 0.03, 0.99, 0.0, 0.0002, 0.0001, 1.0]);
    assert_windows_match(
        vec![
            demo_case("manual distortion", |s, _| s.optics.distortion = 40.0),
            demo_case("manual vignetting", |s, _| s.optics.vignetting = -60.0),
            demo_case("lens profile", |s, info| {
                info.lens = Some(embedded_lens());
                s.optics.lens_profile = true;
            }),
            demo_case("keystone and rotate", |s, _| {
                s.geometry.vertical = 25.0;
                s.geometry.rotate = 3.0;
            }),
            demo_case("stored Upright transform", |s, _| {
                s.geometry.upright = lcc_develop::Upright::Full;
                s.geometry.upright_transform = Some(upright);
            }),
            demo_case("manual CA", |s, _| {
                s.optics.ca_red = 40.0;
                s.optics.ca_blue = -40.0;
            }),
            demo_case("estimated CA", |s, _| s.optics.remove_ca = true),
        ],
        1,
        0.02,
    );
}

// Given a source larger than the output (the resample's area prefilter runs, `k > 1.25`) under a warp, a window is the
// whole render's pixels
#[test]
fn a_window_of_a_downscaled_warped_render_matches_the_whole_render() {
    let src = lcc_scenes::demo_library()[0].render(1920, 1280);
    let mut s = DevelopSettings::default();
    s.optics.distortion = 40.0;
    s.crop.geometry.angle = 3.0;
    assert_windows_match(vec![Case { name: "downscaled, distortion and straighten", src, info: SourceInfo::default(), s, out: (W, H) }], 1, 0.02);
}

// Given a flat-field map (a raw's light fall-off measured from a reference shot), a window is the whole render's: the gain
// is read at source positions through the window's own frame
#[test]
fn a_flat_field_window_matches_the_whole_render() {
    let (src, map, info) = crate::vignetting_calibration::tests::raw_scene();
    let mut s = crate::vignetting_calibration::tests::settings(Some(map), 100.0);
    s.optics.vignetting = -30.0;
    s.crop.flip_h = true;
    assert_windows_match(vec![Case { name: "flat field, flipped", src, info, s, out: (480, 320) }], 1, 0.02);
}

// Given a crop extended past the photo's edge, a window shows the same blank canvas and the same photo, and the same
// coverage (what is the photo and what is not)
#[test]
fn an_extended_crop_window_matches_the_whole_render() {
    let mut s = DevelopSettings::default();
    s.crop.extend = true;
    s.crop.geometry.rect = Rect { x0: -0.1, y0: -0.05, x1: 1.08, y1: 1.1 };
    s.crop.geometry.angle = 2.0;
    let case = Case { name: "extended crop", src: scene(), info: SourceInfo::default(), s, out: (W, H) };
    let req = RenderRequest::fit(W, H);
    let whole = render(&case.src, &case.info, &case.s, &req);
    assert!(whole.coverage.is_some(), "the crop reaches past the photo");
    for win in windows_of((whole.image.width, whole.image.height)) {
        let part = render(&case.src, &case.info, &case.s, &RenderRequest { window: Some(win), ..req });
        // (no coverage mask: the window is wholly the photo)
        let covers = |c: &Option<std::sync::Arc<lcc_raster::Coverage>>, x: usize, y: usize| c.as_ref().is_none_or(|c| c.covers(x, y));
        let mut differing = 0;
        for y in 0..win.h {
            for x in 0..win.w {
                differing += usize::from(covers(&whole.coverage, win.x + x, win.y + y) != covers(&part.coverage, x, y));
            }
        }
        assert!(differing <= win.w + win.h, "{win:?}: {differing} pixels are the photo in one render and not in the other");
    }
    assert_windows_match(vec![case], 1, 0.02);
}

// ---- Spots, red-eye and patches under flips and warps --------------------------------------------

/// The photo's flips and warps the repair stages are tested under: none, each flip, both, and a warp alone and with a flip.
fn framings() -> Vec<(&'static str, fn(&mut DevelopSettings))> {
    vec![
        ("no flip", |_| {}),
        ("flip h", |s| s.crop.flip_h = true),
        ("flip v", |s| s.crop.flip_v = true),
        ("flip h and v", |s| {
            s.crop.flip_h = true;
            s.crop.flip_v = true;
        }),
        ("distortion", |s| s.optics.distortion = 40.0),
        ("flip h and distortion", |s| {
            s.crop.flip_h = true;
            s.optics.distortion = -40.0;
        }),
        ("flip v, turned and keystone", |s| {
            s.crop.flip_v = true;
            s.orientation = Orientation::Rotate90;
            s.geometry.vertical = 20.0;
        }),
    ]
}

/// A grey photo with a field of red discs (6 px across 24 px cells): an ellipse laid anywhere on it holds a red pupil.
fn red_pupils() -> Rgb32f {
    Rgb32f::from_fn(480, 320, |x, y| {
        let (dx, dy) = ((x % 24) as f32 - 11.5, (y % 24) as f32 - 11.5);
        if dx.hypot(dy) < 6.0 { [0.6, 0.08, 0.06] } else { [0.2, 0.19, 0.18] }
    })
}

fn with_framing(name: &'static str, framing: fn(&mut DevelopSettings), edit: impl FnOnce(&mut DevelopSettings)) -> Case {
    let mut s = DevelopSettings::default();
    framing(&mut s);
    edit(&mut s);
    Case { name, src: scene(), info: SourceInfo::default(), s, out: (W, H) }
}

// Given a Clone, a Heal, an Even Out (dust) spot or red eye (each stored at a place on the photo) under a flip or a warp, a
// window is the whole render's pixels, the spot's box and the pupil included (the stored coordinates go through the same
// output -> warp -> flip -> source chain in both)
#[test]
fn spots_and_red_eye_under_flips_and_warps_match_the_whole_render() {
    use lcc_develop::SpotMode;
    let mut cases = Vec::new();
    for (name, framing) in framings() {
        for (what, mode, at) in
            [("clone", SpotMode::Clone, (0.32, 0.45)), ("heal", SpotMode::Heal, (0.62, 0.4)), ("dust", SpotMode::Flat, (0.5, 0.62))]
        {
            let label: &'static str = Box::leak(format!("{what} under {name}").into_boxed_str());
            cases.push(with_framing(label, framing, |s| {
                let mut sp = clone_spot(at);
                sp.mode = mode;
                sp.size = 0.03;
                sp.source_offset = (mode != SpotMode::Flat).then(|| lcc_geom::Point::new(0.12, -0.06));
                s.spots.push(sp);
            }));
        }
        let label: &'static str = Box::leak(format!("red eye under {name}").into_boxed_str());
        let mut case = with_framing(label, framing, |s| {
            s.red_eye.push(lcc_develop::RedEye { center: lcc_geom::Point::new(0.45, 0.42), rx: 0.04, ry: 0.03, ..Default::default() });
            s.red_eye.push(lcc_develop::RedEye { center: lcc_geom::Point::new(0.7, 0.6), rx: 0.04, ry: 0.03, pet: true, ..Default::default() });
        });
        case.src = red_pupils();
        cases.push(case);
    }
    assert_windows_match(cases, 1, 0.02);
}

// ---- Generated patches and the fill of an extended crop ------------------------------------------

/// The patch files of a test photo: variation 0 of each id.
struct Patches(Vec<(&'static str, std::sync::Arc<lcc_genfill::PatchLayer>)>);

impl crate::genpatch::PatchSource for Patches {
    fn patch(&self, id: &str, _: u32) -> Option<std::sync::Arc<lcc_genfill::PatchLayer>> {
        self.0.iter().find(|(i, _)| *i == id).map(|(_, l)| l.clone())
    }
}

/// A patch of a flat colour with a round alpha, `side` source pixels square, centred at normalized (`cx`, `cy`) of the
/// 480 x 320 source.
fn round_patch(cx: f64, cy: f64, side: usize, colour: [f32; 3]) -> std::sync::Arc<lcc_genfill::PatchLayer> {
    let (hw, hh) = (side as f64 / 2.0 / 480.0, side as f64 / 2.0 / 320.0);
    let info = lcc_genfill::PatchInfo { rect: [cx - hw, cy - hh, cx + hw, cy + hh], source_w: 480, source_h: 320, ..Default::default() };
    let r = side as f32 / 2.0;
    let rgb = Rgb32f::from_fn(side, side, |_, _| colour);
    let alpha = lcc_raster::Plane::from_fn(side, side, |x, y| if (x as f32 + 0.5 - r).hypot(y as f32 + 0.5 - r) < r * 0.8 { 1.0 } else { 0.0 });
    std::sync::Arc::new(lcc_genfill::PatchLayer::new(info, rgb, alpha).expect("a patch"))
}

/// A Generate spot showing patch `id`, at normalized (`cx`, `cy`).
fn generate_spot(id: &str, cx: f64, cy: f64) -> lcc_develop::Spot {
    let mut spot =
        lcc_develop::Spot { mode: lcc_develop::SpotMode::Generate, points: vec![lcc_geom::Point::new(cx, cy)], size: 0.04, ..Default::default() };
    spot.generated = Some(lcc_develop::GenFill { id: id.into(), variants: 1, stroke: spot.stroke_key(), scale: 1.0, ..Default::default() });
    spot
}

// Given generated patches (one across the window's left edge, one inside it, one in the far corner), under flips and
// warps, a window is the whole render's pixels: the patch is placed through the frame's own mapping and held whole
#[test]
fn generated_patches_under_flips_and_warps_match_the_whole_render() {
    let store = crate::genpatch::GenStore(std::sync::Arc::new(Patches(vec![
        ("00000000000000aa", round_patch(0.3, 0.45, 80, [0.55, 0.2, 0.2])),
        ("00000000000000bb", round_patch(0.5, 0.55, 60, [0.2, 0.45, 0.25])),
        ("00000000000000cc", round_patch(0.85, 0.8, 50, [0.2, 0.25, 0.5])),
    ])));
    let mut cases = Vec::new();
    for (name, framing) in framings() {
        let label: &'static str = Box::leak(format!("generated patches under {name}").into_boxed_str());
        let mut case = with_framing(label, framing, |s| {
            s.spots.push(generate_spot("00000000000000aa", 0.3, 0.45));
            s.spots.push(generate_spot("00000000000000bb", 0.5, 0.55));
            s.spots.push(generate_spot("00000000000000cc", 0.85, 0.8));
        });
        case.info.generated = Some(store.clone());
        cases.push(case);
    }
    // (the patch's grain is fitted from the pixels around it: a window holds the patch whole, so the fit is the whole render's)
    assert_windows_match(cases, 1, 0.02);
}

// Given a crop extended past the photo and filled with a patch, under a flip and a warp, a window is the whole render's
#[test]
fn the_fill_of_an_extended_crop_matches_the_whole_render_in_a_window() {
    let id = "00000000000000ee";
    // the patch covers the photo and a margin of it on every side
    let info = lcc_genfill::PatchInfo { rect: [-0.2, -0.2, 1.2, 1.2], source_w: 480, source_h: 320, ..Default::default() };
    let (pw, ph) = (140, 96);
    let rgb = Rgb32f::from_fn(pw, ph, |x, y| [0.25 + 0.2 * x as f32 / pw as f32, 0.3, 0.2 + 0.2 * y as f32 / ph as f32]);
    let alpha = lcc_raster::Plane::from_fn(pw, ph, |_, _| 1.0);
    let layer = std::sync::Arc::new(lcc_genfill::PatchLayer::new(info, rgb, alpha).expect("a patch"));
    let store = crate::genpatch::GenStore(std::sync::Arc::new(Patches(vec![("00000000000000ee", layer)])));
    let mut cases = Vec::new();
    for (name, framing) in framings().into_iter().take(6) {
        let label: &'static str = Box::leak(format!("extended crop with its fill under {name}").into_boxed_str());
        let mut case = with_framing(label, framing, |s| {
            s.crop.extend = true;
            s.crop.geometry.rect = Rect { x0: -0.12, y0: -0.1, x1: 1.1, y1: 1.12 };
            s.edge_fill = Some(lcc_develop::EdgeFill {
                kind: lcc_develop::EdgeFillKind::Generative,
                fill: lcc_develop::GenFill { id: id.into(), variants: 1, scale: 1.0, ..Default::default() },
                rect: [-0.2, -0.2, 1.2, 1.2],
            });
        });
        case.info.generated = Some(store.clone());
        cases.push(case);
    }
    assert_windows_match(cases, 1, 0.02);
}
// ---- Defringe ------------------------------------------------------------------------------------

/// Vertical bars of dark and bright grey, each bright edge with a purple fringe on its dark side (3 px wide, as a lens
/// leaves it), so the window's edges cross fringes whose edge contrast comes from pixels beyond the window.
fn fringed_bars() -> Rgb32f {
    Rgb32f::from_fn(480, 320, |x, y| {
        let phase = (x + y / 40) % 40;
        match phase {
            0..=19 => [0.04, 0.04, 0.04],
            20..=22 => [0.30, 0.08, 0.42],
            _ => [0.7, 0.7, 0.7],
        }
    })
}

// Given Defringe, a window is the whole render's pixels to its very edge: the stage reads the dilated contrast around a
// pixel (a min/max filter of its radius), so the window must hold that much more than it shows
#[test]
fn a_defringe_window_matches_the_whole_render() {
    let mut s = DevelopSettings::default();
    s.optics.defringe_purple_amount = 12.0;
    s.optics.defringe_green_amount = 4.0;
    assert_windows_match(vec![Case { name: "defringe", src: fringed_bars(), info: SourceInfo::default(), s, out: (W, H) }], 1, 0.02);
}

// Given the joint colour NR on a preview so much smaller than the original that its blur fades out (the filter changes no
// pixel), the window neither reserves the filter's reach nor measures the whole frame's noise: the three places that ask
// whether the filter runs ask one function. A preview at a normal scale still does both.
#[test]
fn a_preview_the_colour_nr_fades_out_of_measures_no_noise_and_reserves_no_reach() {
    use crate::{StageCache, render_cached};
    use std::sync::Arc;
    let (w, h) = (768usize, 128usize);
    let src = Arc::new(crate::tests::colour_noise_scene(w, h, w * 2 / 3));
    let s = v8_colour_nr();
    let req = RenderRequest { window: Some(PixelWindow { x: 300, y: 32, w: 96, h: 64 }), ..RenderRequest::fit(w, h) };
    let runs = || crate::COLOUR_NOISE_RUNS.with(std::cell::Cell::get);
    for (native_long, runs_the_filter) in [(None, true), (Some(100_000), false)] {
        let info = SourceInfo { native_long, ..Default::default() };
        let p = crate::plan(&src, &info, &s, &req);
        assert_eq!(
            crate::joint_nr_reach(&s, p.detail_scale) > 0.0,
            runs_the_filter,
            "reach, native long edge {native_long:?} (scale {})",
            p.detail_scale
        );
        let before = runs();
        let _ = render_cached(&src, &info, &s, &req, &StageCache::default());
        assert_eq!(runs() - before, usize::from(runs_the_filter), "noise measurements, native long edge {native_long:?}");
    }
}

// ---- The window a render works on is one composition (RINGS, render_window) ----------------------------

/// A window in the middle of a 4000 x 3000 frame, with 1800 px to every side of it for a stage's ring to grow into.
const RING_WIN: PixelWindow = PixelWindow { x: 1800, y: 1300, w: 400, h: 400 };

/// The window `render_window` gives `RING_WIN` for `s` of `info` at 4000 x 3000.
fn ring_window(info: &SourceInfo, s: &DevelopSettings, overlay: crate::Overlay, win: PixelWindow) -> Option<PixelWindow> {
    let frame = crate::geometry::Frame::new(4000, 3000, s, true);
    let ppl = frame.px_per_long(4000);
    let reads = crate::WindowReads { s, info, frame: &frame, full: (4000, 3000), px_per_long: ppl, detail_scale: 1.0, overlay };
    crate::render_window(&reads, win)
}

/// Every row of `RINGS` is folded: in some edit that arms its stage, the window grows by at least that stage's reach on every
/// side, and a stage that reads no ring (the retouch of people's parts is per pixel) is the one row that never grows.
/// Adding a row to the table without an edit here that arms it fails this test, and so does a table that is not folded.
#[test]
fn every_ring_of_the_table_grows_the_window_by_its_reach() {
    use crate::{Overlay, RINGS, WindowReads};
    let mut edits: Vec<(&str, SourceInfo, DevelopSettings, Overlay)> = Vec::new();
    for c in crate::tests_dead_controls::contexts() {
        edits.push((c.name, c.info, c.s, Overlay::None));
    }
    // (the controls that need another one moved first: the colourist wheels, the Tone Equalizer's bands, Glow, Defringe)
    let mut armed = v8_colour_nr();
    for (id, v) in [("toneEq.ev2", 0.8), ("toneEq.ev4", -0.8), ("glow.amount", 60.0), ("optics.defringePurple", 4.0)] {
        assert!(controls::set(&mut armed, id, v), "{id}");
    }
    armed.optics.defringe_purple_amount = 8.0;
    edits.push(("colour NR, tone equalizer, glow, defringe", SourceInfo::default(), armed, Overlay::None));
    edits.push(("the spots overlay", SourceInfo::default(), DevelopSettings::default(), Overlay::Spots(70)));
    let mut grew = vec![false; RINGS.len()];
    for (name, info, s, overlay) in &edits {
        let frame = crate::geometry::Frame::new(4000, 3000, s, true);
        let reads =
            WindowReads { s, info, frame: &frame, full: (4000, 3000), px_per_long: frame.px_per_long(4000), detail_scale: 1.0, overlay: *overlay };
        for (i, ring) in RINGS.iter().enumerate() {
            let reach = (ring.reach)(&reads);
            if reach < 1.0 {
                continue;
            }
            // (the stage alone in the edit's settings may be one of several: the window grows by at least this one's reach)
            let w = crate::render_window(&reads, RING_WIN).expect("no spots: the window is always held");
            let margin = reach.min(1800.0) as usize;
            assert!(
                w.x + margin <= RING_WIN.x && w.y + margin <= RING_WIN.y && w.x + w.w >= RING_WIN.x + RING_WIN.w + margin,
                "`{}` in `{name}` reads {reach} px around a pixel, the window {RING_WIN:?} became {w:?}",
                ring.stage
            );
            grew[i] = true;
        }
    }
    for (ring, grew) in RINGS.iter().zip(&grew) {
        let per_pixel = ring.stage == "retouch";
        assert!(
            *grew != per_pixel,
            "`{}`: {}",
            ring.stage,
            if per_pixel { "reads no ring (per pixel) and should not grow the window" } else { "no edit here arms this row: add one" }
        );
    }
}

// Given a generated patch that lies clear of the window but inside the ring Defringe reads, the window holds the whole patch:
// Defringe reads the pixels the patch is drawn on, so a patch cut at the ring's edge gives the ring other pixels than the whole
// render does (the rings were grown after the patches were held, which cut such a patch at the ring's edge).
#[test]
fn a_patch_in_the_ring_defringe_reads_is_held_whole() {
    let store = crate::genpatch::GenStore(std::sync::Arc::new(Patches(vec![("00000000000000aa", round_patch(0.5, 0.5, 80, [0.55, 0.2, 0.2]))])));
    let mut s = DevelopSettings::default();
    s.optics.defringe_purple_amount = 8.0;
    // a spot too small to reach the window by itself: its patch is what matters
    let mut spot =
        lcc_develop::Spot { mode: lcc_develop::SpotMode::Generate, points: vec![lcc_geom::Point::new(0.5, 0.5)], size: 0.004, ..Default::default() };
    spot.generated =
        Some(lcc_develop::GenFill { id: "00000000000000aa".into(), variants: 1, stroke: spot.stroke_key(), scale: 1.0, ..Default::default() });
    s.spots.push(spot);
    let info = SourceInfo { generated: Some(store), ..Default::default() };
    let frame = crate::geometry::Frame::new(4000, 3000, &s, true);
    let boxes = crate::genpatch::patch_boxes(&s, info.generated.as_ref(), &frame, 4000, 3000);
    assert_eq!(boxes.len(), 1, "the patch is shown");
    let patch = boxes[0];
    let ring = crate::optics::defringe_reach(&s, frame.px_per_long(4000) / crate::optics::DEFRINGE_REF_LONG);
    assert!(ring >= 1.0, "Defringe reads a ring ({ring} px)");
    // a window whose right edge is the patch's left edge (or just before it), so the ring and not the window touches the patch
    let x1 = patch.x0.floor();
    let win = PixelWindow { x: x1 as usize - 200, y: (patch.y0 + patch.height() / 2.0) as usize - 100, w: 200, h: 200 };
    let ring_only = ring_window(&info, &s, crate::Overlay::None, win).expect("held");
    assert!(
        (ring_only.x + ring_only.w) as f64 >= patch.x1 && ring_only.x as f64 <= patch.x0.floor(),
        "the whole patch {patch:?} is held, not the part the ring reaches: {ring_only:?}"
    );
    // (without Defringe the same window does not touch the patch: nothing to hold)
    s.optics.defringe_purple_amount = 0.0;
    assert_eq!(ring_window(&info, &s, crate::Overlay::None, win), Some(win));
}

// Given a spot whose source lies further than one render can hold, the window cannot be held: the pipeline renders the whole
// frame, cut back to the request, never a window that cuts the spot at its edge, and the render is the window of the whole one.
#[test]
fn a_window_that_cannot_be_held_is_rendered_as_the_whole_frame() {
    // a frame wider than the span a window may hold (8192, 4096 on wasm32): the spot reads from 9000 px to its right
    let (w, h) = (10_000usize, 64usize);
    let src = Rgb32f::from_fn(w, h, |x, y| [0.2 + 0.5 * (x % 17) as f32 / 17.0, 0.3 + 0.2 * (y % 5) as f32 / 5.0, 0.4]);
    let mut s = DevelopSettings::default();
    let mut spot = clone_spot((0.01, 0.5));
    spot.size = 0.002;
    spot.source_offset = Some(lcc_geom::Point::new(0.9, 0.0));
    s.spots.push(spot);
    let win = PixelWindow { x: 0, y: 0, w: 300, h: 64 };
    let req = RenderRequest { window: Some(win), ..RenderRequest::exact(w, h) };
    let plan = crate::plan(&src, &SourceInfo::default(), &s, &req);
    assert_eq!((plan.w, plan.h), (w, h), "the whole frame is what is rendered");
    assert_eq!(plan.keep, Some(win), "and the request is cut out of it");
    let whole = render(&src, &SourceInfo::default(), &s, &RenderRequest::exact(w, h)).image;
    let part = render(&src, &SourceInfo::default(), &s, &req).image;
    assert_eq!((part.width, part.height), (win.w, win.h));
    let (max, mean) = compare_inset(&whole, &part, win, 0);
    assert!(max == 0 && mean == 0.0, "the window is the whole render's pixels: max {max}, mean {mean}");
}

// Given several Clone / Heal spots without a source, the plan gives each the source a pick of that spot alone gives (the
// pick is made on one picture of the frame, shared by the spots of a plan, not on one made per spot)
#[test]
fn every_sourceless_spot_of_a_plan_gets_the_source_its_own_pick_gives() {
    let src = scene();
    let info = SourceInfo::default();
    let mut s = DevelopSettings::default();
    for (i, at) in [(0.2, 0.3), (0.55, 0.5), (0.8, 0.7)].into_iter().enumerate() {
        let mut sp = clone_spot(at);
        sp.source_offset = None;
        sp.mode = if i == 1 { lcc_develop::SpotMode::Heal } else { lcc_develop::SpotMode::Clone };
        s.spots.push(sp);
    }
    let plan = crate::plan(&src, &info, &s, &RenderRequest::fit(W, H));
    let mut picks = Vec::new();
    for (given, asked) in plan.settings.spots.iter().zip(&s.spots) {
        let alone = crate::spots::pick_source(&src, &info, &s, asked, None);
        assert!(alone.is_some(), "the fixture's spot has a source to pick");
        assert_eq!(given.source_offset, alone, "{:?}", asked.points);
        picks.push(alone);
    }
    assert!(picks.windows(2).any(|p| p[0] != p[1]), "the spots do not all pick the same offset (the test sees a difference): {picks:?}");
}

// Given a spot whose stored source offset is not a number, the plan gives it a source of its own, as for a spot with none, and the
// picture comes out as that spot's (not a copy of the photo's top-left corner)
#[test]
fn a_spot_whose_stored_source_is_not_a_number_is_given_one() {
    let src = scene();
    let info = SourceInfo::default();
    let spotted = |offset: Option<lcc_geom::Point>| {
        let mut s = DevelopSettings::default();
        let mut sp = clone_spot((0.5, 0.5));
        sp.source_offset = offset;
        s.spots.push(sp);
        s
    };
    let req = RenderRequest::fit(W, H);
    let none = spotted(None);
    let nan = spotted(Some(lcc_geom::Point::new(f64::NAN, 0.1)));
    let given = crate::plan(&src, &info, &nan, &req).settings.spots[0].source_offset.expect("a source was picked");
    assert!(given.x.is_finite() && given.y.is_finite(), "{given:?}");
    assert_eq!(Some(given), crate::plan(&src, &info, &none, &req).settings.spots[0].source_offset, "the pick of a spot with none");
    let a = render(&src, &info, &nan, &req).image;
    let b = render(&src, &info, &none, &req).image;
    assert!(a.data == b.data, "rendered as the spot with none");
}
