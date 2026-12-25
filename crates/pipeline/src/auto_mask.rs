//! Automatic Sky, Subject and Landscape (water, vegetation) selections without a model.
//!
//! Each selection is computed once per photo look on a small proxy of the whole, uncropped,
//! oriented and white-balanced photo ([`proxy`], long edge [`EDGE`]) and kept as a grid over the
//! uncropped photo's normalized coordinates (like a stored SAM 3 segmentation): previews,
//! zoomed windows and exports of any size and crop sample the same grid, and an edge-aware
//! refinement at output resolution snaps it to the photo's edges.
//!
//! - **Sky:** a colour model of the sky, seeded from smooth, plausible (blue, bright neutral or
//!   dark night) pixels near the top and refit from the result twice; each column is split at
//!   the row that best separates sky-like pixels above from the rest below (maximum of the
//!   running sum of `2·skyness − 1`), and strongly non-sky pixels above the split are left out
//!   (branches, poles).
//! - **Subject:** boundary-prior saliency: colours unlike those along the frame's border, sharper
//!   than their surroundings and nearer the centre; thresholded (Otsu) and kept to the
//!   connected regions that hold most of the saliency.
//! - **Water:** below the sky line, smooth and coloured like the sky (reflections, a lake under
//!   a blue sky) or blue-green and smooth. **Vegetation:** green, below the sky line.
//!
//! Sources: own design; the column split follows the idea of skyline detection by a per-column
//! boundary (Lie et al., "A robust dynamic programming algorithm to extract skyline in images
//! for navigation", Pattern Recognition Letters 2005, prose); the subject's boundary prior
//! follows Zhu et al., "Saliency Optimization from Robust Background Detection", CVPR 2014
//! (paper); Otsu's threshold (IEEE SMC 1979).

use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, PoisonError};

use lcc_develop::{DevelopSettings, MaskShape};
use lcc_geom::Point;
use lcc_raster::{Plane, Rgb32f};

use crate::SourceInfo;
use crate::geometry::Frame;

/// Sky continuity: the Oklab step between vertical neighbours at which the sky stops carrying on,
/// and how much of it is kept per row.
const CONT: f32 = 0.012;
const DECAY: f32 = 0.998;
/// Bonus (in rows, as a share of the height) for ending the sky at an edge.
const EDGE_BONUS: f32 = 0.05;

/// Long edge of the analysed proxy (pixels).
pub const EDGE: usize = 256;

/// Selections of one photo over its uncropped, oriented frame (each `0..1`, grid of the proxy).
#[derive(Clone, Debug, PartialEq)]
pub struct AutoMasks {
    pub sky: Plane,
    pub subject: Plane,
    pub water: Plane,
    pub vegetation: Plane,
    /// Every person, when a scene model ([`crate::scene_model`]) saw them; People masks use
    /// [`AutoMasks::subject`] otherwise.
    pub person: Option<Plane>,
    /// The scene model's other Landscape classes ([`LANDSCAPE_TERRAIN`]: mountains, architecture,
    /// natural and artificial ground), by class name; empty without a scene model (the photo
    /// analysis can't tell them apart).
    pub terrain: Vec<(&'static str, Plane)>,
    /// Distance (0 = nearest, 1 = farthest) from the depth model ([`crate::depth_model`]), for
    /// photos with a Depth Range mask; `None` without the model (a Depth Range selects nothing).
    pub depth: Option<Plane>,
}

/// The Landscape classes only the scene model can select (the photo analysis has Sky, Water and
/// Vegetation), as `MaskShape::Landscape { class }` names them.
pub const LANDSCAPE_TERRAIN: [&str; 4] = ["mountains", "architecture", "natural ground", "artificial ground"];

/// Which of [`LANDSCAPE_TERRAIN`] a Landscape `class` names, matching loosely (`Mountain`,
/// `building`, `sand`, `road`…).
pub fn terrain_class(class: &str) -> Option<&'static str> {
    let c = class.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| c.contains(w));
    if has(&["artificial", "road", "pavement", "asphalt", "street"]) {
        Some("artificial ground")
    } else if has(&["natural", "ground", "sand", "snow", "dirt", "gravel", "soil", "earth"]) {
        Some("natural ground")
    } else if has(&["mountain", "rock", "hill", "cliff"]) {
        Some("mountains")
    } else if has(&["architect", "building", "house", "structure", "wall", "bridge"]) {
        Some("architecture")
    } else {
        None
    }
}

impl AutoMasks {
    /// The grid a shape uses, if it has one here.
    pub fn for_shape(&self, shape: &MaskShape) -> Option<&Plane> {
        match shape {
            MaskShape::Sky => Some(&self.sky),
            MaskShape::People { .. } => Some(self.person.as_ref().unwrap_or(&self.subject)),
            MaskShape::Subject | MaskShape::Object { .. } => Some(&self.subject),
            MaskShape::DepthRange { .. } => self.depth.as_ref(),
            MaskShape::Landscape { class } => {
                let c = class.to_ascii_lowercase();
                if c.contains("sky") {
                    Some(&self.sky)
                } else if c.contains("water") {
                    Some(&self.water)
                } else if c.contains("vegetation") || c.contains("plant") || c.contains("tree") {
                    Some(&self.vegetation)
                } else if let Some(t) = terrain_class(&c) {
                    self.terrain.iter().find(|(k, _)| *k == t).map(|(_, p)| p)
                } else {
                    None
                }
            }
            _ => None,
        }
    }
}

/// Whether `shape` would use an automatic selection (no stored segmentation of its own).
pub fn wants(shape: &MaskShape) -> bool {
    match shape {
        MaskShape::Sky
        | MaskShape::Subject
        | MaskShape::Background
        | MaskShape::People { .. }
        | MaskShape::Landscape { .. }
        | MaskShape::DepthRange { .. } => true,
        MaskShape::Object { seg, detail, hint, .. } => seg.is_none() && detail.is_empty() && !hint.is_empty(),
        _ => false,
    }
}

/// Whether any mask (or component) of `s` uses an automatic selection.
pub fn needed(s: &DevelopSettings) -> bool {
    s.masks.iter().any(|m| m.components.iter().any(|c| wants(&c.shape)))
}

/// Whether a render of `s` reads an AI model: an automatic mask selection, or the global Lens Blur, whose distance map
/// is the Depth model's (else made from the Subject selection). The render caches key such a photo by which models are
/// installed.
pub fn reads_a_model(s: &DevelopSettings) -> bool {
    needed(s) || s.lens_blur.active()
}

/// Whether the Subject selection is all analysis `s`'s masks read: every automatic one is a Subject, a Background, or
/// an Object found by its hint ([`AutoMasks::for_shape`]).
fn only_subject(s: &DevelopSettings) -> bool {
    let mut shapes = s.masks.iter().flat_map(|m| &m.components).map(|c| &c.shape).filter(|shape| wants(shape));
    shapes.all(|shape| matches!(shape, MaskShape::Subject | MaskShape::Background | MaskShape::Object { .. }))
}

/// Whether `shape` would use the Subject selection (Subject, Background, People without a person
/// grid, an Object found by its hint), the one the Subject model gives.
pub fn wants_subject(shape: &MaskShape) -> bool {
    match shape {
        MaskShape::Subject | MaskShape::Background | MaskShape::People { .. } => true,
        MaskShape::Object { .. } => wants(shape),
        _ => false,
    }
}

/// Whether any mask (or component) of `s` uses the Subject selection: only then does the Subject
/// model run (a Sky or Landscape mask never waits for it, #969).
pub fn subject_needed(s: &DevelopSettings) -> bool {
    s.masks.iter().any(|m| m.components.iter().any(|c| wants_subject(&c.shape)))
}

/// The selection grid sampled at output pixel `(x, y)` of a `w × h` render of `frame`.
pub fn sample(grid: &Plane, frame: &Frame, w: usize, h: usize) -> Plane {
    let mut out = Plane::new(w, h);
    if grid.width == 0 || grid.height == 0 {
        return out;
    }
    let m = frame.out_to_norm(w, h);
    let (gw, gh) = (grid.width as f32, grid.height as f32);
    crate::for_rows(&mut out.data, w, |y, row| {
        for (x, v) in row.iter_mut().enumerate() {
            let n = m.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
            *v = bilinear(grid, n.x as f32 * gw - 0.5, n.y as f32 * gh - 0.5);
        }
    });
    out
}

fn bilinear(p: &Plane, fx: f32, fy: f32) -> f32 {
    let fx = fx.clamp(0.0, (p.width - 1) as f32);
    let fy = fy.clamp(0.0, (p.height - 1) as f32);
    let (x0, y0) = (fx.floor() as usize, fy.floor() as usize);
    let (x1, y1) = ((x0 + 1).min(p.width - 1), (y0 + 1).min(p.height - 1));
    let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
    let at = |x: usize, y: usize| p.data.get(y * p.width + x).copied().unwrap_or(0.0);
    let a = at(x0, y0) + (at(x1, y0) - at(x0, y0)) * tx;
    let b = at(x0, y1) + (at(x1, y1) - at(x0, y1)) * tx;
    a + (b - a) * ty
}

/// The uncropped frame the analysis grid is stored in: no crop and no output flips, because
/// [`sample`] maps the grid through the render frame's own flips (flipping here would apply them twice).
/// Every analysis of the photo takes its pixels through this frame, the Subject and scene models'
/// input included: a model fed the flipped photo returns a flipped grid.
pub(crate) fn analysis_frame(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings) -> Frame {
    let mut frame = crate::frame_for(src, info, s, false);
    frame.flip_h = false;
    frame.flip_v = false;
    frame
}

