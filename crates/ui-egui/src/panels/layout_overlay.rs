//! View ▸ Loupe Overlay ▸ Layout Image, as in Lightroom Classic: a graphic with transparency (a
//! magazine cover's masthead and cover lines, a web banner's safe areas, a print layout's
//! margins) drawn over the photo in the loupe, so a shot can be judged against the page it is made
//! for. The graphic is fitted inside the photo and centred, and follows zoom and pan with it.
//! `opacity` fades it; `matte` darkens the photo outside its box, where the page would crop it.
//!
//! The file is read and decoded off the UI thread, once per path and Choose Layout Image… (an
//! offline drive never holds up a frame); until it arrives nothing is drawn, and a file that can't
//! be read says so at the canvas' bottom left (so does one the monitor's profile can't be applied
//! to: it isn't shown in wrong colours). Graphics larger than [`MAX_SIDE`] are scaled down once,
//! premultiplied so transparent edges stay clean; one over [`BUDGET_PIXELS`] is first averaged down
//! by a whole factor ([`reduction`]), so no copy of it in floating point is much larger than that (the
//! factor is the one the budget needs, even where that leaves the graphic a little under [`MAX_SIDE`]).
//!
//! One graphic is decoded at a time, and one that was replaced while it waited is not decoded at all. The
//! worker has no activity-stack row: [`draw`] only has the app by `&`, and starting a row takes
//! `&mut` (a follow-up for `detail.rs`'s caller). A decoder that panics is caught and shown as the
//! error, never as a read that doesn't end.

use std::sync::{Arc, Mutex, PoisonError};

use egui::{Color32, Rect, pos2, vec2};
use lcc_raster::Rgba8;

use crate::LccApp;
use crate::theme::Tokens;
use crate::widgets::register;

/// The longest side a layout image keeps (a screen never shows more of it): the most any display shows, and the
/// ceiling over the GPU's own texture limit, which is read as well and wins when it is smaller.
pub const MAX_SIDE: usize = 4096;

/// The most pixels the graphic is held as in floating point (premultiplied, 16 bytes a pixel: about 256 MB) while it is
/// scaled down.
pub const BUDGET_PIXELS: usize = 16 << 20;

/// The decoded graphic once the worker is done, or why it couldn't be read.
type Loaded = Arc<Mutex<Option<Result<Rgba8, String>>>>;

/// What the loupe keeps between frames (in egui's temporary memory).
#[derive(Clone)]
struct Cache {
    /// The (path, revision) the file was read for.
    file: (String, u32),
    loaded: Loaded,
    /// The texture made from the graphic for a display profile, or why it can't be shown (kept as well, so a
    /// failure is not worked out again every frame).
    shown: Option<(Option<u64>, Result<egui::TextureHandle, String>)>,
}

/// The rectangle a `size` (pixels) graphic takes fitted inside `photo` and centred on it.
pub fn fit(photo: Rect, size: [usize; 2]) -> Rect {
    let (w, h) = (size[0].max(1) as f32, size[1].max(1) as f32);
    let scale = (photo.width() / w).min(photo.height() / h).max(0.0);
    Rect::from_center_size(photo.center(), vec2(w * scale, h * scale))
}

/// The parts of `photo` outside `inner` (the matte): up to four strips.
pub fn outside(photo: Rect, inner: Rect) -> Vec<Rect> {
    let inner = inner.intersect(photo);
    // a box that misses the photo darkens all of it (not four strips of an inside-out rectangle)
    if !inner.is_positive() {
        return if photo.is_positive() { vec![photo] } else { Vec::new() };
    }
    let strips = [
        Rect::from_min_max(photo.min, pos2(inner.left(), photo.bottom())),
        Rect::from_min_max(pos2(inner.right(), photo.top()), photo.max),
        Rect::from_min_max(pos2(inner.left(), photo.top()), pos2(inner.right(), inner.top())),
        Rect::from_min_max(pos2(inner.left(), inner.bottom()), pos2(inner.right(), photo.bottom())),
    ];
    strips.into_iter().filter(|r| r.width() > 0.0 && r.height() > 0.0).collect()
}

