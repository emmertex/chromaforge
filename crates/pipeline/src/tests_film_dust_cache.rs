//! Film dust through the stage cache: the cached resample must stay the plain one, so turning Film Dust off (or
//! changing it) after a render with it on shows the picture the settings describe, as an uncached render does.

use std::sync::Arc;

use lcc_develop::DevelopSettings;
use lcc_raster::{Plane, Rgb32f};

use crate::{RenderRequest, SourceInfo, StageCache, render, render_cached};

const W: usize = 320;
const H: usize = 240;
/// A speck of dust: dark in the photo and dark in the scanner's infrared pass (as in the engine's film dust test).
const SPECK: (i64, i64) = (80, 60);

fn on_speck(x: usize, y: usize) -> bool {
    (x as i64 - SPECK.0).pow(2) + (y as i64 - SPECK.1).pow(2) <= 4
}

fn scene() -> (Arc<Rgb32f>, SourceInfo) {
    let src = Rgb32f::from_fn(W, H, |x, y| if on_speck(x, y) { [0.02, 0.02, 0.02] } else { [0.4, 0.4, 0.4] });
    let ir = Plane::from_fn(W, H, |x, y| if on_speck(x, y) { 0.05 } else { 1.0 });
    (Arc::new(src), SourceInfo { infrared: Some(Arc::new(ir)), ..SourceInfo::default() })
}

fn settings(remove: f64, expand: f64) -> DevelopSettings {
    let mut s = DevelopSettings::default();
    s.film_dust.remove = remove;
    s.film_dust.expand = expand;
    s
}

/// The speck's centre pixel (red).
fn speck(r: &crate::Rendered) -> u8 {
    r.image.data[SPECK.1 as usize * r.image.width + SPECK.0 as usize][0]
}

fn req() -> RenderRequest {
    RenderRequest::fit(W, H)
}

#[test]
fn film_dust_fills_the_speck_and_the_speck_comes_back_when_it_is_turned_off() {
    let (src, info) = scene();
    let (on, off) = (settings(1.0, 1.0), settings(0.0, 1.0));
    let dark = speck(&render(&src, &info, &off, &req()));
    let filled = speck(&render(&src, &info, &on, &req()));
    assert!(filled > dark + 40, "the infrared speck is filled in: {dark} -> {filled}");

    // one cache, as the loupe has it: on, off, on again, off again, each as the uncached render of the same settings
    let cache = StageCache::default();
    for (name, s, expected) in [("on", &on, filled), ("off", &off, dark), ("on again", &on, filled), ("off again", &off, dark)] {
        let got = speck(&render_cached(&src, &info, s, &req(), &cache));
        assert_eq!(got, expected, "film dust {name}: the cached render shows {got}, the uncached one {expected}");
    }
}

/// A window of a film dust render is the same pixels of the whole one: the grain borrowed for a filled pixel is chosen by
/// its position in the frame, not in the window (an origin that is not a multiple of 8 chose another grain).
#[test]
fn a_window_of_a_film_dust_render_matches_the_whole_render() {
    use crate::PixelWindow;
    // a noisy photo (the borrowed grain is what separates one choice from another), the speck in it as before
    let noise = |x: usize, y: usize| ((x.wrapping_mul(2654435761) ^ y.wrapping_mul(40503)) % 255) as f32 / 255.0;
    let src = Arc::new(Rgb32f::from_fn(W, H, |x, y| {
        let v = 0.4 + 0.08 * (noise(x, y) - 0.5);
        if on_speck(x, y) { [0.02; 3] } else { [v; 3] }
    }));
    let ir = Plane::from_fn(W, H, |x, y| if on_speck(x, y) { 0.05 } else { 1.0 });
    let info = SourceInfo { infrared: Some(Arc::new(ir)), ..SourceInfo::default() };
    let s = settings(1.0, 1.0);
    let whole = render(&src, &info, &s, &req()).image;
    let win = PixelWindow { x: 37, y: 19, w: 110, h: 80 };
    let part = render(&src, &info, &s, &RenderRequest { window: Some(win), ..req() }).image;
    let mut worst = 0u8;
    for y in 30..90usize {
        for x in 55..110usize {
            let (a, b) = (whole.data[y * W + x], part.data[(y - win.y) * part.width + (x - win.x)]);
            for k in 0..3 {
                worst = worst.max(a[k].abs_diff(b[k]));
            }
        }
    }
    assert!(worst <= 1, "around the filled speck the window differs from the whole render by up to {worst}");
}

