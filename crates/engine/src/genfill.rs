//! Generative fill, the session's side (`docs/generative-fill.md`).
//!
//! * **Patches on disk.** A generated variation is a `.lcpatch` file in the library's `genfill`
//!   folder (`genfill/<photo id>/<generation id>-<n>.lcpatch`), never in the catalog or XMP; the
//!   spot's [`GenFill`] refers to it. Renders get the files through [`Session::genfill_store`]
//!   ([`GenStore`]), read on the render thread and kept in a small shared cache. A missing or
//!   damaged file renders the spot as a content-aware Fill and the panel offers Generate again.
//! * **Generating**: a send to a service goes through [`crate::genfill_send`] only: planned from
//!   the full-size photo, shown, and started by the person's press. The plan cuts the context crop
//!   around each spot ([`plan`]) and encodes it with the fixed transform ([`Neutral`]); the run
//!   brings the results back to linear as-shot light, matches them to the photo around the hole
//!   and writes the patches.
//! * **Keys and consent** live in the app's settings folder (see [`lcc_genfill::cloud::keys`]).
//! * **A paid result is never lost** (test note 5). Each generation's patches and a small record of it
//!   (`<id>.json`: the stroke it was made for, the service, the prompt) are written before it is shown. A finished
//!   generation always lands on a spot, also when the spot was edited, moved or deleted meanwhile. Generate Again
//!   keeps the spot's earlier generations among its variations. A spot that shows a fill is not moved or resized
//!   by accident (its brush size is the next stroke's); one moved before this was so can be put back
//!   ([`lcc_develop::Spot::put_back`]). Every generation in the library's folder can be restored
//!   ([`Session::genfill_results`], [`Session::genfill_restore`]). A generation that failed after the service
//!   accepted it is fetched, not paid for again, when it is tried again within a few minutes ([`Resume`]), Fill
//!   Edges too.

#[cfg(not(target_arch = "wasm32"))]
use crate::genfill_upload::{Scrub, Turn};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError};

use lcc_catalog::{Photo, PhotoId};
use lcc_develop::{DevelopSettings, GenFill, GenStroke, Spot, SpotMode};
use lcc_genfill::PatchLayer;
#[cfg(not(target_arch = "wasm32"))]
use lcc_genfill::patch::PatchInfo;
use lcc_geom::Point;
use lcc_pipeline::genpatch::{GenStore, PatchSource};
#[cfg(not(target_arch = "wasm32"))]
use lcc_raster::{Plane, Rgb32f};

/// Whether a saved choice names a service that is no longer offered.
pub use lcc_genfill::retired;

/// The store of the services' keys, writing as the app writes a secret.
#[cfg(not(target_arch = "wasm32"))]
pub fn key_store(path: Option<PathBuf>) -> lcc_genfill::cloud::keys::KeyStore {
    lcc_genfill::cloud::keys::KeyStore::new(path, lcc_catalog::safe_file::write_atomic_private)
}

/// Name of the folder (in the library) the patches are kept in.
pub const DIR: &str = lcc_catalog::library_files::GENFILL_DIR;
/// Most variations one Generate makes.
pub const MAX_VARIATIONS: u32 = 4;
/// Most requests one Generate sends (one per variation for some services).
pub const MAX_REQUESTS: u32 = 16;
/// What a generation says, before anything is sent, when its area can't go in one request at
/// [`MIN_SCALE`] or more (decided wording: a fill is never sent in pieces).
pub const TOO_LARGE: &str = "The model can't take an area this large. Please select a smaller area.";
/// The lowest resolution (sent size ÷ native size) a fill is sent at: a larger area would come back
/// too soft to use, and is refused with [`TOO_LARGE`] instead.
pub const MIN_SCALE: f64 = 0.5;
/// Largest patch file read.
const MAX_FILE: u64 = 1 << 30;
/// Bytes of patches kept in memory.
const CACHE_BYTES: usize = 1 << 30;

/// Patch files read so far, by path (`None`: missing or unreadable, re-checked after a while).
#[derive(Default)]
pub struct PatchCache {
    map: Mutex<HashMap<PathBuf, (Option<Arc<PatchLayer>>, web_time::Instant)>>,
}

impl PatchCache {
    fn get(&self, path: &Path) -> Option<Arc<PatchLayer>> {
        let mut map = self.map.lock().unwrap_or_else(PoisonError::into_inner);
        // answers are re-checked every few seconds: a file that appears or goes (deleted, an offline
        // drive) is noticed
        if let Some((hit, at)) = map.get_mut(path) {
            if at.elapsed().as_secs() < 3 {
                return hit.clone();
            }
            if hit.is_some() && path.is_file() {
                *at = web_time::Instant::now();
                return hit.clone();
            }
        }
        let read = read_patch(path).ok().map(Arc::new);
        let used: usize = map.values().filter_map(|(l, _)| l.as_ref()).map(|l| l.bytes()).sum();
        if used + read.as_ref().map_or(0, |l| l.bytes()) > CACHE_BYTES {
            map.clear();
        }
        map.insert(path.to_path_buf(), (read.clone(), web_time::Instant::now()));
        read
    }

    pub fn forget(&self, path: &Path) {
        self.map.lock().unwrap_or_else(PoisonError::into_inner).remove(path);
    }
}

/// Most bytes a generation's record may have.
const MAX_RECORD_BYTES: u64 = 16 * 1024 * 1024;
/// Most bytes the consent file may have.
const MAX_CONSENT_BYTES: u64 = 64 * 1024;
/// Which description of what is sent to a service a consent was given to. Raise it when the description is corrected or
/// more is sent: a consent to an earlier one is asked again, at the next send. Turning on the model on this computer
/// sends nothing, so it is not asked again.
const CONSENT_TEXT: u32 = 2;

/// Read a generation's record (`None`: missing or unreadable).
pub fn read_record(path: &Path) -> Option<Record> {
    serde_json::from_slice(&lcc_readcap::read(path, MAX_RECORD_BYTES).ok()?).ok()
}

/// Read a patch file (size-capped; a damaged file is an error).
pub fn read_patch(path: &Path) -> Result<PatchLayer, String> {
    let bytes = lcc_readcap::read(path, MAX_FILE).map_err(|e| match e {
        lcc_readcap::ReadError::TooLarge(_) => "patch file too large".to_string(),
        e => e.to_string(),
    })?;
    PatchLayer::from_bytes(&bytes).map_err(|e| e.to_string())
}

/// The patches of one photo, for renders.
struct PhotoPatches {
    dir: PathBuf,
    cache: Arc<PatchCache>,
}

impl PatchSource for PhotoPatches {
    fn patch(&self, id: &str, variant: u32) -> Option<Arc<PatchLayer>> {
        if !GenFill::valid_id(id) {
            return None;
        }
        self.cache.get(&self.dir.join(format!("{id}-{variant}.lcpatch")))
    }
    fn edge_patch(&self, id: &str, variant: u32) -> Option<Arc<PatchLayer>> {
        if !GenFill::valid_id(id) {
            return None;
        }
        self.cache.get(&self.dir.join(crate::expand::EDGE_DIR).join(format!("{id}-{variant}.lcpatch")))
    }
}

/// Whether `provider` is the model on this computer.
fn is_local(provider: &str) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    return lcc_genfill::cloud::Provider::Local.info().id == provider;
    #[cfg(target_arch = "wasm32")]
    {
        let _ = provider;
        false
    }
}

/// A session's own folder name (a new generation id).
#[derive(Clone, Debug)]
pub struct Scratch(pub String);

impl Default for Scratch {
    fn default() -> Self {
        // (no process ids in the web build, nor generative fill)
        #[cfg(not(target_arch = "wasm32"))]
        return Scratch(new_id(0));
        #[cfg(target_arch = "wasm32")]
        return Scratch("web".into());
    }
}

/// What the user agreed to, per provider (`provider id → date`), and to which description ([`CONSENT_TEXT`]; absent in
/// a consent from before they were numbered).
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
struct ConsentFile {
    accepted: BTreeMap<String, String>,
    #[serde(default)]
    text: BTreeMap<String, u32>,
}

/// Where a generation stands.
#[derive(Clone, Debug, PartialEq)]
pub enum JobState {
    Running { done: u32, total: u32 },
    Done,
    Failed(String),
    Cancelled,
}

/// What a finished generation made.
#[derive(Clone, Debug)]
pub struct Generated {
    pub fill: GenFill,
    pub warnings: Vec<String>,
}

/// A removal that was refused until the user confirms it (a mask over a tenth of the photo, or one nobody
/// named): the app asks `question` and, on yes, runs `spot.fromMask` with `confirm`.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingRemoval {
    pub mask: u32,
    /// `fill` or `generate`.
    pub mode: String,
    pub question: String,
}

/// The prompt as sent: trimmed. `mode` decides its meaning (`Intent::of`): never guessed from the words.
pub fn effective_prompt(prompt: &str) -> String {
    // the button decides (Remove edits by instruction, Generate paints the description): the words are never guessed at
    prompt.trim().to_string()
}