/// Picture a per-photo analysis of `src` is made from when not `src` itself: the photo's fixed analysis source
/// ([`SourceInfo::analysis`]), read only when an analysis has to be made. `None` (use the render's own source) when the
/// render has none, the photo has no identity (analyses keyed by pixels), a Source filter changes what analyses see
/// (also keyed by filtered pixels), or the picture can't be read.
pub(crate) fn fixed_source(info: &SourceInfo, s: &DevelopSettings) -> Option<Arc<Rgb32f>> {
    info.identity?;
    if s.active_plugin_filters(lcc_develop::FilterStage::Source).next().is_some() {
        return None;
    }
    info.analysis.as_ref()?.read().filter(|p| p.width > 0 && p.height > 0)
}

/// `src` at `edge` px on its long edge as the models sample it ([`analysis_frame`]), from the photo's fixed analysis
/// source when the render has one ([`fixed_source`]). Returns the sample's width and height too.
pub(crate) fn model_sample(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, edge: usize) -> (Rgb32f, usize, usize) {
    let fixed = fixed_source(info, s);
    let src = fixed.as_deref().unwrap_or(src);
    let frame = analysis_frame(src, info, s);
    let (w, h) = frame.fit(edge, edge);
    let (w, h) = (w.max(1), h.max(1));
    (frame.sample(src, w, h), w, h)
}

/// The whole uncropped, oriented photo at [`EDGE`] px, white-balanced (what the analysis sees).
pub fn proxy(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings) -> Rgb32f {
    let frame = analysis_frame(src, info, s);
    let (w, h) = frame.fit(EDGE, EDGE);
    let mut img = frame.sample(src, w.max(1), h.max(1));
    crate::local::white_balance(&mut img, info, s);
    img
}

/// Recently analysed photos (a key per source pixels, framing and white balance).
static CACHE: Mutex<Vec<(u64, Arc<AutoMasks>)>> = Mutex::new(Vec::new());
/// (16: going back to a photo edited a few photos ago doesn't run its models again; the
/// automatic grids are small, a model's selection a few MB)
const CACHE_LEN: usize = 16;

/// Long edge of the frame [`photo_key`] describes a photo's framing with.
const KEY_EDGE: f64 = 1024.0;

/// Key of a per-photo analysis of `src` under `s` (`extra`: what else the analysis depends on). The
/// framing it describes is [`analysis_frame`]'s: output flips never count, since the grids are stored
/// unflipped, so toggling a flip keeps the analysis and the models' selections. With the source's
/// [`SourceInfo::identity`] it is the same at every size the photo is decoded at: the framing is described on a frame of a fixed
/// size with the source's aspect, so the loupe's preview-size source, a 1:1 window's and an
/// export's full-size one share the analysis (the Subject model took 18–160 s on the processor,
/// and ran again for each). Without an identity, or when a Source filter changes the pixels the
/// analysis sees: the size, framing and (strided) pixels.
pub(crate) fn photo_key(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, what: &str, extra: impl Hash) -> u64 {
    let mut hs = std::collections::hash_map::DefaultHasher::new();
    (what, extra).hash(&mut hs);
    let filtered = s.active_plugin_filters(lcc_develop::FilterStage::Source).next().is_some();
    match info.identity.filter(|_| !filtered) {
        Some(id) => {
            // the original's shape, turned like the source (a decode's own size rounds)
            let [a, b] = id.size;
            let (long, short) = (a.max(b), a.min(b));
            let (w, h) = match short > 0 {
                true if src.width >= src.height => (long as f64, short as f64),
                true => (short as f64, long as f64),
                false => (src.width.max(1) as f64, src.height.max(1) as f64),
            };
            let k = KEY_EDGE / w.max(h);
            let (kw, kh) = (((w * k).round() as usize).max(1), ((h * k).round() as usize).max(1));
            let mut frame = Frame::with_lens(kw, kh, s, false, info.lens.as_ref());
            frame.flip_h = false;
            frame.flip_v = false;
            // what else `analysis_frame` (`frame_for`) puts in the frame the models sample: the vignetting calibration's
            // gain, and the lateral CA estimate, which is read from the pixels (not here, where the sizes differ), so
            // its switch stands for it
            frame.add_vignetting_calibration(crate::vignetting_calibration::field_for(info, s, frame.orient));
            let remove_ca = s.optics.remove_ca && s.section_enabled("optics");
            (id.key, format!("{frame:?}"), remove_ca).hash(&mut hs);
        }
        None => {
            let frame = analysis_frame(src, info, s);
            (src.width, src.height, format!("{frame:?}")).hash(&mut hs);
            // the pixels themselves (strided: ~4096 samples)
            let step = (src.data.len() / 4096).max(1);
            for c in src.data.iter().step_by(step) {
                c.map(f32::to_bits).hash(&mut hs);
            }
        }
    }
    hs.finish()
}

/// [`analyze`] of `src` under `s`, cached: a slider drag, a zoomed window or an export of the
/// same photo reuses it ([`photo_key`]).
pub fn for_source(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings) -> Arc<AutoMasks> {
    for_source_with(src, info, s, |src, info| crate::depth_model::depth(src, info, s))
}

/// [`for_source`] with the depth grid's source given (`depth`: only called when `s` has a Depth Range mask). An analysis
/// whose depth model gave nothing is cached without a grid, and the depth is asked for again at the next call (the depth
/// model remembers its own failures for a while, [`crate::depth_model`]) so a Depth Range mask picks it up once the
/// model works, as Lens Blur does; it is not a verdict on the photo for as long as the analysis stays cached.
fn for_source_with(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, depth: impl Fn(&Rgb32f, &SourceInfo) -> Option<Plane>) -> Arc<AutoMasks> {
    // (before any model is read: see `keep`)
    let stamp = model_generation();
    let (t, tint) = crate::local::effective_wb(info, s);
    let want_depth = crate::depth_model::wanted(s);
    let want_subject = subject_needed(s) && has_subject_model();
    // a Subject-alone analysis is kept apart from a whole one
    let alone = want_subject && !want_depth && only_subject(s);
    let key = photo_key(src, info, s, "auto", (t.to_bits(), tint.to_bits(), want_depth, want_subject, alone));
    let hit = CACHE.lock().unwrap_or_else(PoisonError::into_inner).iter().find(|(k, _)| *k == key).map(|(_, a)| a.clone());
    if let Some(a) = hit {
        if !want_depth || a.depth.is_some() {
            return a;
        }
        // the earlier run of the depth model gave nothing: ask again
        let Some(grid) = depth(src, info) else { return a };
        let mut with = (*a).clone();
        with.depth = Some(grid);
        let with = Arc::new(with);
        if let Some(slot) = CACHE.lock().unwrap_or_else(PoisonError::into_inner).iter_mut().find(|(k, _)| *k == key) {
            slot.1 = with.clone();
        }
        return with;
    }
    // Subject and Background masks read the Subject grid alone: nothing else is analysed with the model's selection, and
    // the analysis source is read only if the model has to run (a kept selection costs no decode).
    let mut model_failed = false;
    if alone {
        match model_subject(src, info, s) {
            Some(subject) => {
                let none = || Plane::new(0, 0);
                let a =
                    Arc::new(AutoMasks { sky: none(), subject, water: none(), vegetation: none(), person: None, terrain: Vec::new(), depth: None });
                let mut c = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
                keep(&mut c, CACHE_LEN, stamp, key, a.clone());
                return a;
            }
            None => model_failed = true,
        }
    }
    // from the photo's fixed analysis source when the render has one, read once for all models (each gets it as the
    // source, keyed as this analysis is)
    let fixed = fixed_source(info, s);
    let plain = fixed.as_ref().map(|_| SourceInfo { analysis: None, ..info.clone() });
    let (src, info) = (fixed.as_deref().unwrap_or(src), plain.as_ref().unwrap_or(info));
    let mut analysed = analyze(&proxy(src, info, s));
    if want_subject
        && !model_failed
        && let Some(subject) = model_subject(src, info, s)
    {
        analysed.subject = subject;
    }
    if let Some(scene) = crate::scene_model::selection(src, info, s) {
        crate::scene_model::apply(&mut analysed, &scene);
    }
    if want_depth {
        analysed.depth = depth(src, info);
    }
    let a = Arc::new(analysed);
    let mut c = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    keep(&mut c, CACHE_LEN, stamp, key, a.clone());
    a
}

/// Forget the cached analyses (a model was installed or removed) and move [`model_generation`] on. Called by
/// [`install_model`] alone, which writes the model, records its identity, calls this, and only then empties the
/// installing module's own cache: the generation moves before any cache is emptied, which is what [`keep`] relies on.
pub(crate) fn clear_cache() {
    MODEL_GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    CACHE.lock().unwrap_or_else(PoisonError::into_inner).clear();
}

/// Put `value` under `key` in a model cache `list` of at most `cap` entries (oldest out first), unless a model was
/// installed or removed since `stamp` ([`model_generation`], read BEFORE the model was read): the result then is the
/// replaced model's, which the caller still uses for its own render but must not leave behind as the new model's
/// answer. The one place the Subject, scene and depth caches and the analysis cache decide this; call it with the
/// cache's lock held. Installers move the generation before they empty a cache, so a stamp that still matches under
/// the lock means the emptying (if any) is still to come. Returns whether the value was kept.
pub(crate) fn keep<T>(list: &mut Vec<(u64, T)>, cap: usize, stamp: u64, key: u64, value: T) -> bool {
    if model_generation() != stamp {
        return false;
    }
    if list.len() >= cap {
        list.remove(0);
    }
    list.push((key, value));
    true
}

