//! What a zoomed Export preview needs beyond its picture: the file at full size, rendered when first zoomed in
//! on a file whose picture is smaller, and the part of it on screen. The web build has no threads: it renders no full
//! version, and cuts the part on screen on the UI thread.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use egui::{Rect, TextureHandle, TextureId, pos2, vec2};
use lcc_catalog::PhotoId;
use lcc_engine::activity::Cancel;
use lcc_engine::export::{ExportOptions, FullPreview, PREVIEW_LONG_EDGE, PreparedExport};
use lcc_engine::export_hdr_preview::HdrLayer;
use lcc_raster::Rgba8;

use crate::LccApp;
use crate::export_fit::Placed;
use crate::export_hdr::{self, Hdr, Made, Part, Rendered, Screen};

/// Screen pixels uploaded beyond the visible part, on each side, so that a small pan shows sharp pixels at once.
const MARGIN_PX: f32 = 256.0;

/// The rendered picture zoomed views are cut from.
#[derive(Clone)]
pub(crate) struct Source {
    /// Which settings it shows.
    pub of: u64,
    pub pic: Rendered,
    /// HDR was asked of the render (a picture without it then has none to give).
    pub asked_hdr: bool,
}

/// What the zoomed view wants now.
pub(crate) struct Wish {
    pub photo: PhotoId,
    pub opts: ExportOptions,
    /// Which settings and photo (without the size the picture is shown at).
    pub of: u64,
    /// The size of the file.
    pub file: [usize; 2],
    /// The picture's render, when it is the file's own size.
    pub real: Option<Source>,
    /// The screen HDR is shown on, when it is.
    pub screen: Option<Screen>,
}

struct FullJob {
    of: u64,
    cancel: Arc<AtomicBool>,
    done: Arc<Mutex<Option<Result<Source, String>>>>,
}

/// The part of a [`Source`] uploaded.
pub(crate) struct Window {
    pub of: u64,
    pub tex: TextureHandle,
    /// The same part in HDR.
    pub hdr: Option<TextureId>,
    /// The screen the HDR one was made for ([`Screen::key`]).
    lit_for: Option<u32>,
    /// The part of the picture it shows, 0 to 1 each way.
    pub covers: Rect,
    scale: f32,
    /// The source's long edge.
    from: usize,
}

impl Window {
    /// Take the HDR texture, and the screen the part is lit for ([`export_hdr::light`]).
    pub(crate) fn light(&mut self, hdr: Option<TextureId>, lit_for: Option<u32>) {
        (self.hdr, self.lit_for) = (hdr, lit_for);
    }
}

struct Cut {
    of: u64,
    screen: Option<u32>,
    /// What its HDR is a try at ([`export_hdr::what`]).
    what: u64,
    covers: Rect,
    scale: f32,
    from: usize,
    nearest: bool,
    done: Arc<Mutex<Option<(Rgba8, Option<Result<Part, String>>)>>>,
}

#[derive(Default)]
pub(crate) struct Detail {
    full: Option<Source>,
    job: Option<FullJob>,
    failed: Option<(u64, String)>,
    pub window: Option<Window>,
    cut: Option<Cut>,
    /// Something is on its way (the headless tests wait for it).
    pub busy: bool,
    /// Full renders started (tests).
    pub renders: u64,
    /// Stands in for the engine's memory limit (tests).
    pub(crate) limit: Option<usize>,
}

impl Detail {
    /// Why the full version of `of` can't be made.
    pub(crate) fn error(&self, of: u64) -> Option<&str> {
        self.failed.as_ref().filter(|(k, _)| *k == of).map(|(_, e)| e.as_str())
    }

    /// The source zoomed views of `wish` are cut from, if there is one.
    pub(crate) fn source(&self, wish: &Wish) -> Option<Source> {
        wish.real.clone().filter(|s| s.of == wish.of).or_else(|| self.full.clone().filter(|s| s.of == wish.of))
    }

    /// Whether the full render in progress has been cancelled; `None` when there is none.
    #[cfg(test)]
    pub(crate) fn cancelled(&self) -> Option<bool> {
        self.job.as_ref().map(|j| j.cancel.load(Ordering::Relaxed))
    }

