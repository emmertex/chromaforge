//! `faces.detect`: find faces with the open MediaPipe face model (Face Landmarker: BlazeFace and FaceMesh-V2,
//! Apache-2.0, `ai.models.download {"id": "face"}`), the one Retouch uses. It replaced YuNet, whose weights were
//! trained on WIDER FACE (CC BY-NC-ND); a YuNet installed by an older version is left where it is and not used.
//!
//! The photo is rendered upright and uncropped with default settings (so edits, crops and rotations you have
//! made do not matter), the detector runs on it, and the faces come back as fractions of the photo's width
//! and height, the same frame face regions from XMP use. Unless `apply` is false, they are added to the photo as
//! unnamed face regions in one undoable step; earlier detections are replaced, and regions that came from XMP (or
//! that you drew or named) are never touched. Its unnamed boxes stay in the catalog: they are never written to a sidecar
//! (`crate::sidecar`), which is not rewritten for them.

use std::sync::{Arc, Mutex, PoisonError};
use web_time::Instant;

use lcc_catalog::Op;
use lcc_develop::DevelopSettings;
use lcc_faces::yunet::Face;
use lcc_meta::{Region, RegionKind};
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd, has_selection};
use crate::{AiModel, EngineError, Result, Session};

const C: &str = "faces.detect";
/// Regions made by this command say so in their description; only those are replaced on a new run.
pub(crate) const MARK: &str = "Detected by ";
pub(crate) const LABEL: &str = "MediaPipe Face Landmarker";
/// Long edge of the picture the detector looks at.
const LOOK_EDGE: usize = 1280;
/// How much a detection must overlap a region the photo already has to count as the same face.
const EXISTING_IOU: f64 = 0.3;
/// The default score a face must reach (BlazeFace's own floor is 0.65).
const DEFAULT_SCORE: f32 = 0.65;
/// The score a face found only in the tiles of `fine` must reach (issue #1794). Over a hundred enlarged views of
/// one picture make textures (foliage, windows, clothes) look like faces: on a 450-photo sample of a real library,
/// 70 of 82 false faces were found only in the tiles, against 12 of 180 named faces.
const TILE_ONLY_SCORE: f32 = 0.95;
/// Most faces one photo gives.
const DEFAULT_MAX_FACES: usize = 200;

/// Why [`detector`] has no detector to give.
#[derive(Debug)]
pub(crate) enum NoDetector {
    /// Not downloaded yet: a frontend offers the download ([`crate::ErrorKind::ModelMissing`]).
    #[cfg_attr(not(feature = "sam"), allow(dead_code))]
    NotInstalled(String),
    /// Not in this build, or there but unusable: says what to do.
    Unusable(String),
}

impl NoDetector {
    /// Command `cmd`'s error for it (an invalid-parameters message, as before kinds existed).
    pub(crate) fn into_error(self, cmd: &str) -> EngineError {
        match self {
            Self::NotInstalled(why) => EngineError::ModelMissing { model: AiModel::FaceDetector, msg: bad(cmd, why).to_string() },
            Self::Unusable(why) => bad(cmd, why),
        }
    }
}

/// The open face model, loaded.
pub(crate) struct Finder {
    #[cfg(feature = "sam")]
    model: Arc<lcc_segment::people::FaceModel>,
    #[cfg(feature = "sam")]
    score: f32,
}

impl Finder {
    /// The faces in an 8-bit RGB picture (`w × h`), left to right: boxes and five landmarks as fractions of the
    /// picture (the eyes, the nose tip and the mouth corners, from FaceMesh where it placed its landmarks). `fine`
    /// also looks in overlapping tiles of half the picture, which finds smaller faces (group photos) at about four
    /// times the cost; a face found only there needs [`TILE_ONLY_SCORE`] and FaceMesh's confirmation.
    pub(crate) fn detect(&self, rgb: &[u8], w: usize, h: usize, fine: bool) -> std::result::Result<Vec<Face>, String> {
        #[cfg(feature = "sam")]
        {
            use lcc_tflite::mediapipe;
            if w == 0 || h == 0 || rgb.len() < w.saturating_mul(h).saturating_mul(3) {
                return Ok(Vec::new());
            }
            let mut dets = self.model.detect(rgb, w, h).map_err(|e| e.to_string())?;
            let whole = if fine { dets.clone() } else { Vec::new() };
            if fine && w.min(h) >= 512 {
                // half-size tiles, overlapping by half: each is searched like a whole photo
                let (tw, th) = (w / 2, h / 2);
                let tiles = [0, w / 4, w - tw].into_iter().flat_map(|x| [0, h / 4, h - th].into_iter().map(move |y| (x, y)));
                for (x0, y0) in tiles {
                    let mut tile = Vec::with_capacity(tw * th * 3);
                    for y in y0..y0 + th {
                        tile.extend_from_slice(rgb.get((y * w + x0) * 3..(y * w + x0 + tw) * 3).unwrap_or(&[]));
                    }
                    if tile.len() != tw * th * 3 {
                        continue;
                    }
                    for d in self.model.detect(&tile, tw, th).map_err(|e| e.to_string())? {
                        dets.push(d.from_window(x0 as f32, y0 as f32, 1.0));
                    }
                }
                dets = mediapipe::merge_windows(dets, 0.3);
                dets.sort_by(|a, b| a.center()[0].total_cmp(&b.center()[0]));
            }
            let mut out = Vec::new();
            for d in dets {
                let tile_only = fine && !whole.iter().any(|o| o.overlap(&d) > 0.3);
                // Reject tiny/weak candidates before running the expensive landmark model.
                if !passes_score(d.score, self.score, tile_only) || d.width().min(d.height()) < 24.0 {
                    continue;
                }
                let landmarks = self.model.landmarks(rgb, w, h, &d).map_err(|e| e.to_string())?;
                if !confirmed(d.score, tile_only, landmarks.is_some()) {
                    continue;
                }
                // A retry crop can lock onto a neighbouring face. Never attach that person's
                // embedding to this box (for example a false detection on their hand).
                if landmarks.as_ref().is_some_and(|lm| !mediapipe::landmarks_match_detection(&d, lm)) {
                    continue;
                }
                let found = crate::segment::FoundFace::from_pixels(&lcc_segment::people::Face { detection: d, landmarks }, w as f32, h as f32);
                let [x0, y0, x1, y1] = found.rect;
                out.push(Face { x0, y0, x1, y1, score: found.score, landmarks: found.five() });
            }
            Ok(out)
        }
        #[cfg(not(feature = "sam"))]
        {
            let _ = (rgb, w, h, fine);
            Err(NOT_AVAILABLE.into())
        }
    }