/// [`scene`] with a dark halo around the speck that the infrared pass does not mark: a larger `expand` grows the marks
/// over it and fills it in, so the settings change the picture (in the plain scene the fill and the background agree).
fn haloed_scene() -> (Arc<Rgb32f>, SourceInfo) {
    let near = |x: usize, y: usize, r2: i64| (x as i64 - SPECK.0).pow(2) + (y as i64 - SPECK.1).pow(2) <= r2;
    let src = Rgb32f::from_fn(W, H, |x, y| {
        if on_speck(x, y) {
            [0.02; 3]
        } else if near(x, y, 36) {
            [0.2; 3]
        } else {
            [0.4; 3]
        }
    });
    let ir = Plane::from_fn(W, H, |x, y| if on_speck(x, y) { 0.05 } else { 1.0 });
    (Arc::new(src), SourceInfo { infrared: Some(Arc::new(ir)), ..SourceInfo::default() })
}

fn dust_runs() -> usize {
    crate::DUST_STAGE_RUNS.with(std::cell::Cell::get)
}

fn with_sensitivity(mut s: DevelopSettings, sensitivity: f64) -> DevelopSettings {
    s.film_dust.sensitivity = sensitivity;
    s
}

/// A second frame with film dust still on re-uses the dusted copy the first one cached (the dust stage runs once), and a
/// frame after the sensitivity or the expand changed does not (it runs again, and shows what the uncached render of those
/// settings shows).
#[test]
fn consecutive_frames_with_film_dust_on_reuse_the_dusted_copy_until_its_settings_change() {
    let (src, info) = haloed_scene();
    let cache = StageCache::default();
    let base = settings(1.0, 1.0);
    let start = dust_runs();
    let first = render_cached(&src, &info, &base, &req(), &cache);
    assert_eq!(dust_runs() - start, 1, "the first frame dusts");
    let second = render_cached(&src, &info, &base, &req(), &cache);
    assert_eq!(dust_runs() - start, 1, "the second frame re-uses the dusted copy");
    assert_eq!(first.image.data, second.image.data);
    // a setting that changes what the dust stage does is a new copy, each time, and the picture is the uncached one
    for (n, s) in [(1, with_sensitivity(settings(1.0, 1.0), 85.0)), (2, settings(1.0, 14.0))] {
        let before = dust_runs();
        let got = render_cached(&src, &info, &s, &req(), &cache);
        assert_eq!(dust_runs() - before, 1, "change {n}: the dust stage runs again for the changed settings");
        // and the frame after that, unchanged, re-uses it again
        render_cached(&src, &info, &s, &req(), &cache);
        assert_eq!(dust_runs() - before, 1, "change {n}: unchanged again, no new run");
        // (the uncached render runs the stage too, so it is made last)
        assert_eq!(got.image.data, render(&src, &info, &s, &req()).image.data, "the cached render is the uncached one");
    }
    // the expand that was changed to is a different picture from the one before it (the test would pass with a stale hit otherwise)
    let (a, b) = (render(&src, &info, &settings(1.0, 1.0), &req()), render(&src, &info, &settings(1.0, 14.0), &req()));
    assert_ne!(a.image.data, b.image.data, "expand changes the picture");
}