static MODEL_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Changes whenever the Subject or the scene model is installed or removed: render and mask
/// caches mix it into their keys for photos whose masks use an automatic selection, so those
/// re-render at once with the new model.
pub fn model_generation() -> u64 {
    MODEL_GENERATION.load(std::sync::atomic::Ordering::SeqCst)
}

/// The three AI models an automatic selection can come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelSlot {
    Subject,
    Scene,
    Depth,
}

impl ModelSlot {
    /// Every slot, in the order the engine mixes their identities ([`model_identities`]). The one list of slots: the
    /// registry of what is installed ([`MODEL_IDENTITIES`]) is as long as it is and indexed by [`Self::index`], and
    /// the const assertion below pins that the two agree.
    pub const ALL: [ModelSlot; 3] = [ModelSlot::Subject, ModelSlot::Scene, ModelSlot::Depth];

    /// Where this slot is in [`Self::ALL`] and in the registry.
    pub const fn index(self) -> usize {
        self as usize
    }

    /// What names this slot where the identities are mixed into one number ([`Self::index`] plus one, never 0 so a
    /// slot's tag is never "no term").
    pub const fn tag(self) -> u64 {
        self as u64 + 1
    }
}

const _: () = {
    let mut i = 0;
    while i < ModelSlot::ALL.len() {
        assert!(ModelSlot::ALL[i].index() == i, "ModelSlot::ALL must list the slots in the order of their indexes");
        i += 1;
    }
};

/// What an installer gives for a model whose identity it does not know: installed, but no more is known of it (the
/// bit the keys followed before models had identities); a real identity is any other number.
pub const MODEL_IDENTITY_UNKNOWN: u64 = 1;

/// The one record of which model each slot holds, 0 for none: written only by [`install_model`] (through
/// [`record_identity`]), and read for both "is a model installed" ([`has_model`], which the `has_*_model` answers) and
/// "which one" ([`model_identity`], [`model_identities`]), so the two cannot differ. One entry per slot of
/// [`ModelSlot::ALL`].
static MODEL_IDENTITIES: [std::sync::atomic::AtomicU64; ModelSlot::ALL.len()] =
    [const { std::sync::atomic::AtomicU64::new(0) }; ModelSlot::ALL.len()];

/// Note which model `slot` now holds: `identity` is the installer's stable name for the model it installs (a hash of
/// its path, file length and modification time, taken once, where it was installed), `None` for a removed one. Called
/// BEFORE [`clear_cache`] by [`install_model`], so whoever sees the generation move sees the identity that goes with it.
fn record_identity(slot: ModelSlot, identity: Option<u64>) {
    // (an installed model is never 0, which is "none")
    let value = identity.map_or(0, |i| i.max(MODEL_IDENTITY_UNKNOWN));
    MODEL_IDENTITIES[slot.index()].store(value, std::sync::atomic::Ordering::SeqCst);
}

/// Install `model` (`None`: remove it) in `holder`, the one place a model is installed: the slot's model is written,
/// then its `identity` recorded, then [`clear_cache`] moves the generation, and only then `clear_own` empties the
/// installing module's own cache. The order is what [`keep`] relies on (the generation moves after the identity is
/// recorded and before any cache is emptied), and each of the three installers (`set_*_model_identified`) is this call
/// and nothing else, so no installer can leave it out.
pub(crate) fn install_model<M: ?Sized>(
    slot: ModelSlot,
    holder: &std::sync::RwLock<Option<Arc<M>>>,
    model: Option<Arc<M>>,
    identity: u64,
    clear_own: impl FnOnce(),
) {
    let installed = model.is_some();
    *holder.write().unwrap_or_else(PoisonError::into_inner) = model;
    record_identity(slot, installed.then_some(identity));
    clear_cache();
    clear_own();
}

/// The identity of the model installed in `slot`: 0 when there is none.
pub fn model_identity(slot: ModelSlot) -> u64 {
    MODEL_IDENTITIES[slot.index()].load(std::sync::atomic::Ordering::SeqCst)
}

/// Whether a model is installed in `slot`: the registry's answer ([`model_identity`] is not 0), which the
/// `has_subject_model`, `has_scene_model` and `has_depth_model` functions give.
pub fn has_model(slot: ModelSlot) -> bool {
    model_identity(slot) != 0
}

/// The identity of each slot's model, in the order of [`ModelSlot::ALL`] (0 for a slot with none). The engine mixes
/// them into the one number the render keys hold (`media::models_identity`).
pub fn model_identities() -> [u64; ModelSlot::ALL.len()] {
    ModelSlot::ALL.map(model_identity)
}

/// A segmentation model for the Subject (and, inverted, Background) selection: given the whole
/// uncropped, oriented photo as 8-bit sRGB (`w × h`, row-major RGB), a `0..1` grid of any size
/// covering the same frame, or `None` when it can't (the photo analysis is used then). The engine
/// installs one when the model is installed ([`set_subject_model`]); this layer only calls it.
pub type SubjectModel = dyn Fn(&[u8], usize, usize) -> Option<Plane> + Send + Sync;

static SUBJECT_MODEL: std::sync::RwLock<Option<Arc<SubjectModel>>> = std::sync::RwLock::new(None);
/// Model selections by photo (pixels and framing; white balance left out, so a WB drag never
/// re-runs the model).
static SUBJECT_CACHE: Mutex<Vec<(u64, Plane)>> = Mutex::new(Vec::new());
/// The photos (keys) the model runs for now: a second render of the same photo waits and takes the cached result;
/// other photos run beside it (one lock for all made six export workers queue for the model;
/// a model that can't run twice at once keeps its own lock).
static SUBJECT_RUNNING: Mutex<Vec<u64>> = Mutex::new(Vec::new());
static SUBJECT_DONE: std::sync::Condvar = std::sync::Condvar::new();

/// Holds a photo in [`SUBJECT_RUNNING`] while the model runs for it.
struct SubjectRun(u64);

impl SubjectRun {
    /// Wait while the model runs for `key` elsewhere, then hold it.
    fn claim(key: u64) -> SubjectRun {
        let mut running = SUBJECT_RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
        while running.contains(&key) {
            running = SUBJECT_DONE.wait(running).unwrap_or_else(PoisonError::into_inner);
        }
        running.push(key);
        SubjectRun(key)
    }
}

impl Drop for SubjectRun {
    fn drop(&mut self) {
        SUBJECT_RUNNING.lock().unwrap_or_else(PoisonError::into_inner).retain(|k| *k != self.0);
        SUBJECT_DONE.notify_all();
    }
}

/// Long edge of the image the subject model is given.
pub const MODEL_EDGE: usize = 1024;

/// Where the model's selections are kept beyond this process's memory ([`set_subject_store`]): the engine keeps them
/// with the library, so an export (and the next session) reuses the selection a preview build or the loupe found
/// instead of running the model again for every photo (six export workers each
/// waited 10–38 s for the model per photo, of photos whose previews had found their subject already).
pub trait SubjectStore: Send + Sync {
    /// The selection kept under `key` ([`photo_key`] of the photo), if there is one. `photo` is the photo's
    /// [`crate::SourceIdentity::key`] (`None`: a source without one), so a store with a size cap can keep the
    /// selections of the photos that are open.
    fn get(&self, key: u64, photo: Option<u64>) -> Option<Plane>;
    /// Keep `plane` under `key`. Failures are the store's to log: the selection is in memory either way.
    fn put(&self, key: u64, photo: Option<u64>, plane: &Plane);
}

static SUBJECT_STORE: std::sync::RwLock<Option<Arc<dyn SubjectStore>>> = std::sync::RwLock::new(None);

/// Keep the model's selections in `store` as well as in memory (`None`: in memory only).
pub fn set_subject_store(store: Option<Arc<dyn SubjectStore>>) {
    *SUBJECT_STORE.write().unwrap_or_else(PoisonError::into_inner) = store;
}

/// A selection the store keeps under `key` that fits: the same shape rules as the model's own output.
fn stored_subject(key: u64, photo: Option<u64>) -> Option<Plane> {
    let store = SUBJECT_STORE.read().unwrap_or_else(PoisonError::into_inner).clone()?;
    store.get(key, photo).filter(|p| p.width > 0 && p.height > 0 && p.data.len() == p.width.saturating_mul(p.height))
}

/// Remember `p` under `key` in memory, unless a model was installed or removed since `stamp` ([`keep`]). Returns
/// whether it was kept.
fn remember_subject(stamp: u64, key: u64, p: &Plane) -> bool {
    let mut c = SUBJECT_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    keep(&mut c, CACHE_LEN, stamp, key, p.clone())
}

/// Install (or with `None` remove) the subject model; cached model selections are dropped. The model has no identity
/// of its own ([`MODEL_IDENTITY_UNKNOWN`]): the engine installs with [`set_subject_model_identified`].
pub fn set_subject_model(m: Option<Arc<SubjectModel>>) {
    set_subject_model_identified(m, MODEL_IDENTITY_UNKNOWN);
}

/// [`set_subject_model`] for a model whose stable `identity` the installer took (see [`install_model`]): which model
/// it is moves the keys of what was kept from the old one, in this launch and in the next.
pub fn set_subject_model_identified(m: Option<Arc<SubjectModel>>, identity: u64) {
    install_model(ModelSlot::Subject, &SUBJECT_MODEL, m, identity, || {
        SUBJECT_CACHE.lock().unwrap_or_else(PoisonError::into_inner).clear();
    });
}

/// Whether a subject model is installed.
pub fn has_subject_model() -> bool {
    has_model(ModelSlot::Subject)
}