    /// The five landmarks a recogniser aligns by (fractions of the picture, as [`Finder::detect`] gives them) for the
    /// face inside a region box `[x0, y0, x1, y1]` (fractions of the picture) that no detection matched: a loose
    /// sidecar box or a hand-drawn one. FaceMesh is run on the box as if the detector had found an upright face there;
    /// `None` when it sees no face there, or one that is not the box's (a neighbour, a much smaller or larger face).
    pub(crate) fn landmarks_in_box(&self, rgb: &[u8], w: usize, h: usize, rect: [f32; 4]) -> Option<[(f32, f32); 5]> {
        #[cfg(feature = "sam")]
        {
            if w == 0 || h == 0 || rgb.len() < w.saturating_mul(h).saturating_mul(3) || !rect.iter().all(|v| v.is_finite()) {
                return None;
            }
            let (wf, hf) = (w as f32, h as f32);
            let [x0, y0, x1, y1] =
                [rect[0].clamp(0.0, 1.0) * wf, rect[1].clamp(0.0, 1.0) * hf, rect[2].clamp(0.0, 1.0) * wf, rect[3].clamp(0.0, 1.0) * hf];
            let (bw, bh) = (x1 - x0, y1 - y0);
            if bw.min(bh) < 24.0 {
                return None;
            }
            // where BlazeFace puts an upright face's eyes, nose, mouth and ears in its box: only the eyes' slope (level)
            // and the box itself steer where FaceMesh looks
            let at = |u: f32, v: f32| [x0 + u * bw, y0 + v * bh];
            let d = lcc_tflite::mediapipe::Detection {
                x0,
                y0,
                x1,
                y1,
                score: 1.0,
                keypoints: [at(0.3, 0.4), at(0.7, 0.4), at(0.5, 0.58), at(0.5, 0.76), at(0.05, 0.45), at(0.95, 0.45)],
            };
            let lm = self.model.landmarks(rgb, w, h, &d).ok()??;
            if !lcc_tflite::mediapipe::landmarks_match_detection(&d, &lm) {
                return None;
            }
            let found = crate::segment::FoundFace::from_pixels(&lcc_segment::people::Face { detection: d, landmarks: Some(lm) }, wf, hf);
            let five = found.five();
            five.iter().all(|(x, y)| x.is_finite() && y.is_finite()).then_some(five)
        }
        #[cfg(not(feature = "sam"))]
        {
            let _ = (rgb, w, h, rect);
            None
        }
    }
}

/// Whether a detection scoring `score` is strong enough, the user's `floor` holding for every face and
/// [`TILE_ONLY_SCORE`] for one found only in the tiles of `fine`.
#[cfg_attr(not(feature = "sam"), allow(dead_code))]
fn passes_score(score: f32, floor: f32, tile_only: bool) -> bool {
    score >= floor && (!tile_only || score >= TILE_ONLY_SCORE.max(floor))
}

/// Whether FaceMesh's verdict (`meshed`: it placed landmarks) confirms a detection. A detector at least 0.9 sure
/// stands without it, except for a face found only in the tiles: FaceMesh not seeing a face there means a pattern, a
/// paw, a circuit board (the detector alone takes those for faces, mostly in the tiles of `fine`).
#[cfg_attr(not(feature = "sam"), allow(dead_code))]
fn confirmed(score: f32, tile_only: bool, meshed: bool) -> bool {
    meshed || (!tile_only && score >= 0.9)
}

#[cfg(not(feature = "sam"))]
const NOT_AVAILABLE: &str = "finding faces needs the open AI models, which this build does not include";

/// The installed face model, loaded once and kept (a new one is loaded when its folder changes).
/// (also used by the background scan, which aligns faces by the landmarks and finds faces in photos that have none)
pub(crate) fn detector(s: &Session) -> std::result::Result<Arc<Finder>, NoDetector> {
    #[cfg(feature = "sam")]
    {
        let dir = match s.segmenter.require_open_model("face", AiModel::FaceDetector) {
            Ok(d) => d,
            Err(EngineError::ModelMissing { msg, .. }) => return Err(NoDetector::NotInstalled(msg)),
            Err(e) => return Err(NoDetector::Unusable(e.to_string())),
        };
        let model = crate::segment::face_model(&dir).map_err(NoDetector::Unusable)?;
        #[cfg(not(target_arch = "wasm32"))]
        offer_detection_gpu(s, &model);
        let score = s.face_models_dir.as_deref().map(super::face_models::read_settings).unwrap_or_default().detection_score();
        Ok(Arc::new(Finder { model, score }))
    }
    #[cfg(not(feature = "sam"))]
    {
        let _ = s;
        Err(NoDetector::Unusable(NOT_AVAILABLE.into()))
    }
}

/// The face model last offered to the GPU (its address), so each loaded model is checked once.
#[cfg(all(feature = "sam", not(target_arch = "wasm32")))]
static DETECTION_OFFERED: Mutex<usize> = Mutex::new(0);

/// Offer a newly loaded face model to the GPU ([`offer_gpu`]: in the background, checked against the CPU, kept only
/// when faster), or move it off a card that stopped working ([`move_off_lost_card`]).
#[cfg(all(feature = "sam", not(target_arch = "wasm32")))]
fn offer_detection_gpu(s: &Session, model: &Arc<lcc_segment::people::FaceModel>) {
    let attach = |m: Arc<lcc_segment::people::FaceModel>| {
        move |gpu: Arc<dyn lcc_faces::net::Accelerator>| -> std::result::Result<(), String> {
            let what = m.accelerate(gpu, true)?;
            log::info!("faces: {what} run on the GPU");
            Ok(())
        }
    };
    let at = Arc::as_ptr(model) as usize;
    let fresh = {
        let mut offered = DETECTION_OFFERED.lock().unwrap_or_else(PoisonError::into_inner);
        std::mem::replace(&mut *offered, at) != at
    };
    if fresh {
        offer_gpu(s, "detection", attach(model.clone()));
    } else {
        move_off_lost_card(s, "detection", model.accelerated(), attach(model.clone()));
    }
}