/// The same with a Source plug-in filter on: its cached result is keyed apart from the dusted copy, and follows the film
/// dust settings (`plugin_filters::Stack::resolve` encodes them a second time; the two keys must agree).
#[test]
fn a_source_plugin_stack_follows_the_film_dust_settings_through_the_cache() {
    use crate::tests_plugin_filters::{info as host, with};
    use lcc_develop::FilterStage;
    let (src, plain) = haloed_scene();
    let info = SourceInfo { infrared: plain.infrared, ..host() };
    let stacked = |remove: f64, sensitivity: f64, expand: f64| {
        let mut s = with(&[FilterStage::Source], "t.invert");
        s.film_dust.remove = remove;
        s.film_dust.sensitivity = sensitivity;
        s.film_dust.expand = expand;
        s
    };
    let cache = StageCache::default();
    let (on, off) = (stacked(1.0, 50.0, 1.0), stacked(0.0, 50.0, 1.0));
    let (dark, filled) = (speck(&render(&src, &info, &off, &req())), speck(&render(&src, &info, &on, &req())));
    assert_ne!(dark, filled, "the dust shows through the filter");
    let (small, large) = (render(&src, &info, &stacked(1.0, 50.0, 1.0), &req()), render(&src, &info, &stacked(1.0, 50.0, 14.0), &req()));
    assert_ne!(small.image.data, large.image.data, "expand changes the picture under the filter, so a stale hit would show");
    for (name, s) in [
        ("on", &on),
        ("off", &off),
        ("on again", &on),
        ("off again", &off),
        ("on, other sensitivity", &stacked(1.0, 90.0, 1.0)),
        ("on, other expand", &stacked(1.0, 50.0, 14.0)),
    ] {
        let (got, want) = (render_cached(&src, &info, s, &req(), &cache), render(&src, &info, s, &req()));
        assert_eq!(got.image.data, want.image.data, "film dust {name} under a Source filter: the cached render is the uncached one");
    }
}

/// A window of a film dust render is the whole render's pixels also where a wide mark is cut by the window's edge: the
/// window is grown by the fill's reach (`film_dust::reach`), so the fill sees the pixels it sees in the whole frame (a mark
/// 48 px wide centred on the window's left edge was filled from the right-hand side alone).
#[test]
fn a_mark_cut_by_the_windows_edge_is_filled_as_in_the_whole_render() {
    use crate::PixelWindow;
    let (cx, cy, r2) = (150i64, 120i64, 24 * 24);
    let patch = |x: usize, y: usize| (x as i64 - cx).pow(2) + (y as i64 - cy).pow(2) <= r2;
    // a left-to-right gradient with grain: what the fill borrows from the left differs from what it borrows from the right
    let noise = |x: usize, y: usize| ((x.wrapping_mul(2654435761) ^ y.wrapping_mul(40503)) % 255) as f32 / 255.0;
    let src = Arc::new(Rgb32f::from_fn(W, H, |x, y| {
        let v = 0.15 + 0.5 * x as f32 / W as f32 + 0.04 * (noise(x, y) - 0.5);
        if patch(x, y) { [0.02; 3] } else { [v; 3] }
    }));
    let ir = Plane::from_fn(W, H, |x, y| if patch(x, y) { 0.05 } else { 1.0 });
    let info = SourceInfo { infrared: Some(Arc::new(ir)), ..SourceInfo::default() };
    let s = settings(1.0, 1.0);
    let whole = render(&src, &info, &s, &req()).image;
    let win = PixelWindow { x: 150, y: 60, w: 130, h: 120 };
    let part = render(&src, &info, &s, &RenderRequest { window: Some(win), ..req() }).image;
    assert_eq!((part.width, part.height), (win.w, win.h));
    let mut worst = 0u8;
    for y in 0..win.h {
        for x in 0..win.w {
            let (a, b) = (whole.data[(y + win.y) * W + x + win.x], part.data[y * part.width + x]);
            for k in 0..3 {
                worst = worst.max(a[k].abs_diff(b[k]));
            }
        }
    }
    assert!(worst <= 1, "a mark cut by the window's left edge differs from the whole render by up to {worst}");
    // and the window is grown only when there is dust to fill (no infrared pass, or film dust off: the window is its size)
    let grown = |i: &SourceInfo, s: &DevelopSettings| crate::plan(&src, i, s, &RenderRequest { window: Some(win), ..req() }).w;
    assert!(grown(&info, &s) > win.w, "the window is grown for the fill");
    assert_eq!(grown(&info, &settings(0.0, 1.0)), win.w, "film dust off");
    assert_eq!(grown(&SourceInfo::default(), &s), win.w, "no infrared pass");
}

