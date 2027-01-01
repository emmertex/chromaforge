//! The Export tab's picture: the export's own rendering on a thread of its own, scaled to the screen pixels it
//! covers. One render at a time; a newer wish cancels the running one and starts when it has ended. The web build
//! has no threads: there it renders on the UI thread, a frame after the page has drawn that it is loading.

use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use egui::{TextureHandle, TextureId};
use lcc_catalog::PhotoId;
use lcc_engine::activity::Cancel;
use lcc_engine::export::ExportOptions;
use lcc_raster::Rgba8;

use crate::LccApp;
use crate::export_detail::{Detail, Source};
use crate::export_fit::Kind;
use crate::export_hdr::{self, Made, Part, Rendered, Screen, Tries};

pub(crate) const KIND: &str = "exportTabPreview";
pub(crate) const TASK: &str = lcc_brand::msgid("Rendering export preview");
/// How long a wish must stand still before it is rendered (s): a slider being dragged renders nothing.
const DEBOUNCE: f64 = 0.15;

/// The picture the tab wants now.
pub(crate) struct Wish {
    pub photo: PhotoId,
    /// What to render: a rendered format.
    pub opts: ExportOptions,
    /// The longest edge to render ([`crate::export_fit::render_edge`]).
    pub edge: u32,
    /// The screen pixels the picture covers.
    pub px: [usize; 2],
    pub file: FileInfo,
    /// The screen HDR is shown on, when it is.
    pub screen: Option<Screen>,
}

/// The file a picture stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FileInfo {
    pub kind: Kind,
    /// The size the label says.
    pub size: [usize; 2],
    /// The size the picture is placed by: `size`, but the developed photo's for a file that is not the picture.
    pub picture: [usize; 2],
}

/// The picture on screen.
pub(crate) struct Shown {
    pub photo: PhotoId,
    pub file: FileInfo,
    pub tex: TextureHandle,
    /// The same picture in HDR.
    pub hdr: Option<TextureId>,
    /// The screen the HDR one was made for ([`Screen::key`]).
    lit_for: Option<u32>,
    /// Which settings it shows (without the size it was rendered at).
    pub of: u64,
    key: u64,
    px: [usize; 2],
}

/// A render kept to scale it again when only the window changes.
#[derive(Clone)]
struct Frame {
    key: u64,
    of: u64,
    pic: Rendered,
}

type Slot = Arc<Mutex<Option<Result<(Frame, Rgba8, Option<Result<Part, String>>), String>>>>;

type Work = Box<dyn FnOnce() + Send>;

struct Job {
    photo: PhotoId,
    file: FileInfo,
    key: u64,
    px: [usize; 2],
    of: u64,
    screen: Option<u32>,
    /// What its HDR is a try at ([`export_hdr::what`]).
    what: u64,
    cancel: Arc<AtomicBool>,
    done: Slot,
    /// The render not started yet, and the frame it was asked for in: it runs on the UI thread ([`Picture::inline`]).
    queued: Option<(Work, u64)>,
}

#[derive(Default)]
pub(crate) struct Picture {
    /// Which of the HDR textures (fit, zoomed) are on the GPU ([`export_hdr::tidy`] frees those nothing shows).
    pub uploaded: [bool; 2],
    /// The failed tries at the same two textures.
    pub tries: [Tries; 2],
    pub shown: Option<Shown>,
    /// Why the current wish has no picture.
    failed: Option<(u64, String)>,
    frame: Option<Frame>,
    job: Option<Job>,
    /// The wish seen last and since when.
    seen: Option<(u64, [usize; 2], f64)>,
    /// A picture is on its way (the headless tests wait for it).
    pub busy: bool,
    /// The record of the shown photo as renders read it: photo, catalog revision, fingerprint.
    source: Option<(PhotoId, u64, u64)>,
    /// Render on the UI thread also where there are threads (tests).
    pub run_inline: bool,
    /// Held by a test, a render waits for it.
    #[cfg(test)]
    pub hold: Option<Arc<Mutex<()>>>,
    /// Full renders started (tests).
    pub renders: u64,
    /// The full-size version and the part on screen, for zoomed views.
    pub detail: Detail,
}

/// What the shown photo is rendered from ([`lcc_engine::Session::render_fingerprint`]), worked out again only when the
/// catalog has changed. Not the revision itself: ratings, other photos and imports would cancel a slow render forever.
fn source_of(app: &mut LccApp, id: PhotoId) -> u64 {
    let revision = app.session.catalog.revision;
    if let Some((photo, at, print)) = app.export_picture.source
        && photo == id
        && at == revision
    {
        return print;
    }
    let print = app.session.render_fingerprint(id);
    app.export_picture.source = Some((id, revision, print));
    print
}