/// The session's generative fill state.
#[derive(Default)]
pub struct GenfillState {
    /// Planning a send, and the planned one waiting for its press.
    pub send: crate::genfill_send::SendState,
    /// Areas of the last run that failed, with the error (stroke key, message).
    pub failed: Vec<(u64, String)>,
    /// What trying the last run's failed and unsent areas again would send.
    pub(crate) retry: Option<(crate::genfill_send::Wanted, Vec<Vec<String>>)>,
    /// The removal waiting for the user's yes ([`PendingRemoval`]).
    pub pending_removal: Option<PendingRemoval>,
    #[cfg(not(target_arch = "wasm32"))]
    pub keys: lcc_genfill::cloud::keys::KeyStore,
    pub(crate) consent_path: Option<PathBuf>,
    /// Consent given this session when there is no settings folder (tests, a disabled folder).
    consent_mem: ConsentFile,
    /// Run generations in the background and apply them in [`Session::genfill_poll`] (the app);
    /// otherwise `spot.generate` waits (CLI, MCP, tests).
    pub background: bool,
    /// A local mock server to send to instead of the providers (tests; `<PREFIX>_GENFILL_MOCK`
    /// does the same for a whole process). Only loopback addresses are accepted.
    pub mock: Option<String>,
    pub cache: Arc<PatchCache>,
    /// This session's own folder name for a library that is not on disk ([`Session::genfill_dir`]).
    pub scratch: Scratch,
    pub job: Option<Arc<crate::genfill_send::Job>>,
    /// The last finished job's warnings or error, for the panel.
    pub last: Option<Result<Generated, String>>,
}

/// The consent kept in `p` of at most `max` bytes (a FIFO or a device in its place is not opened): `None` when it can't be used.
fn read_consent(p: &Path, max: u64) -> Option<ConsentFile> {
    serde_json::from_slice(&lcc_readcap::read(p, max).ok()?).ok()
}

impl GenfillState {
    fn consent_file(&self) -> ConsentFile {
        let Some(p) = &self.consent_path else { return self.consent_mem.clone() };
        read_consent(p, MAX_CONSENT_BYTES).unwrap_or_default()
    }

    /// Whether an acceptance is on record, current or given to an earlier description: what can be withdrawn.
    pub fn accepted(&self, provider: &str) -> bool {
        self.consent_file().accepted.contains_key(provider)
    }

    /// Whether the user accepted the service terms, as now described, or explicitly enabled local generation.
    pub fn consented(&self, provider: &str) -> bool {
        let f = self.consent_file();
        f.accepted.contains_key(provider) && (is_local(provider) || f.text.get(provider).is_some_and(|&v| v >= CONSENT_TEXT))
    }

    /// Whether `provider` is ready to use: a service with the user's key, or this computer with its model installed.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn configured(&self, provider: lcc_genfill::cloud::Provider) -> bool {
        if provider.is_local() {
            self.consented(provider.info().id) && lcc_genfill::local::available()
        } else {
            self.keys.status(provider) != lcc_genfill::cloud::keys::KeySource::None
        }
    }

    /// What generating with `provider` needs before anything runs: the key (a service whose terms the user accepted), or
    /// nothing (this computer, once its model is installed and the build can run it). An error says what is missing.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn credentials(&self, provider: lcc_genfill::cloud::Provider) -> Result<String, String> {
        if provider.is_local() {
            if !lcc_onnxrt::compiled_in() {
                return Err("this build can't generate on this computer (it has no ONNX Runtime)".into());
            }
            if !lcc_genfill::local::available() {
                return Err("FLUX.2 klein is not installed: download it in Settings ▸ AI Models (about 6.7 GB)".into());
            }
            if !self.consented(provider.info().id) {
                return Err("Enable This computer in Settings ▸ Generative Fill first".into());
            }
            return Ok(String::new());
        }
        if !self.consented(provider.info().id) {
            return Err(format!("accept {}'s terms first (the consent dialog, or genfill.consent)", provider.info().name));
        }
        match self.keys.get(provider) {
            Ok(Some((k, _))) => Ok(k),
            Ok(None) => Err(lcc_genfill::cloud::GenError::NoKey.to_string()),
            // (a key that is set up but unusable is said as it is: another one is never used in its place)
            Err(problem) => Err(problem.to_string()),
        }
    }

    /// Where `provider`'s requests go: the session's mock, else what [`lcc_genfill::cloud::Endpoint::resolve`] says.
    /// What a command reports and what a request uses both come from here.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn endpoint(&self, provider: lcc_genfill::cloud::Provider) -> Result<lcc_genfill::cloud::Endpoint, String> {
        match &self.mock {
            Some(m) if !provider.is_local() => lcc_genfill::cloud::Endpoint::mock(m),
            _ => lcc_genfill::cloud::Endpoint::resolve(provider),
        }
    }

    pub fn set_consent(&mut self, provider: &str, accept: bool, today: &str) -> Result<(), String> {
        let mut f = self.consent_file();
        if accept {
            f.accepted.insert(provider.to_string(), today.to_string());
            f.text.insert(provider.to_string(), CONSENT_TEXT);
        } else {
            f.accepted.remove(provider);
            f.text.remove(provider);
        }
        match &self.consent_path {
            None => {
                self.consent_mem = f;
                Ok(())
            }
            Some(p) => {
                if let Some(d) = p.parent() {
                    std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
                }
                std::fs::write(p, serde_json::to_vec_pretty(&f).unwrap_or_default()).map_err(|e| format!("could not save the consent: {e}"))
            }
        }
    }

    pub fn running(&self) -> bool {
        self.job.as_ref().is_some_and(|j| matches!(j.state(), JobState::Running { .. }))
    }

    /// Where generative fill stands, as `genfill.status` and the control protocol's `ui.inspect`
    /// (`genfill`) report it: `{running, done, total, provider, photo, spot, last: {ok, warnings?,
    /// id?, error?} | null}`.
    pub fn status_json(&self) -> serde_json::Value {
        use serde_json::json;
        let (running, done, total) = match self.job.as_ref().map(|j| j.state()) {
            Some(JobState::Running { done, total }) => (true, done, total),
            _ => (false, 0, 0),
        };
        let last = match &self.last {
            Some(Ok(g)) => json!({"ok": true, "warnings": g.warnings, "id": g.fill.id}),
            Some(Err(e)) => json!({"ok": false, "error": e}),
            None => serde_json::Value::Null,
        };
        let job = self.job.as_ref();
        json!({"running": running, "done": done, "total": total, "provider": job.map(|j| j.provider.clone()), "photo": job.map(|j| j.photo.0), "spot": job.map(|j| j.area().0).filter(|i| *i != usize::MAX), "last": last})
    }
}

// Planning the crop

/// The hole of a spot in source pixels and how it is sent.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Plan {
    /// Source size (px) the plan is for.
    pub src_w: usize,
    pub src_h: usize,
    /// The stroke's dabs in source px: centre and hole radius (grown like Fill).
    pub dabs: Vec<(f64, f64, f64)>,
    /// Blend margin outside the hole and the ring of original pixels around it (px).
    pub feather: f64,
    pub ring: f64,
    pub opacity: f32,
    /// The patch rectangle (source px, `[x0, y0, x1, y1)`).
    pub rect: [usize; 4],
    /// What is sent: the one crop, in source px, with the size it is sent at.
    pub tile: Tile,
    /// Sent size ÷ native size (1 = native; below 1 the result is softer than the photo).
    pub scale: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Tile {
    /// `[x0, y0, x1, y1)` in source px.
    pub crop: [usize; 4],
    /// Blank around the crop where the canvas sent reaches past the photo: left, top, right, bottom (source px).
    pub pad: [usize; 4],
    /// The size the canvas (crop and padding) is sent at, before the person's Rotate.
    pub send: (usize, usize),
}

impl Tile {
    /// The size of the crop with its padding, in source px.
    pub fn canvas(&self) -> (usize, usize) {
        let [x0, y0, x1, y1] = self.crop;
        let [l, t, r, b] = self.pad;
        (x1.saturating_sub(x0) + l + r, y1.saturating_sub(y0) + t + b)
    }
}

/// `w × h` as a service that takes any size is sent it: no more than 3:1 (the short side is widened), each side a
/// multiple of 16 and at most `max`.
pub(crate) fn free_shape(w: usize, h: usize, max: usize) -> (usize, usize) {
    let (w, h) = (w.max(h.div_ceil(3)), h.max(w.div_ceil(3)));
    let step = |v: usize| (v.div_ceil(16).max(1) * 16).min(max);
    (step(w), step(h))
}

/// Provider limits for [`plan`].
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub max_side: usize,
    /// Fixed sizes (the crop is cut to the nearest aspect), or none.
    pub sizes: &'static [(u32, u32)],
}