/// The fill of a window of the frame equals the whole frame's where the window was cut `reach` pixels wider than the part
/// kept: the contract `film_dust::reach` is for (`grow_window` makes that cut in the pipeline), tested on the fill itself so
/// a band of dust as wide as the rings are long can be had (the infrared pass of a real scan does not mark a band that
/// wide, but a zoomed-in render of a mark a tenth as wide is one). Marks are `band` pixels wide and span the whole height;
/// the source is a gradient with strong grain, and the fill borrows that grain by position. `keep` is the part the window
/// shows, from its left edge `from` to `from + 240`.
fn window_fill_matches_the_whole(reach: usize, half: i64, from: usize) -> bool {
    let (w, h) = (640usize, 24usize);
    let cx = 320i64;
    let marked = |x: usize| (x as i64 - cx).abs() <= half;
    let noise = |x: usize, y: usize| ((x.wrapping_mul(2654435761) ^ y.wrapping_mul(40503)) % 255) as f32 / 255.0;
    let src = Rgb32f::from_fn(w, h, |x, y| {
        let v = 0.15 + 0.5 * x as f32 / w as f32 + 0.3 * (noise(x, y) - 0.5);
        if marked(x) { [0.02; 3] } else { [v; 3] }
    });
    let mask = Plane::from_fn(w, h, |x, _| if marked(x) { 1.0 } else { 0.0 });
    let mut whole = src.clone();
    assert!(crate::film_dust::inpaint_at(&mut whole, &mask, (0, 0)));
    // the part kept, cut `reach` wider on both sides
    let (x0, x1) = (from.saturating_sub(reach), (from + 240 + reach).min(w));
    let mut part = Rgb32f::from_fn(x1 - x0, h, |x, y| src.data[y * w + x0 + x]);
    let part_mask = Plane::from_fn(x1 - x0, h, |x, y| mask.data[y * w + x0 + x]);
    assert!(crate::film_dust::inpaint_at(&mut part, &part_mask, (x0, 0)));
    (from..(from + 240).min(w)).all(|x| {
        (0..h).all(|y| {
            let (a, b) = (whole.data[y * w + x], part.data[y * (x1 - x0) + x - x0]);
            (0..3).all(|k| (a[k] - b[k]).abs() <= 1e-5)
        })
    })
}

/// A band of dust 193 pixels wide (the fill's rings run their whole length across it), cut by the window's edge a pixel
/// short of its middle, on a grainy gradient: the window's first pixel is filled from known pixels as far as the rings go on its
/// outer side, so the window holds exactly what `film_dust::reach` says, and no less: a shorter reach (30, 60, one short of
/// the rings' length) gives other pixels.
#[test]
fn a_window_cut_through_a_wide_band_is_filled_as_the_whole_frame_only_with_the_full_reach() {
    let reach = crate::film_dust::fill_read_distance();
    let rings = crate::film_dust::MAX_RINGS;
    // the band is 96 px each side of the middle: its first known pixel on the left is 96 px from the window's first pixel,
    // which is the farthest the rings go
    let (half, from) = (96, 319);
    assert!(window_fill_matches_the_whole(reach, half, from), "the window cut by the reach is the whole frame's pixels");
    for shorter in [30, 60, rings - 1] {
        assert!(!window_fill_matches_the_whole(shorter, half, from), "a window cut {shorter} px wider than its part is not enough");
    }
    // (and the same for the other windows through the band's left half: none of them needs more than the reach)
    for from in [225, 260, 300, 318, 320] {
        assert!(window_fill_matches_the_whole(reach, half, from), "window from {from}");
    }
}