/// `img` with its longest side at most `max` pixels (scaled premultiplied, so transparent edges
/// keep their colour); an empty graphic is an error.
pub fn fit_within(img: Rgba8, max: usize) -> Result<Rgba8, String> {
    fit_within_budget(img, max, BUDGET_PIXELS)
}

/// The whole factor a `w` x `h` graphic is averaged down by to hold about `budget` pixels or fewer in floating point:
/// 1 when it is within the budget already, else the least whole factor that brings its area to the budget (whatever the
/// size limit, which is applied afterwards: a 8000 x 8000 graphic is 64 M pixels, a gigabyte of floats, even though
/// its longest side is under twice the limit).
pub fn reduction(w: usize, h: usize, budget: usize) -> usize {
    let pixels = w.saturating_mul(h);
    if pixels <= budget {
        return 1;
    }
    ((pixels as f64 / budget.max(1) as f64).sqrt().ceil() as usize).max(1)
}

/// [`fit_within`] holding at most about `budget` pixels in floating point ([`reduction`]). A graphic the factor brings
/// under `max` is that size; one still over it is scaled to it.
fn fit_within_budget(img: Rgba8, max: usize, budget: usize) -> Result<Rgba8, String> {
    let (w, h) = (img.width, img.height);
    if w == 0 || h == 0 {
        return Err("the layout image is empty".into());
    }
    let max = max.max(1);
    if w.max(h) <= max {
        return Ok(img);
    }
    let s = max as f32 / w.max(h) as f32;
    let (nw, nh) = (((w as f32 * s).round() as usize).clamp(1, max), ((h as f32 * s).round() as usize).clamp(1, max));
    // (allocations are fallible: a machine that can't give the memory is an error shown, not an abort)
    let pre = premultiplied(&img, reduction(w, h, budget)).map_err(|e| e.to_string())?;
    let scaled = if pre.width.max(pre.height) <= max {
        pre
    } else {
        lcc_raster::resample::try_resize(&pre, nw, nh, lcc_raster::resample::Filter::Mitchell).map_err(|e| e.to_string())?
    };
    let mut out = Rgba8::try_new(scaled.width, scaled.height).map_err(|e| e.to_string())?;
    for (o, px) in out.data.iter_mut().zip(&scaled.data) {
        let [r, g, b, a] = *px;
        let a = a.clamp(0.0, 1.0);
        let c = |v: f32| if a <= 1e-4 { 0 } else { (v / a).round().clamp(0.0, 255.0) as u8 };
        *o = [c(r), c(g), c(b), (a * 255.0).round() as u8];
    }
    Ok(out)
}

/// `img` premultiplied, in floating point, each `by` x `by` block of it averaged into one pixel (a block cut
/// short at the right and bottom edges averages the pixels it has). `by` of 1 is the image itself. An image
/// that can't be had in memory is an error.
fn premultiplied(img: &Rgba8, by: usize) -> Result<lcc_raster::Image<[f32; 4]>, lcc_raster::AllocError> {
    let by = by.max(1);
    let (w, h) = (img.width, img.height);
    let mut out = lcc_raster::Image::<[f32; 4]>::try_new(w.div_ceil(by), h.div_ceil(by))?;
    for y in 0..out.height {
        for x in 0..out.width {
            let (x0, y0) = (x * by, y * by);
            let (x1, y1) = ((x0 + by).min(w), (y0 + by).min(h));
            let mut sum = [0.0f32; 4];
            for yy in y0..y1 {
                for xx in x0..x1 {
                    let p = img.get(xx, yy);
                    let a = p[3] as f32 / 255.0;
                    for (s, v) in sum.iter_mut().zip([p[0] as f32 * a, p[1] as f32 * a, p[2] as f32 * a, a]) {
                        *s += v;
                    }
                }
            }
            let n = ((x1 - x0) * (y1 - y0)).max(1) as f32;
            if let Some(o) = out.data.get_mut(y * out.width + x) {
                *o = sum.map(|v| v / n);
            }
        }
    }
    Ok(out)
}