impl Limits {
    /// `provider`'s limits.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn for_provider(provider: lcc_genfill::cloud::Provider) -> Limits {
        Limits { max_side: provider.info().max_side as usize, sizes: provider.info().sizes }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn smooth(e0: f64, e1: f64, x: f64) -> f64 {
    let t = ((x - e0) / (e1 - e0).max(1e-9)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Plan sending `spot` of a photo developed with `s` (orientation, lens corrections and geometry
/// place the stroke on the source), for a source of `src_w × src_h` px.
pub fn plan(
    spot: &Spot,
    s: &DevelopSettings,
    lens: Option<&lcc_develop::EmbeddedLens>,
    src_w: usize,
    src_h: usize,
    lim: Limits,
) -> Result<Plan, String> {
    if src_w < 16 || src_h < 16 {
        return Err("the photo is too small".into());
    }
    let frame = lcc_pipeline::geometry::Frame::with_lens(src_w, src_h, s, false, lens);
    let long = frame.ow.max(frame.oh);
    let r_t = spot.size * long;
    if !r_t.is_finite() || r_t <= 0.0 {
        return Err("the spot has no size".into());
    }
    let mut dabs = Vec::new();
    for p in spot.points.iter().take(20_000) {
        let c = lcc_pipeline::genpatch::transformed_to_source(&frame, *p);
        let ex = lcc_pipeline::genpatch::transformed_to_source(&frame, Point::new(p.x + r_t / frame.ow, p.y));
        let ey = lcc_pipeline::genpatch::transformed_to_source(&frame, Point::new(p.x, p.y + r_t / frame.oh));
        let r = (c.dist(ex) + c.dist(ey)) / 2.0;
        if c.x.is_finite() && c.y.is_finite() && r.is_finite() && r > 0.0 {
            dabs.push((c.x, c.y, r * f64::from(lcc_pipeline::spots::GROW) + 1.0));
        }
    }
    if dabs.is_empty() {
        return Err("the spot is outside the photo".into());
    }
    let r = dabs.iter().map(|d| d.2).fold(0.0f64, f64::max);
    let feather = (r * (0.08 + 0.25 * (spot.feather / 100.0).clamp(0.0, 1.0))).max(3.0);
    let ring = (r * 0.3).max(16.0);
    let pad = r + feather + ring;
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for (x, y, _) in &dabs {
        (x0, y0, x1, y1) = (x0.min(x - pad), y0.min(y - pad), x1.max(x + pad), y1.max(y + pad));
    }
    let clampx = |v: f64| v.clamp(0.0, src_w as f64) as usize;
    let clampy = |v: f64| v.clamp(0.0, src_h as f64) as usize;
    let rect = [clampx(x0.floor()), clampy(y0.floor()), clampx(x1.ceil()), clampy(y1.ceil())];
    if rect[2] <= rect[0] + 2 || rect[3] <= rect[1] + 2 {
        return Err("the spot is outside the photo".into());
    }
    let (rw, rh) = (rect[2] - rect[0], rect[3] - rect[1]);
    // the send size: a fixed size of the nearest aspect, or up to the provider's longest side
    let send_for = |w: usize, h: usize| -> (usize, usize) {
        match lim.sizes.iter().min_by(|a, b| {
            let ar = w as f64 / h.max(1) as f64;
            let da = (f64::from(a.0) / f64::from(a.1) / ar).ln().abs();
            let db = (f64::from(b.0) / f64::from(b.1) / ar).ln().abs();
            da.total_cmp(&db)
        }) {
            Some(&(a, b)) => (a as usize, b as usize),
            None => (w.min(lim.max_side), h.min(lim.max_side)),
        }
    };
    // context: the hole and a generous margin, as much as the provider takes at native size
    let ctx = (rw.max(rh) as f64 * 0.75).max(256.0) as usize;
    let want = (rw + 2 * ctx, rh + 2 * ctx);
    let minimum = (rw + 2 * 48, rh + 2 * 48);
    let (sw, sh) = send_for(want.0, want.1);
    let fits = |w: usize, h: usize| minimum.0 <= w && minimum.1 <= h;
    let crop_around = |cw: usize, ch: usize, cx: f64, cy: f64| -> [usize; 4] {
        let (cw, ch) = (cw.min(src_w), ch.min(src_h));
        let x0 = (cx - cw as f64 / 2.0).clamp(0.0, (src_w - cw) as f64) as usize;
        let y0 = (cy - ch as f64 / 2.0).clamp(0.0, (src_h - ch) as f64) as usize;
        [x0, y0, x0 + cw, y0 + ch]
    };
    let (cx, cy) = ((rect[0] + rect[2]) as f64 / 2.0, (rect[1] + rect[3]) as f64 / 2.0);
    let opacity = (spot.opacity / 100.0).clamp(0.0, 1.0) as f32;
    // a canvas around the area: the photo's pixels, and blank where it reaches past the photo (never resampled here)
    let tile = |canvas: (usize, usize), send: (usize, usize)| -> Tile {
        let crop = crop_around(canvas.0, canvas.1, cx, cy);
        let (dx, dy) = (canvas.0.saturating_sub(crop[2] - crop[0]), canvas.1.saturating_sub(crop[3] - crop[1]));
        Tile { crop, send, pad: [dx / 2, dy / 2, dx - dx / 2, dy - dy / 2] }
    };
    let free = lim.sizes.is_empty();
    if fits(sw, sh) {
        // native: a service with fixed sizes takes more or less context; one that takes any size, no more than the
        // photo has
        let canvas = if free { free_shape(sw.min(src_w), sh.min(src_h), lim.max_side) } else { (sw, sh) };
        return Ok(Plan { src_w, src_h, dabs, feather, ring, opacity, rect, tile: tile(canvas, canvas), scale: 1.0 });
    }
    // too big for one native crop: one downscaled crop, the area with a little context, sent
    // smaller (a softer patch). Never several pieces: below MIN_SCALE nothing is sent at all.
    let (need, (sw, sh)) = if free {
        let need = (minimum.0.max(minimum.1.div_ceil(3)), minimum.1.max(minimum.0.div_ceil(3)));
        let k = (lim.max_side as f64 / need.0.max(need.1) as f64).min(1.0);
        let at = |v: usize| (v as f64 * k).round() as usize;
        (need, free_shape(at(need.0), at(need.1), lim.max_side))
    } else {
        (minimum, send_for(minimum.0, minimum.1))
    };
    let k = (sw as f64 / need.0 as f64).min(sh as f64 / need.1 as f64).min(1.0);
    if k < MIN_SCALE {
        return Err(TOO_LARGE.into());
    }
    let canvas = ((sw as f64 / k).round() as usize, (sh as f64 / k).round() as usize);
    Ok(Plan { src_w, src_h, dabs, feather, ring, opacity, rect, tile: tile(canvas, (sw, sh)), scale: k })
}

impl Plan {
    /// Distance (px) from source pixel centre `(x, y)` to the nearest dab's hole edge (≤ 0 inside).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn field(&self) -> Plane {
        let [x0, y0, x1, y1] = self.rect;
        let (w, h) = (x1 - x0, y1 - y0);
        let mut d = Plane { width: w, height: h, data: vec![f32::MAX; w * h] };
        let reach = self.feather + self.ring + 2.0;
        for (cx, cy, r) in &self.dabs {
            let (ax, bx) = (((cx - r - reach).floor().max(x0 as f64)) as usize, ((cx + r + reach).ceil().min(x1 as f64)).max(0.0) as usize);
            let (ay, by) = (((cy - r - reach).floor().max(y0 as f64)) as usize, ((cy + r + reach).ceil().min(y1 as f64)).max(0.0) as usize);
            for y in ay..by {
                for x in ax..bx {
                    let v = ((x as f64 + 0.5 - cx).hypot(y as f64 + 0.5 - cy) - r) as f32;
                    if let Some(p) = d.data.get_mut((y - y0) * w + (x - x0))
                        && v < *p
                    {
                        *p = v;
                    }
                }
            }
        }
        d
    }
}

/// One area as it is uploaded, and what matching the reply needs.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct AreaUpload {
    /// The size of the picture and mask as sent.
    pub size: (usize, usize),
    pub rgb: Vec<u8>,
    pub mask: Vec<u8>,
    pub neutral: lcc_genfill::Neutral,
    /// The area (the plan's rect) of what was uploaded, at the source's resolution.
    pub base: Rgb32f,
    /// Where the patch must weigh nothing: past its own hole, pixels that are not the photo's own or lie in another
    /// area's hole.
    pub keep_out: Vec<bool>,
}

/// `w × h` pixels of `img` from `(x0, y0)`, reserved fallibly.
#[cfg(not(target_arch = "wasm32"))]
fn piece(img: &Rgb32f, (x0, y0): (usize, usize), (w, h): (usize, usize)) -> Result<Rgb32f, String> {
    let mut data = Vec::new();
    w.checked_mul(h)
        .filter(|n| data.try_reserve_exact(*n).is_ok())
        .ok_or_else(|| format!("not enough memory to fill a {w}×{h} area; paint a smaller area"))?;
    for y in y0..y0 + h {
        for x in x0..x0 + w {
            data.push(img.data.get(y * img.width + x).copied().unwrap_or_default());
        }
    }
    Ok(Rgb32f { width: w, height: h, data })
}

/// What plan `p` uploads of `src`: the one builder of an area's picture, for the send and for its preview. `stroke` is
/// the key of the spot it was planned for.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn area_upload(src: &Rgb32f, p: &Plan, scrub: &Scrub, stroke: u64) -> Result<AreaUpload, String> {
    let t = &p.tile;
    let [x0, y0, x1, y1] = t.crop;
    let (w, h) = (x1.saturating_sub(x0).max(1), y1.saturating_sub(y0).max(1));
    let mut region = piece(src, (x0, y0), (w, h))?;
    let field = p.field();
    let [rx0, ry0, rx1, ry1] = p.rect;
    // what the person painted, with its blend margin
    let reach = p.feather + 2.0;
    let painted = |i: usize| {
        let (x, y) = (x0 + i % w, y0 + i / w);
        x >= rx0 && y >= ry0 && x < rx1 && y < ry1 && field.data.get((y - ry0) * field.width + (x - rx0)).is_some_and(|d| f64::from(*d) < reach)
    };
    let altered = scrub.apply(&mut region, (x0 as f64, y0 as f64), 1.0, &painted, Some(stroke))?;
    // the encoding is measured on the photo's own pixels
    let own: Vec<[f32; 3]> = region.data.iter().zip(&altered).filter(|(_, a)| !**a).map(|(p, _)| *p).collect();
    let neutral = lcc_genfill::Neutral::for_crop(&Rgb32f { width: own.len(), height: 1, data: own });

    let (rw, rh) = (rx1 - rx0, ry1 - ry0);
    let offset = (rx0.saturating_sub(x0), ry0.saturating_sub(y0));
    let base = piece(&region, offset, (rw, rh))?;
    let others = scrub.other_holes(Some(stroke), (rx0 as f64, ry0 as f64), 1.0, rw, rh);
    let keep_out = (0..rw * rh)
        .map(|i| {
            let j = (offset.1 + i / rw.max(1)) * w + offset.0 + i % rw.max(1);
            let not_own = altered.get(j) == Some(&true) || others.get(i) == Some(&true);
            not_own && field.data.get(i).is_some_and(|d| *d > 0.0)
        })
        .collect();

    // onto the canvas, at the size sent, as the person sees it
    let (cw, ch) = t.canvas();
    let mut canvas = region;
    if t.pad != [0; 4] {
        let mean = crate::genfill_upload::mean_of(&canvas, |i| altered.get(i) == Some(&false));
        let [l, top, ..] = t.pad;
        canvas = Rgb32f::from_fn(cw, ch, |x, y| {
            let inside = x >= l && y >= top && x - l < w && y - top < h;
            if inside { canvas.data.get((y - top) * w + (x - l)).copied().unwrap_or(mean) } else { mean }
        });
    }
    let sized =
        if (cw, ch) == t.send { canvas } else { lcc_raster::resample::resize(&canvas, t.send.0, t.send.1, lcc_raster::resample::Filter::Mitchell) };
    let turn = scrub.turn();
    let picture = turn.turn(sized);
    let mask = turn.turn(lcc_raster::Image { width: t.send.0, height: t.send.1, data: tile_mask(p, &field, t) });
    Ok(AreaUpload { size: (picture.width, picture.height), rgb: neutral.encode(&picture), mask: mask.data, neutral, base, keep_out })
}

/// The mask of the crop at its send size (255 = generate): the hole's pixels.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn tile_mask(p: &Plan, field: &Plane, t: &Tile) -> Vec<u8> {
    let (cw, ch) = t.canvas();
    let (cw, ch) = (cw as f64, ch as f64);
    // the canvas's top left corner on the source
    let (left, top) = (t.crop[0] as f64 - t.pad[0] as f64, t.crop[1] as f64 - t.pad[1] as f64);
    let (sw, sh) = t.send;
    let mut m = vec![0u8; sw * sh];
    let [rx0, ry0, rx1, ry1] = p.rect;
    // a send pixel is masked when any source pixel under it is in the hole (so nothing is missed)
    let k = (cw / sw as f64).max(ch / sh as f64).max(1.0);
    for y in 0..sh {
        for x in 0..sw {
            let (sx, sy) = (left + (x as f64 + 0.5) * cw / sw as f64, top + (y as f64 + 0.5) * ch / sh as f64);
            let (ix, iy) = (sx as usize, sy as usize);
            if sx < 0.0 || sy < 0.0 || ix < rx0 || iy < ry0 || ix >= rx1 || iy >= ry1 {
                continue;
            }
            let d = field.data.get((iy - ry0) * field.width + (ix - rx0)).copied().unwrap_or(f32::MAX);
            if f64::from(d) < k + 1.0
                && let Some(v) = m.get_mut(y * sw + x)
            {
                *v = 255;
            }
        }
    }
    m
}