/// Keep face detection on the CPU (`cpu`), or let the next run offer it to the GPU again.
fn set_detection_cpu_only(s: &Session, cpu: bool) {
    #[cfg(all(feature = "sam", not(target_arch = "wasm32")))]
    {
        *DETECTION_OFFERED.lock().unwrap_or_else(PoisonError::into_inner) = 0;
        if s.segmenter.open_model_installed("face")
            && let Ok(dir) = s.segmenter.require_open_model("face", AiModel::FaceDetector)
            && let Ok(model) = crate::segment::face_model(&dir)
        {
            model.detach();
        }
    }
    let _ = s;
    let st = if cpu { GpuState { why: Some("the CPU is chosen in Settings".into()), ..GpuState::default() } } else { GpuState::default() };
    set_gpu_state("detection", st);
}

/// Where a face model runs, for Settings ▸ Faces and `faces.gpu`.
#[derive(Clone, Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GpuState {
    /// The background check is still running.
    pub checking: bool,
    /// The GPU it runs on; `None` when it runs on the CPU.
    pub device: Option<String>,
    /// Which card that is (`second`, the second graphics card, or `editing`); `None` on the CPU.
    pub card: Option<&'static str>,
    /// Active compute precision (`"fp16"` or `"fp32"`); `None` on the CPU.
    pub precision: Option<&'static str>,
    /// Why it runs on the CPU.
    pub why: Option<String>,
}

/// Each model's [`GpuState`], by what it does ("detection", "recognition").
static GPU_STATE: Mutex<Vec<(&'static str, GpuState)>> = Mutex::new(Vec::new());

pub(crate) fn gpu_state(what: &str) -> Option<GpuState> {
    GPU_STATE.lock().unwrap_or_else(PoisonError::into_inner).iter().find(|(w, _)| *w == what).map(|(_, st)| st.clone())
}

/// Counts the writes to recognition's state, so a late check can tell that a newer answer is there.
static RECOGNITION_WRITES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(test)]
pub(crate) fn set_gpu_state_for_test(what: &'static str, st: GpuState) {
    set_gpu_state(what, st);
}

fn set_gpu_state(what: &'static str, st: GpuState) {
    if what == "recognition" {
        RECOGNITION_WRITES.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }
    let mut all = GPU_STATE.lock().unwrap_or_else(PoisonError::into_inner);
    match all.iter_mut().find(|(w, _)| *w == what) {
        Some((_, old)) => *old = st,
        None => all.push((what, st)),
    }
}

/// The user chose the CPU for face models (Settings ▸ Faces).
pub(crate) fn cpu_only(s: &Session) -> bool {
    s.face_models_dir.as_deref().is_some_and(|d| super::face_models::read_settings(d).is_cpu_only())
}

#[cfg(not(target_arch = "wasm32"))]
fn configured_gpu(s: &Session) -> (String, lcc_gpu::faces::Precision, Option<std::path::PathBuf>) {
    let st = s.face_models_dir.as_deref().map(super::face_models::read_settings).unwrap_or_default();
    let device = st.effective_device();
    let precision = match st.effective_precision() {
        "fp16" => lcc_gpu::faces::Precision::Fp16,
        "fp32" => lcc_gpu::faces::Precision::Fp32,
        _ => lcc_gpu::faces::Precision::Auto,
    };
    let cache_dir = s.face_models_dir.as_deref().map(|d| d.join(".gpu-cache"));
    (device, precision, cache_dir)
}

/// Check in the background whether the GPU runs a face model faster than the CPU and gives its results; the model
/// runs on the CPU meanwhile, and stays there when the GPU is off, missing, wrong or slower, or the user chose the CPU.
/// In `auto` precision mode, tries FP16 first (on adapters supporting `SHADER_F16`) and automatically falls back to
/// FP32 and then CPU if FP16 has accuracy drift or is slower. The check shows in the activity stack while it runs.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn offer_gpu(
    s: &Session,
    what: &'static str,
    mut attach: impl FnMut(Arc<dyn lcc_faces::net::Accelerator>) -> std::result::Result<(), String> + Send + 'static,
) {
    if cpu_only(s) {
        set_gpu_state(what, GpuState { why: Some("the CPU is chosen in Settings".into()), ..GpuState::default() });
        return;
    }
    let (device_choice, prec, cache_dir) = configured_gpu(s);
    lcc_gpu::faces::set_cache_dir(cache_dir);
    let task = s.activity.start(
        "facesGpu",
        "Checking the GPU for faces",
        crate::activity::Cancel::Drop("one GPU check that writes nothing; the next start checks again"),
    );
    task.detail(what);
    set_gpu_state(what, GpuState { checking: true, ..GpuState::default() });
    let spawned = std::thread::Builder::new().name(format!("faces-gpu-{what}")).spawn(move || {
        let _task = task;
        let gpu = match lcc_gpu::faces::accelerator_for((device_choice != "auto").then_some(device_choice.as_str()), prec) {
            Ok(gpu) => gpu,
            Err(why) => {
                log::info!("faces: {what} runs on the CPU ({why})");
                return set_gpu_state(what, GpuState { why: Some(why), ..GpuState::default() });
            }
        };
        let (res, used_gpu) = match attach(gpu.clone() as Arc<dyn lcc_faces::net::Accelerator>) {
            Ok(()) => (Ok(()), gpu),
            Err(why) if prec == lcc_gpu::faces::Precision::Auto && gpu.precision_name() == "fp16" => {
                let fp32 = gpu.as_fp32();
                log::info!("faces: {what} FP16 check fell back ({why}); trying FP32");
                (attach(fp32.clone() as Arc<dyn lcc_faces::net::Accelerator>), fp32)
            }
            Err(why) => (Err(why), gpu),
        };
        match res {
            Ok(()) => {
                let device = lcc_faces::net::Accelerator::device(&*used_gpu);
                let card = used_gpu.card().id();
                let precision = used_gpu.precision_name();
                log::info!("faces: {what} runs on {device} ({precision}, the {card} card)");
                set_gpu_state(what, GpuState { device: Some(device), card: Some(card), precision: Some(precision), ..GpuState::default() });
            }
            Err(why) => {
                log::info!("faces: {what} stays on the CPU: {why}");
                set_gpu_state(what, GpuState { why: Some(why), ..GpuState::default() });
            }
        }
    });
    if let Err(e) = spawned {
        log::warn!("faces: could not check the GPU for {what}: {e}");
        set_gpu_state(what, GpuState { why: Some(format!("could not check the GPU: {e}")), ..GpuState::default() });
    }
}