    /// The long edge of the full version held (tests).
    #[cfg(test)]
    pub(crate) fn full_edge(&self) -> Option<usize> {
        self.full.as_ref().map(|s| s.pic.sdr.width.max(s.pic.sdr.height))
    }

    /// Free everything and stop the full render (it ends at its next step). Called every frame the tab is away.
    pub(crate) fn forget(&mut self) {
        if let Some(job) = &self.job {
            job.cancel.store(true, Ordering::Relaxed);
            if job.done.lock().unwrap_or_else(PoisonError::into_inner).is_some() {
                self.job = None;
            }
        }
        (self.full, self.failed, self.window, self.cut, self.busy) = (None, None, None, None, false);
    }

    /// The picture is at home: nothing of the zoomed view stays on the GPU. A running full render goes on and is kept.
    pub(crate) fn rest(&mut self) {
        (self.window, self.cut) = (None, None);
    }

    /// Every frame on the tab, zoomed or not: take finished work over, and cancel and free what is of other settings or
    /// another photo.
    /// Returns the HDR part to put up with the window just taken over.
    pub(crate) fn tend(&mut self, ctx: &egui::Context, of: u64) -> Option<Made> {
        // the full version of other settings is memory held for nothing
        if self.full.as_ref().is_some_and(|s| s.of != of) {
            self.full = None;
        }
        if let Some(job) = &self.job {
            if job.of != of {
                job.cancel.store(true, Ordering::Relaxed);
            }
            let result = job.done.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some(result) = result
                && let Some(job) = self.job.take()
                && !job.cancel.load(Ordering::Relaxed)
            {
                match result {
                    Ok(source) => self.full = Some(source),
                    Err(e) => self.failed = Some((job.of, e)),
                }
            }
        }
        let cut = self.cut.as_ref().and_then(|c| c.done.lock().unwrap_or_else(PoisonError::into_inner).take());
        let (picture, hdr) = cut?;
        let c = self.cut.take()?;
        let color = egui::ColorImage::from_rgba_unmultiplied([picture.width, picture.height], &picture.as_bytes());
        // the file's own pixels as squares; anything else smooth
        let options = if c.nearest { crate::render::PHOTO_TEXTURE } else { egui::TextureOptions::LINEAR };
        let tex = match self.window.take() {
            Some(mut w) => {
                w.tex.set(color, options);
                w.tex
            }
            None => ctx.load_texture("export-tab-window", color, options),
        };
        self.window = Some(Window { of: c.of, tex, hdr: None, lit_for: None, covers: c.covers, scale: c.scale, from: c.from });
        Some(Made { hdr, screen: c.screen, what: c.what })
    }
}

/// Bring the zoomed view towards `wish`, drawn at `at` in `area`. `ready`: the picture itself is of these settings.
pub(crate) fn update(app: &mut LccApp, ctx: &egui::Context, wish: &Wish, at: Placed, area: Rect, ready: bool, paused: bool) {
    let detail = &app.export_picture.detail;
    let source = detail.source(wish);
    // a full version rendered before HDR was to be shown has none: it is rendered again, with it
    let lacks = source.as_ref().is_none_or(|s| wish.screen.is_some() && !s.asked_hdr && s.pic.hdr.is_none());
    let needs_full = !app.export_picture.inline() && lacks && wish.real.is_none() && detail.error(wish.of).is_none();
    if needs_full && ready && !paused && detail.job.is_none() {
        start_full(app, ctx, wish);
    }
    if let Some(source) = source {
        cut(app, ctx, wish, source, at, area);
    }
    let detail = &mut app.export_picture.detail;
    detail.busy = !paused && (detail.job.is_some() || detail.cut.is_some());
}