/// Newest [`start`] (each gets a number): a decode that finds a newer one waiting behind it is not worth doing.
static LATEST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Held while a graphic is decoded: one decode at a time, however often the file is chosen again.
static DECODING: Mutex<()> = Mutex::new(());

/// Runs `job`, a decoder that panics (a hostile file) being the error the note shows, not a read that never ends.
fn guarded(job: impl FnOnce() -> Result<Rgba8, String> + std::panic::UnwindSafe) -> Result<Rgba8, String> {
    std::panic::catch_unwind(job).unwrap_or_else(|_| Err("the file could not be decoded".to_string()))
}

/// The decode of ticket number `ticket` (the number [`start`] took): one decode runs at a time, and a ticket that a
/// newer one has overtaken by the time it is its turn is not decoded.
fn decode_turn(ticket: u64, decode: impl FnOnce() -> Result<Rgba8, String> + std::panic::UnwindSafe) -> Result<Rgba8, String> {
    decode_turn_in(&DECODING, &LATEST, ticket, decode)
}

/// [`decode_turn`] on the given lock and newest-ticket counter (the tests' own, not the process-wide pair).
fn decode_turn_in(
    lock: &Mutex<()>,
    latest: &std::sync::atomic::AtomicU64,
    ticket: u64,
    decode: impl FnOnce() -> Result<Rgba8, String> + std::panic::UnwindSafe,
) -> Result<Rgba8, String> {
    let _turn = lock.lock().unwrap_or_else(PoisonError::into_inner);
    if latest.load(std::sync::atomic::Ordering::SeqCst) != ticket {
        return Err("a newer layout image was chosen".into());
    }
    guarded(decode)
}

/// Reads and decodes `path` on a worker thread (in place on the web, which has no threads and no
/// files to read: the error says so).
fn start(ctx: &egui::Context, path: &str) -> Loaded {
    let loaded: Loaded = Default::default();
    let max = match ctx.input(|i| i.max_texture_side) {
        0 => MAX_SIDE,
        m => m.min(MAX_SIDE),
    };
    let (out, repaint, path) = (loaded.clone(), ctx.clone(), path.to_string());
    let ticket = LATEST.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    let work = move || {
        let r = decode_turn(ticket, || lcc_engine::export::read_graphic(&path).and_then(|img| fit_within(img, max)));
        *out.lock().unwrap_or_else(PoisonError::into_inner) = Some(r);
        repaint.request_repaint();
    };
    #[cfg(not(target_arch = "wasm32"))]
    if let Err(e) = std::thread::Builder::new().name("lc-layout-image".into()).spawn(work) {
        *loaded.lock().unwrap_or_else(PoisonError::into_inner) = Some(Err(format!("can't start reading the layout image: {e}")));
    }
    #[cfg(target_arch = "wasm32")]
    work();
    loaded
}

/// Draws the layout image (when shown) over `photo`, the photo's rectangle on screen; `p` clips it
/// to the canvas.
pub fn draw(app: &LccApp, p: &egui::Painter, photo: Rect) {
    let li = &app.ui.layout_image;
    let path = li.path.trim();
    if !li.show || path.is_empty() || photo.width() < 1.0 || photo.height() < 1.0 {
        return;
    }
    let ctx = p.ctx().clone();
    let id = egui::Id::new("loupe-layout-image");
    let file = (path.to_string(), li.revision);
    let mut cache = match ctx.data(|d| d.get_temp::<Cache>(id)) {
        Some(c) if c.file == file => c,
        _ => Cache { loaded: start(&ctx, path), file, shown: None },
    };
    let display_id = app.renderer.display_id();
    if cache.shown.as_ref().is_none_or(|(d, _)| *d != display_id) {
        let made = match cache.loaded.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
            // still reading: the worker repaints when it is done
            None => None,
            Some(Err(e)) => Some(Err(e.clone())),
            Some(Ok(img)) => {
                let mut img = img.clone();
                // shown through the monitor profile like every other preview; one it can't be put through is not
                // shown in colours that are wrong without a word
                let profiled = match app.renderer.display() {
                    Some(d) => d.profile.from_srgb(&mut img).map_err(|e| format!("the monitor's colour profile can't be applied: {e}")),
                    None => Ok(()),
                };
                Some(profiled.map(|()| {
                    let color = egui::ColorImage::from_rgba_unmultiplied([img.width, img.height], &img.as_bytes());
                    ctx.load_texture("loupe-layout-image", color, egui::TextureOptions::LINEAR)
                }))
            }
        };
        if let Some(made) = made {
            cache.shown = Some((display_id, made));
        }
    }
    if let Some((_, Err(why))) = &cache.shown {
        note(p, why);
    }
    if let Some((_, Ok(tex))) = &cache.shown {
        let r = fit(photo, tex.size());
        let (veil, alpha) = alphas(li.matte, li.opacity);
        if veil > 0 {
            for strip in outside(photo, r) {
                p.rect_filled(strip, 0.0, Color32::from_black_alpha(veil));
            }
        }
        p.image(tex.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::from_white_alpha(alpha));
        register(&ctx, "canvas:layoutImage", r.intersect(p.clip_rect()));
    }
    ctx.data_mut(|d| d.insert_temp(id, cache));
}