/// The photo as the subject model sees it: framed, exposure-normalized to its median, a gentle
/// display curve, sRGB primaries and encoding.
pub fn model_input(img: &Rgb32f) -> Vec<u8> {
    let mut ys: Vec<f32> = img.data.iter().map(|c| 0.2627 * c[0] + 0.678 * c[1] + 0.0593 * c[2]).collect();
    let k = ys.len() / 2;
    let gain = if ys.is_empty() {
        1.0
    } else {
        ys.select_nth_unstable_by(k, |a, b| a.total_cmp(b));
        0.18 / ys.get(k).copied().unwrap_or(0.18).max(1e-4)
    };
    let mut out = Vec::with_capacity(img.data.len() * 3);
    for c in &img.data {
        // linear Rec.2020 → linear sRGB (ITU-R BT.2087)
        let [r, g, b] = c.map(|v| (v * gain).max(0.0));
        let srgb = [1.6605 * r - 0.5876 * g - 0.0728 * b, -0.1246 * r + 1.1329 * g - 0.0083 * b, -0.0182 * r - 0.1006 * g + 1.1187 * b];
        for v in srgb {
            let v = v.max(0.0);
            out.push(lcc_color::transfer::encode_srgb8((1.5 * v / (1.0 + v)).min(1.0)));
        }
    }
    out
}

/// The installed model's Subject selection of `src` under `s` (cached), if there is a model.
fn model_subject(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings) -> Option<Plane> {
    let stamp = model_generation();
    let model = SUBJECT_MODEL.read().unwrap_or_else(PoisonError::into_inner).clone()?;
    model_subject_with(&*model, stamp, src, info, s)
}

/// [`model_subject`] with `model`, read after `stamp` ([`model_generation`]).
fn model_subject_with(model: &SubjectModel, stamp: u64, src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings) -> Option<Plane> {
    let key = photo_key(src, info, s, "subject", ());
    let cached = || SUBJECT_CACHE.lock().unwrap_or_else(PoisonError::into_inner).iter().find(|(k, _)| *k == key).map(|(_, p)| p.clone());
    if let Some(p) = cached() {
        return Some(p);
    }
    // (looked up before waiting for a run of the same photo: a kept selection never waits)
    let photo = info.identity.map(|id| id.key);
    if let Some(p) = stored_subject(key, photo) {
        remember_subject(stamp, key, &p);
        return Some(p);
    }
    let _running = SubjectRun::claim(key);
    if let Some(p) = cached() {
        return Some(p);
    }
    let (img, w, h) = model_sample(src, info, s, MODEL_EDGE);
    let rgb = model_input(&img);
    let p = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| model(&rgb, w, h))).ok().flatten()?;
    if p.width == 0 || p.height == 0 || p.data.len() != p.width * p.height {
        return None;
    }
    if remember_subject(stamp, key, &p)
        && let Some(store) = SUBJECT_STORE.read().unwrap_or_else(PoisonError::into_inner).clone()
    {
        store.put(key, photo, &p);
    }
    Some(p)
}

use lcc_raster::smoothstep as smooth;

fn d2(a: [f32; 3], b: [f32; 3]) -> f32 {
    // lightness at half weight: a sky's gradient changes it more than its hue
    0.25 * (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)
}

/// A few k-means centres of `samples` (deterministic: seeded along the sorted lightness).
fn centres(samples: &[[f32; 3]], k: usize) -> Vec<[f32; 3]> {
    if samples.is_empty() {
        return Vec::new();
    }
    let mut sorted = samples.to_vec();
    sorted.sort_by(|a, b| a[0].total_cmp(&b[0]));
    let mut c: Vec<[f32; 3]> = (0..k).filter_map(|i| sorted.get((2 * i + 1) * sorted.len() / (2 * k)).copied()).collect();
    for _ in 0..6 {
        let mut sum = vec![[0.0f32; 3]; c.len()];
        let mut n = vec![0usize; c.len()];
        for s in samples {
            let j = (0..c.len()).min_by(|&a, &b| d2(*s, c[a]).total_cmp(&d2(*s, c[b]))).unwrap_or(0);
            if let (Some(acc), Some(cnt)) = (sum.get_mut(j), n.get_mut(j)) {
                for (a, v) in acc.iter_mut().zip(s) {
                    *a += v;
                }
                *cnt += 1;
            }
        }
        for ((cj, s), n) in c.iter_mut().zip(&sum).zip(&n) {
            if *n > 0 {
                *cj = s.map(|v| v / *n as f32);
            }
        }
    }
    c
}

fn nearest(c: &[[f32; 3]], p: [f32; 3]) -> f32 {
    c.iter().map(|q| d2(p, *q)).fold(f32::MAX, f32::min).sqrt()
}

/// Analyse an oriented, white-balanced linear Rec.2020 photo (a [`proxy`]).
pub fn analyze(img: &Rgb32f) -> AutoMasks {
    let (w, h) = (img.width, img.height);
    let empty = || Plane::new(w, h);
    if w < 4 || h < 4 {
        return AutoMasks { sky: empty(), subject: empty(), water: empty(), vegetation: empty(), person: None, terrain: Vec::new(), depth: None };
    }
    // exposure-normalize to the photo's median brightness, then a display-like curve
    let mut ys: Vec<f32> = img.data.iter().map(|c| 0.2627 * c[0] + 0.678 * c[1] + 0.0593 * c[2]).collect();
    let k = ys.len() / 2;
    ys.select_nth_unstable_by(k, |a, b| a.total_cmp(b));
    let gain = 0.18 / ys.get(k).copied().unwrap_or(0.18).max(1e-4);
    let lab: Vec<[f32; 3]> =
        img.data.iter().map(|c| lcc_color::perceptual::oklab_from_2020(crate::masks::tonemap_for_select(c.map(|v| (v * gain).max(0.0))))).collect();
    let l = Plane { width: w, height: h, data: lab.iter().map(|p| p[0]).collect() };
    // texture: deviation from a small blur of lightness
    let blur = lcc_raster::blur::gaussian(&l, 1.5);
    let tex_raw = l.zip_map(&blur, |a, b| (a - b).abs());
    let tex = lcc_raster::blur::gaussian(&tex_raw, 1.0);
    let smoothness: Vec<f32> = tex.data.iter().map(|t| 1.0 - smooth(0.006, 0.03, *t)).collect();

    let sky = sky(&lab, &smoothness, w, h);
    let subject = subject(&lab, &tex, w, h);
    let (water, vegetation) = landscape(&lab, &smoothness, &sky, w, h);
    AutoMasks { sky: sky.alpha, subject, water, vegetation, person: None, terrain: Vec::new(), depth: None }
}

struct Sky {
    alpha: Plane,
    /// Per column, the row the sky ends at.
    line: Vec<usize>,
    centres: Vec<[f32; 3]>,
}

/// How plausible a colour is for a sky: blue, bright and neutral, or dark (night).
fn sky_colour(p: [f32; 3]) -> f32 {
    let chroma = (p[1] * p[1] + p[2] * p[2]).sqrt();
    let blue = smooth(0.0, 0.05, -p[2]) * (1.0 - smooth(0.04, 0.1, p[1].abs()));
    let neutral_bright = smooth(0.55, 0.8, p[0]) * (1.0 - smooth(0.04, 0.1, chroma));
    let dark = 1.0 - smooth(0.15, 0.3, p[0]);
    // warm sunset skies are plausible near the top only through the colour model
    blue.max(neutral_bright).max(dark).max(0.35)
}

fn sky(lab: &[[f32; 3]], smoothness: &[f32], w: usize, h: usize) -> Sky {
    let at = |x: usize, y: usize| lab.get(y * w + x).copied().unwrap_or([0.0; 3]);
    let sm = |x: usize, y: usize| smoothness.get(y * w + x).copied().unwrap_or(0.0);
    // seed: smooth, plausible pixels of the top band
    let band = (h / 10).max(2);
    let mut seed = Vec::new();
    for y in 0..band {
        for x in 0..w {
            let p = at(x, y);
            if sm(x, y) > 0.6 && sky_colour(p) > 0.5 {
                seed.push(p);
            }
        }
    }
    let mut line = vec![0usize; w];
    let mut centres_now = centres(&seed, 4);
    let sigma = 0.07f32;
    let skyness = |c: &[[f32; 3]], x: usize, y: usize| {
        let p = at(x, y);
        let near = (-(nearest(c, p) / sigma).powi(2)).exp();
        near * (0.3 + 0.7 * sm(x, y)) * sky_colour(p).sqrt()
    };
    if centres_now.is_empty() {
        return Sky { alpha: Plane::new(w, h), line, centres: centres_now };
    }
    for pass in 0..3 {
        for (x, b) in line.iter_mut().enumerate() {
            let (mut run, mut best, mut at_best) = (0.0f32, 0.0f32, 0usize);
            let mut prev = 0.0f32;
            for y in 0..h {
                // a smooth gradient carries the sky on from the pixel above (sunset skies
                // turn warm towards the horizon, away from the colours seen at the top)
                let cont = if y > 0 { (-(d2(at(x, y), at(x, y - 1)).sqrt() / CONT).powi(2)).exp() * sm(x, y) } else { 0.0 };
                let s = skyness(&centres_now, x, y).max(prev * cont * DECAY);
                prev = s;
                run += 2.0 * s - 1.0;
                // the sky ends at an edge more likely than in a smooth stretch
                let edge = if y + 1 < h { (d2(at(x, y + 1), at(x, y)).sqrt() / 0.04).min(1.0) } else { 1.0 };
                let score = run + EDGE_BONUS * h as f32 * edge;
                if score > best {
                    best = score;
                    at_best = y + 1;
                }
            }
            *b = at_best;
        }
        if pass == 2 {
            break;
        }
        // refit the colour model to what is now sky (sampled: at most ~8000 pixels)
        let total: usize = line.iter().sum();
        let step = (total / 8000).max(1);
        let mut samples = Vec::new();
        let mut i = 0usize;
        for (x, b) in line.iter().enumerate() {
            for y in 0..*b {
                if i.is_multiple_of(step) && sm(x, y) > 0.3 {
                    samples.push(at(x, y));
                }
                i += 1;
            }
        }
        if samples.len() > 32 {
            centres_now = centres(&samples, 6);
        }
    }
    let mut alpha = Plane::new(w, h);
    for (x, b) in line.iter().enumerate() {
        for y in 0..*b {
            let s = skyness(&centres_now, x, y);
            if let Some(v) = alpha.data.get_mut(y * w + x) {
                // inside the sky, only clearly foreign pixels (branches, wires) are left out
                *v = smooth(0.02, 0.15, s);
            }
        }
    }
    let alpha = lcc_raster::blur::gaussian(&alpha, 0.7);
    Sky { alpha, line, centres: centres_now }
}