/// The most memory one variation's copy of the filled area may take (2 GiB: a 170 MP area).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const MAX_VARIATION_BYTES: usize = 2 << 30;

/// A copy of `base` for one variation to be pasted into, or an error when it is past
/// [`MAX_VARIATION_BYTES`] or can't be reserved (never an allocation abort).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn variation_canvas(base: &Rgb32f) -> Result<Rgb32f, String> {
    let too_big = || format!("not enough memory to fill a {}×{} area; paint a smaller area", base.width, base.height);
    let pixels = base.width.checked_mul(base.height).filter(|n| *n == base.data.len());
    if pixels.and_then(|n| n.checked_mul(std::mem::size_of::<[f32; 3]>())).is_none_or(|b| b > MAX_VARIATION_BYTES) {
        return Err(too_big());
    }
    let mut data = Vec::new();
    data.try_reserve_exact(base.data.len()).map_err(|_| too_big())?;
    data.extend_from_slice(&base.data);
    Ok(Rgb32f { width: base.width, height: base.height, data })
}

#[cfg(not(target_arch = "wasm32"))]
/// One request's results for a tile: decoded to linear light at the crop's native size.
pub(crate) fn receive(img: &lcc_genfill::cloud::Image, neutral: lcc_genfill::Neutral, t: &Tile, turn: Turn) -> Option<Rgb32f> {
    let lin = turn.back(neutral.decode(img.width, img.height, &img.rgb)?);
    Some(to_native(lin, t))
}

/// A result at its crop's native size, without the canvas's padding. Sent smaller, the model's own grain comes back
/// enlarged as blotches: it is smoothed away (the photo's own grain is added when the patch renders).
#[cfg(not(target_arch = "wasm32"))]
fn to_native(lin: Rgb32f, t: &Tile) -> Rgb32f {
    let (cw, ch) = t.canvas();
    let full = if (lin.width, lin.height) == (cw, ch) {
        lin
    } else {
        let up = lcc_raster::resample::resize(&lin, cw, ch, lcc_raster::resample::Filter::Mitchell);
        let k = (t.send.0 as f64 / cw.max(1) as f64).min(t.send.1 as f64 / ch.max(1) as f64);
        if k < 0.9 && k > 0.0 { lcc_raster::blur::gaussian(&up, (0.8 / k) as f32) } else { up }
    };
    if t.pad == [0; 4] {
        return full;
    }
    let [x0, y0, x1, y1] = t.crop;
    let [l, top, ..] = t.pad;
    Rgb32f::from_fn(x1.saturating_sub(x0), y1.saturating_sub(y0), |x, y| full.data.get((y + top) * cw + x + l).copied().unwrap_or_default())
}