/// The alpha (0..=255) of the matte's veil and of the graphic for the settings' `matte` and `opacity` (each 0..=1,
/// held to it). A value that is not a number (a settings file written by hand) counts as the plain overlay: no matte,
/// fully opaque.
fn alphas(matte: f32, opacity: f32) -> (u8, u8) {
    let unit = |v: f32, or: f32| (if v.is_finite() { v.clamp(0.0, 1.0) } else { or } * 255.0).round() as u8;
    (unit(matte, 0.0), unit(opacity, 1.0))
}

/// Why the layout image isn't shown, at the canvas' bottom left.
fn note(p: &egui::Painter, why: &str) {
    let t = Tokens::get(p.ctx());
    let canvas = p.clip_rect();
    let lines = [crate::i18n::tr("The layout image can't be shown"), why];
    let mut y = canvas.bottom() - 14.0;
    let mut widest = 0.0f32;
    for (i, l) in lines.iter().enumerate().rev() {
        let font = if i == 0 { t.semibold(13.0) } else { t.font(12.0) };
        let g = p.layout_no_wrap(l.to_string(), font, Color32::WHITE);
        widest = widest.max(g.size().x);
        y -= g.size().y;
        let at = pos2(canvas.left() + 14.0, y);
        p.galley(at + vec2(1.0, 1.0), g.clone(), Color32::from_black_alpha(200));
        p.galley(at, g, Color32::WHITE);
        y -= 3.0;
    }
    // (the note's own box: its text, with its margin)
    register(
        p.ctx(),
        "canvas:layoutImageError",
        Rect::from_min_max(pos2(canvas.left(), y), pos2(canvas.left() + 14.0 + widest + 14.0, canvas.bottom())),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_graphic_fits_inside_the_photo_centred() {
        let photo = Rect::from_min_size(pos2(100.0, 50.0), vec2(600.0, 400.0));
        // a portrait cover over a landscape photo: as tall as the photo, centred across
        let r = fit(photo, [800, 1000]);
        assert!((r.height() - 400.0).abs() < 1e-3 && (r.width() - 320.0).abs() < 1e-3, "{r:?}");
        assert!((r.center().x - photo.center().x).abs() < 1e-3 && (r.center().y - photo.center().y).abs() < 1e-3);
        // the same shape fills it
        let same = fit(photo, [1200, 800]);
        assert!((same.width() - 600.0).abs() < 1e-3 && (same.height() - 400.0).abs() < 1e-3);
        // a zero-size graphic never divides by zero
        assert!(fit(photo, [0, 0]).width().is_finite());
    }

    #[test]
    fn the_matte_covers_the_photo_outside_the_graphic_only() {
        let photo = Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 400.0));
        let r = fit(photo, [800, 1000]);
        let strips = outside(photo, r);
        assert_eq!(strips.len(), 2, "{strips:?}");
        let area: f32 = strips.iter().map(|s| s.area()).sum();
        assert!((area - (photo.area() - r.area())).abs() < 1e-2);
        assert!(strips.iter().all(|s| s.intersect(r).area() < 1e-3));
        // a graphic of the photo's own shape leaves nothing to darken
        assert!(outside(photo, fit(photo, [3, 2])).is_empty());
    }

    #[test]
    fn large_graphics_are_scaled_down_keeping_shape_and_transparency() {
        // a transparent graphic with an opaque red bar across the middle
        let img = Rgba8::from_fn(5000, 2500, |_, y| if (1000..1500).contains(&y) { [255, 0, 0, 255] } else { [0, 0, 0, 0] });
        let out = fit_within(img, 1000).unwrap();
        assert_eq!((out.width, out.height), (1000, 500));
        assert_eq!(out.get(500, 250), [255, 0, 0, 255]);
        assert_eq!(out.get(500, 20)[3], 0);
        // small graphics are kept as they are, empty ones are refused
        let small = Rgba8::from_fn(10, 4, |x, _| [x as u8, 0, 0, 255]);
        assert_eq!(fit_within(small.clone(), 1000).unwrap().data, small.data);
        assert!(fit_within(Rgba8::new(0, 0), 1000).is_err());
    }

    /// A graphic with no pixels on either side is refused; one pixel row or column is a graphic. At the
    /// size limit it is kept as it is, one pixel over it is scaled, and a limit of nothing counts as one.
    #[test]
    fn the_size_limit_and_empty_graphics_have_their_boundaries() {
        for (w, h) in [(0, 0), (0, 5), (5, 0)] {
            assert!(fit_within(Rgba8::new(w, h), 1000).is_err(), "{w}x{h}");
        }
        let one = fit_within(Rgba8::from_fn(1, 7, |_, _| [9, 9, 9, 255]), 1000).unwrap();
        assert_eq!((one.width, one.height), (1, 7));
        let at = |side: usize| Rgba8::from_fn(side, side / 2, |_, _| [1, 2, 3, 255]);
        let kept = fit_within(at(1000), 1000).unwrap();
        assert_eq!((kept.width, kept.height), (1000, 500), "at the limit: kept as it is");
        let over = fit_within(at(1001), 1000).unwrap();
        assert_eq!(over.width, 1000, "one over: scaled to the limit");
        assert!(over.height >= 499 && over.height <= 501, "{}", over.height);
        let tiny = fit_within(at(10), 0).unwrap();
        assert_eq!(tiny.width.max(tiny.height), 1, "a limit of 0 is 1");
    }

    /// The factor that brings a graphic to the budget: 1 at the budget and below, 2 one pixel over it, and in step with
    /// the area from there, whatever the size limit; at the real budget a 64 M pixel graphic (longest side under twice
    /// the side limit) is held to about the budget, which the old cap by the side limit did not do.
    #[test]
    fn the_reduction_factor_follows_the_budget_alone() {
        assert_eq!(reduction(1000, 1000, 1_000_000), 1, "at the budget");
        assert_eq!(reduction(999, 1000, 1_000_000), 1, "below");
        assert_eq!(reduction(1000, 1001, 1_000_000), 2, "one row over");
        assert_eq!(reduction(2000, 2000, 1_000_000), 2, "four times the area: twice a side");
        assert_eq!(reduction(2001, 2000, 1_000_000), 3, "just over four times the area");
        assert_eq!(reduction(10, 10, 0), 10, "a budget of nothing counts as one pixel");
        assert!(reduction(usize::MAX, usize::MAX, BUDGET_PIXELS) >= 1, "no overflow");
        for (w, h) in [(4097, 4097), (5000, 5000), (8000, 8000), (8192, 8192), (65_536, 1024), (16_384, 4096), (4096, 4097)] {
            let by = reduction(w, h, BUDGET_PIXELS);
            let (rw, rh) = (w.div_ceil(by), h.div_ceil(by));
            // (a block cut short at an edge adds at most a row and a column)
            assert!(rw * rh <= BUDGET_PIXELS + rw + rh, "{w}x{h} by {by}: {rw}x{rh} floats");
            assert!(by == 1 || w * h > BUDGET_PIXELS, "{w}x{h}: only a graphic over the budget is reduced");
        }
        assert_eq!(reduction(4096, 4096, BUDGET_PIXELS), 1, "the largest square the side limit allows needs no reduction");
    }

    /// A graphic over the floating-point budget is averaged down by the whole factor the budget needs and comes out
    /// no larger than the limit, the same shape, with the opaque band kept and the transparent part transparent; a
    /// graphic still over the limit after it is scaled to it, the same as one that went straight through.
    #[test]
    fn a_graphic_over_the_budget_is_reduced_first_and_comes_out_alike() {
        let band = |_x: usize, y: usize| if (400..600).contains(&y) { [255, 0, 255, 255] } else { [0, 0, 0, 0] };
        let img = Rgba8::from_fn(2000, 1000, band);
        let whole = fit_within_budget(img.clone(), 500, usize::MAX).unwrap();
        // budgets whose factor leaves it at or over the limit (2 M px: 500 k gives 2, 200 k gives 4: 500 x 250)
        for budget in [500_000usize, 200_000] {
            let reduced = fit_within_budget(img.clone(), 500, budget).unwrap();
            assert_eq!((reduced.width, reduced.height), (500, 250), "budget {budget}");
            assert_eq!(reduced.get(250, 125), [255, 0, 255, 255], "budget {budget}: the band");
            assert_eq!(reduced.get(250, 30)[3], 0, "budget {budget}: transparent above");
            assert_eq!(reduced.get(250, 220)[3], 0, "budget {budget}: transparent below");
            assert_eq!(whole.get(250, 125), reduced.get(250, 125));
        }
        // a budget that needs more than the limit allows is met: the result is what the factor leaves, under the limit
        for budget in [100_000usize, 10_000] {
            let by = reduction(2000, 1000, budget);
            let reduced = fit_within_budget(img.clone(), 500, budget).unwrap();
            assert_eq!((reduced.width, reduced.height), (2000usize.div_ceil(by), 1000usize.div_ceil(by)), "budget {budget}");
            assert!(
                reduced.width * reduced.height <= budget.max(1) + reduced.width + reduced.height,
                "budget {budget}: {}x{}",
                reduced.width,
                reduced.height
            );
            assert!(reduced.width.max(reduced.height) <= 500);
            assert_eq!(reduced.get(reduced.width / 2, reduced.height / 2)[3], 255, "budget {budget}: the band is kept");
        }
        // the block cut short at the edge averages what it has: 7 x 5 reduced by 3 is 3 x 2, no pixel left out
        let odd = premultiplied(&Rgba8::from_fn(7, 5, |_, _| [200, 100, 50, 255]), 3).unwrap();
        assert_eq!((odd.width, odd.height), (3, 2));
        assert_eq!(odd.get(2, 1), [200.0, 100.0, 50.0, 1.0], "an edge block is the mean of its own pixels, not diluted");
        // a half-transparent pixel is premultiplied before it is averaged
        let two = Rgba8::from_fn(2, 1, |x, _| if x == 0 { [255, 0, 0, 255] } else { [0, 255, 0, 0] });
        let m = premultiplied(&two, 2).unwrap().get(0, 0);
        assert!((m[0] - 127.5).abs() < 1e-3 && m[1].abs() < 1e-3 && (m[3] - 0.5).abs() < 1e-6, "transparent green adds no green: {m:?}");
    }

    /// The same relation as the real constants, at a size a test can hold: a graphic with a longest side between the
    /// limit and twice it (the case the old cap left whole) is reduced, and what is held in floating point is within
    /// the budget.
    #[test]
    fn a_graphic_under_twice_the_limit_is_still_reduced_to_the_budget() {
        let (max, budget) = (64usize, 64 * 64);
        // 100 x 100 is 10 000 px: over the 4096 budget, longest side 1.6 x the limit
        let img = Rgba8::from_fn(100, 100, |x, _| if x < 50 { [255, 0, 0, 255] } else { [0, 0, 255, 255] });
        let by = reduction(100, 100, budget);
        assert!(by >= 2, "{by}");
        let pre = premultiplied(&img, by).unwrap();
        assert!(pre.width * pre.height <= budget + pre.width + pre.height, "{}x{} floats for a budget of {budget}", pre.width, pre.height);
        let out = fit_within_budget(img, max, budget).unwrap();
        assert!(out.width.max(out.height) <= max, "{}x{}", out.width, out.height);
        assert_eq!((out.get(2, 2), out.get(out.width - 2, 2)), ([255, 0, 0, 255], [0, 0, 255, 255]), "the two halves keep their colours");
    }

    /// A decoder that panics is the error shown, a decode that answers is passed through.
    #[test]
    fn a_decoder_that_panics_is_the_error_shown() {
        let why = guarded(|| panic!("the decoder broke")).err().unwrap_or_default();
        assert_eq!(why, "the file could not be decoded");
        assert_eq!(guarded(|| Err("no such file".into())).err().as_deref(), Some("no such file"));
        assert_eq!(guarded(|| Ok(Rgba8::new(1, 1))).map(|i| (i.width, i.height)), Ok((1, 1)));
    }

    /// One decode at a time, and one that was overtaken while it waited is not decoded: the decoder is not even called.
    #[test]
    fn a_layout_image_that_was_replaced_before_its_turn_is_not_decoded() {
        use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
        let (lock, latest, calls) = (Mutex::new(()), AtomicU64::new(0), AtomicUsize::new(0));
        let run = |ticket: u64| {
            decode_turn_in(&lock, &latest, ticket, || {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(Rgba8::new(2, 2))
            })
        };
        latest.store(3, Ordering::SeqCst);
        assert!(run(1).is_err() && run(2).is_err(), "older tickets are overtaken");
        assert_eq!(calls.load(Ordering::SeqCst), 0, "and are not decoded");
        assert!(run(3).is_ok(), "the newest is");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(run(4).is_err(), "a ticket that is not the newest (one from the future cannot be) is not decoded either");
        // a decoder that panicked inside its turn leaves the next turn usable
        let panicked = decode_turn_in(&lock, &latest, 3, || panic!("broke"));
        assert!(panicked.is_err());
        assert!(run(3).is_ok(), "the lock is not stuck");
    }

    /// The matte's veil and the graphic's alpha: each held to 0..=1, at the ends exact, and a value that is
    /// not a number is the plain overlay.
    #[test]
    fn matte_and_opacity_are_held_to_the_unit_range_and_nan_is_the_plain_overlay() {
        assert_eq!(alphas(0.0, 1.0), (0, 255));
        assert_eq!(alphas(1.0, 0.0), (255, 0));
        assert_eq!(alphas(0.5, 0.5), (128, 128));
        assert_eq!(alphas(-3.0, 7.0), (0, 255), "held to the range");
        assert_eq!(alphas(7.0, -3.0), (255, 0));
        assert_eq!(alphas(f32::NAN, f32::NAN), (0, 255), "no matte, opaque");
        assert_eq!(alphas(f32::INFINITY, f32::NEG_INFINITY), (0, 255));
    }

    /// A box that misses the photo (or has no area) darkens all of the photo, as the slideshow's matte does,
    /// instead of four strips cut from an inside-out rectangle; a photo with no area has nothing to darken.
    #[test]
    fn a_box_off_the_photo_darkens_all_of_it() {
        let photo = Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 400.0));
        for inner in [Rect::from_min_size(pos2(700.0, 50.0), vec2(100.0, 100.0)), Rect::from_min_size(pos2(-300.0, -300.0), vec2(100.0, 100.0))] {
            assert_eq!(outside(photo, inner), vec![photo], "{inner:?}");
        }
        assert_eq!(outside(photo, Rect::from_min_size(pos2(100.0, 100.0), vec2(0.0, 0.0))), vec![photo], "no area");
        assert!(outside(Rect::from_min_size(pos2(0.0, 0.0), vec2(0.0, 0.0)), photo).is_empty());
    }
}