fn start_full(app: &mut LccApp, ctx: &egui::Context, wish: &Wish) {
    let limit = app.export_picture.detail.limit.unwrap_or_else(lcc_engine::export::full_preview_limit);
    let Some(photo) = app.session.catalog.photo(wish.photo) else { return };
    let hdr = wish.screen.is_some();
    let (plan, hdr_fits) = match hdr {
        true => lcc_engine::export::full_preview_with_hdr(photo, &wish.opts, limit),
        false => (lcc_engine::export::full_preview(photo, &wish.opts, limit), false),
    };
    let gpu = lcc_engine::export::export_gpu() && plan != FullPreview::OnProcessor;
    let (edge, mut bytes) = match plan {
        FullPreview::TooLarge => (PREVIEW_LONG_EDGE, 0),
        _ => (u32::MAX, lcc_engine::export::full_preview_bytes(photo, &wish.opts, gpu)),
    };
    if hdr_fits {
        let (w, h) = lcc_engine::export::written_size(photo, &wish.opts);
        bytes = bytes.saturating_add(w.saturating_mul(h).saturating_mul(lcc_engine::export::GAIN_MAP_BYTES_PER_PX));
    }
    // HDR that doesn't fit at full size comes from a smaller render of its own, and the SDR picture stays the file's
    let with_first = hdr && (hdr_fits || plan == FullPreview::TooLarge);
    let mut prepare = |edge: u32, keep: bool| {
        lcc_engine::export::prepare_preview_at(&mut app.session, wish.photo, &wish.opts, edge)
            .map(|p| p.keep_hdr(keep))
            .map(|p| if plan == FullPreview::OnProcessor { p.on_processor() } else { p })
    };
    let prepared =
        prepare(edge, with_first).and_then(|first| Ok((first, (hdr && !with_first).then(|| prepare(PREVIEW_LONG_EDGE, true)).transpose()?)));
    let (first, smaller) = match prepared {
        Ok(p) => p,
        Err(e) => {
            app.export_picture.detail.failed = Some((wish.of, e));
            ctx.request_repaint();
            return;
        }
    };
    let cancel = Arc::new(AtomicBool::new(false));
    let done = Arc::new(Mutex::new(None));
    let guard = app.session.activity.start(
        crate::export_picture::KIND,
        crate::export_picture::TASK,
        Cancel::Drop("a preview render that writes nothing; a newer one replaces it"),
    );
    #[cfg(test)]
    let hold = app.export_picture.hold.clone();
    let started = std::thread::Builder::new().name("lc-export-tab-full".into()).spawn({
        let (cancel, done, ctx, of) = (Arc::clone(&cancel), Arc::clone(&done), ctx.clone(), wish.of);
        let opts = wish.opts.clone();
        move || {
            let _guard = guard;
            #[cfg(test)]
            let _held = hold.as_ref().map(|h| h.lock().unwrap_or_else(PoisonError::into_inner));
            let stopped = || cancel.load(Ordering::Relaxed);
            let result = match lcc_engine::export::hold_preview_memory(bytes, &stopped) {
                None => Err("cancelled".to_string()),
                Some(_memory) => render(first, &opts, with_first, &stopped).and_then(|mut pic| {
                    if let Some(smaller) = smaller {
                        pic.hdr = render(smaller, &opts, true, &stopped)?.hdr;
                    }
                    Ok(Source { of, pic, asked_hdr: hdr })
                }),
            };
            *done.lock().unwrap_or_else(PoisonError::into_inner) = Some(result);
            ctx.request_repaint();
        }
    });
    let detail = &mut app.export_picture.detail;
    match started {
        Ok(_) => {
            detail.renders = detail.renders.saturating_add(1);
            detail.job = Some(FullJob { of: wish.of, cancel, done });
        }
        Err(e) => detail.failed = Some((wish.of, format!("the preview could not be started: {e}"))),
    }
}

/// The export's picture as `prepared` renders it: SDR, and HDR when it keeps it.
pub(crate) fn render(prepared: PreparedExport, opts: &ExportOptions, hdr: bool, stop: &dyn Fn() -> bool) -> Result<Rendered, String> {
    let mut preview = prepared.preview_as_exported_until(stop)?;
    // (a file that holds only HDR is rendered in HDR whatever is asked: not kept when it is not to be shown)
    preview.hdr = preview.hdr.filter(|_| hdr);
    let space = preview.space;
    let check = || if stop() { Err("cancelled".to_string()) } else { Ok(()) };
    let (sdr, layer) = HdrLayer::split(preview, opts, &check)?;
    let sdr = Arc::new(sdr);
    let hdr = layer.map(|layer| Hdr { base: Arc::clone(&sdr), layer: Arc::new(layer) });
    Ok(Rendered { sdr, space, hdr })
}