#[cfg(not(target_arch = "wasm32"))]
/// Paste the result into the working patch `gen` (rect-sized) where the hole and its margin are.
pub(crate) fn paste(p: &Plan, field: &Plane, t: &Tile, res: &Rgb32f, gen_img: &mut Rgb32f) {
    let [rx0, ry0, rx1, ry1] = p.rect;
    // the whole ring `finish` measures the match over: a part left as the original would read as already matching
    let reach = (p.feather + p.ring) as f32;
    for y in t.crop[1].max(ry0)..t.crop[3].min(ry1) {
        for x in t.crop[0].max(rx0)..t.crop[2].min(rx1) {
            let i = (y - ry0) * gen_img.width + (x - rx0);
            if field.data.get(i).is_some_and(|d| *d < reach)
                && let (Some(g), Some(v)) = (gen_img.data.get_mut(i), res.data.get((y - t.crop[1]) * res.width + (x - t.crop[0])))
            {
                *g = *v;
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
/// The finished patch of one variation: matched to the photo, with its blend weight.
pub(crate) fn finish(
    orig: &Rgb32f,
    p: &Plan,
    field: &Plane,
    mut gen_img: Rgb32f,
    provider: &str,
    neutral: lcc_genfill::Neutral,
    keep_out: &[bool],
) -> Result<PatchLayer, String> {
    let [rx0, ry0, rx1, ry1] = p.rect;
    let kept_out = |i: usize| keep_out.get(i) == Some(&true);
    let area: Vec<bool> = field.data.iter().map(|d| f64::from(*d) < p.feather).collect();
    // (the match is measured on the photo's own pixels)
    let ring: Vec<bool> =
        field.data.iter().enumerate().map(|(i, d)| f64::from(*d) >= p.feather && f64::from(*d) < p.feather + p.ring && !kept_out(i)).collect();
    let _ = lcc_genfill::matching::match_to_surroundings(&mut gen_img, orig, &area, &ring);
    // outside the blend area the patch is the photo itself (its weight is 0 there)
    for (i, a) in area.iter().enumerate() {
        if !a && let (Some(g), Some(o)) = (gen_img.data.get_mut(i), orig.data.get(i)) {
            *g = *o;
        }
    }
    let alpha = Plane {
        width: field.width,
        height: field.height,
        data: field
            .data
            .iter()
            .enumerate()
            .map(|(i, d)| if kept_out(i) { 0.0 } else { ((1.0 - smooth(0.0, p.feather, f64::from(*d))) as f32) * p.opacity })
            .collect(),
    };
    let (sw, sh) = (p.src_w as f64, p.src_h as f64);
    let info = PatchInfo {
        rect: [rx0 as f64 / sw, ry0 as f64 / sh, rx1 as f64 / sw, ry1 as f64 / sh],
        source_w: p.src_w as u32,
        source_h: p.src_h as u32,
        scale: p.scale,
        provider: provider.to_string(),
        neutral,
        ..Default::default()
    };
    PatchLayer::new(info, gen_img, alpha).map_err(|e| e.to_string())
}

/// Write `layer` to `path` (a temporary name, then renamed).
pub fn write_patch(path: &Path, layer: &PatchLayer) -> Result<(), String> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("could not create the generative fill folder: {e}"))?;
    }
    let tmp = path.with_extension("lcpatch.tmp");
    std::fs::write(&tmp, layer.to_bytes()).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("could not save the generated patch: {e}")
    })?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("could not save the generated patch: {e}")
    })
}

/// Write a generation's record (a temporary name, then renamed).
pub fn write_record(path: &Path, r: &Record) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(r).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, path)).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("could not save the generated fill's record: {e}")
    })
}

/// Most generations listed for one photo.
const MAX_LISTED: usize = 256;

/// A generation found in a photo's folder ([`Session::genfill_results`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub id: String,
    pub variants: u32,
    pub provider: String,
    pub prompt: String,
    /// Seconds since 1970 (the file's time when there is no record).
    pub made: u64,
    /// The spot that keeps it (shown or among its earlier generations), if any.
    pub spot: Option<usize>,
    /// Whether that spot shows it now.
    pub shown: bool,
}

