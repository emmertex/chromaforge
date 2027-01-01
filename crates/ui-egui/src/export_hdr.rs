//! The Export tab's HDR view: whether it is offered or why not, what the part on screen looks like as SDR and as HDR,
//! and the two textures the HDR one goes to. The picture itself is rendered by `export_picture` and `export_detail`,
//! drawn by `export_module`.

use std::hash::{Hash, Hasher};
use std::sync::Arc;

use egui::TextureId;
use lcc_catalog::PhotoId;
use lcc_engine::export::ExportOptions;
use lcc_engine::export_hdr_preview::HdrLayer;
use lcc_pipeline::OutputSpace;
use lcc_raster::Rgba8;

use crate::LccApp;

/// The HDR texture slot of the picture scaled to the view, and of the zoomed part ([`crate::HdrOutput::upload`]).
pub(crate) const FIT_SLOT: u8 = 4;
pub(crate) const ZOOM_SLOT: u8 = 5;

const RESTART: &str = "To see HDR here, start the app on the HDR screen with HDR turned on in the system settings.";
pub(crate) const APPROXIMATE: &str = "SDR is approximate: this file holds only HDR, and each viewer makes its own SDR version.";

/// How often a failed HDR upload is tried again, and how many seconds after the last try.
const RETRIES: u8 = 3;
const RETRY_AFTER: f64 = 1.0;

/// What [`part`] gives instead of HDR that isn't to be tried now: no failure of its own.
const NOT_TRIED: &str = "not tried";

/// The failed tries at one of the two HDR textures.
#[derive(Clone, Copy, Default)]
pub(crate) struct Tries {
    /// What they were at ([`what`]).
    what: u64,
    failed: u8,
    /// When the last try was made, in the app's time.
    pub(crate) at: f64,
}

impl Tries {
    /// Whether the last try at `what` failed.
    pub(crate) fn failed(&self, what: u64) -> bool {
        self.what == what && self.failed > 0
    }

    /// `what` was tried as often as it will be.
    fn given_up(&self, what: u64) -> bool {
        self.what == what && self.failed > RETRIES
    }

    /// Whether `what` may be tried at time `now`.
    pub(crate) fn due(&self, what: u64, now: f64) -> bool {
        !self.failed(what) || (!self.given_up(what) && now >= self.at + RETRY_AFTER)
    }

    /// The seconds until `what` is tried again, while it waits for that.
    pub(crate) fn wait(&self, what: u64, now: f64) -> Option<f64> {
        (self.failed(what) && !self.given_up(what) && !self.due(what, now)).then(|| self.at + RETRY_AFTER - now)
    }

    fn note(&mut self, what: u64, now: f64) {
        let before = if self.what == what { self.failed } else { 0 };
        *self = Tries { what, failed: before.saturating_add(1), at: now };
    }
}

/// What a try at an HDR texture is for: the photo and settings (`of`), the zoom and the screen. Another of these starts
/// the count again.
pub(crate) fn what(app: &LccApp, of: u64, screen: Option<Screen>) -> u64 {
    let scale = app.export_zoom.placed().filter(|_| app.export_zoom.zoomed()).map_or(0, |p| p.scale.to_bits());
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (of, scale, Screen::key(screen)).hash(&mut h);
    h.finish()
}

/// What the tab offers for the settings it shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Offer {
    /// HDR output isn't asked for (or this is the web build): the tab is as ever.
    Nothing,
    /// HDR is asked for but not shown: why.
    Why(&'static str),
    /// The SDR / HDR switch.
    Switch,
}

pub(crate) fn offer(app: &LccApp, id: PhotoId, opts: &ExportOptions) -> Offer {
    if cfg!(target_arch = "wasm32") || !opts.hdr {
        return Offer::Nothing;
    }
    if app.session.catalog.photo(id).is_some_and(|p| lcc_engine::export::is_video_clip(p)) {
        return Offer::Why(crate::export_preview::FORMAT_IS_SDR);
    }
    match crate::export_preview::hdr_state(app, id, opts) {
        crate::export_preview::Hdr::Shown => Offer::Switch,
        // no HDR output at all: the window was made for the screen it started on
        crate::export_preview::Hdr::Not(why) if why == crate::panels::edit::HDR_SDR_WINDOW_NOTE && cfg!(windows) => {
            Offer::Why(if app.services.hdr_output.is_none() { RESTART } else { why })
        }
        crate::export_preview::Hdr::Not(why) => Offer::Why(why),
    }
}