/// Prepare a TensorRT session for an ONNX face recognizer on a worker; the model's checked Rust/wgpu path remains
/// available throughout and is used automatically if TensorRT cannot load, fails its equivalence check, or later errors.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn offer_tensorrt(s: &Session, embedder: Arc<lcc_faces::runtime::Embedder>) {
    if cpu_only(s) {
        return;
    }
    let task = s.activity.start(
        "facesGpu",
        "Preparing TensorRT for face recognition",
        crate::activity::Cancel::Drop("a TensorRT session check whose result needs no saving"),
    );
    task.detail("TensorRT recognition");
    set_gpu_state("recognition", GpuState { checking: true, ..GpuState::default() });
    let spawned = std::thread::Builder::new().name("faces-tensorrt-setup".into()).spawn(move || {
        let _task = task;
        match embedder.enable_tensorrt() {
            Ok(provider) => {
                log::info!("faces: recognition uses {provider}");
                set_gpu_state(
                    "recognition",
                    GpuState { device: Some("TensorRT (ONNX Runtime)".into()), precision: Some("fp16"), ..GpuState::default() },
                );
            }
            Err(why) => {
                log::warn!("faces: TensorRT recognition setup failed; the verified Rust/wgpu fallback stays active: {why}");
                let fallback = if let Some(accelerator) = embedder.net().accelerator() {
                    GpuState { device: Some(accelerator.device()), precision: Some(accelerator.precision()), ..GpuState::default() }
                } else {
                    GpuState { why: Some(why.to_string()), ..GpuState::default() }
                };
                set_gpu_state("recognition", fallback);
            }
        }
    });
    if let Err(e) = spawned {
        log::warn!("faces: could not start TensorRT setup: {e}");
        set_gpu_state("recognition", GpuState { why: Some(format!("could not start TensorRT setup: {e}")), ..GpuState::default() });
    }
}

/// The card a model that was on the GPU (`st`) has to leave: its net dropped the accelerator (`attached` false) because
/// that card stopped working. A model the GPU merely failed once (out of memory, a wrong answer) stays on the CPU, as
/// before there were two cards.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn lost_card(st: &GpuState, attached: bool) -> Option<lcc_gpu::faces::Card> {
    if st.checking || attached || st.device.is_none() {
        return None;
    }
    let card = lcc_gpu::ai::CARDS.into_iter().find(|c| st.card == Some(c.id()))?;
    lcc_gpu::faces::broken_reason_on(card).is_some().then_some(card)
}

/// When the card model `what` ran on stopped working ([`lost_card`]), offer the model to the GPU again: it goes to the
/// other card when that works ([`lcc_gpu::faces::accelerator_for`], checked against the CPU there as at first), else it
/// stays on the CPU and says why. Cheap to call every frame; each card is given up on once, so this ends.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn move_off_lost_card(
    s: &Session,
    what: &'static str,
    attached: bool,
    attach: impl FnMut(Arc<dyn lcc_faces::net::Accelerator>) -> std::result::Result<(), String> + Send + 'static,
) -> bool {
    let Some(card) = gpu_state(what).and_then(|st| lost_card(&st, attached)) else { return false };
    log::info!("faces: the {} card stopped working; {what} tries the other card", card.id());
    offer_gpu(s, what, attach);
    true
}

/// `faces.gpu`: where the face models run, and the device/precision choices.
fn gpu(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "faces.gpu";
    let cpu_param = match p.get("cpuOnly") {
        None => None,
        Some(v) => Some(v.as_bool().ok_or_else(|| bad(C, "`cpuOnly` is true or false"))?),
    };
    let dev_param = match p.get("device") {
        None => None,
        Some(v) => {
            let raw = v.as_str().ok_or_else(|| bad(C, "`device` must be a string"))?.trim();
            if raw.is_empty() || raw.eq_ignore_ascii_case("auto") {
                Some("auto".to_string())
            } else if raw.eq_ignore_ascii_case("cpu") {
                Some("cpu".to_string())
            } else {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    let parsed = lcc_gpu::cards::AdapterKey::parse(raw).ok_or_else(|| bad(C, format!("unknown device `{raw}`")))?;
                    let adapters = if s.draws_a_window {
                        lcc_gpu::adapters_or_list_later().ok_or_else(|| bad(C, "the graphics cards are still being listed; try again"))?
                    } else {
                        lcc_gpu::faces::available_devices()
                    };
                    let entry = lcc_gpu::cards::find_card(&adapters, &parsed, |_| true)
                        .and_then(|i| adapters.get(i))
                        .ok_or_else(|| bad(C, format!("unknown graphics card `{raw}`")))?;
                    if !entry.usable {
                        let reason = entry.why_not.as_deref().unwrap_or("card is not usable");
                        return Err(bad(C, format!("graphics card `{raw}` is not usable: {reason}")));
                    }
                    Some(entry.key.to_string())
                }
                #[cfg(target_arch = "wasm32")]
                {
                    return Err(bad(C, "GPU devices are not supported on this platform"));
                }
            }
        }
    };
    let backend_param = match p.get("onnxBackend") {
        None => None,
        Some(v) => {
            let raw = v.as_str().ok_or_else(|| bad(C, "`onnxBackend` must be a string"))?.trim();
            if raw.is_empty() || raw.eq_ignore_ascii_case("auto") {
                Some("auto".to_string())
            } else if raw.eq_ignore_ascii_case("tensorrt") {
                Some("tensorrt".to_string())
            } else {
                return Err(bad(C, "`onnxBackend` is `auto` or `tensorrt`"));
            }
        }
    };
    let prec_param = match p.get("precision") {
        None => None,
        Some(v) => {
            let raw = v.as_str().ok_or_else(|| bad(C, "`precision` must be a string"))?.trim();
            if raw.is_empty() || raw.eq_ignore_ascii_case("auto") {
                Some("auto".to_string())
            } else if raw.eq_ignore_ascii_case("fp16") {
                Some("fp16".to_string())
            } else if raw.eq_ignore_ascii_case("fp32") {
                Some("fp32".to_string())
            } else {
                return Err(bad(C, "`precision` is `auto`, `fp16`, or `fp32`"));
            }
        }
    };

    if let (Some(cpu), Some(dev)) = (cpu_param, dev_param.as_deref()) {
        if cpu && dev != "cpu" {
            return Err(bad(C, "cannot set both `cpuOnly: true` and a GPU `device`"));
        }
        if !cpu && dev == "cpu" {
            return Err(bad(C, "cannot set both `cpuOnly: false` and `device: \"cpu\"`"));
        }
    }

    let resolved_device = dev_param.or_else(|| cpu_param.map(|cpu| if cpu { "cpu".to_string() } else { "auto".to_string() }));
    if resolved_device.is_some() || prec_param.is_some() || backend_param.is_some() {
        let dir = s.face_models_dir.clone().ok_or_else(|| bad(C, "this build has nowhere to keep face models (the desktop app does)"))?;
        #[cfg(not(target_arch = "wasm32"))]
        lcc_gpu::faces::set_cache_dir(Some(dir.join(".gpu-cache")));
        let saved = super::face_models::set_gpu_settings(&dir, resolved_device.as_deref(), prec_param.as_deref(), backend_param.as_deref())?;
        let cpu = saved.is_cpu_only();
        #[cfg(not(target_arch = "wasm32"))]
        let embedder = s.faces.embedder.as_ref().map(|(_, e)| e.clone());
        #[cfg(target_arch = "wasm32")]
        let embedder: Option<Arc<lcc_faces::runtime::Embedder>> = None;
        set_detection_cpu_only(s, cpu);
        if cpu {
            if let Some(e) = &embedder {
                e.disable_tensorrt();
                e.net().detach();
            }
            set_gpu_state("recognition", GpuState { why: Some("the CPU is chosen in Settings".into()), ..GpuState::default() });
        } else {
            #[cfg(not(target_arch = "wasm32"))]
            {
                lcc_gpu::faces::reset();
                if let Some(e) = embedder {
                    e.disable_tensorrt();
                    e.net().detach();
                    let for_gpu = e.clone();
                    offer_gpu(s, "recognition", move |gpu| for_gpu.accelerate(gpu, true).map_err(|e| e.to_string()));
                    if saved.effective_onnx_backend() == "tensorrt" {
                        offer_tensorrt(s, e);
                    }
                } else {
                    set_gpu_state("recognition", GpuState::default());
                }
                if s.segmenter.open_model_installed("face") {
                    let _ = detector(s);
                }
            }
        }
    }
    Ok(gpu_json(s))
}