/// The wish as two numbers: what to render, and which settings and photo that is (without the size).
fn key_of(app: &mut LccApp, w: &Wish) -> (u64, u64) {
    let source = source_of(app, w.photo);
    let opts = crate::export_preview::picture_opts(&w.opts).to_json().to_string();
    let device = (lcc_engine::export::export_gpu(), app.renderer.display_id());
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (w.photo, source, opts, w.opts.video_max_side, device).hash(&mut h);
    let of = h.finish();
    w.edge.hash(&mut h);
    (h.finish(), of)
}

impl Picture {
    /// Why `wish`'s picture can't be shown.
    pub(crate) fn error(&self) -> Option<&str> {
        self.failed.as_ref().map(|(_, e)| e.as_str())
    }

    /// Whether renders run on the UI thread.
    pub(crate) fn inline(&self) -> bool {
        cfg!(target_arch = "wasm32") || self.run_inline
    }

    /// Whether a render on the UI thread waits for the next frame: the page says it is loading before it pauses.
    pub(crate) fn waiting(&self) -> bool {
        self.job.as_ref().is_some_and(|j| j.queued.is_some())
    }

    /// Whether the render in progress has been cancelled; `None` when there is none.
    #[cfg(test)]
    pub(crate) fn cancelled(&self) -> Option<bool> {
        self.job.as_ref().map(|j| j.cancel.load(Ordering::Relaxed))
    }

    /// Leaving the tab: drop the picture and stop the render (it ends at its next step).
    pub(crate) fn forget(&mut self) {
        if let Some(job) = &self.job {
            job.cancel.store(true, Ordering::Relaxed);
            if job.queued.is_some() || job.done.lock().unwrap_or_else(PoisonError::into_inner).is_some() {
                self.job = None;
            }
        }
        (self.shown, self.failed, self.frame, self.seen, self.source, self.busy) = (None, None, None, None, None, false);
        self.tries = Default::default();
        self.detail.forget();
    }

    /// The render kept, when it is the file's own size (a pixel less for a movie's even sides): a zoomed view is cut
    /// from it, with no full render of its own.
    pub(crate) fn real(&self, file: [usize; 2]) -> Option<Source> {
        let f = self.frame.as_ref()?;
        (f.pic.sdr.width.max(f.pic.sdr.height).saturating_add(1) >= file[0].max(file[1])).then(|| Source {
            of: f.of,
            pic: f.pic.clone(),
            asked_hdr: false,
        })
    }

    /// Take a finished render over.
    /// Returns the HDR picture to put up with it.
    fn collect(&mut self, ctx: &egui::Context, photo: PhotoId) -> Option<Made> {
        let job = self.job.as_ref()?;
        let result = job.done.lock().unwrap_or_else(PoisonError::into_inner).take()?;
        let job = self.job.take()?;
        // a cancelled render's result, whatever it is, is of a wish that is gone
        if job.cancel.load(Ordering::Relaxed) || job.photo != photo {
            return None;
        }
        match result {
            Err(e) => {
                self.failed = Some((job.key, e));
                None
            }
            Ok((frame, picture, hdr)) => {
                let color = egui::ColorImage::from_rgba_unmultiplied([picture.width, picture.height], &picture.as_bytes());
                // smooth: zoomed in, it stands in until the file's own pixels are up
                let options = egui::TextureOptions::LINEAR;
                let tex = match self.shown.take() {
                    Some(mut s) => {
                        s.tex.set(color, options);
                        s.tex
                    }
                    None => ctx.load_texture("export-tab", color, options),
                };
                self.frame = Some(frame);
                self.failed = None;
                self.shown = Some(Shown { photo: job.photo, file: job.file, tex, hdr: None, lit_for: None, of: job.of, key: job.key, px: job.px });
                Some(Made { hdr, screen: job.screen, what: job.what })
            }
        }
    }
}