/// What the stage reads and what the window holds are one rule: the reach is the fill's own read distance while film dust
/// is active (on, with an infrared pass) and nothing otherwise, and the stage, the window growth and the cache key all ask
/// `film_dust::active`. (The distance itself is pinned by the two window tests above, which fail when it is made shorter.)
#[test]
fn the_reach_is_the_fills_read_distance_when_active_and_nothing_otherwise() {
    let (_, info) = scene();
    let (on, off) = (settings(1.0, 1.0), settings(0.0, 1.0));
    assert!(crate::film_dust::active(&info, &on));
    assert_eq!(crate::film_dust::reach(&on, &info), crate::film_dust::fill_read_distance() as f64);
    assert!(!crate::film_dust::active(&info, &off));
    assert_eq!(crate::film_dust::reach(&off, &info), 0.0, "film dust off");
    let no_pass = SourceInfo::default();
    assert!(!crate::film_dust::active(&no_pass, &on));
    assert_eq!(crate::film_dust::reach(&on, &no_pass), 0.0, "no infrared pass");
    // the CPU-only test follows the same predicate, and also asks for the overlays that show the pass
    assert!(crate::film_dust::needs_cpu(&info, &on, crate::Overlay::None));
    assert!(!crate::film_dust::needs_cpu(&info, &off, crate::Overlay::None));
    assert!(crate::film_dust::needs_cpu(&info, &off, crate::Overlay::Infrared));
    assert!(!crate::film_dust::needs_cpu(&no_pass, &on, crate::Overlay::Infrared));
}

/// Film Dust Expand at its maximum grows each mark (in pass pixels: 40 per 2400 px of the long edge) before it is filled; a
/// window cut through the grown mark is still the whole render's pixels.
#[test]
fn a_mark_grown_by_the_largest_expand_cut_by_the_windows_edge_is_filled_as_in_the_whole_render() {
    use crate::PixelWindow;
    let (cx, cy, r2) = (150i64, 120i64, 12 * 12);
    let patch = |x: usize, y: usize| (x as i64 - cx).pow(2) + (y as i64 - cy).pow(2) <= r2;
    let noise = |x: usize, y: usize| ((x.wrapping_mul(2654435761) ^ y.wrapping_mul(40503)) % 255) as f32 / 255.0;
    let src = Arc::new(Rgb32f::from_fn(W, H, |x, y| {
        let v = 0.15 + 0.5 * x as f32 / W as f32 + 0.3 * (noise(x, y) - 0.5);
        if patch(x, y) { [0.02; 3] } else { [v; 3] }
    }));
    let ir = Plane::from_fn(W, H, |x, y| if patch(x, y) { 0.05 } else { 1.0 });
    let info = SourceInfo { infrared: Some(Arc::new(ir)), ..SourceInfo::default() };
    let s = settings(1.0, 40.0);
    let whole = render(&src, &info, &s, &req()).image;
    // the mark is bigger than the speck's radius 12 (it was grown), and the window's edge goes through its middle
    let plain = render(&src, &info, &settings(1.0, 1.0), &req()).image;
    assert_ne!(whole.data, plain.data, "the largest expand fills more than the smallest");
    let win = PixelWindow { x: 150, y: 60, w: 130, h: 120 };
    let part = render(&src, &info, &s, &RenderRequest { window: Some(win), ..req() }).image;
    let mut worst = 0u8;
    for y in 0..win.h {
        for x in 0..win.w {
            let (a, b) = (whole.data[(y + win.y) * W + x + win.x], part.data[y * part.width + x]);
            for k in 0..3 {
                worst = worst.max(a[k].abs_diff(b[k]));
            }
        }
    }
    assert!(worst <= 1, "the window differs from the whole render by up to {worst}");
}

/// Two places a speck can be, and a pass that marks one of them.
const SPECKS: [(usize, usize); 2] = [(80, 60), (200, 150)];

fn near(at: (usize, usize), x: usize, y: usize) -> bool {
    (x as i64 - at.0 as i64).pow(2) + (y as i64 - at.1 as i64).pow(2) <= 4
}

fn pass_marking(at: (usize, usize)) -> Arc<Plane> {
    Arc::new(Plane::from_fn(W, H, |x, y| if near(at, x, y) { 0.05 } else { 1.0 }))
}