fn subject(lab: &[[f32; 3]], tex: &Plane, w: usize, h: usize) -> Plane {
    let at = |x: usize, y: usize| lab.get(y * w + x).copied().unwrap_or([0.0; 3]);
    // background model: the frame's border
    let bw = (w.min(h) / 25).max(1);
    let mut border = Vec::new();
    for y in 0..h {
        for x in 0..w {
            if x < bw || y < bw || x >= w - bw || y >= h - bw {
                border.push(at(x, y));
            }
        }
    }
    let bg = centres(&border, 8);
    // sharpness, relative to the photo's own
    let mut tsorted: Vec<f32> = tex.data.clone();
    let k = (tsorted.len() * 9 / 10).min(tsorted.len().saturating_sub(1));
    tsorted.select_nth_unstable_by(k, |a, b| a.total_cmp(b));
    let t90 = tsorted.get(k).copied().unwrap_or(1.0).max(1e-4);
    let sharp = lcc_raster::blur::gaussian(&tex.map(|t| (t / t90).min(1.5)), (w.max(h) as f32) * 0.02);
    let mut sal = Plane::new(w, h);
    let (cx, cy) = (w as f32 / 2.0, h as f32 * 0.5);
    let r = w.max(h) as f32;
    for y in 0..h {
        for x in 0..w {
            let d = nearest(&bg, at(x, y));
            let contrast = smooth(0.02, 0.15, d);
            let dc = ((x as f32 - cx).powi(2) + (y as f32 - cy).powi(2)).sqrt() / r;
            let centre = (-(dc / 0.45).powi(2)).exp();
            let s = sharp.data.get(y * w + x).copied().unwrap_or(0.0);
            if let Some(v) = sal.data.get_mut(y * w + x) {
                *v = contrast * centre * (0.5 + 0.5 * s.min(1.0));
            }
        }
    }
    let sal = lcc_raster::blur::gaussian(&sal, (w.max(h) as f32) * 0.008);
    let t = otsu(&sal.data);
    let mut bin: Vec<bool> = sal.data.iter().map(|v| *v > t).collect();
    keep_main_regions(&mut bin, &sal.data, w, h);
    let mut out = Plane { width: w, height: h, data: bin.iter().map(|b| if *b { 1.0 } else { 0.0 }).collect() };
    // soft edge proportional to the frame
    out = lcc_raster::blur::gaussian(&out, (w.max(h) as f32) * 0.004);
    out
}

/// Otsu's threshold of values in 0..max over 64 bins.
fn otsu(v: &[f32]) -> f32 {
    let max = v.iter().copied().fold(0.0f32, f32::max).max(1e-6);
    let mut hist = [0usize; 64];
    for x in v {
        let b = ((x / max) * 63.0).clamp(0.0, 63.0) as usize;
        if let Some(c) = hist.get_mut(b) {
            *c += 1;
        }
    }
    let total = v.len().max(1) as f64;
    let sum_all: f64 = hist.iter().enumerate().map(|(i, c)| i as f64 * *c as f64).sum();
    let (mut wb, mut sb, mut best, mut best_t) = (0.0f64, 0.0f64, -1.0f64, 0usize);
    for (i, c) in hist.iter().enumerate() {
        wb += *c as f64;
        if wb == 0.0 {
            continue;
        }
        let wf = total - wb;
        if wf <= 0.0 {
            break;
        }
        sb += i as f64 * *c as f64;
        let (mb, mf) = (sb / wb, (sum_all - sb) / wf);
        let between = wb * wf * (mb - mf).powi(2);
        if between > best {
            best = between;
            best_t = i;
        }
    }
    (best_t as f32 + 0.5) / 63.0 * max
}

/// Keep the 4-connected regions of `bin` holding at least a fifth of the saliency of the
/// strongest one.
fn keep_main_regions(bin: &mut [bool], sal: &[f32], w: usize, h: usize) {
    let mut label = vec![0u32; bin.len()];
    let mut mass = vec![0.0f32];
    let mut stack = Vec::new();
    for start in 0..bin.len() {
        if !bin.get(start).copied().unwrap_or(false) || label.get(start).copied().unwrap_or(1) != 0 {
            continue;
        }
        let id = mass.len() as u32;
        let mut m = 0.0;
        stack.push(start);
        if let Some(l) = label.get_mut(start) {
            *l = id;
        }
        while let Some(i) = stack.pop() {
            m += sal.get(i).copied().unwrap_or(0.0);
            let (x, y) = (i % w, i / w);
            let mut push = |j: usize| {
                if bin.get(j).copied().unwrap_or(false)
                    && let Some(l) = label.get_mut(j)
                    && *l == 0
                {
                    *l = id;
                    stack.push(j);
                }
            };
            if x > 0 {
                push(i - 1);
            }
            if x + 1 < w {
                push(i + 1);
            }
            if y > 0 {
                push(i - w);
            }
            if y + 1 < h {
                push(i + w);
            }
        }
        mass.push(m);
    }
    let top = mass.iter().copied().fold(0.0f32, f32::max);
    for (b, l) in bin.iter_mut().zip(&label) {
        if *b && mass.get(*l as usize).copied().unwrap_or(0.0) < 0.2 * top {
            *b = false;
        }
    }
}