/// A new generation id: 16 hex digits from the time, the process and a counter.
pub fn new_id(salt: u64) -> String {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let t = web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
    let mut h = 0xcbf2_9ce4_8422_2325u64
        ^ t
        ^ salt.rotate_left(17)
        ^ u64::from(std::process::id()) << 40
        ^ N.fetch_add(1, Ordering::Relaxed).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    h = (h ^ (h >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h = (h ^ (h >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    format!("{:016x}", h ^ (h >> 31))
}

/// The record of a generation kept next to its patches (`<id>.json`), so it can be restored onto the photo
/// whatever happened to its spot.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Record {
    pub fill: GenFill,
    /// When it was made (seconds since 1970).
    #[serde(default)]
    pub made: u64,
}

/// Name of generation `id`'s record file.
pub fn record_name(id: &str) -> String {
    format!("{id}.json")
}

/// Generative fill's settings files: keys and accepted terms.
pub(crate) const GENFILL_FILES: [&str; 2] = ["genfill-keys.json", "genfill-consent.json"];

/// Copy each [`GENFILL_FILES`] entry `current` lacks from the first legacy folder having it (errors: set up again).
pub fn migrate_genfill_files(current: &Path, legacy: &[PathBuf]) {
    for name in GENFILL_FILES {
        let _ = lcc_brand::migrate_private_file_from(current, legacy, name);
    }
}

impl crate::Session {
    /// Keep API keys and consent in the app's settings folder ([`crate::config::config_dir`]).
    pub fn with_default_genfill(mut self) -> Self {
        let dir = crate::config::config_dir();
        // keys/consent from a previous name come along (never overwriting), else the service shows as not set up;
        // only in the user's own settings folder (not an override or portable one).
        if let (Some(d), Some(own)) = (&dir, lcc_brand::settings_dir())
            && *d == own
        {
            migrate_genfill_files(d, &lcc_brand::legacy_settings_dirs());
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.genfill.keys = key_store(dir.as_ref().map(|d| d.join("genfill-keys.json")));
        }
        self.genfill.consent_path = dir.map(|d| d.join("genfill-consent.json"));
        self
    }

    /// The folder photo `id`'s patches are kept in: the library's `genfill/<id>`, or (a library
    /// that is not on disk) a folder of this session's in the system's temporary folder (photo ids of
    /// libraries that are not on disk repeat, so their fills must not meet).
    pub fn genfill_dir(&self, id: PhotoId) -> PathBuf {
        let root = self
            .library
            .as_ref()
            .filter(|l| l.on_disk)
            .map(|l| l.dir.join(DIR))
            .unwrap_or_else(|| std::env::temp_dir().join("lcc-genfill").join(&self.genfill.scratch.0));
        root.join(id.0.to_string())
    }

    /// How many photos other than `id` have generative fill requests still on record. Reads only.
    pub fn genfill_other_on_record(&self, id: PhotoId) -> usize {
        let dir = self.genfill_dir(id);
        let Some(entries) = dir.parent().and_then(|root| std::fs::read_dir(root).ok()) else { return 0 };
        let has_records = |d: PathBuf| {
            std::fs::read_dir(d.join("requests"))
                .is_ok_and(|mut files| files.any(|f| f.is_ok_and(|f| f.file_name().to_string_lossy().ends_with(".plan.json"))))
        };
        entries.filter_map(Result::ok).filter(|e| e.path() != dir && has_records(e.path())).count()
    }

    /// The patches photo `p` shows, for its renders (`None` when no spot shows one).
    pub fn genfill_store(&self, p: &Photo) -> Option<GenStore> {
        if !p.develop.spots.iter().any(|s| s.shown_gen().is_some()) && p.develop.shown_edge_fill().is_none() {
            return None;
        }
        Some(GenStore(Arc::new(PhotoPatches { dir: self.genfill_dir(p.id), cache: self.genfill.cache.clone() })))
    }

    /// Whether spot `index` of photo `id` shows a patch that can't be read (missing file).
    pub fn genfill_missing(&self, id: PhotoId, index: usize) -> bool {
        let Some(p) = self.catalog.photo(id) else { return false };
        let Some(g) = p.develop.spots.get(index).and_then(|s| s.shown_gen()) else { return false };
        !self.genfill_dir(id).join(g.file_name(g.variant)).is_file()
    }

    /// The first crop generating spot `index` with `provider` would send, as it is sent (8-bit,
    /// through the fixed transform) and its mask, from the photo's preview-size source (the
    /// framing is the real one; the real crop has the photo's full resolution).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn genfill_preview(
        &mut self,
        id: PhotoId,
        index: usize,
        provider: lcc_genfill::cloud::Provider,
    ) -> Result<(usize, usize, Vec<u8>, Vec<u8>), String> {
        let p = self.catalog.photo(id).ok_or("no such photo")?.clone();
        let spot = p.develop.spots.get(index).cloned().ok_or("no such spot")?;
        let src = self.source_now(id, crate::media::SourceLevel::Preview)?;
        // the native plan, scaled to this source (so the framing is the one that will be sent)
        let (nw, nh) = (p.width.max(1) as usize, p.height.max(1) as usize);
        let lim = Limits::for_provider(provider);
        let native = plan(&spot, &p.develop, crate::media::render_lens(&p), nw, nh, lim)?;
        let k = src.width as f64 / nw as f64;
        let sc = |v: usize, max: usize| ((v as f64 * k).round() as usize).min(max);
        let mut small = native.clone();
        small.src_w = src.width;
        small.src_h = src.height;
        small.dabs = native.dabs.iter().map(|(x, y, r)| (x * k, y * k, r * k)).collect();
        small.feather *= k;
        small.ring *= k;
        small.rect = [sc(native.rect[0], src.width), sc(native.rect[1], src.height), sc(native.rect[2], src.width), sc(native.rect[3], src.height)];
        small.tile = {
            let t = &native.tile;
            let crop = [sc(t.crop[0], src.width), sc(t.crop[1], src.height), sc(t.crop[2], src.width), sc(t.crop[3], src.height)];
            let pad = t.pad.map(|v| (v as f64 * k).round() as usize);
            let (cw, ch) = Tile { crop, pad, send: t.send }.canvas();
            // at most the crop's own pixels at this size (a preview is never upscaled)
            let f = (cw as f64 / t.send.0 as f64).min(ch as f64 / t.send.1 as f64).min(1.0);
            let send = (((t.send.0 as f64 * f).round() as usize).max(1), ((t.send.1 as f64 * f).round() as usize).max(1));
            Tile { crop, pad, send }
        };
        let store = self.genfill_store(&p);
        let stroke = spot.stroke_key();
        let scrub = Scrub::new(src.width, src.height, &p.develop, crate::media::render_lens(&p), store.as_ref(), !provider.is_local())?;
        let up = area_upload(&src, &small, &scrub, stroke)?;
        Ok((up.size.0, up.size.1, up.rgb, up.mask))
    }

    /// Accept (or withdraw) `provider`'s terms.
    pub fn genfill_consent(&mut self, provider: &str, accept: bool) -> Result<(), String> {
        let today: String = (self.clock)().chars().take(10).collect();
        self.genfill.set_consent(provider, accept, &today)?;
        if !accept {
            self.edge_fill_stop_sending(provider);
            // turned off: what this computer is making stops (it would load the model again for its next area), and the
            // model's memory is given back
            #[cfg(not(target_arch = "wasm32"))]
            if is_local(provider) {
                if let Some(j) = self.genfill.job.as_ref().filter(|j| j.provider == provider && self.genfill.running()) {
                    j.cancel();
                }
                self.edge_fill_stop_local();
                lcc_genfill::local::unload();
            }
        }
        Ok(())
    }

    /// The photo's Generate spots that have no fill yet (their index and stroke), `first` excluded: what Generate on
    /// several areas sends after it.
    pub fn genfill_waiting(&self, id: PhotoId, first: usize) -> Vec<(usize, u64)> {
        let Some(d) = self.develop_of(id) else { return Vec::new() };
        d.spots
            .iter()
            .enumerate()
            .filter(|(i, s)| *i != first && s.mode == SpotMode::Generate && s.generated.is_none() && !s.points.is_empty())
            .map(|(i, s)| (i, s.stroke_key()))
            .collect()
    }

    /// Put a finished generation on its spot (one undo step). It always lands: on the spot it was made for, wherever
    /// that spot went meanwhile (spots added or deleted before it), else back on its stroke (the spot was moved or
    /// resized meanwhile), else on a spot of its own again (the spot was deleted). Generate Again keeps the spot's
    /// earlier generations. Returns a note when the spot had changed.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn genfill_apply(&mut self, photo: PhotoId, at: usize, stroke: u64, spot_at: &Spot, fill: &GenFill) -> Result<Option<String>, String> {
        let mut d = (*self.develop_of(photo).ok_or("the photo is gone")?).clone();
        let same = |s: &Spot| s.stroke_key() == stroke && s.mode == SpotMode::Generate;
        let found = d
            .spots
            .get(at)
            .filter(|s| same(s))
            .map(|_| at)
            .or_else(|| d.spots.iter().position(same))
            .or_else(|| d.spots.get(at).filter(|s| s.mode == SpotMode::Generate).map(|_| at));
        let (index, note) = match found {
            Some(i) if d.spots.get(i).is_some_and(same) => (i, None),
            Some(i) => (i, Some("The spot was changed while it was generating: it is back where the fill was made.".to_string())),
            None => {
                d.spots.push(Spot { mode: SpotMode::Generate, generated: None, ..spot_at.clone() });
                (d.spots.len() - 1, Some("The spot was removed while it was generating: it is back with its fill.".to_string()))
            }
        };
        let sp = d.spots.get_mut(index).ok_or("the spot is gone")?;
        sp.mode = SpotMode::Generate;
        sp.generated = Some(match &sp.generated {
            Some(prev) => {
                let mut next = prev.followed_by(fill.clone());
                next.earlier.retain(|e| e.id != next.id);
                next.place = next.earlier.len() as u32;
                next
            }
            None => fill.clone(),
        });
        sp.put_back();
        self.set_develop(photo, d, "Generative Fill").map_err(|e| e.to_string())?;
        if self.active() == Some(photo) && note.is_some() {
            self.active_spot = Some(index);
        }
        Ok(note)
    }

    /// Put a fill fetched from a record on its spot, unless the spot has moved on since it was sent: gone, or given
    /// another generation. `sent` is the spot as it was then.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn genfill_land(&mut self, photo: PhotoId, at: usize, stroke: u64, sent: &Spot, fill: &GenFill) -> Result<Option<String>, String> {
        const KEPT: &str = "the spot has changed since: the fill is kept, and Restore puts it back";
        let mut d = (*self.develop_of(photo).ok_or("the photo is gone")?).clone();
        let same = |s: &Spot| s.stroke_key() == stroke && s.mode == SpotMode::Generate;
        let found = d.spots.get(at).filter(|s| same(s)).map(|_| at).or_else(|| d.spots.iter().position(same));
        let Some(index) = found else { return Ok(Some(KEPT.to_string())) };
        let spot = d.spots.get_mut(index).ok_or("the spot is gone")?;
        match &mut spot.generated {
            // some of its variations were already there: the others join them, and the one shown stays
            Some(g) if g.id == fill.id => g.variants = fill.variants,
            Some(g) if g.earlier.iter().any(|e| e.id == fill.id) => {
                for e in g.earlier.iter_mut().filter(|e| e.id == fill.id) {
                    e.variants = fill.variants;
                }
            }
            _ => {
                let then: Vec<String> = sent.generated.as_ref().map(|g| g.generations().into_iter().map(|g| g.id).collect()).unwrap_or_default();
                let now = spot.generated.as_ref().map(|g| g.generations()).unwrap_or_default();
                if now.iter().any(|g| !then.contains(&g.id)) {
                    return Ok(Some(KEPT.to_string()));
                }
                return self.genfill_apply(photo, index, stroke, sent, fill);
            }
        }
        self.set_develop(photo, d, "Generative Fill").map_err(|e| e.to_string())?;
        Ok(None)
    }

    /// The generations in photo `id`'s folder, newest first: each one's record, and the spot that keeps it.
    pub fn genfill_results(&self, id: PhotoId) -> Vec<Found> {
        let dir = self.genfill_dir(id);
        let Ok(listing) = lcc_readcap::list_dir_capped(&dir, MAX_LISTED * 8) else { return Vec::new() };
        if listing.truncated {
            log::warn!("generative fill: {} holds more than {} entries; the rest are not listed", dir.display(), MAX_LISTED * 8);
        }
        let mut found: BTreeMap<String, Found> = BTreeMap::new();
        for e in listing.entries {
            let name = e.file_name().to_string_lossy().to_string();
            let Some((which, variant)) = name.strip_suffix(".lcpatch").and_then(|s| s.split_once('-')) else { continue };
            let (Some(v), true) = (variant.parse::<u32>().ok(), GenFill::valid_id(which)) else { continue };
            let made = e
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            let f = found.entry(which.to_string()).or_insert_with(|| Found {
                id: which.to_string(),
                variants: 0,
                provider: String::new(),
                prompt: String::new(),
                made,
                spot: None,
                shown: false,
            });
            f.variants = f.variants.max(v.saturating_add(1));
        }
        let spots = self.develop_of(id).map(|d| d.spots.clone()).unwrap_or_default();
        let mut out: Vec<Found> = found
            .into_values()
            .map(|mut f| {
                if let Some(r) = read_record(&dir.join(record_name(&f.id))) {
                    (f.provider, f.prompt) = (r.fill.provider, r.fill.prompt);
                    f.made = if r.made > 0 { r.made } else { f.made };
                }
                f.spot = spots.iter().position(|s| s.generated.as_ref().is_some_and(|g| g.generations().iter().any(|x| x.id == f.id)));
                f.shown = spots.iter().any(|s| s.shown_gen().is_some_and(|g| g.id == f.id));
                f
            })
            .collect();
        out.sort_by(|a, b| b.made.cmp(&a.made).then(a.id.cmp(&b.id)));
        out.truncate(MAX_LISTED);
        out
    }

    /// Show generation `which` of photo `id` again (one undo step): on the spot that keeps it (put back on its stroke
    /// if the spot moved), else on a new spot where it was made (from its record, the photo's history, or the patch
    /// itself). Returns the spot's index, which becomes the selected spot.
    pub fn genfill_restore(&mut self, id: PhotoId, which: &str) -> Result<usize, String> {
        if !GenFill::valid_id(which) {
            return Err("not a generated fill's id".into());
        }
        let dir = self.genfill_dir(id);
        if !dir.join(format!("{which}-0.lcpatch")).is_file() {
            return Err("this generated fill is not in the catalog any more".into());
        }
        let mut d = (*self.develop_of(id).ok_or("no such photo")?).clone();
        let kept = d.spots.iter().position(|s| s.generated.as_ref().is_some_and(|g| g.generations().iter().any(|x| x.id == which)));
        let index = match kept {
            Some(i) => {
                let sp = d.spots.get_mut(i).ok_or("no such spot")?;
                sp.mode = SpotMode::Generate;
                if let Some(g) = &mut sp.generated {
                    let gens = g.generations();
                    let first: u32 = gens.iter().take_while(|x| x.id != which).map(|x| x.variants.max(1)).fold(0, u32::saturating_add);
                    if g.id != which {
                        g.choose(first);
                    }
                }
                sp.put_back();
                i
            }
            None => {
                let mut sp = self.genfill_spot_for(id, which).ok_or("could not tell where this generated fill belongs")?;
                sp.put_back();
                d.spots.push(sp);
                d.spots.len() - 1
            }
        };
        self.set_develop(id, d, "Restore Generated Fill").map_err(|e| e.to_string())?;
        if self.active() == Some(id) {
            self.active_spot = Some(index);
        }
        Ok(index)
    }

    /// A Generate spot showing generation `which` where it was made: from its record, else from a step of the photo's
    /// history that showed it, else around its patch (fills made before records were kept).
    fn genfill_spot_for(&self, id: PhotoId, which: &str) -> Option<Spot> {
        let dir = self.genfill_dir(id);
        if let Some(r) = read_record(&dir.join(record_name(which)))
            && let Some(at) = r.fill.made_for.clone()
        {
            let fill = GenFill { stroke: at.key(), ..r.fill };
            return Some(Spot { mode: SpotMode::Generate, points: at.points, size: at.size, generated: Some(fill), ..Default::default() });
        }
        let p = self.catalog.photo(id)?;
        for step in p.history.iter().rev() {
            for s in &step.settings.spots {
                if let Some(g) = s.shown_gen().filter(|g| g.id == which) {
                    let fill =
                        GenFill { made_for: Some(GenStroke { points: s.points.clone(), size: s.size }), earlier: Vec::new(), place: 0, ..g.clone() };
                    return Some(Spot { generated: Some(fill), ..s.clone() });
                }
            }
        }
        // only the patch: a spot over it (the patch carries its own shape, the spot marks where it is)
        let layer = read_patch(&dir.join(format!("{which}-0.lcpatch"))).ok()?;
        let [x0, y0, x1, y1] = layer.info.rect;
        let frame = crate::media::render_frame(p);
        let (sw, sh) = (f64::from(layer.info.source_w.max(1)), f64::from(layer.info.source_h.max(1)));
        // its centre, oriented (lens corrections and perspective left out: the spot only marks the place)
        let Point { x: cx, y: cy } = frame.source_to_photo(Point::new((x0 + x1) / 2.0, (y0 + y1) / 2.0));
        let fin = |v: f64, lo: f64, hi: f64, or: f64| if v.is_finite() { v.clamp(lo, hi) } else { or };
        let at = GenStroke {
            points: vec![Point::new(fin(cx, 0.0, 1.0, 0.5), fin(cy, 0.0, 1.0, 0.5))],
            size: fin(((x1 - x0) * sw).min((y1 - y0) * sh) / 2.0 / sw.max(sh), 0.002, 0.25, 0.02),
        };
        let variants = (0..MAX_VARIATIONS).take_while(|v| dir.join(format!("{which}-{v}.lcpatch")).is_file()).count() as u32;
        let fill = GenFill {
            id: which.to_string(),
            variants: variants.max(1),
            provider: layer.info.provider.clone(),
            stroke: at.key(),
            scale: layer.info.scale,
            made_for: Some(at.clone()),
            ..Default::default()
        };
        Some(Spot { mode: SpotMode::Generate, points: at.points, size: at.size, generated: Some(fill), ..Default::default() })
    }

    /// Put spot `index` of photo `id` back on the stroke its fill was made for (one undo step): from the fill's
    /// record of it, else from a step of the photo's history where the spot showed it.
    pub fn genfill_put_back(&mut self, id: PhotoId, index: usize) -> Result<(), String> {
        let mut d = (*self.develop_of(id).ok_or("no such photo")?).clone();
        let sp = d.spots.get_mut(index).ok_or("no such spot")?;
        let g = sp.generated.clone().ok_or("this spot has no generated fill")?;
        if sp.shown_gen().is_some() {
            return Ok(());
        }
        if !sp.put_back() {
            let p = self.catalog.photo(id).ok_or("no such photo")?;
            let old = p
                .history
                .iter()
                .rev()
                .flat_map(|h| h.settings.spots.iter())
                .find(|s| s.stroke_key() == g.stroke)
                .ok_or("where this fill was made is not known any more")?;
            (sp.points, sp.size) = (old.points.clone(), old.size);
            if let Some(f) = &mut sp.generated {
                f.made_for = Some(GenStroke { points: old.points.clone(), size: old.size });
            }
        }
        sp.mode = SpotMode::Generate;
        self.set_develop(id, d, "Put Back Generated Fill").map_err(|e| e.to_string())
    }

    /// Cancel the running generation (if any).
    pub fn genfill_cancel(&mut self) -> bool {
        let planning = self.genfill_planning();
        self.genfill_plan_drop();
        let running = match &self.genfill.job {
            Some(j) if self.genfill.running() => {
                j.cancel();
                true
            }
            _ => false,
        };
        planning || running
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_variation_past_the_memory_budget_is_an_error() {
        let base = Rgb32f::filled(6, 4, [0.25, 0.5, 0.75]);
        assert_eq!(variation_canvas(&base).expect("a small area copies"), base);
        // claims 2^20 × 2^20 pixels (12 TiB): refused before anything is reserved
        let huge = Rgb32f { width: 1 << 20, height: 1 << 20, data: Vec::new() };
        assert!(variation_canvas(&huge).is_err());
        let overflow = Rgb32f { width: usize::MAX, height: 3, data: Vec::new() };
        assert!(variation_canvas(&overflow).is_err());
    }

    fn spot(x: f64, y: f64, size: f64) -> Spot {
        Spot { mode: SpotMode::Generate, points: vec![Point::new(x, y)], size, ..Default::default() }
    }

    const OPENAI: Limits = Limits { max_side: 1536, sizes: &[(1024, 1024), (1536, 1024), (1024, 1536)] };
    const FREE: Limits = Limits { max_side: 2048, sizes: &[] };

    #[test]
    fn a_small_hole_is_sent_at_native_size_with_context() {
        let s = DevelopSettings::default();
        let p = plan(&spot(0.5, 0.5, 0.02), &s, None, 6000, 4000, OPENAI).unwrap();
        let t = &p.tile;
        assert_eq!(t.send, (t.crop[2] - t.crop[0], t.crop[3] - t.crop[1]), "native: one source pixel per sent pixel");
        assert!(matches!(t.send, (1024, 1024) | (1536, 1024)));
        assert!((p.scale - 1.0).abs() < 1e-9);
        // the crop holds the whole patch rectangle
        assert!(t.crop[0] <= p.rect[0] && t.crop[2] >= p.rect[2] && t.crop[1] <= p.rect[1] && t.crop[3] >= p.rect[3]);
        let free = plan(&spot(0.5, 0.5, 0.02), &s, None, 6000, 4000, FREE).unwrap();
        assert!(free.tile.crop[2] - free.tile.crop[0] <= 2048);
    }

    /// Never several pieces (decided): a larger area goes as one crop, sent smaller; one that
    /// would come back at under half the photo's resolution is refused with the decided wording,
    /// a long thin one (a wire across the frame) too.
    #[test]
    fn a_large_area_goes_as_one_crop_or_not_at_all() {
        let s = DevelopSettings::default();
        let mid = plan(&spot(0.5, 0.5, 0.06), &s, None, 6000, 4000, OPENAI).unwrap();
        assert!(mid.scale < 0.95 && mid.scale >= MIN_SCALE, "{}", mid.scale);
        let t = &mid.tile;
        assert!(t.crop[0] <= mid.rect[0] && t.crop[2] >= mid.rect[2] && t.crop[1] <= mid.rect[1] && t.crop[3] >= mid.rect[3]);
        // the 4-piece case of the first real test: people painted out of a tall portrait
        let big = Spot { points: vec![Point::new(0.45, 0.4), Point::new(0.5, 0.5), Point::new(0.55, 0.6)], ..spot(0.0, 0.0, 0.09) };
        assert_eq!(plan(&big, &s, None, 5464, 8192, OPENAI).unwrap_err(), TOO_LARGE);
        let wire = Spot { points: (0..60).map(|i| Point::new(0.1 + i as f64 * 0.013, 0.3)).collect(), ..spot(0.0, 0.0, 0.003) };
        assert_eq!(plan(&wire, &s, None, 6000, 4000, FREE).unwrap_err(), TOO_LARGE);
        assert_eq!(TOO_LARGE, "The model can't take an area this large. Please select a smaller area.");
    }

    #[test]
    fn a_rotated_photo_places_the_hole_on_the_source() {
        let s = DevelopSettings { orientation: lcc_geom::Orientation::Rotate90, ..Default::default() };
        // top-left of the rotated view = bottom-left of the stored image
        let p = plan(&spot(0.1, 0.1, 0.01), &s, None, 6000, 4000, FREE).unwrap();
        let (x, y, _) = p.dabs[0];
        assert!(x < 1000.0 && y > 3000.0, "{x} {y}");
    }

    /// A result that differs from the photo only in tone is matched back to it over the whole hole: the margin the
    /// match is measured over is all pasted, so no part of it reads as already matching.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn a_tone_shift_is_corrected_in_full_at_every_spot_size() {
        let src = Rgb32f::filled(1600, 1200, [0.2, 0.3, 0.4]);
        for size in [0.005, 0.02, 0.06] {
            let p = plan(&spot(0.5, 0.5, size), &DevelopSettings::default(), None, src.width, src.height, FREE).unwrap();
            let field = p.field();
            let [cx0, cy0, cx1, cy1] = p.tile.crop;
            let shifted = Rgb32f::filled(cx1 - cx0, cy1 - cy0, [0.14, 0.21, 0.28]);
            let [x0, y0, x1, y1] = p.rect;
            let mut patch = Rgb32f::filled(x1 - x0, y1 - y0, [0.2, 0.3, 0.4]);
            paste(&p, &field, &p.tile, &shifted, &mut patch);
            let orig = Rgb32f::filled(x1 - x0, y1 - y0, [0.2, 0.3, 0.4]);
            let layer = finish(&orig, &p, &field, patch, "test", lcc_genfill::Neutral::for_crop(&src), &[]).unwrap();
            let centre = layer.rgb.data[(layer.rgb.height / 2) * layer.rgb.width + layer.rgb.width / 2];
            for (got, want) in centre.iter().zip([0.2, 0.3, 0.4]) {
                assert!((got / want - 1.0).abs() < 0.02, "size {size}: {centre:?}");
            }
        }
    }

    #[test]
    fn hostile_spots_are_errors() {
        let s = DevelopSettings::default();
        for sp in [
            spot(f64::NAN, 0.5, 0.02),
            spot(5.0, 5.0, 0.02),
            spot(0.5, 0.5, 0.0),
            spot(0.5, 0.5, f64::INFINITY),
            Spot { points: vec![], ..spot(0.5, 0.5, 0.02) },
        ] {
            assert!(plan(&sp, &s, None, 6000, 4000, OPENAI).is_err(), "{sp:?}");
        }
        assert!(plan(&spot(0.5, 0.5, 0.02), &s, None, 8, 8, OPENAI).is_err());
        // a photo smaller than the provider's size is sent whole
        let p = plan(&spot(0.5, 0.5, 0.05), &s, None, 640, 480, OPENAI).unwrap();
        assert_eq!(p.tile.crop, [0, 0, 640, 480]);
    }

    #[test]
    fn ids_are_hex_and_differ() {
        let (a, b) = (new_id(1), new_id(1));
        assert!(GenFill::valid_id(&a) && GenFill::valid_id(&b) && a != b);
    }
}