/// One photo after another, each pass freed before the next is made (so the next is likely to get the freed
/// address), over one source: every pass gets its own map, never an earlier one's.
#[test]
fn a_new_pass_is_never_given_the_map_of_a_freed_one() {
    let src = Rgb32f::from_fn(W, H, |_, _| [0.4; 3]);
    let fd = settings(1.0, 1.0).film_dust;
    for i in 0..32 {
        let at = SPECKS[i % 2];
        let other = SPECKS[(i + 1) % 2];
        let ir = pass_marking(at);
        let map = crate::film_dust::cached_map(&ir, &src, &fd).expect("a map");
        assert!(map.get(at.0, at.1) > 0.0, "photo {i}: its own speck is marked");
        assert_eq!(map.get(other.0, other.1), 0.0, "photo {i}: the earlier photo's speck is not");
    }
}

/// The same through the stage cache of one view: a pass that replaces another (over the same source) is a new
/// dusted copy, not the freed one's.
#[test]
fn a_new_pass_is_never_given_the_dusted_copy_of_a_freed_one() {
    let src = Arc::new(Rgb32f::from_fn(W, H, |x, y| if near(SPECKS[0], x, y) || near(SPECKS[1], x, y) { [0.02; 3] } else { [0.4; 3] }));
    let cache = StageCache::default();
    let s = settings(1.0, 1.0);
    for i in 0..32 {
        let (at, other) = (SPECKS[i % 2], SPECKS[(i + 1) % 2]);
        let info = SourceInfo { infrared: Some(pass_marking(at)), ..SourceInfo::default() };
        let got = render_cached(&src, &info, &s, &req(), &cache).image;
        let (filled, left) = (got.data[at.1 * W + at.0][0], got.data[other.1 * W + other.0][0]);
        assert!(filled > left + 40, "photo {i}: its own speck is filled ({filled}) and the other left ({left})");
    }
}

/// A pass's number is the same for its clones and another for every other pass, including one made where a
/// freed one was.
#[test]
fn a_passes_number_is_its_own() {
    let a = pass_marking(SPECKS[0]);
    let first = crate::film_dust::pass_id(&a);
    assert_eq!(crate::film_dust::pass_id(&a.clone()), first);
    let mut seen = std::collections::HashSet::from([first]);
    for i in 0..64 {
        assert!(seen.insert(crate::film_dust::pass_id(&pass_marking(SPECKS[i % 2]))), "pass {i} has an earlier pass's number");
    }
    assert_eq!(crate::film_dust::pass_id(&a), first, "still its own after others came and went");
}

/// One pass over two sources of one size (as a decode and its denoised copy are): the red channel is part of what
/// the map is made from, so each source has its own.
#[test]
fn another_source_under_the_same_pass_has_its_own_map() {
    let fd = settings(1.0, 1.0).film_dust;
    // lines that leak into the pass, taken out only when red shows them too
    let line = |x: usize, y: usize| x % 50 < 2 && (40..200).contains(&y);
    let bright = |x: usize, y: usize| (x / 25 + y / 25).is_multiple_of(2) && (200..230).contains(&y);
    let noise = |x: usize, y: usize| (((x * 7919 + y * 104_729) % 97) as f32 / 97.0 - 0.5) * 0.02;
    let ir = Arc::new(Plane::from_fn(W, H, |x, y| {
        let k = if line(x, y) {
            1.0 - 0.075
        } else if bright(x, y) {
            1.075
        } else {
            1.0
        };
        (0.6 + noise(x, y)) * k
    }));
    let leaking = Rgb32f::from_fn(W, H, |x, y| {
        let k = if line(x, y) {
            0.4
        } else if bright(x, y) {
            1.6
        } else {
            1.0
        };
        [(0.4 + noise(y, x)) * k; 3]
    });
    let flat = Rgb32f::from_fn(W, H, |_, _| [0.4; 3]);
    let want = |src: &Rgb32f| crate::film_dust::infrared_map(&ir, crate::film_dust::red_of(src, &ir).as_ref(), 50.0, 0).expect("a map");
    assert_ne!(want(&leaking), want(&flat), "the two sources give different maps");
    for src in [&leaking, &flat, &leaking] {
        let mut s = fd;
        s.expand = 0.0;
        assert_eq!(*crate::film_dust::cached_map(&ir, src, &s).expect("a map"), want(src));
    }
}
