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

/// The fill's reach follows the numbers it is made of (the rings, the smoothing, the grain's blur and its farthest source),
/// so a change to one of them cannot leave the window growth behind.
#[test]
fn the_fills_reach_is_what_it_reads() {
    let r = crate::film_dust::reach();
    assert!((96.0 + 4.0 + 4.0 + 16.0..200.0).contains(&r), "{r}");
}