/// Where face detection runs, for Settings ▸ Faces and `faces.gpu`.
pub(crate) fn detection_gpu_state(s: &Session) -> GpuState {
    if !s.segmenter.open_model_installed("face") {
        return GpuState { why: Some("Face detector model not installed".into()), ..GpuState::default() };
    }
    if cpu_only(s) {
        return GpuState { why: Some("the CPU is chosen in Settings".into()), ..GpuState::default() };
    }
    if let Some(st) = gpu_state("detection")
        && (st.device.is_some() || st.checking || st.why.is_some())
    {
        return st;
    }
    // Load the installed detector now, as recognition is, so it is offered to the GPU (in the background) before
    // the first scan instead of the status saying it is not loaded (#978). The model is cached once loaded.
    #[cfg(all(feature = "sam", not(target_arch = "wasm32")))]
    if detector(s).is_ok()
        && let Some(st) = gpu_state("detection")
        && (st.device.is_some() || st.checking || st.why.is_some())
    {
        return st;
    }
    GpuState {
        why: Some("Face Landmarker runs multithreaded on the CPU until faces are first looked for and the GPU is checked".into()),
        ..GpuState::default()
    }
}

/// Where face recognition runs, for Settings ▸ Faces and `faces.gpu`.
pub(crate) fn recognition_gpu_state(s: &Session) -> GpuState {
    // The user's CPU choice wins over the process-wide entry, which a background GPU check (or another session)
    // can still write after the switch, as `detection_gpu_state` does.
    if cpu_only(s) {
        return GpuState { why: Some("the CPU is chosen in Settings".into()), ..GpuState::default() };
    }
    if let Some(st) = gpu_state("recognition")
        && (st.device.is_some() || st.checking || st.why.is_some())
    {
        return st;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some((_, e)) = &s.faces.embedder
        && let Some(a) = e.net().accelerator()
    {
        return GpuState { device: Some(a.device()), precision: Some(a.precision()), ..GpuState::default() };
    }
    let dir = s.face_models_dir.as_deref();
    let has_embedder = dir.is_some_and(|d| super::face_models::read_settings(d).embedder.is_some());
    if !has_embedder {
        return GpuState { why: Some("No recognition model chosen".into()), ..GpuState::default() };
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        // asked for on the UI thread (the People view is where a start can open): no driver is waited for before one
        // has answered a listing
        if s.draws_a_window && lcc_gpu::adapters_or_list_later().is_none() {
            return GpuState { checking: true, ..GpuState::default() };
        }
        let (device_choice, prec, cache_dir) = configured_gpu(s);
        lcc_gpu::faces::set_cache_dir(cache_dir);
        if s.draws_a_window {
            return recognition_checked_later(device_choice, prec);
        }
        match lcc_gpu::faces::accelerator_for((device_choice != "auto").then_some(device_choice.as_str()), prec) {
            Ok(gpu) => GpuState {
                device: Some(lcc_faces::net::Accelerator::device(&*gpu)),
                card: Some(gpu.card().id()),
                precision: Some(gpu.precision_name()),
                ..GpuState::default()
            },
            Err(why) => GpuState { why: Some(why), ..GpuState::default() },
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        GpuState { why: Some("GPU acceleration is not supported on WebAssembly".into()), ..GpuState::default() }
    }
}

/// Making a face device waits for the driver: on a thread of its own, so the frame that asked goes on. The answer is
/// kept for the next ask.
#[cfg(not(target_arch = "wasm32"))]
fn recognition_checked_later(device_choice: String, prec: lcc_gpu::faces::Precision) -> GpuState {
    let checking = GpuState { checking: true, ..GpuState::default() };
    set_gpu_state("recognition", checking.clone());
    let asked = RECOGNITION_WRITES.load(std::sync::atomic::Ordering::Acquire);
    let spawned = std::thread::Builder::new().name("lc-face-gpu-status".into()).spawn(move || {
        let state = match lcc_gpu::faces::accelerator_for((device_choice != "auto").then_some(device_choice.as_str()), prec) {
            Ok(gpu) => GpuState {
                device: Some(lcc_faces::net::Accelerator::device(&*gpu)),
                card: Some(gpu.card().id()),
                precision: Some(gpu.precision_name()),
                ..GpuState::default()
            },
            Err(why) => GpuState { why: Some(why), ..GpuState::default() },
        };
        // not over a verdict or a choice made meanwhile
        if RECOGNITION_WRITES.load(std::sync::atomic::Ordering::Acquire) == asked {
            set_gpu_state("recognition", state);
        }
    });
    if spawned.is_err() {
        set_gpu_state("recognition", GpuState::default());
    }
    checking
}

/// What `faces.gpu` and `faces.models.list` say about the GPU.
pub(crate) fn gpu_json(s: &Session) -> Value {
    let st = s.face_models_dir.as_deref().map(super::face_models::read_settings).unwrap_or_default();
    let cpu_only = st.is_cpu_only();
    let device_choice = st.effective_device();
    let precision_choice = st.effective_precision();
    let onnx_backend_choice = st.effective_onnx_backend();
    let mut recognition = recognition_gpu_state(s);
    #[cfg(not(target_arch = "wasm32"))]
    let tensorrt_active = s.faces.embedder.as_ref().is_some_and(|(_, embedder)| embedder.tensorrt_active());
    #[cfg(target_arch = "wasm32")]
    let tensorrt_active = false;
    if tensorrt_active {
        recognition = GpuState { device: Some("TensorRT (ONNX Runtime)".into()), precision: Some("fp16"), ..GpuState::default() };
    } else if recognition.device.as_deref() == Some("TensorRT (ONNX Runtime)") {
        recognition = GpuState::default();
    }
    #[cfg(not(target_arch = "wasm32"))]
    let gpu_devices: Vec<Value> = {
        // a one-shot CLI or MCP call waits for the list: it has no later moment to show it
        let cards = if s.draws_a_window { lcc_gpu::adapters_or_list_later().unwrap_or_default() } else { lcc_gpu::faces::available_devices() };
        cards
            .iter()
            .map(|a| {
                let mut name = a.name.clone();
                if cards.iter().filter(|c| c.key.same_model(&a.key)).count() > 1 {
                    name = format!("{name} #{}", a.key.index);
                }
                if a.drives_screen {
                    name = format!("{name} (screen)");
                }
                json!({
                    "id": a.key.to_string(),
                    "name": name,
                    "backend": a.backend,
                    "kind": "gpu",
                    "usable": a.usable,
                    "dedicated": a.kind == lcc_gpu::cards::AdapterKind::Dedicated,
                    "nvidia": a.key.vendor == 0x10de,
                    "whyNot": a.why_not,
                })
            })
            .collect()
    };
    #[cfg(target_arch = "wasm32")]
    let gpu_devices: Vec<Value> = Vec::new();
    let available_devices: Vec<Value> = std::iter::once(json!({
        "id": "auto",
        "name": "Automatic",
        "kind": "auto",
    }))
    .chain(std::iter::once(json!({
        "id": "cpu",
        "name": "CPU",
        "kind": "cpu",
    })))
    .chain(gpu_devices)
    .collect();
    json!({
        "cpuOnly": cpu_only,
        "deviceChoice": device_choice,
        "precisionChoice": precision_choice,
        "onnxBackendChoice": onnx_backend_choice,
        "availableDevices": available_devices,
        "detection": detection_gpu_state(s),
        "recognition": recognition,
    })
}

fn face_json(f: &Face) -> Value {
    json!({
        "rect": {"x0": f.x0, "y0": f.y0, "x1": f.x1, "y1": f.y1},
        "score": f.score,
        "landmarks": f.landmarks.iter().map(|(x, y)| json!([x, y])).collect::<Vec<_>>(),
    })
}

/// A detected face that lies on a region the photo already has (from XMP, drawn or named) is that region, not a new face.
pub(crate) fn overlaps_existing(f: &Face, regions: &[Region]) -> bool {
    regions.iter().any(|r| {
        let (w, h) = (
            (r.rect.x1.min(f64::from(f.x1)) - r.rect.x0.max(f64::from(f.x0))).max(0.0),
            (r.rect.y1.min(f64::from(f.y1)) - r.rect.y0.max(f64::from(f.y0))).max(0.0),
        );
        let inter = w * h;
        let union = (r.rect.x1 - r.rect.x0) * (r.rect.y1 - r.rect.y0) + f64::from((f.x1 - f.x0) * (f.y1 - f.y0)) - inter;
        union > 0.0 && inter / union >= EXISTING_IOU
    })
}

/// A region Detect Faces may replace: one it found earlier that is still an unnamed Face region.
/// Ignored faces, named faces and other region kinds stay in the catalog.
pub(crate) fn is_detected(r: &Region) -> bool {
    r.kind == RegionKind::Face
        && r.name.as_deref().is_none_or(|name| name.trim().is_empty())
        && r.description.as_deref().is_some_and(|d| d.starts_with(MARK))
}

/// What `faces.detect` was asked for.
#[derive(Clone, Copy)]
struct Options {
    apply: bool,
    score: f32,
    max_faces: usize,
    fine: bool,
}

fn options(p: &Value) -> Options {
    Options {
        apply: p.get("apply").and_then(Value::as_bool).unwrap_or(true),
        score: p.get("score").and_then(Value::as_f64).filter(|v| v.is_finite()).map_or(DEFAULT_SCORE, |v| v as f32),
        max_faces: p.get("maxFaces").and_then(Value::as_u64).map_or(DEFAULT_MAX_FACES, |v| usize::try_from(v).unwrap_or(DEFAULT_MAX_FACES)),
        fine: p.get("fine").and_then(Value::as_bool).unwrap_or(true),
    }
}

/// The photo `job` renders, as 8-bit RGB with its size.
fn rgb_of(job: crate::media::RenderJob) -> std::result::Result<(Vec<u8>, usize, usize), String> {
    let image = job.run().rendered?.image;
    let rgb: Vec<u8> = image.data.iter().flat_map(|px| [px[0], px[1], px[2]]).collect();
    Ok((rgb, image.width, image.height))
}

/// The faces in one photo that pass `o`.
fn find(detector: &Finder, job: crate::media::RenderJob, o: Options) -> std::result::Result<Vec<Face>, String> {
    let (rgb, width, height) = rgb_of(job)?;
    let mut f = detector.detect(&rgb, width, height, o.fine)?;
    f.retain(|f| f.score >= o.score);
    f.truncate(o.max_faces);
    Ok(f)
}

/// The job that renders `id` as the faces see it: upright, uncropped, default settings, its long edge at most [`LOOK_EDGE`].
fn look_job(s: &mut Session, id: lcc_catalog::PhotoId) -> Option<crate::media::RenderJob> {
    s.preview_job(id, LOOK_EDGE, LOOK_EDGE, false, &DevelopSettings::default())
}

/// Add the faces found to their photos (earlier detections replaced) in one undo step, and say what was done.
fn finish(s: &mut Session, o: Options, found: Vec<(lcc_catalog::PhotoId, std::result::Result<Vec<Face>, String>)>, ms: f64) -> Result<Value> {
    let (mut results, mut ops) = (Vec::new(), Vec::new());
    for (id, r) in found {
        let faces = match r {
            Ok(f) => f,
            Err(e) => {
                results.push(json!({"id": id.0, "error": e}));
                continue;
            }
        };
        if o.apply
            && let Some(photo) = s.catalog.photo(id)
        {
            let mut meta = photo.meta.clone();
            meta.regions.retain(|r| !is_detected(r));
            let fresh: Vec<&Face> = faces.iter().filter(|f| !overlaps_existing(f, &meta.regions)).collect();
            for f in fresh {
                meta.regions.push(Region {
                    rect: lcc_geom::Rect { x0: f64::from(f.x0), y0: f64::from(f.y0), x1: f64::from(f.x1), y1: f64::from(f.y1) },
                    kind: RegionKind::Face,
                    name: None,
                    description: Some(format!("{MARK}{LABEL}")),
                });
            }
            ops.push(Op::SetMeta { id, meta: Box::new(meta) });
        }
        results.push(json!({"id": id.0, "faces": faces.iter().map(face_json).collect::<Vec<_>>()}));
    }
    let applied = !ops.is_empty();
    if applied {
        let t = Instant::now();
        let n = ops.len();
        s.commit("Detect Faces", Op::Batch { ops })?;
        log::info!("faces: detected faces added to {n} photos in {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
        // regions are not written to XMP, so a sidecar must not be rewritten for this
        s.skip_auto_write = true;
    }
    Ok(json!({"detector": LABEL, "applied": applied, "photos": results, "ms": ms}))
}

/// A background Detect Faces run: its results arrive on `rx`; `cancel` stops it between photos.
pub(crate) struct DetectRun {
    rx: Mutex<std::sync::mpsc::Receiver<Done>>,
    cancel: Arc<std::sync::atomic::AtomicBool>,
    options: Options,
    total: usize,
    started: Instant,
}

enum Done {
    Photo(lcc_catalog::PhotoId, std::result::Result<Vec<Face>, String>),
    End { cancelled: bool },
}

/// `faces.detect`. Without `wait` it runs in the background (a row in the activity stack, cancellable) and the faces
/// land in one undo step when it is done (`faces.detectPump`, called every frame by the app).
fn detect(s: &mut Session, p: &Value) -> Result<Value> {
    use std::sync::atomic::{AtomicBool, Ordering};
    let o = options(p);
    let detector = detector(s).map_err(|e| e.into_error(C))?;
    let t0 = Instant::now();
    let ids = s.targets(p)?;
    if p.get("wait").and_then(Value::as_bool).unwrap_or(false) {
        let started = Instant::now();
        let found = ids
            .into_iter()
            .map(|id| {
                let r = look_job(s, id).ok_or_else(|| "no such photo".to_string()).and_then(|job| find(&detector, job, o));
                (id, r)
            })
            .collect();
        return finish(s, o, found, started.elapsed().as_secs_f64() * 1000.0);
    }
    if s.face_detect.as_ref().is_some_and(|r| !r.cancel.load(Ordering::Relaxed)) {
        return Err(bad(C, "a run is in progress already"));
    }
    let jobs: Vec<(lcc_catalog::PhotoId, Option<crate::media::RenderJob>)> = ids.into_iter().map(|id| (id, look_job(s, id))).collect();
    let total = jobs.len();
    let cancel = Arc::new(AtomicBool::new(false));
    let task = s.activity.start("faces", "Detecting faces", crate::activity::Cancel::Flag(cancel.clone()));
    task.progress(0, total as u64);
    let (tx, rx) = std::sync::mpsc::channel();
    let flag = cancel.clone();
    std::thread::Builder::new()
        .name("faces-detect".into())
        .spawn(move || {
            let mut done = 0u64;
            for (id, job) in jobs {
                if flag.load(Ordering::Relaxed) {
                    break;
                }
                let r = match job {
                    None => Err("no such photo".to_string()),
                    Some(job) => crate::guard::catch("finding faces", || find(&detector, job, o)).and_then(|r| r),
                };
                done += 1;
                task.progress(done, total as u64);
                let _ = tx.send(Done::Photo(id, r));
            }
            let _ = tx.send(Done::End { cancelled: flag.load(Ordering::Relaxed) });
            drop(task);
        })
        .map_err(|e| bad(C, format!("could not start ({e})")))?;
    log::info!("faces: {total} photos queued in {:.0} ms", t0.elapsed().as_secs_f64() * 1000.0);
    s.face_detect = Some(Arc::new(DetectRun { rx: Mutex::new(rx), cancel, options: o, total, started: Instant::now() }));
    s.face_detect_results.clear();
    Ok(json!({"done": false, "photos": total}))
}

/// `faces.detectPump`: cheap every frame. Takes in finished photos; when the run is over, adds the faces (one undo
/// step) and returns the summary once (`done: true`).
fn pump(s: &mut Session, _: &Value) -> Result<Value> {
    let Some(run) = s.face_detect.clone() else { return Ok(json!({"active": false})) };
    let mut end = None;
    {
        let rx = run.rx.lock().unwrap_or_else(PoisonError::into_inner);
        for d in rx.try_iter() {
            match d {
                Done::Photo(id, r) => s.face_detect_results.push((id, r)),
                Done::End { cancelled } => end = Some(cancelled),
            }
        }
    }
    let Some(cancelled) = end else {
        return Ok(json!({"active": true, "done": false, "looked": s.face_detect_results.len(), "photos": run.total}));
    };
    s.face_detect = None;
    let found = std::mem::take(&mut s.face_detect_results);
    log::info!("faces: detection of {} photos ran {:.1} s", found.len(), run.started.elapsed().as_secs_f64());
    let t = Instant::now();
    let mut out = finish(s, run.options, found, run.started.elapsed().as_secs_f64() * 1000.0)?;
    log::info!("faces: results taken in {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
    out["active"] = json!(false);
    out["done"] = json!(true);
    out["cancelled"] = json!(cancelled);
    Ok(out)
}

/// `faces.clearAndRescan`: forget what the scan learned about these photos' faces and detect them again. Faces you
/// named, drew or ignored are kept; the ones an earlier detection made are replaced.
fn clear_and_rescan(s: &mut Session, p: &Value) -> Result<Value> {
    let ids: Vec<lcc_catalog::PhotoId> = if p.get("ids").is_some() || s.selection.ids.len() > 1 { s.targets(p)? } else { s.visible_cloned() };
    let mut params = p.as_object().cloned().unwrap_or_default();
    params.insert("ids".into(), json!(ids.iter().map(|i| i.0).collect::<Vec<_>>()));
    let t = Instant::now();
    let started = detect(s, &Value::Object(params))?;
    log::info!("faces: rescan started in {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
    #[cfg(not(target_arch = "wasm32"))]
    {
        let t = Instant::now();
        for id in ids {
            s.faces.content_replaced(id);
        }
        log::info!("faces: scan state cleared in {:.0} ms", t.elapsed().as_secs_f64() * 1000.0);
        s.faces.epoch = s.faces.epoch.wrapping_add(1);
    }
    #[cfg(target_arch = "wasm32")]
    let _ = ids;
    Ok(started)
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "faces.detect",
            "Detect Faces",
            ["Library", "Faces"],
            None,
            "{ids?, wait?: bool (false: runs in the background, an activity row, and `faces.detectPump` takes the results), apply?: bool (default true), score?: 0.65, maxFaces?: 200, fine?: bool (true: also looks in tiles, for the small faces of group photos)} → {photos: [{id, faces: [{rect, score, landmarks}]}]}. Finds faces with the open MediaPipe face model (Apache-2.0; download it first: `ai.models.download {id: \"face\", acknowledged: true}`) and, unless `apply` is false, adds them as unnamed face regions (one undo step), replacing earlier detections but never regions from XMP or ones you named; unnamed detections are never written to the sidecar, which is not touched",
            has_selection,
            detect
        ),
        cmd!(
            "faces.detectPump",
            "Detect Faces: Take Results",
            [],
            None,
            "{}: cheap every frame: when a Detect Faces run has finished, add its faces (one undo step) and return its summary once → {active, done, photos, …}",
            always,
            pump
        ),
        cmd!(
            "faces.clearAndRescan",
            "Clear Faces and Rescan",
            ["Library", "Faces"],
            None,
            "{ids?}: the selected photos (else all in view): forget what the scan learned about their faces and detect them again in the background (faces you named, drew or ignored are kept) → {done: false, photos}",
            always,
            clear_and_rescan
        ),
        cmd!(
            query "faces.gpu",
            "Face Models on the GPU",
            [],
            None,
            "{cpuOnly?: bool, device?: string, precision?: auto | fp16 | fp32, onnxBackend?: auto | tensorrt} → {cpuOnly, deviceChoice, precisionChoice, onnxBackendChoice, availableDevices, detection, recognition}: where the face models run, each as {checking, device, precision, why}. The GPU is used only after a background check shows it gives the CPU's results faster; `device` picks `auto` (prefers dedicated NVIDIA GPUs), `cpu`, or an adapter key; `precision` picks `auto` (FP16 when supported & accurate, else FP32), `fp16`, or `fp32`; `onnxBackend: tensorrt` uses TensorRT for ONNX face-recognition models only (Face detection and FaceMesh remain TFLite); `cpuOnly: true` keeps every face model on the CPU",
            always,
            gpu
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn face(x0: f32, y0: f32, x1: f32, y1: f32) -> Face {
        Face { x0, y0, x1, y1, score: 0.9, landmarks: [(0.0, 0.0); 5] }
    }
    fn region(x0: f64, y0: f64, x1: f64, y1: f64) -> Region {
        Region { rect: lcc_geom::Rect { x0, y0, x1, y1 }, kind: RegionKind::Face, name: Some("Ann".into()), description: None }
    }

    #[test]
    fn a_face_found_only_in_the_tiles_needs_a_higher_score_and_facemesh() {
        // whole-picture faces keep the user's floor
        assert!(passes_score(0.76, 0.75, false));
        assert!(!passes_score(0.74, 0.75, false));
        // tile-only faces need 0.95, or the floor when it is higher
        assert!(!passes_score(0.94, 0.75, true));
        assert!(passes_score(0.95, 0.75, true));
        assert!(!passes_score(0.97, 0.98, true));
        assert!(!passes_score(f32::NAN, 0.75, true));
        // FaceMesh: a sure whole-picture face stands without it, a tile-only one never does
        assert!(confirmed(0.92, false, false));
        assert!(!confirmed(0.85, false, false));
        assert!(!confirmed(0.99, true, false));
        assert!(confirmed(0.96, true, true));
    }

    #[test]
    fn a_detection_on_an_existing_region_is_not_a_new_face() {
        let existing = [region(0.40, 0.20, 0.60, 0.50), region(0.10, 0.10, 0.20, 0.20)];
        // the same face, a bit larger or shifted (a Lightroom box is not the detector's box)
        assert!(overlaps_existing(&face(0.38, 0.18, 0.64, 0.54), &existing));
        assert!(overlaps_existing(&face(0.42, 0.22, 0.58, 0.48), &existing));
        // another face, a sliver of overlap, and no regions at all
        assert!(!overlaps_existing(&face(0.70, 0.20, 0.90, 0.50), &existing));
        assert!(!overlaps_existing(&face(0.59, 0.49, 0.80, 0.80), &existing));
        assert!(!overlaps_existing(&face(0.0, 0.0, 0.0, 0.0), &existing), "an empty box overlaps nothing");
        assert!(!overlaps_existing(&face(0.4, 0.2, 0.6, 0.5), &[]));
    }

    /// A model whose card stopped working leaves it (for the other card, else the CPU); one the GPU failed once, still
    /// attached or still being checked stays where it is.
    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn a_model_leaves_a_card_that_stopped_working() {
        use lcc_gpu::faces::Card;
        // (only the second card is given up on: the other tests here may run on the card for editing)
        lcc_gpu::faces::give_up_on(Card::Second, "device lost (test)");
        let on = |card: &'static str| GpuState { device: Some("a card".into()), card: Some(card), ..GpuState::default() };
        assert_eq!(lost_card(&on("second"), false), Some(Card::Second), "dropped by a card that broke");
        assert_eq!(lost_card(&on("second"), true), None, "still attached");
        assert_eq!(lost_card(&GpuState { checking: true, ..on("second") }, false), None, "being checked");
        assert_eq!(lost_card(&on("editing"), false), None, "dropped by a card that still works (out of memory, say)");
        assert_eq!(lost_card(&GpuState::default(), false), None, "on the CPU");
        assert_eq!(lost_card(&GpuState { why: Some("slower".into()), ..GpuState::default() }, false), None);
    }
}