fn landscape(lab: &[[f32; 3]], smoothness: &[f32], sky: &Sky, w: usize, h: usize) -> (Plane, Plane) {
    let mut water = Plane::new(w, h);
    let mut veg = Plane::new(w, h);
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            let below = sky.line.get(x).is_none_or(|b| y >= *b);
            if !below {
                continue;
            }
            let p = lab.get(i).copied().unwrap_or([0.0; 3]);
            let sm = smoothness.get(i).copied().unwrap_or(0.0);
            // reflections carry the sky's hue, darker
            let hue_d = sky.centres.iter().map(|c| ((p[1] - c[1]).powi(2) + (p[2] - c[2]).powi(2)).sqrt()).fold(f32::MAX, f32::min);
            let like_sky = (-(hue_d / 0.05).powi(2)).exp();
            let blue_green = smooth(0.0, 0.04, -p[2]) * (1.0 - smooth(0.0, 0.06, p[1]));
            if let Some(v) = water.data.get_mut(i) {
                *v = smooth(0.3, 0.8, sm) * like_sky.max(blue_green);
            }
            let green = smooth(0.0, 0.04, -p[1]) * smooth(-0.02, 0.03, p[2]);
            if let Some(v) = veg.data.get_mut(i) {
                *v = green;
            }
        }
    }
    let r = w.max(h) as f32 * 0.006;
    (lcc_raster::blur::gaussian(&water, r), lcc_raster::blur::gaussian(&veg, r))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plane() -> Plane {
        Plane { width: 1, height: 1, data: vec![0.5] }
    }

    fn masks() -> Arc<AutoMasks> {
        Arc::new(AutoMasks { sky: plane(), subject: plane(), water: plane(), vegetation: plane(), person: None, terrain: Vec::new(), depth: None })
    }

    /// Installing a model of any of the three slots is [`install_model`] and nothing else: the slot records the identity
    /// the installer gave (never 0 for a model, whatever the installer gave), and only its own slot; "is a model
    /// installed" is the record's answer, which the three `has_*_model` functions give; removing clears the record and
    /// the generation moves for every install and removal.
    #[test]
    fn the_three_installers_share_one_record_of_what_is_installed() {
        let _caches = crate::depth_model::GLOBAL_CACHES.lock().unwrap_or_else(PoisonError::into_inner);
        let install = |slot: ModelSlot, identity: u64, present: bool| match slot {
            ModelSlot::Subject => {
                set_subject_model_identified(present.then(|| Arc::new(|_: &[u8], _: usize, _: usize| None) as Arc<SubjectModel>), identity)
            }
            ModelSlot::Scene => crate::scene_model::set_scene_model_identified(
                present.then(|| Arc::new(|_: &[u8], _: usize, _: usize| None) as Arc<crate::scene_model::SceneModel>),
                identity,
            ),
            ModelSlot::Depth => crate::depth_model::set_depth_model_identified(
                present.then(|| Arc::new(|_: &[u8], _: usize, _: usize| None) as Arc<crate::depth_model::DepthModel>),
                identity,
            ),
        };
        let has = |slot: ModelSlot| match slot {
            ModelSlot::Subject => has_subject_model(),
            ModelSlot::Scene => crate::scene_model::has_scene_model(),
            ModelSlot::Depth => crate::depth_model::has_depth_model(),
        };
        for slot in ModelSlot::ALL {
            install(slot, 0, false);
        }
        assert_eq!(model_identities(), [0; 3]);
        for (i, slot) in ModelSlot::ALL.into_iter().enumerate() {
            assert_eq!(ModelSlot::ALL.get(slot.index()), Some(&slot), "{slot:?}: the registry's index is the slot's place in ALL");
            assert_eq!(slot.tag(), i as u64 + 1, "{slot:?}: tags are 1, 2, 3 in ALL's order (a pinned part of the keys)");
            let before = model_generation();
            install(slot, 0x40 + i as u64, true);
            assert!(model_generation() > before, "{slot:?}: installing moves the generation");
            assert_eq!(model_identity(slot), 0x40 + i as u64, "{slot:?}: the identity the installer gave");
            assert!(has(slot) && has_model(slot), "{slot:?}: installed, by the one record");
            for other in ModelSlot::ALL.into_iter().filter(|o| *o != slot) {
                assert!(!has(other), "{other:?}: not installed by {slot:?}'s install");
            }
            // an installer that cannot name its model still installs one
            install(slot, 0, true);
            assert_eq!(model_identity(slot), MODEL_IDENTITY_UNKNOWN, "{slot:?}: an installed model is never 'none'");
            let before = model_generation();
            install(slot, 0, false);
            assert!(model_generation() > before, "{slot:?}: removing moves the generation");
            assert_eq!(model_identity(slot), 0, "{slot:?}: removed");
            assert!(!has(slot) && !has_model(slot), "{slot:?}: removed, by the one record");
        }
        assert_eq!(model_identities(), [0; 3]);
    }

    /// An install or removal empties the analysis cache and the installing module's own cache (the Subject model's here;
    /// the scene and depth models' are checked in their own modules): what was made with the model that went is not
    /// served to the one that came.
    #[test]
    fn installing_a_subject_model_empties_the_caches_of_its_results() {
        let _caches = crate::depth_model::GLOBAL_CACHES.lock().unwrap_or_else(PoisonError::into_inner);
        for present in [true, false] {
            CACHE.lock().unwrap_or_else(PoisonError::into_inner).push((1, masks()));
            SUBJECT_CACHE.lock().unwrap_or_else(PoisonError::into_inner).push((1, plane()));
            set_subject_model_identified(present.then(|| Arc::new(|_: &[u8], _: usize, _: usize| None) as Arc<SubjectModel>), 7);
            assert!(CACHE.lock().unwrap_or_else(PoisonError::into_inner).is_empty(), "present {present}: the analyses are forgotten");
            assert!(SUBJECT_CACHE.lock().unwrap_or_else(PoisonError::into_inner).is_empty(), "present {present}: so are the model's selections");
        }
    }

    /// A photo whose depth model gave nothing is not stuck without a depth grid for as long as its analysis stays
    /// cached: the next render asks again (as Lens Blur does), uses the grid once there is one, and then stops asking.
    #[test]
    fn a_depth_range_mask_picks_up_the_depth_model_once_it_works() {
        use std::cell::Cell;
        let _caches = crate::depth_model::GLOBAL_CACHES.lock().unwrap_or_else(PoisonError::into_inner);
        let mut s = DevelopSettings::default();
        s.masks.push(lcc_develop::Mask {
            id: 1,
            components: vec![lcc_develop::MaskComponent {
                anchor: None,
                name: None,
                op: lcc_develop::MaskOp::Add,
                invert: false,
                shape: lcc_develop::MaskShape::DepthRange { lo: 0.0, hi: 0.5, feather: 0.1 },
            }],
            ..Default::default()
        });
        // (this test's own picture: the analysis cache is process-wide)
        let src = Rgb32f::from_fn(32, 24, |x, y| [x as f32 / 32.0, y as f32 / 24.0, 0.4231]);
        let info = SourceInfo::default();
        let asked = Cell::new(0usize);
        let answer: Cell<Option<f32>> = Cell::new(None);
        let depth = |_: &Rgb32f, _: &SourceInfo| {
            asked.set(asked.get() + 1);
            answer.get().map(|v| Plane { width: 4, height: 3, data: vec![v; 12] })
        };
        let first = for_source_with(&src, &info, &s, depth);
        assert!(first.depth.is_none(), "the model gave nothing");
        let again = for_source_with(&src, &info, &s, depth);
        assert!(again.depth.is_none());
        assert_eq!(asked.get(), 2, "the failed depth is asked for again, not cached as a verdict");
        answer.set(Some(0.25));
        let now = for_source_with(&src, &info, &s, depth);
        assert_eq!(now.depth.as_ref().map(|d| d.data[0]), Some(0.25), "the grid is used once the model works");
        assert_eq!(asked.get(), 3);
        // and it stays: no more questions, and the rest of the analysis is what it was
        let kept = for_source_with(&src, &info, &s, depth);
        assert_eq!(asked.get(), 3);
        assert_eq!(kept.depth, now.depth);
        assert_eq!(kept.subject, first.subject);
        // a photo with no Depth Range mask never asks
        let plain = DevelopSettings::default();
        let other = Rgb32f::from_fn(32, 24, |x, y| [y as f32 / 24.0, x as f32 / 32.0, 0.5171]);
        assert!(for_source_with(&other, &info, &plain, depth).depth.is_none());
        assert_eq!(asked.get(), 3);
    }

    /// A selection the store keeps is used instead of running the model again: an export of a photo whose preview
    /// found its subject (the in-memory cache holds only the last 16 photos) reads it back, at any decode size.
    #[test]
    fn a_kept_subject_selection_is_not_found_again() {
        #[derive(Default)]
        struct Kept(Mutex<std::collections::HashMap<u64, Plane>>);
        impl SubjectStore for Kept {
            fn get(&self, key: u64, _: Option<u64>) -> Option<Plane> {
                self.0.lock().unwrap().get(&key).cloned()
            }
            fn put(&self, key: u64, _: Option<u64>, plane: &Plane) {
                self.0.lock().unwrap().insert(key, plane.clone());
            }
        }
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = runs.clone();
        let model = move |_: &[u8], _: usize, _: usize| -> Option<Plane> {
            counted.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let mut p = Plane::new(4, 4);
            p.data[5] = 1.0;
            Some(p)
        };
        // the model generation and the store are the process's: no other test installs a model meanwhile
        let _caches = crate::depth_model::GLOBAL_CACHES.lock().unwrap_or_else(PoisonError::into_inner);
        struct Installed;
        impl Drop for Installed {
            fn drop(&mut self) {
                set_subject_store(None);
            }
        }
        let kept = Arc::new(Kept::default());
        set_subject_store(Some(kept.clone()));
        let _installed = Installed;
        let s = DevelopSettings::default();
        let photo = SourceInfo { identity: Some(crate::SourceIdentity { key: 0x57_0be5_7a11, size: [6000, 4000] }), ..Default::default() };
        let small = Rgb32f::from_fn(300, 200, |x, _| [x as f32 / 300.0, 0.3, 0.2]);
        let first = model_subject_with(&model, model_generation(), &small, &photo, &s).expect("a selection");
        assert_eq!(runs.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert_eq!(kept.0.lock().unwrap().len(), 1, "kept in the store");
        // the in-memory cache has moved on (more than 16 photos since)
        let key = photo_key(&small, &photo, &s, "subject", ());
        SUBJECT_CACHE.lock().unwrap().retain(|(k, _)| *k != key);
        let large = Rgb32f::from_fn(900, 600, |x, _| [x as f32 / 900.0, 0.3, 0.2]);
        let again = model_subject_with(&model, model_generation(), &large, &photo, &s).expect("the kept selection");
        assert_eq!(runs.load(std::sync::atomic::Ordering::Relaxed), 1, "the model did not run again");
        assert_eq!(again.data, first.data);
    }

    /// Two photos' selections are found at once (a model on each graphics card); the same photo twice runs the model
    /// once, the second render taking the first one's result.
    #[test]
    fn photos_find_their_subjects_side_by_side() {
        let _caches = crate::depth_model::GLOBAL_CACHES.lock().unwrap_or_else(PoisonError::into_inner);
        let inside = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let most = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (i, m, r) = (inside.clone(), most.clone(), runs.clone());
        let model = move |_: &[u8], _: usize, _: usize| -> Option<Plane> {
            use std::sync::atomic::Ordering::SeqCst;
            r.fetch_add(1, SeqCst);
            let now = i.fetch_add(1, SeqCst) + 1;
            m.fetch_max(now, SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(300));
            i.fetch_sub(1, SeqCst);
            Some(Plane::new(4, 4))
        };
        let s = DevelopSettings::default();
        let src = Rgb32f::from_fn(60, 40, |x, _| [x as f32 / 60.0, 0.3, 0.2]);
        let info = |key| SourceInfo { identity: Some(crate::SourceIdentity { key, size: [6000, 4000] }), ..Default::default() };
        std::thread::scope(|sc| {
            for key in [0x5e1d_0001, 0x5e1d_0002, 0x5e1d_0002] {
                let (model, src, s) = (&model, &src, &s);
                sc.spawn(move || model_subject_with(model, model_generation(), src, &info(key), s).expect("a selection"));
            }
        });
        use std::sync::atomic::Ordering::SeqCst;
        assert_eq!(most.load(SeqCst), 2, "the two photos ran at once");
        assert_eq!(runs.load(SeqCst), 2, "the same photo ran once");
    }

    /// The stored grid is in unflipped image coordinates: a crop flip is applied once, by the
    /// render frame in [`sample`], not also to the analysis proxy.
    #[test]
    fn flips_are_applied_once() {
        let mut s = DevelopSettings::default();
        s.crop.flip_h = true;
        s.crop.flip_v = true;
        let src = Rgb32f::new(8, 8);
        let a = analysis_frame(&src, &SourceInfo::default(), &s);
        assert!(!a.flip_h && !a.flip_v);
        // the grid selects the image's left half; the flipped render shows it on the right
        let mut grid = Plane::new(8, 8);
        grid.data.iter_mut().enumerate().for_each(|(i, v)| *v = if i % 8 < 4 { 1.0 } else { 0.0 });
        let out = sample(&grid, &Frame::new(8, 8, &s, true), 8, 8);
        assert!(out.get(7, 1) > 0.9 && out.get(0, 1) < 0.1);
    }

    /// A photo's automatic selections are analysed once whatever size it is decoded at: the
    /// loupe's preview-size source and an export's (or a 1:1 window's) full-size one share them
    /// when the source says which photo it is. Before, the key held the size and the pixels, so
    /// an export of a photo with a Subject mask ran the Subject model again (18–160 s on the
    /// processor). Another photo, another framing, or a source without identity: analysed anew.
    #[test]
    fn a_photo_is_analysed_once_at_every_size() {
        let scene = |w: usize, h: usize, seed: f32| {
            Rgb32f::from_fn(w, h, |x, y| {
                let (u, v) = (x as f32 / w as f32, y as f32 / h as f32);
                let person = ((u - 0.5).powi(2) + (v - 0.6).powi(2)) < 0.04;
                if person {
                    [0.6 + seed, 0.3, 0.2]
                } else if v < 0.4 {
                    [0.3, 0.5, 0.9]
                } else {
                    [0.2, 0.4 + seed, 0.2]
                }
            })
        };
        // (the cache is process-wide, and a test of the depth model's installs clears it)
        let _caches = crate::depth_model::GLOBAL_CACHES.lock().unwrap_or_else(PoisonError::into_inner);
        let s = DevelopSettings::default();
        let id = |key| Some(crate::SourceIdentity { key, size: [6000, 4000] });
        let photo = SourceInfo { identity: id(0x5eed_0001), ..Default::default() };
        let small = scene(300, 200, 0.01);
        let large = scene(900, 600, 0.01);
        let a = for_source(&small, &photo, &s);
        let b = for_source(&large, &photo, &s);
        assert!(Arc::ptr_eq(&a, &b), "the full-size source analysed the photo again");
        // a decode whose size rounded the other way (301 × 200): still the same photo
        assert!(Arc::ptr_eq(&a, &for_source(&scene(301, 200, 0.01), &photo, &s)), "a rounding of the size analysed it again");
        // another photo of the same size: its own analysis
        let other = SourceInfo { identity: id(0x5eed_0002), ..Default::default() };
        assert!(!Arc::ptr_eq(&a, &for_source(&large, &other, &s)));
        // the photo turned: framed anew
        let mut turned = s.clone();
        turned.orientation = lcc_geom::Orientation::Rotate90;
        assert!(!Arc::ptr_eq(&a, &for_source(&small, &photo, &turned)));
        // no identity: kept by the pixels, as before
        let anon = SourceInfo::default();
        let c = for_source(&scene(300, 200, 0.02), &anon, &s);
        assert!(!Arc::ptr_eq(&c, &for_source(&scene(900, 600, 0.02), &anon, &s)));
        assert!(Arc::ptr_eq(&c, &for_source(&scene(300, 200, 0.02), &anon, &s)));
    }

    /// A photo's Subject selection is made from its fixed analysis source ([`SourceInfo::analysis`]) whichever render
    /// asks first, so the same photo exports identically across app runs (issue #1938; before, the first render to ask
    /// decided: a run whose loupe analysed first, from the preview-size source, exported a different Subject mask).
    /// Renders carrying the source share one model run, which reads it only when it runs; a render without one keeps
    /// its own.
    #[test]
    fn every_render_reads_the_photos_one_subject_whichever_asked_first() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        // a photo no other test uses, with detail a smaller decode holds differently
        let scene = |w: usize, h: usize| {
            Rgb32f::from_fn(w, h, |x, y| {
                let (u, v) = (x as f32 / w as f32, y as f32 / h as f32);
                let fine = if (x / 3 + y / 2) % 2 == 0 { 0.08 } else { 0.0 };
                [0.2 + 0.5 * u + fine, 0.3 + 0.2 * v, 0.6173 - 0.3 * u]
            })
        };
        let (small, fixed, large) = (scene(270, 180), Arc::new(scene(540, 360)), scene(1080, 720));
        let _guard = SubjectModelGuard { _lock: crate::depth_model::GLOBAL_CACHES.lock().unwrap_or_else(PoisonError::into_inner) };
        let runs = Arc::new(AtomicUsize::new(0));
        let counted = runs.clone();
        // the model's answer is the red of its input
        let model: Arc<SubjectModel> = Arc::new(move |rgb: &[u8], w: usize, h: usize| {
            counted.fetch_add(1, Ordering::SeqCst);
            Some(Plane { width: w, height: h, data: (0..w * h).map(|i| f32::from(rgb.get(i * 3).copied().unwrap_or(0)) / 255.0).collect() })
        });
        let reads = Arc::new(AtomicUsize::new(0));
        let (read, picture) = (reads.clone(), fixed.clone());
        let source = crate::AnalysisSource(Arc::new(move || {
            read.fetch_add(1, Ordering::SeqCst);
            Some(picture.clone())
        }));
        let identity = Some(crate::SourceIdentity { key: 0x1938_0001, size: [6000, 4000] });
        let with_source = SourceInfo { identity, analysis: Some(source), ..Default::default() };
        let own = SourceInfo { identity, ..Default::default() };
        let s = DevelopSettings {
            masks: vec![lcc_develop::Mask {
                id: 1,
                components: vec![lcc_develop::MaskComponent {
                    anchor: None,
                    name: None,
                    op: Default::default(),
                    invert: false,
                    shape: MaskShape::Subject,
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        let view = crate::RenderRequest::fit(270, 180);
        let export = crate::RenderRequest { exact_size: true, ..crate::RenderRequest::fit(1080, 720) };
        let subject = |src: &Rgb32f, info: &SourceInfo, req: &crate::RenderRequest| {
            let plan = crate::plan(src, info, &s, req);
            plan.mattes.as_ref().and_then(|m| m.auto.clone()).map(|a| a.subject.data.clone()).expect("a Subject mask has the analysis")
        };
        // what each picture gives the model alone
        set_subject_model(Some(model.clone()));
        let of_small = subject(&small, &own, &view);
        let of_large = subject(&large, &own, &export);
        let of_fixed = subject(&fixed, &own, &crate::RenderRequest::fit(540, 360));
        assert!(of_small != of_large && of_small != of_fixed && of_large != of_fixed, "three pictures, three answers (else this proves nothing)");
        // export-first and loupe-first runs: same mask, made once from the fixed source
        for first_view in [false, true] {
            set_subject_model(Some(model.clone()));
            let (runs0, reads0) = (runs.load(Ordering::SeqCst), reads.load(Ordering::SeqCst));
            let (a, b) = match first_view {
                true => (subject(&small, &with_source, &view), subject(&large, &with_source, &export)),
                false => (subject(&large, &with_source, &export), subject(&small, &with_source, &view)),
            };
            assert_eq!(a, of_fixed, "made from the fixed source (loupe first: {first_view})");
            assert_eq!(b, of_fixed, "the other render shares it (loupe first: {first_view})");
            assert_eq!(runs.load(Ordering::SeqCst), runs0 + 1, "one model run for the photo");
            assert_eq!(reads.load(Ordering::SeqCst), reads0 + 1, "the fixed source is read only to make the analysis");
        }
        // a render without the fixed source keeps its own, apart from the photo's shared one
        assert_eq!(subject(&large, &own, &export), of_large);
        assert_eq!(subject(&small, &with_source, &view), of_fixed, "the shared one is unchanged by it");
    }

    /// A photo whose AI masks are all Subject or Background is analysed for the Subject alone, reading its analysis
    /// source only when the model has to run: exporting a photo with a kept selection decodes nothing extra (issue
    /// #1938). A Sky mask beside them brings back the whole analysis, same Subject.
    #[test]
    fn a_kept_subject_needs_no_analysis_source() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let _guard = SubjectModelGuard { _lock: crate::depth_model::GLOBAL_CACHES.lock().unwrap_or_else(PoisonError::into_inner) };
        set_subject_model(Some(Arc::new(|_: &[u8], w: usize, h: usize| Some(Plane { width: w, height: h, data: vec![0.75; w * h] }))));
        let picture = Arc::new(Rgb32f::from_fn(300, 200, |x, y| [0.2 + x as f32 / 600.0, 0.5, 0.9 - y as f32 / 400.0]));
        let reads = Arc::new(AtomicUsize::new(0));
        let (read, given) = (reads.clone(), picture.clone());
        let source = crate::AnalysisSource(Arc::new(move || {
            read.fetch_add(1, Ordering::SeqCst);
            Some(given.clone())
        }));
        let identity = Some(crate::SourceIdentity { key: 0x1938_0002, size: [6000, 4000] });
        let info = SourceInfo { identity, analysis: Some(source), ..Default::default() };
        let masks = |shapes: &[MaskShape]| DevelopSettings {
            masks: shapes
                .iter()
                .map(|shape| lcc_develop::Mask {
                    id: 1,
                    components: vec![lcc_develop::MaskComponent {
                        anchor: None,
                        name: None,
                        op: Default::default(),
                        invert: false,
                        shape: shape.clone(),
                    }],
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        let subject_only = masks(&[MaskShape::Subject, MaskShape::Background]);
        let first = for_source(&picture, &info, &subject_only);
        assert_eq!(reads.load(Ordering::SeqCst), 1, "read to make the selection");
        assert!(first.sky.data.is_empty() && first.person.is_none(), "nothing else is analysed");
        // analysis left memory; selection kept
        CACHE.lock().unwrap_or_else(PoisonError::into_inner).clear();
        let again = for_source(&picture, &info, &subject_only);
        assert_eq!(reads.load(Ordering::SeqCst), 1, "a kept selection reads nothing");
        assert_eq!(again.subject.data, first.subject.data);
        let with_sky = for_source(&picture, &info, &masks(&[MaskShape::Subject, MaskShape::Sky]));
        assert_eq!(reads.load(Ordering::SeqCst), 2, "a Sky mask needs the whole analysis");
        assert!(!with_sky.sky.data.is_empty());
        assert_eq!(with_sky.subject.data, first.subject.data);
    }

    /// Degenerate and hostile proxies (tiny, flat, NaN / infinite pixels) give empty or finite
    /// selections, never a panic.
    #[test]
    fn hostile_proxies_never_panic() {
        for (w, h) in [(0, 0), (1, 1), (3, 200), (200, 3), (5, 5)] {
            let a = analyze(&Rgb32f::new(w, h));
            assert_eq!(a.sky.data.len(), w * h);
        }
        let mut img = Rgb32f::filled(40, 30, [0.3, 0.4, 0.8]);
        img.data[7] = [f32::NAN, f32::INFINITY, -1.0];
        img.data[100] = [f32::INFINITY; 3];
        let a = analyze(&img);
        assert_eq!(a.subject.data.len(), 40 * 30);
        let grid = Plane::new(0, 0);
        let f = Frame::new(10, 10, &DevelopSettings::default(), true);
        assert!(sample(&grid, &f, 10, 10).data.iter().all(|v| *v == 0.0));
    }

    /// Removes the Subject model a test installed, also when the test fails.
    struct SubjectModelGuard {
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl Drop for SubjectModelGuard {
        fn drop(&mut self) {
            set_subject_model(None);
        }
    }

    /// The Subject model is given the photo as it is, not as the crop's flips show it: with Flip H
    /// on, the Subject grid shown is the mirror of the unflipped one, and a flip is not another
    /// photo (the model runs once). Before, the model was fed the flipped photo and the mask came
    /// out mirrored.
    #[test]
    fn a_flipped_photo_gets_the_mirror_of_the_subject() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        // a photo no other test uses, brightening from left to right, and what the model is given of it
        const W: usize = 48;
        const H: usize = 18;
        let input = (MODEL_EDGE, MODEL_EDGE * H / W);
        let src = Rgb32f::from_fn(W, H, |x, _| [0.1 + 0.8 * x as f32 / W as f32, 0.3, 0.3]);
        let _guard = SubjectModelGuard { _lock: crate::depth_model::GLOBAL_CACHES.lock().unwrap_or_else(PoisonError::into_inner) };
        let runs = Arc::new(AtomicUsize::new(0));
        let counted = runs.clone();
        let model: Arc<SubjectModel> = Arc::new(move |rgb: &[u8], w: usize, h: usize| {
            if (w, h) != input {
                return None;
            }
            counted.fetch_add(1, Ordering::SeqCst);
            Some(Plane { width: w, height: h, data: (0..w * h).map(|i| f32::from(rgb[i * 3]) / 255.0).collect() })
        });
        set_subject_model(Some(model.clone()));
        let with_subject = |h: bool, v: bool| {
            let mut s = DevelopSettings::default();
            s.crop.flip_h = h;
            s.crop.flip_v = v;
            s.masks = vec![lcc_develop::Mask {
                id: 1,
                components: vec![lcc_develop::MaskComponent {
                    anchor: None,
                    name: None,
                    op: Default::default(),
                    invert: false,
                    shape: MaskShape::Subject,
                }],
                ..Default::default()
            }];
            s
        };
        // (`fresh`: the same model installed again, which empties the caches, so what is checked is
        // what the model was given, not what an earlier run left)
        let shown = |s: &DevelopSettings, fresh: bool| {
            if fresh {
                set_subject_model(Some(model.clone()));
            }
            let a = for_source(&src, &SourceInfo::default(), s);
            sample(&a.subject, &Frame::new(W, H, s, true), W, H)
        };
        let plain = shown(&with_subject(false, false), true);
        assert!(plain.get(W - 3, 4) > plain.get(2, 4) + 0.1, "the model's subject brightens to the right");
        let mirrored = shown(&with_subject(true, false), true);
        let upside_down = shown(&with_subject(false, true), true);
        assert_eq!(runs.load(Ordering::SeqCst), 3);
        // a flip is not another photo: no further run
        shown(&with_subject(true, true), false);
        assert_eq!(runs.load(Ordering::SeqCst), 3, "a flip ran the model again");
        for (x, y) in [(2, 4), (10, 9), (W - 3, 4), (W - 1, 17)] {
            assert!((mirrored.get(x, y) - plain.get(W - 1 - x, y)).abs() < 1e-4, "({x}, {y}) Flip H");
            assert!((upside_down.get(x, y) - plain.get(x, H - 1 - y)).abs() < 1e-4, "({x}, {y}) Flip V");
        }
    }
    /// A Subject model replaced while it ran: its result serves the render it was started for, but is not kept as the
    /// new model's answer for the photo (D69: only the scene model had this guard), neither in the model's own cache
    /// nor in the analysis cache.
    #[test]
    fn a_subject_result_of_a_model_replaced_while_it_ran_is_not_kept() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        const W: usize = 40;
        const H: usize = 15;
        let input = (MODEL_EDGE, MODEL_EDGE * H / W);
        let src = Rgb32f::from_fn(W, H, |x, _| [0.15 + 0.7 * x as f32 / W as f32, 0.35, 0.3]);
        let _guard = SubjectModelGuard { _lock: crate::depth_model::GLOBAL_CACHES.lock().unwrap_or_else(PoisonError::into_inner) };
        let (info, s) = (SourceInfo::default(), DevelopSettings::default());
        let newer_runs = Arc::new(AtomicUsize::new(0));
        let counted = newer_runs.clone();
        let newer: Arc<SubjectModel> = Arc::new(move |_: &[u8], w: usize, h: usize| {
            if (w, h) != input {
                return None;
            }
            counted.fetch_add(1, Ordering::SeqCst);
            Some(Plane { width: w, height: h, data: vec![0.25; w * h] })
        });
        let make_older = || -> Arc<SubjectModel> {
            let swap = newer.clone();
            Arc::new(move |_: &[u8], w: usize, h: usize| {
                if (w, h) != input {
                    return None;
                }
                // a settings change in the middle of the run installs another model
                set_subject_model(Some(swap.clone()));
                Some(Plane { width: w, height: h, data: vec![0.75; w * h] })
            })
        };
        set_subject_model(Some(make_older()));
        let first = model_subject(&src, &info, &s).expect("the run still answers its own render");
        assert!(first.data.iter().all(|v| *v == 0.75));
        assert_eq!(newer_runs.load(Ordering::SeqCst), 0);
        let second = model_subject(&src, &info, &s).expect("the new model answers");
        assert_eq!(newer_runs.load(Ordering::SeqCst), 1, "the old model's result was kept for the new one");
        assert!(second.data.iter().all(|v| *v == 0.25));
        // the analysis cache too: an analysis made with the replaced model is not kept under the new one
        let with_subject = DevelopSettings {
            masks: vec![lcc_develop::Mask {
                id: 1,
                components: vec![lcc_develop::MaskComponent {
                    anchor: None,
                    name: None,
                    op: Default::default(),
                    invert: false,
                    shape: MaskShape::Subject,
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        set_subject_model(Some(make_older()));
        let a = for_source(&src, &info, &with_subject);
        assert!(a.subject.data.iter().all(|v| *v == 0.75), "the render the run was started for used the old model");
        let b = for_source(&src, &info, &with_subject);
        assert!(!Arc::ptr_eq(&a, &b), "the analysis of the replaced model stayed cached");
        assert!(b.subject.data.iter().all(|v| *v == 0.25), "the new model's subject");
    }
    /// A photo keyed by its identity is keyed by the frame the models sample, which carries the vignetting calibration's
    /// gain and the estimated lateral CA (I-A03): turning either on is another frame, so a cached Sky, Subject or scene
    /// analysis made on the other one is not reused. White balance and the flips are not part of it, and one photo at
    /// two decode sizes is one key.
    #[test]
    fn an_identity_key_follows_the_calibration_and_remove_ca_and_nothing_the_models_do_not_see() {
        use crate::vignetting_calibration::tests::{raw_scene, settings};
        let (img, map, raw_info) = raw_scene();
        let info = SourceInfo { identity: Some(crate::SourceIdentity { key: 99, size: [240, 160] }), ..raw_info };
        let key = |s: &DevelopSettings| photo_key(&img, &info, s, "scene", ());
        let base = DevelopSettings::default();
        let k = key(&base);
        let cal = settings(Some(map.clone()), 100.0);
        assert_ne!(key(&cal), k, "the calibration");
        assert_ne!(key(&cal), key(&settings(Some(map), 40.0)), "its amount");
        let mut ca = base.clone();
        ca.optics.remove_ca = true;
        assert_ne!(key(&ca), k, "Remove CA");
        let mut ca_off = ca.clone();
        ca_off.disabled_sections.push("optics".into());
        assert_eq!(key(&ca_off), k, "Remove CA with the Optics eye off applies nothing");
        let mut other = base.clone();
        other.light.exposure = 1.0;
        other.wb.temp = 9000.0;
        other.crop.flip_h = true;
        assert_eq!(key(&other), k, "exposure, white balance and a flip");
        let small = Rgb32f::from_fn(120, 80, |x, y| [x as f32 / 120.0, y as f32 / 80.0, 0.3]);
        assert_eq!(photo_key(&small, &info, &cal, "scene", ()), key(&cal), "another decode size of the photo");
    }
}