/// Whether the file holds only HDR, so that the SDR picture shown is one of many a viewer might make.
pub(crate) fn hdr_only(app: &LccApp, id: PhotoId, opts: &ExportOptions) -> bool {
    opts.hdr_output()
        && !opts.gain_map()
        && app.session.catalog.photo(id).is_some_and(|p| p.develop.hdr.enabled && !lcc_engine::export::is_video_clip(p))
}

/// The HDR side of a rendered picture: the SDR picture it goes with (the same as the one shown, or a smaller render's
/// when the file's size is too much for HDR).
#[derive(Clone)]
pub(crate) struct Hdr {
    pub base: Arc<Rgba8>,
    pub layer: Arc<HdrLayer>,
}

/// A rendered picture, kept in the file's colour space.
#[derive(Clone)]
pub(crate) struct Rendered {
    pub sdr: Arc<Rgba8>,
    pub space: OutputSpace,
    pub hdr: Option<Hdr>,
}

/// What an HDR part on screen is for: the screen's headroom, and whether the texels are made on the worker.
#[derive(Clone, Copy)]
pub(crate) struct Screen {
    pub headroom: f32,
    texels: Option<f32>,
    /// HDR is not to be tried for what is about to be made, waiting or given up: none is prepared.
    skip: bool,
}

impl Screen {
    /// What an HDR texture was made for, to tell when it must be made again.
    pub(crate) fn key(screen: Option<Screen>) -> Option<u32> {
        screen.map(|s| s.headroom.to_bits())
    }

    /// The screen as it is now; `None` when HDR isn't to be shown (`offer` other than the switch).
    pub(crate) fn of(app: &LccApp, offer: Offer) -> Option<Screen> {
        let headroom = app.hdr_headroom.filter(|_| offer == Offer::Switch)?;
        let texels = app.services.hdr_output.as_ref().and_then(|o| o.texel_headroom());
        Some(Screen { headroom, texels, skip: false })
    }

    /// This screen for making `what` at time `now`, knowing how `tries` went: a part made for another reason (a new
    /// size, a drag) doesn't try before its time.
    pub(crate) fn after(self, tries: &Tries, what: u64, now: f64) -> Screen {
        Screen { skip: !tries.due(what, now), ..self }
    }
}

/// The HDR part of a picture, ready for its texture.
pub(crate) struct Part {
    size: [usize; 2],
    floats: Vec<f32>,
    /// The same, encoded for the headroom beside them, when the output takes that.
    texels: Option<(Vec<u16>, f32)>,
}

/// The HDR side of a part made on a worker.
pub(crate) struct Made {
    /// `None` when there is no HDR to show.
    pub hdr: Option<Result<Part, String>>,
    /// The screen it was made for ([`Screen::key`]).
    pub screen: Option<u32>,
    pub what: u64,
}

/// Part `from` (`[x0, y0, x1, y1]` in pixels of `img`) at `size` pixels (no more than it has).
fn cut(img: &Rgba8, from: [usize; 4], size: [usize; 2]) -> Rgba8 {
    let [x0, y0, x1, y1] = from;
    if [x0, y0, x1, y1] == [0, 0, img.width, img.height] && size == [img.width, img.height] {
        return img.clone();
    }
    let mut part = Rgba8::new(x1 - x0, y1 - y0);
    for (row, out) in part.data.chunks_mut((x1 - x0).max(1)).enumerate() {
        let start = (y0 + row).saturating_mul(img.width).saturating_add(x0);
        if let Some(line) = img.data.get(start..start.saturating_add(out.len())) {
            out.copy_from_slice(line);
        }
    }
    if size[0] < part.width || size[1] < part.height { crate::export_preview::resize8(&part, size[0], size[1]) } else { part }
}

/// `region` (fractions of the picture) as whole pixels of an image of `w` x `h`.
pub(crate) fn pixels(region: [f32; 4], w: usize, h: usize) -> [usize; 4] {
    let at = |v: f32, of: usize| (v * of as f32).round().max(0.0) as usize;
    let (w, h) = (w.max(1), h.max(1));
    let (x0, y0) = (at(region[0], w).min(w - 1), at(region[1], h).min(h - 1));
    let (x1, y1) = (at(region[0] + region[2], w).clamp(x0 + 1, w), at(region[1] + region[3], h).clamp(y0 + 1, h));
    [x0, y0, x1, y1]
}