/// The visible part of the picture drawn at `at` in `area`, 0 to 1 each way.
fn visible(at: Placed, area: Rect) -> Rect {
    let seen = at.rect.intersect(area);
    let size = at.rect.size().max(vec2(f32::MIN_POSITIVE, f32::MIN_POSITIVE));
    let part = |p: egui::Pos2| pos2(((p.x - at.rect.left()) / size.x).clamp(0.0, 1.0), ((p.y - at.rect.top()) / size.y).clamp(0.0, 1.0));
    Rect::from_min_max(part(seen.min), part(seen.max))
}

/// Upload the part of `source` on screen, unless what is up covers it.
fn cut(app: &mut LccApp, ctx: &egui::Context, wish: &Wish, source: Source, at: Placed, area: Rect) {
    if app.export_picture.detail.cut.is_some() {
        return;
    }
    let screen = wish.screen.filter(|_| source.pic.hdr.is_some());
    let what = export_hdr::what(app, source.of, screen);
    let [_, tries] = app.export_picture.tries;
    let now = ctx.input(|i| i.time);
    if screen.is_some()
        && let Some(wait) = tries.wait(what, now)
    {
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(wait.max(0.0)));
    }
    let screen = screen.map(|s| s.after(&tries, what, now));
    let detail = &mut app.export_picture.detail;
    let seen = visible(at, area);
    let from = source.pic.sdr.width.max(source.pic.sdr.height);
    let covered = detail.window.as_ref().is_some_and(|w| {
        // (a pixel of slack: the part is cut at whole source pixels)
        w.of == source.of
            && w.from == from
            && w.scale == at.scale
            && w.covers.expand(1e-4).contains_rect(seen)
            && (screen.is_none() || w.lit_for == Screen::key(screen) || !tries.due(what, now))
    });
    if covered {
        return;
    }
    // the picture's size on screen, in screen pixels
    let on_screen = vec2(wish.file[0] as f32, wish.file[1] as f32) * at.scale;
    let margin = vec2(MARGIN_PX, MARGIN_PX) / on_screen.max(vec2(1.0, 1.0));
    let want = Rect::from_min_max(seen.min - margin, seen.max + margin).intersect(Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)));
    let (sw, sh) = (source.pic.sdr.width.max(1), source.pic.sdr.height.max(1));
    let x0 = ((want.left() * sw as f32).floor().max(0.0) as usize).min(sw - 1);
    let y0 = ((want.top() * sh as f32).floor().max(0.0) as usize).min(sh - 1);
    let x1 = ((want.right() * sw as f32).ceil().max(0.0) as usize).clamp(x0 + 1, sw);
    let y1 = ((want.bottom() * sh as f32).ceil().max(0.0) as usize).clamp(y0 + 1, sh);
    let covers = Rect::from_min_max(pos2(x0 as f32 / sw as f32, y0 as f32 / sh as f32), pos2(x1 as f32 / sw as f32, y1 as f32 / sh as f32));
    // the screen pixels that part covers: a source with more of them is scaled down, else uploaded as it is
    let size = [(covers.width() * on_screen.x).round().max(1.0) as usize, (covers.height() * on_screen.y).round().max(1.0) as usize];
    let real = sw.max(sh) >= wish.file[0].max(wish.file[1]);
    let done = Arc::new(Mutex::new(None));
    let display = app.renderer.display().cloned();
    let work = {
        let (done, ctx, pic) = (Arc::clone(&done), ctx.clone(), source.pic.clone());
        move || {
            let region = [covers.left(), covers.top(), covers.width(), covers.height()];
            let part = export_hdr::part(&pic, region, size, screen, display.as_deref());
            *done.lock().unwrap_or_else(PoisonError::into_inner) = Some(part);
            ctx.request_repaint();
        }
    };
    // without threads it runs here: a crop and a resize of about what the screen shows
    let started = if app.export_picture.inline() {
        work();
        Ok(())
    } else {
        std::thread::Builder::new().name("lc-export-tab-window".into()).spawn(work).map(|_| ())
    };
    let detail = &mut app.export_picture.detail;
    match started {
        Ok(()) => {
            detail.cut =
                Some(Cut { of: source.of, screen: Screen::key(screen), what, covers, scale: at.scale, from, nearest: real && at.scale >= 1.0, done })
        }
        Err(e) => log::warn!("export preview: the zoomed view could not be started: {e}"),
    }
}