#[cfg(test)]
mod migrate_tests {
    use super::*;

    #[test]
    fn keys_and_consent_set_up_under_the_old_name_come_along_without_overwriting() {
        let root = std::env::temp_dir().join(format!("lcc-genfill-migrate-{}", std::process::id()));
        let (old, new) = (root.join("Old"), root.join("New"));
        std::fs::create_dir_all(&old).unwrap();
        std::fs::create_dir_all(&new).unwrap();
        std::fs::write(old.join("genfill-keys.json"), br#"{"openai":"old-key-123456"}"#).unwrap();
        std::fs::write(old.join("genfill-consent.json"), br#"{"accepted":{"openai":"2026-10-15"}}"#).unwrap();
        // existing keys in the new folder are kept
        std::fs::write(new.join("genfill-keys.json"), br#"{"openai":"new-key-654321"}"#).unwrap();
        migrate_genfill_files(&new, std::slice::from_ref(&old));
        assert!(std::fs::read_to_string(new.join("genfill-keys.json")).unwrap().contains("new-key"));
        assert!(std::fs::read_to_string(new.join("genfill-consent.json")).unwrap().contains("2026-10-15"));
        // no keys yet: copied; old ones stay
        std::fs::remove_file(new.join("genfill-keys.json")).unwrap();
        migrate_genfill_files(&new, std::slice::from_ref(&old));
        assert!(std::fs::read_to_string(new.join("genfill-keys.json")).unwrap().contains("old-key"));
        assert!(old.join("genfill-keys.json").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(new.join("genfill-keys.json")).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_fifo_for_a_record_or_a_patch_is_not_opened() {
        let dir = lcc_testkit::TempDir::new("lc-genfill-fifo");
        let (record, patch) = (dir.join("r.json"), dir.join("p.lcpatch"));
        if !lcc_testkit::make_fifo(&record) || !lcc_testkit::make_fifo(&patch) {
            lcc_testkit::skip!(System, "mkfifo is not available");
            return;
        }
        let got = lcc_testkit::within(10, move || (read_record(&record).is_none(), read_patch(&patch).is_err())).expect("a FIFO must not be opened");
        assert_eq!(got, (true, true));
    }

    #[cfg(unix)]
    #[test]
    fn a_record_or_patch_past_the_size_limit_is_refused_without_being_read() {
        let dir = lcc_testkit::TempDir::new("lc-genfill-record-size");
        let file = dir.join("r.json");
        // (sparse files past the limits: refused for their size before any byte of them is read)
        let f = std::fs::File::create(&file).unwrap();
        f.set_len(MAX_RECORD_BYTES + 1).unwrap();
        drop(f);
        assert!(read_record(&file).is_none());
        let patch = dir.join("p.lcpatch");
        let f = std::fs::File::create(&patch).unwrap();
        f.set_len(MAX_FILE + 1).unwrap();
        drop(f);
        assert_eq!(read_patch(&patch).unwrap_err(), "patch file too large");
    }

    #[test]
    fn the_consent_file_is_read_at_its_limit_and_not_past_it_and_a_fifo_is_not_opened() {
        let dir = lcc_testkit::TempDir::new("lc-genfill-consent");
        let file = dir.join("genfill-consent.json");
        for (len, read) in [(19, true), (20, true), (21, false)] {
            let mut text = String::from("{\"accepted\":{}}");
            text.push_str(&" ".repeat(len - text.len()));
            std::fs::write(&file, text).unwrap();
            assert_eq!(read_consent(&file, 20).is_some(), read, "{len} bytes under a limit of 20");
        }
        assert_eq!(MAX_CONSENT_BYTES, 64 * 1024, "the limit the app reads it with");
        std::fs::remove_file(&file).unwrap();
        if !lcc_testkit::make_fifo(&file) {
            lcc_testkit::skip!(System, "mkfifo is not available");
            return;
        }
        assert!(lcc_testkit::within(10, move || read_consent(&file, 100).is_none()).expect("a FIFO must not be opened"));
    }

    #[test]
    fn a_consent_to_an_earlier_description_of_what_is_sent_is_asked_again() {
        let dir = lcc_testkit::TempDir::new("lc-genfill-consent-text");
        let file = dir.join("genfill-consent.json");
        let mut g = GenfillState { consent_path: Some(file.clone()), ..Default::default() };
        let write = |text: String| {
            let accepted = r#""accepted":{"openai":"2026-10-15","local":"2026-10-15"}"#;
            std::fs::write(&file, format!("{{{accepted}{text}}}")).unwrap();
        };
        // from before consents were numbered
        write(String::new());
        assert!(!g.consented("openai"));
        assert!(g.accepted("openai") && !g.accepted("bfl"), "an earlier acceptance can still be withdrawn");
        assert!(g.consented("local"), "turning on the model on this computer sends nothing");
        for (v, current) in [(CONSENT_TEXT - 1, false), (CONSENT_TEXT, true), (CONSENT_TEXT + 1, true)] {
            write(format!(r#","text":{{"openai":{v}}}"#));
            assert_eq!(g.consented("openai"), current, "{v}");
        }
        // a number without an acceptance is none
        write(format!(r#","text":{{"bfl":{CONSENT_TEXT}}}"#));
        assert!(!g.consented("bfl"));
        // accepting numbers it, withdrawing takes both away
        write(String::new());
        g.set_consent("openai", true, "2027-01-02").unwrap();
        assert!(g.consented("openai"));
        g.set_consent("openai", false, "2027-01-02").unwrap();
        let left = std::fs::read_to_string(&file).unwrap();
        assert!(!g.consented("openai") && !g.accepted("openai") && !left.contains("openai"), "{left}");
    }
}