/// Part `region` (`[x, y, w, h]`, fractions) of `of` as it goes on screen at `size` pixels (no more than it has): the
/// SDR picture through the screen's profile, and its HDR one when `screen` asks for it.
pub(crate) fn part(
    of: &Rendered,
    region: [f32; 4],
    size: [usize; 2],
    screen: Option<Screen>,
    display: Option<&lcc_engine::display::Display>,
) -> (Rgba8, Option<Result<Part, String>>) {
    let from = pixels(region, of.sdr.width, of.sdr.height);
    let size = [size[0].min(from[2] - from[0]).max(1), size[1].min(from[3] - from[1]).max(1)];
    let mut sdr = cut(&of.sdr, from, size);
    let hdr = screen.zip(of.hdr.as_ref()).and_then(|(screen, hdr)| {
        let base = (!Arc::ptr_eq(&hdr.base, &of.sdr)).then(|| {
            let from = pixels(region, hdr.base.width, hdr.base.height);
            cut(&hdr.base, from, [size[0].min(from[2] - from[0]).max(1), size[1].min(from[3] - from[1]).max(1)])
        });
        let base = base.as_ref().unwrap_or(&sdr);
        if screen.skip {
            return Some(Err(NOT_TRIED.to_owned()));
        }
        let made = hdr.layer.screen_part(base, region, of.space, screen.headroom).and_then(|floats| {
            let texels =
                screen.texels.map(|h| lcc_engine::hdr_texture::encode_rgba16f(&floats, base.width, base.height, h).map(|t| (t, h))).transpose()?;
            Ok(Part { size: [base.width, base.height], floats, texels })
        });
        Some(made)
    });
    lcc_engine::export::to_srgb8(&mut sdr, of.space);
    if let Some(d) = display
        && let Err(e) = d.profile.from_srgb(&mut sdr)
    {
        log::warn!("display profile: {e}");
    }
    (sdr, hdr)
}

/// Put what was made into the texture of `slot` ([`FIT_SLOT`] or [`ZOOM_SLOT`]). Returns the texture, and the screen the
/// picture is now lit for: one only after a successful upload, or when there was nothing to upload. A failure is counted,
/// to be tried again ([`Tries`]).
pub(crate) fn light(app: &mut LccApp, slot: u8, made: Made, now: f64) -> (Option<TextureId>, Option<u32>) {
    let n = usize::from(slot == ZOOM_SLOT);
    let Some(hdr) = made.hdr else { return (None, made.screen) };
    let result = hdr.and_then(|part| upload(app, slot, part));
    let Some(tries) = app.export_picture.tries.get_mut(n) else { return (None, None) };
    match result {
        Ok(tex) => {
            *tries = Tries::default();
            (Some(tex), made.screen)
        }
        Err(e) => {
            if e != NOT_TRIED {
                log::warn!("export preview HDR: {e}");
                tries.note(made.what, now);
            }
            (None, None)
        }
    }
}

fn upload(app: &mut LccApp, slot: u8, part: Part) -> Result<TextureId, String> {
    let Some(out) = app.services.hdr_output.as_mut() else { return Err("there is no HDR output".to_owned()) };
    let [w, h] = part.size;
    let taken = part.texels.and_then(|(texels, headroom)| out.upload_texels(slot, w, h, &texels, headroom));
    // (texels refused, as when the headroom has just changed: the floats go up, as the output's contract says)
    let tex = match taken {
        Some(tex) => tex,
        None => out.upload(slot, w, h, &part.floats),
    };
    if let Some(uploaded) = app.export_picture.uploaded.get_mut(usize::from(slot == ZOOM_SLOT)) {
        *uploaded = true;
    }
    tex
}

/// Free the HDR textures nothing shows any more.
pub(crate) fn tidy(app: &mut LccApp) {
    let fit = app.export_picture.shown.as_ref().is_some_and(|s| s.hdr.is_some());
    let zoom = app.export_picture.detail.window.as_ref().is_some_and(|w| w.hdr.is_some());
    let Some(out) = app.services.hdr_output.as_mut() else { return };
    for ((uploaded, shown), slot) in app.export_picture.uploaded.iter_mut().zip([fit, zoom]).zip([FIT_SLOT, ZOOM_SLOT]) {
        if *uploaded && !shown {
            out.release(slot);
            *uploaded = false;
        }
    }
}