/// Bring the tab's picture towards `wish`; `paused` (an export running, the Export dialog open) keeps what is shown.
/// Returns the wish's settings and whether the picture shown is of them.
pub(crate) fn update(app: &mut LccApp, ctx: &egui::Context, wish: Wish, paused: bool) -> (u64, bool) {
    let now = ctx.input(|i| i.time);
    if let Some(made) = app.export_picture.collect(ctx, wish.photo) {
        let (shows, lit_for) = export_hdr::light(app, export_hdr::FIT_SLOT, made, now);
        if let Some(s) = &mut app.export_picture.shown {
            (s.hdr, s.lit_for) = (shows, lit_for);
        }
    }
    let (key, of) = key_of(app, &wish);
    let what = export_hdr::what(app, of, wish.screen);
    let [tries, _] = app.export_picture.tries;
    let ready = app.export_picture.shown.as_ref().is_some_and(|s| s.key == key);
    let state = &mut app.export_picture;
    if state.failed.as_ref().is_some_and(|(k, _)| *k != key) {
        state.failed = None;
    }
    // (HDR to be shown: the picture up has it, made for the screen as it is now, or a failed upload isn't to be
    // tried again yet)
    let lit = |s: &Shown| wish.screen.is_none() || s.lit_for == Screen::key(wish.screen) || !tries.due(what, now);
    if wish.screen.is_some()
        && let Some(wait) = tries.wait(what, now)
    {
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(wait.max(0.0)));
    }
    let current = state.failed.is_some() || state.shown.as_ref().is_some_and(|s| s.key == key && s.px == wish.px && lit(s));
    state.busy = !paused && !current;
    if let Some(job) = &mut state.job
        && job.queued.is_some()
    {
        if job.key != key {
            // never started: nothing to cancel or wait for
            state.job = None;
        } else if let Some((work, _)) = job.queued.take_if(|(_, frame)| ctx.cumulative_frame_nr() > *frame) {
            work();
        } else {
            ctx.request_repaint();
        }
    }
    if let Some(job) = &state.job {
        // one render at a time: an outdated one is cancelled and waited for (a new size of the same render reuses it)
        if job.key != key {
            job.cancel.store(true, Ordering::Relaxed);
        }
        return (of, ready);
    }
    if paused || current {
        state.seen = None;
        if paused {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
        return (of, ready);
    }
    let since = match state.seen {
        Some((k, px, since)) if k == key && px == wish.px && since <= now => since,
        _ => {
            state.seen = Some((key, wish.px, now));
            now
        }
    };
    if now - since < DEBOUNCE {
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(DEBOUNCE));
        return (of, ready);
    }
    start(app, ctx, wish, key, of);
    (of, ready)
}

fn start(app: &mut LccApp, ctx: &egui::Context, wish: Wish, key: u64, of: u64) {
    let what = export_hdr::what(app, of, wish.screen);
    let [tries, _] = app.export_picture.tries;
    let screen = wish.screen.map(|s| s.after(&tries, what, ctx.input(|i| i.time)));
    let kept = app.export_picture.frame.clone().filter(|f| f.key == key && (screen.is_none() || f.pic.hdr.is_some()));
    let prepared = match kept {
        Some(_) => None,
        None => match lcc_engine::export::prepare_preview_at(&mut app.session, wish.photo, &wish.opts, wish.edge) {
            Ok(p) => {
                app.export_picture.renders = app.export_picture.renders.saturating_add(1);
                Some(p.keep_hdr(screen.is_some()))
            }
            Err(e) => {
                app.export_picture.failed = Some((key, e));
                ctx.request_repaint();
                return;
            }
        },
    };
    let display = app.renderer.display().cloned();
    let cancel = Arc::new(AtomicBool::new(false));
    let done: Slot = Arc::new(Mutex::new(None));
    // (no ✕: a stopped render leaves no result, and the picture would wait for one that never comes)
    let guard = app.session.activity.start(KIND, TASK, Cancel::Drop("a preview render that writes nothing; a newer one replaces it"));
    #[cfg(test)]
    let hold = app.export_picture.hold.clone();
    let work = {
        let (cancel, done, ctx, px, opts) = (Arc::clone(&cancel), Arc::clone(&done), ctx.clone(), wish.px, wish.opts.clone());
        move || {
            let _guard = guard;
            #[cfg(test)]
            let _held = hold.as_ref().map(|h| h.lock().unwrap_or_else(PoisonError::into_inner));
            let stopped = || cancel.load(Ordering::Relaxed);
            let frame = match (kept, prepared) {
                (Some(f), _) => Ok(f),
                (None, Some(p)) => crate::export_detail::render(p, &opts, screen.is_some(), &stopped).map(|pic| Frame { key, of, pic }),
                (None, None) => Err("there is nothing to render".into()),
            };
            // (the screen's colours and profile, here rather than on the UI thread: a lookup-table profile over a
            // whole view takes a while)
            let result = frame.map(|f| {
                let (picture, hdr) = export_hdr::part(&f.pic, [0.0, 0.0, 1.0, 1.0], px, screen, display.as_deref());
                (f, picture, hdr)
            });
            *done.lock().unwrap_or_else(PoisonError::into_inner) = Some(result);
            ctx.request_repaint();
        }
    };
    let mut job = Job { photo: wish.photo, file: wish.file, key, of, screen: Screen::key(screen), what, px: wish.px, cancel, done, queued: None };
    if app.export_picture.inline() {
        job.queued = Some((Box::new(work), ctx.cumulative_frame_nr()));
        ctx.request_repaint();
    } else if let Err(e) = std::thread::Builder::new().name("lc-export-tab-preview".into()).spawn(work) {
        app.export_picture.failed = Some((key, format!("the preview could not be started: {e}")));
        return;
    }
    app.export_picture.job = Some(job);
}
