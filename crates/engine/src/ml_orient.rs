//! AI orientation detection (issue #490) in the session: `photo.autoOrient` finds photos shown the wrong way up and
//! turns them (one undoable "Auto Orient" step, like Rotate Left/Right: the file is never touched), `ml.orientation.fit`
//! fits the classifier on a library whose photos stand upright, and `ml.orientation.status` says which classifier is
//! used and how the last run went.
//!
//! Each photo is rendered as it is shown now (its orientation, nothing else), turned four ways and embedded by the
//! active CLIP model on the shared AI queue (`lcc_ml::Queue`, the GPU when there is one: ONNX Runtime, then our wgpu
//! kernels, each checked against the CPU encoder), then `lcc_ml::orient` pools the four answers. The run has its own
//! row in the activity stack ("Detecting orientation · 3 of 20"); its ✕ stops it and nothing is turned. See
//! `docs/ml-backend.md`.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::Duration;

use chrono::{DateTime, Utc};
use lcc_catalog::{Op, PhotoId};
use lcc_develop::DevelopSettings;
use lcc_geom::Orientation;
use lcc_ml::orient::{self, Example, FitOptions, Head, Verdict};
use lcc_ml::{Ctx, Encoder, Job, JobError, Outcome, Priority, RgbImage};
use serde_json::{Value, json};

use crate::activity::{Cancel, TaskGuard};
use crate::cmd::bad;
use crate::ml::Output;
use crate::ml::Pace;
use crate::{AiModel, EngineError, Session};

/// The activity row's kind and labels.
pub(crate) const ROW_KIND: &str = "mlOrient";
const ROW_LABEL: &str = lcc_brand::msgid("Detecting orientation");
const FIT_ROW_LABEL: &str = lcc_brand::msgid("Fitting the orientation classifier");
pub(crate) const KEY: &str = "orient:";
/// The job key for the gradient-descent fit step that runs once all photo views are embedded.
pub(crate) const FIT_TRAIN_KEY: &str = "orient-fit:train";
/// Minimum number of upright photos required to fit and validate a classifier (`orient::fit` needs 8 train + 2 held-out).
const MIN_FIT_PHOTOS: usize = 10;
/// The long edge each photo is rendered at: CLIP's 224 px crop with room to downscale from.
const VIEW_EDGE: usize = 448;
/// How long `wait: true` waits by default, and at most (`photo.autoOrient`; the fit has its own).
const WAIT_MS: u64 = 60_000;
const WAIT_MAX_MS: u64 = 3_600_000;
const FIT_WAIT_MS: u64 = 6 * 3_600_000;
const FIT_WAIT_MAX_MS: u64 = 48 * 3_600_000;

/// What one photo's job gives back: its four views' embeddings and the orientation it was shown in.
struct ViewsOutput {
    id: PhotoId,
    shown: Orientation,
    embeddings: Vec<Vec<f32>>,
}

/// What the background gradient-descent fit job gives back once the head has been written to disk.
struct FitTrainOutput {
    summary: Value,
}

struct Found {
    id: PhotoId,
    shown: Orientation,
    verdict: Verdict,
}

struct Run {
    waiting: HashSet<PhotoId>,
    total: usize,
    apply: bool,
    min_confidence: f32,
    head: Head,
    found: Vec<Found>,
    failed: Vec<(PhotoId, String)>,
    row: TaskGuard,
    cancel: Arc<AtomicBool>,
}

struct Fit {
    waiting: HashSet<PhotoId>,
    total: usize,
    examples: Vec<Example>,
    failed: usize,
    embedder: String,
    embed_dim: usize,
    steps: usize,
    out: PathBuf,
    training: bool,
    row: TaskGuard,
    cancel: Arc<AtomicBool>,
}

pub(crate) struct State {
    /// How hard a background run (or fit) may work now: `ml.pump` sets it from the spare capacity
    /// ([`Session::spare_pace`], `crate::sched`); its jobs wait while it says pause. A run asked to `wait` doesn't look.
    pub(crate) pace: Arc<AtomicU8>,
    run: Option<Run>,
    fit: Option<Fit>,
    last: Option<Value>,
    /// The last finished fit's answer (`ml.orientation.status`).
    last_fit: Option<Value>,
    /// Photos turned by finished runs since the frontend last asked (`ml.pump` reports and clears it).
    pub(crate) turned_unseen: usize,
    /// Finished background fit event not yet reported by `ml.pump`.
    pub(crate) fit_done_unseen: Option<Value>,
}

impl Default for State {
    fn default() -> Self {
        State {
            pace: Arc::new(AtomicU8::new(Pace::Normal as u8)),
            run: None,
            fit: None,
            last: None,
            last_fit: None,
            turned_unseen: 0,
            fit_done_unseen: None,
        }
    }
}

impl State {
    pub(crate) fn busy(&self) -> bool {
        self.run.is_some() || self.fit.is_some()
    }
}

/// A background job's turn: waits while `pace` says pause, rests a moment at light pace. `Err` when it was cancelled.
fn wait_for_spare(pace: &AtomicU8, ctx: &Ctx) -> Result<(), JobError> {
    while Pace::from_u8(pace.load(Ordering::Relaxed)) == Pace::Pause {
        ctx.check()?;
        std::thread::sleep(crate::ml::PAUSE_POLL);
    }
    if Pace::from_u8(pace.load(Ordering::Relaxed)) == Pace::Light {
        std::thread::sleep(crate::ml::LIGHT_REST);
    }
    ctx.check()
}

/// The classifier fitted for an embedding model, saved beside the models (`<models>/orientation-<model id>.json`).
fn fitted_head_path(models_dir: &std::path::Path, model_id: &str) -> PathBuf {
    models_dir.join(format!("orientation-{model_id}.json"))
}

fn read_capped(path: &std::path::Path) -> Result<Vec<u8>, String> {
    lcc_readcap::read(path, orient::MAX_HEAD_BYTES).map_err(|e| format!("{}: {e}", path.display()))
}

fn verdict_json(f: &Found, applied: bool, not_applied: Option<NotApplied>) -> Value {
    json!({
        "id": f.id.0,
        "turn": f.verdict.degrees(),
        "confidence": f.verdict.confidence,
        "applied": applied,
        // (why a photo was not turned, from a closed list; absent for a photo that was)
        "notApplied": not_applied.map(NotApplied::as_str),
    })
}

/// Why a photo in the answer of `photo.autoOrient` was not turned (a closed vocabulary: the answer carries
/// [`NotApplied::as_str`], and nothing branches on a message).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NotApplied {
    /// The classifier found it upright.
    NoTurnNeeded,
    /// It would turn, but the answer is below `minConfidence`.
    NotSure,
    /// `apply: false`: the run only reports.
    ApplyOff,
    /// It was turned by hand while the run looked at it: the answer was about how it was.
    TurnedMeanwhile,
    /// A video clip: Auto Orient judges one poster frame, so it leaves a clip to Rotate Left / Right.
    VideoClip,
    /// The photo has no settings to turn (it left the catalog), or the batch could not be saved.
    NotSaved,
}

impl NotApplied {
    fn as_str(self) -> &'static str {
        match self {
            NotApplied::NoTurnNeeded => "noTurnNeeded",
            NotApplied::NotSure => "notSure",
            NotApplied::ApplyOff => "applyOff",
            NotApplied::TurnedMeanwhile => "turnedMeanwhile",
            NotApplied::VideoClip => "videoClip",
            NotApplied::NotSaved => "notSaved",
        }
    }

    /// The first reason that stops the photo being turned, in the order the checks are made; `None`: it is turned.
    fn of(apply: bool, sure: bool, wants_turn: bool, still_shown: bool, clip: bool) -> Option<NotApplied> {
        if !wants_turn {
            Some(NotApplied::NoTurnNeeded)
        } else if !sure {
            Some(NotApplied::NotSure)
        } else if !apply {
            Some(NotApplied::ApplyOff)
        } else if !still_shown {
            Some(NotApplied::TurnedMeanwhile)
        } else if clip {
            Some(NotApplied::VideoClip)
        } else {
            None
        }
    }
}

impl Session {
    /// Loads the active CLIP encoder, flagging a missing download as [`AiModel::Clip`] when a models folder exists.
    fn ensure_orient_encoder(&mut self, cmd: &'static str, fresh: bool) -> crate::Result<Arc<dyn Encoder>> {
        match self.ensure_ml_encoder(fresh) {
            Ok(enc) => Ok(enc),
            Err(why) => {
                if self.ml_models_dir.is_some() && self.selected_ml_model().is_none() {
                    Err(EngineError::ModelMissing { model: AiModel::Clip, msg: bad(cmd, why).to_string() })
                } else {
                    Err(bad(cmd, why))
                }
            }
        }
    }

    /// The orientation classifier for `enc`, where it comes from (`fitted` or `builtIn`), and the fitted file's path
    /// when loaded from disk.
    fn orientation_head(&self, enc: &dyn Encoder) -> Result<(Head, &'static str, Option<PathBuf>), String> {
        let m = enc.manifest();
        let tag = m.tag();
        if let Some(dir) = &self.ml_models_dir {
            let path = fitted_head_path(dir, &m.id);
            if path.is_file() {
                match read_capped(&path).and_then(|b| Head::from_json(&b)) {
                    Ok(h) if h.embedder == tag => return Ok((h, "fitted", Some(path))),
                    Ok(h) => log::warn!("ml: {} was fitted for {}, not {tag}; it is not used", path.display(), h.embedder),
                    Err(e) => log::warn!("ml: {} is not used: {e}", path.display()),
                }
            }
        }
        if let Some(h) = orient::builtin(&tag) {
            return Ok((h, "builtIn", None));
        }
        Err(format!(
            "there is no orientation classifier for {} yet: fit one on a library of upright photos in Settings ▸ AI Models (or with `ml.orientation.fit`)",
            m.name
        ))
    }

    /// Queues photo `id`'s four views on the AI queue. `false` when it can't be (not in the catalogue, queue full).
    fn queue_orient_views(&mut self, enc: &Arc<dyn Encoder>, id: PhotoId, priority: Priority) -> bool {
        let Some(dev) = self.develop_of(id) else {
            return false;
        };
        let shown = dev.orientation;
        // as it is shown: turned as the photo is, nothing else applied
        let settings = DevelopSettings { orientation: shown, ..DevelopSettings::default() };
        let Some(job) = self.preview_job(id, VIEW_EDGE, VIEW_EDGE, false, &settings) else {
            return false;
        };
        let name = self.catalog.photo(id).map(|p| p.file_name.clone()).unwrap_or_default();
        let enc = Arc::clone(enc);
        let mut job = Some(job);
        // The queue runs a job again on the CPU when the graphics card fails it (`JobError::Device`), so the four
        // views, once made, are kept: the render job runs only once.
        let mut views: Option<[RgbImage; orient::CLASSES]> = None;
        let key = format!("{KEY}{}", id.0);
        let pace = Arc::clone(&self.ml.orient.pace);
        let work = Job::new(key, move |ctx: &Ctx| -> Result<Output, JobError> {
            ctx.check()?;
            // (rank 3 in the background: waits while an export, an import or the photo on screen needs the machine)
            if priority == Priority::Background {
                wait_for_spare(&pace, ctx)?;
            }
            let four = match views.take() {
                Some(four) => four,
                None => {
                    let rendered = job
                        .take()
                        .ok_or_else(|| JobError::Failed("the photo's render was already used".into()))?
                        .run()
                        .rendered
                        .map_err(|e| JobError::Failed(format!("the photo could not be rendered: {e}")))?;
                    ctx.check()?;
                    let img = &rendered.image;
                    let mut rgb = Vec::with_capacity(img.data.len() * 3);
                    for px in &img.data {
                        rgb.extend_from_slice(&[px[0], px[1], px[2]]);
                    }
                    orient::views(&RgbImage::new(img.width as u32, img.height as u32, rgb).map_err(JobError::Failed)?)
                }
            };
            let embeddings = enc.encode_images(&four, ctx);
            views = Some(four);
            Ok(Box::new(ViewsOutput { id, shown, embeddings: embeddings? }))
        })
        .name(name)
        .priority(priority);
        self.ml_submit(work).is_ok()
    }

    /// A finished `orient:` job from the AI queue (`crate::ml`'s drain hands them here).
    pub(crate) fn orient_finished(&mut self, id: PhotoId, outcome: Outcome<Output>) {
        let result: Result<ViewsOutput, String> = match outcome {
            Outcome::Done(any) => any.downcast::<ViewsOutput>().map(|b| *b).map_err(|_| "an answer of the wrong kind".to_string()),
            Outcome::Failed(why) => Err(why),
            Outcome::Cancelled => Err("cancelled".into()),
        };
        if let Some(fit) = self.ml.orient.fit.as_mut()
            && fit.waiting.remove(&id)
        {
            match result {
                Ok(out) if out.embeddings.len() == orient::CLASSES => fit.examples.push(Example { group: out.id.0, views: out.embeddings }),
                Ok(_) => fit.failed += 1,
                Err(why) => {
                    fit.failed += 1;
                    log::warn!("ml: photo {} left out of the orientation fit: {why}", id.0);
                }
            }
            let done = fit.total.saturating_sub(fit.waiting.len());
            fit.row.progress(done as u64, fit.total as u64);
            if let Some(name) = self.catalog.photo(id).map(|p| p.file_name.clone()) {
                fit.row.detail(&name);
            }
            if fit.waiting.is_empty() {
                self.start_orient_fit_training();
            }
            return;
        }
        let Some(run) = self.ml.orient.run.as_mut() else { return };
        if !run.waiting.remove(&id) {
            return;
        }
        match result.and_then(|out| orient::decide(&run.head, &out.embeddings).map(|v| (out, v))) {
            Ok((out, verdict)) => run.found.push(Found { id: out.id, shown: out.shown, verdict }),
            Err(why) => run.failed.push((id, why)),
        }
        let done = run.total.saturating_sub(run.waiting.len());
        run.row.progress(done as u64, run.total as u64);
        if let Some(name) = self.catalog.photo(id).map(|p| p.file_name.clone()) {
            run.row.detail(&name);
        }
        if run.waiting.is_empty() {
            self.finish_orient_run();
        }
    }

    /// Starts phase 2 of `ml.orientation.fit`: runs softmax regression and writes the head on the AI queue so the UI
    /// thread never blocks.
    fn start_orient_fit_training(&mut self) {
        if self.ml.orient.fit.as_ref().is_some_and(|f| f.cancel.load(Ordering::Relaxed)) {
            self.orient_check_cancel();
            return;
        }
        let lib_dir = self.library.as_ref().map(|l| l.dir.display().to_string()).unwrap_or_default();
        let Some(fit) = self.ml.orient.fit.as_mut() else { return };
        if fit.training {
            return;
        }
        fit.training = true;
        fit.row.detail("Fitting");
        let examples = std::mem::take(&mut fit.examples);
        let embedder = fit.embedder.clone();
        let embed_dim = fit.embed_dim;
        let source = format!("{} photos in {lib_dir}", examples.len());
        let steps = fit.steps;
        let out = fit.out.clone();
        let failed = fit.failed;
        let not_reached = fit.waiting.len();
        let cancel = Arc::clone(&fit.cancel);
        let work = Job::new(FIT_TRAIN_KEY, move |ctx: &Ctx| -> Result<Output, JobError> {
            ctx.check()?;
            if cancel.load(Ordering::Relaxed) {
                return Err(JobError::Cancelled);
            }
            let opts = FitOptions { steps, ..FitOptions::default() };
            let head = orient::fit(&examples, &embedder, embed_dim, &source, &opts).map_err(JobError::Failed)?;
            ctx.check()?;
            if cancel.load(Ordering::Relaxed) {
                return Err(JobError::Cancelled);
            }
            let bytes = head.to_json().map_err(JobError::Failed)?;
            if let Some(parent) = out.parent() {
                std::fs::create_dir_all(parent).map_err(|e| JobError::Failed(format!("{}: {e}", parent.display())))?;
            }
            crate::denoise::write_atomic(&out, &bytes).map_err(|e| JobError::Failed(format!("{}: {e}", out.display())))?;
            let summary = json!({
                "done": true,
                "ok": true,
                "path": out.display().to_string(),
                "embedder": head.embedder,
                "photos": examples.len(),
                "failed": failed,
                "notReached": not_reached,
                "minConfidence": head.min_confidence,
                "report": head.report,
            });
            Ok(Box::new(FitTrainOutput { summary }))
        })
        .name("Fitting")
        .priority(Priority::Interactive);
        if let Err(e) = self.ml_submit(work) {
            self.ml.orient.fit = None;
            let v = json!({"done": true, "ok": false, "error": format!("could not start orientation classifier fit: {e}")});
            self.ml.orient.last_fit = Some(v.clone());
            self.ml.orient.fit_done_unseen = Some(v);
        }
    }

    /// Completes phase 2 of `ml.orientation.fit` once [`FIT_TRAIN_KEY`] finishes on the AI queue.
    pub(crate) fn orient_fit_train_finished(&mut self, outcome: Outcome<Output>) {
        if self.ml.orient.fit.take().is_none() {
            return;
        }
        let summary = match outcome {
            Outcome::Done(any) => match any.downcast::<FitTrainOutput>() {
                Ok(out) => out.summary,
                Err(_) => json!({"done": true, "ok": false, "error": "an answer of the wrong kind"}),
            },
            Outcome::Cancelled => json!({"done": true, "cancelled": true}),
            Outcome::Failed(why) => json!({"done": true, "ok": false, "error": why}),
        };
        self.ml.orient.last_fit = Some(summary.clone());
        self.ml.orient.fit_done_unseen = Some(summary);
    }

    /// Called on every drain: a run or fit whose ✕ was clicked stops here (its waiting jobs cancelled, nothing saved).
    pub(crate) fn orient_check_cancel(&mut self) {
        if self.ml.orient.run.as_ref().is_some_and(|r| r.cancel.load(Ordering::Relaxed))
            && let Some(run) = self.ml.orient.run.take()
        {
            if let Some(q) = self.ml.queue.as_ref() {
                for id in &run.waiting {
                    q.cancel(&format!("{KEY}{}", id.0));
                }
            }
            let checked = run.total.saturating_sub(run.waiting.len());
            self.ml.orient.last = Some(json!({"cancelled": true, "checked": checked, "total": run.total, "turned": []}));
        }
        if self.ml.orient.fit.as_ref().is_some_and(|f| f.cancel.load(Ordering::Relaxed))
            && let Some(fit) = self.ml.orient.fit.take()
        {
            if let Some(q) = self.ml.queue.as_ref() {
                for id in &fit.waiting {
                    q.cancel(&format!("{KEY}{}", id.0));
                }
                q.cancel(FIT_TRAIN_KEY);
            }
            let v = json!({"done": true, "cancelled": true, "checked": fit.total.saturating_sub(fit.waiting.len()), "total": fit.total});
            self.ml.orient.last_fit = Some(v.clone());
            self.ml.orient.fit_done_unseen = Some(v);
        }
    }

    /// Turns the run's photos whose answer is sure enough (still shown as they were when they were looked at) in one
    /// undoable step.
    fn finish_orient_run(&mut self) {
        let Some(run) = self.ml.orient.run.take() else { return };
        let mut ops = Vec::new();
        let mut results = Vec::new();
        let mut uncertain = 0usize;
        for f in &run.found {
            let sure = f.verdict.confidence >= run.min_confidence;
            let wants_turn = f.verdict.correction != 0;
            if !sure && wants_turn {
                uncertain += 1;
            }
            let mut applied = false;
            let before = self.develop_of(f.id);
            let still_shown = before.as_ref().is_none_or(|b| b.orientation == f.shown);
            let mut why = NotApplied::of(run.apply, sure, wants_turn, still_shown, self.is_clip(f.id));
            if why.is_none() {
                match before {
                    None => why = Some(NotApplied::NotSaved),
                    Some(before) => {
                        let d = crate::cmd::library::turned(self, f.id, &before, true, f.verdict.correction);
                        match self.develop_op(f.id, d, "Auto Orient") {
                            Some(op) => {
                                ops.push(op);
                                applied = true;
                            }
                            None => why = Some(NotApplied::NotSaved),
                        }
                    }
                }
            }
            results.push(verdict_json(f, applied, why));
        }
        let turned = ops.len();
        if turned > 0 {
            if let Err(e) = self.commit("Auto Orient", Op::Batch { ops }) {
                log::warn!("ml: the orientation changes could not be saved: {e}");
                for r in &mut results {
                    if r.get("applied") == Some(&json!(true)) {
                        r["applied"] = json!(false);
                        r["notApplied"] = json!(NotApplied::NotSaved.as_str());
                    }
                }
            } else {
                self.ml.orient.turned_unseen = self.ml.orient.turned_unseen.saturating_add(turned);
            }
        }
        let failed: Vec<Value> = run.failed.iter().map(|(id, why)| json!({"id": id.0, "error": why})).collect();
        self.ml.orient.last = Some(json!({
            "done": true,
            "checked": run.found.len(),
            "total": run.total,
            "turnedCount": turned,
            "uncertain": uncertain,
            "minConfidence": run.min_confidence,
            "photos": results,
            "failed": failed,
        }));
    }

    /// `photo.autoOrient {ids?, minConfidence?, apply?: true, wait?: false, budgetMs?: 60000}`.
    pub(crate) fn photo_auto_orient(&mut self, p: &Value) -> crate::Result<Value> {
        const C: &str = "photo.autoOrient";
        let targets = self.targets(p).map_err(|e| bad(C, e.to_string()))?;
        if targets.is_empty() {
            return Err(bad(C, "no photos are selected"));
        }
        let min_confidence = match p.get("minConfidence") {
            None | Some(Value::Null) => None,
            Some(v) => match v.as_f64() {
                Some(c) if (0.0..=1.0).contains(&c) => Some(c as f32),
                _ => return Err(bad(C, "`minConfidence` must be a number from 0 to 1")),
            },
        };
        let apply = p.get("apply").and_then(Value::as_bool).unwrap_or(true);
        let wait = p.get("wait").and_then(Value::as_bool).unwrap_or(false);
        let budget = p.get("budgetMs").and_then(Value::as_u64).unwrap_or(WAIT_MS).clamp(1, WAIT_MAX_MS);
        if self.ml.orient.busy() {
            return Err(bad(C, "orientation detection is already running; wait for it, or stop it in the activity stack"));
        }
        let enc = self.ensure_orient_encoder(C, true)?;
        let (head, _, _) = self
            .orientation_head(&*enc)
            .map_err(|e| EngineError::ModelMissing { model: AiModel::OrientationClassifier, msg: bad(C, e).to_string() })?;
        let min_confidence = min_confidence.unwrap_or(head.min_confidence);

        let cancel = Arc::new(AtomicBool::new(false));
        let row = self.activity.start(ROW_KIND, ROW_LABEL, Cancel::Flag(Arc::clone(&cancel)));
        let priority = if wait { Priority::Interactive } else { Priority::Background };
        let mut waiting = HashSet::new();
        let mut skipped = 0usize;
        for id in targets {
            if waiting.contains(&id) {
                continue;
            }
            if self.queue_orient_views(&enc, id, priority) {
                waiting.insert(id);
            } else {
                skipped += 1;
            }
        }
        if waiting.is_empty() {
            return Err(bad(C, "none of the photos could be looked at"));
        }
        let total = waiting.len();
        row.progress(0, total as u64);
        self.ml.orient.last = None;
        self.ml.orient.run = Some(Run { waiting, total, apply, min_confidence, head, found: Vec::new(), failed: Vec::new(), row, cancel });
        if wait {
            self.wait_orient(Duration::from_millis(budget), |s| s.ml.orient.run.is_none());
        }
        Ok(match (&self.ml.orient.run, &self.ml.orient.last) {
            (None, Some(last)) => {
                let mut v = last.clone();
                if let Some(o) = v.as_object_mut() {
                    o.insert("skipped".into(), json!(skipped));
                }
                v
            }
            (Some(run), _) => {
                let checked = run.total.saturating_sub(run.waiting.len());
                json!({"done": false, "queued": run.total, "checked": checked, "skipped": skipped, "minConfidence": min_confidence})
            }
            (None, None) => json!({"done": false, "queued": 0, "skipped": skipped}),
        })
    }

    /// Drains the AI queue until `done` (or `budget` runs out).
    fn wait_orient(&mut self, budget: Duration, done: impl Fn(&Session) -> bool) {
        let started = web_time::Instant::now();
        while started.elapsed() < budget {
            self.drain_ml_results();
            if done(self) {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        self.drain_ml_results();
    }

    /// `ml.orientation.fit {ids?, out?, steps?: 600, wait?: true, budgetMs?}`: fits the classifier on the library's
    /// photos (or `ids`) as they are shown, taken to be upright, and saves it where `photo.autoOrient` finds it (or at
    /// `out`). With `wait: false`, runs asynchronously in the background and finishes via `ml.pump`.
    pub(crate) fn ml_orientation_fit(&mut self, p: &Value) -> crate::Result<Value> {
        const C: &str = "ml.orientation.fit";
        let ids: Vec<PhotoId> = match p.get("ids") {
            None | Some(Value::Null) => self.catalog.photos().filter(|ph| ph.in_library()).map(|ph| ph.id).collect(),
            Some(_) => self.targets(p).map_err(|e| bad(C, e.to_string()))?,
        };
        let steps = p.get("steps").and_then(Value::as_u64).unwrap_or(600).clamp(10, 20_000) as usize;
        let wait = p.get("wait").and_then(Value::as_bool).unwrap_or(true);
        let budget = p.get("budgetMs").and_then(Value::as_u64).unwrap_or(FIT_WAIT_MS).clamp(1, FIT_WAIT_MAX_MS);
        if self.ml.orient.busy() {
            return Err(bad(C, "orientation detection is already running; wait for it, or stop it in the activity stack"));
        }
        let enc = self.ensure_orient_encoder(C, true)?;
        let m = enc.manifest().clone();
        let out = match p.get("out").and_then(Value::as_str) {
            Some(path) => PathBuf::from(path),
            None => fitted_head_path(self.ml_models_dir.as_deref().ok_or_else(|| bad(C, "no AI models folder is configured"))?, &m.id),
        };
        if ids.len() < MIN_FIT_PHOTOS {
            return Err(bad(
                C,
                format!(
                    "the open library has {} photo(s); at least {MIN_FIT_PHOTOS} upright photos are needed to fit an orientation classifier",
                    ids.len()
                ),
            ));
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let row = self.activity.start(ROW_KIND, FIT_ROW_LABEL, Cancel::Flag(Arc::clone(&cancel)));
        let priority = if wait { Priority::Interactive } else { Priority::Background };
        let mut waiting = HashSet::new();
        for id in ids {
            if !waiting.contains(&id) && self.queue_orient_views(&enc, id, priority) {
                waiting.insert(id);
            }
        }
        if waiting.len() < MIN_FIT_PHOTOS {
            if let Some(q) = self.ml.queue.as_ref() {
                for id in &waiting {
                    q.cancel(&format!("{KEY}{}", id.0));
                }
            }
            return Err(bad(
                C,
                format!(
                    "only {} photo(s) could be queued; at least {MIN_FIT_PHOTOS} upright photos are needed to fit an orientation classifier",
                    waiting.len()
                ),
            ));
        }
        let total = waiting.len();
        row.progress(0, total as u64);
        self.ml.orient.last_fit = None;
        self.ml.orient.fit_done_unseen = None;
        self.ml.orient.fit = Some(Fit {
            waiting,
            total,
            examples: Vec::new(),
            failed: 0,
            embedder: m.tag(),
            embed_dim: m.embed_dim as usize,
            steps,
            out,
            training: false,
            row,
            cancel,
        });
        if !wait {
            return Ok(json!({
                "done": false,
                "queued": total,
                "checked": 0,
                "total": total,
                "phase": "embedding",
            }));
        }
        self.wait_orient(Duration::from_millis(budget), |s| s.ml.orient.fit.is_none());
        if let Some(fit) = self.ml.orient.fit.take() {
            if let Some(q) = self.ml.queue.as_ref() {
                for id in &fit.waiting {
                    q.cancel(&format!("{KEY}{}", id.0));
                }
                q.cancel(FIT_TRAIN_KEY);
            }
            if fit.training {
                return Err(bad(C, "orientation classifier fit timed out while fitting"));
            }
            fit.row.detail("Fitting");
            let lib_dir = self.library.as_ref().map(|l| l.dir.display().to_string()).unwrap_or_default();
            let source = format!("{} photos in {lib_dir}", fit.examples.len());
            let opts = FitOptions { steps: fit.steps, ..FitOptions::default() };
            let head = orient::fit(&fit.examples, &fit.embedder, fit.embed_dim, &source, &opts).map_err(|e| bad(C, e))?;
            let bytes = head.to_json().map_err(|e| bad(C, e))?;
            if let Some(parent) = fit.out.parent() {
                std::fs::create_dir_all(parent).map_err(|e| bad(C, format!("{}: {e}", parent.display())))?;
            }
            crate::denoise::write_atomic(&fit.out, &bytes).map_err(|e| bad(C, e))?;
            let summary = json!({
                "done": true,
                "ok": true,
                "path": fit.out.display().to_string(),
                "embedder": head.embedder,
                "photos": fit.examples.len(),
                "failed": fit.failed,
                "notReached": fit.waiting.len(),
                "minConfidence": head.min_confidence,
                "report": head.report,
            });
            self.ml.orient.last_fit = Some(summary.clone());
            self.ml.orient.fit_done_unseen = None;
            return Ok(summary);
        }
        self.ml.orient.fit_done_unseen = None;
        match self.ml.orient.last_fit.clone() {
            Some(v) if v.get("ok").and_then(Value::as_bool) == Some(true) => Ok(v),
            Some(v) if v.get("cancelled").and_then(Value::as_bool) == Some(true) => {
                Err(EngineError::Cancelled("orientation classifier fit cancelled".into()))
            }
            Some(v) => Err(bad(C, v.get("error").and_then(Value::as_str).unwrap_or("orientation classifier fit failed"))),
            None => Err(bad(C, "the orientation classifier fit did not produce a result")),
        }
    }

    /// `ml.orientation.clear {}`: removes the fitted orientation classifier file for the active CLIP model.
    pub(crate) fn ml_orientation_clear(&mut self, _p: &Value) -> crate::Result<Value> {
        const C: &str = "ml.orientation.clear";
        if self.ml.orient.busy() {
            return Err(bad(C, "orientation detection is already running; wait for it, or stop it in the activity stack"));
        }
        let dir = self.ml_models_dir.clone().ok_or_else(|| bad(C, "no AI models folder is configured"))?;
        let model_id = match self.ensure_ml_encoder(false) {
            Ok(enc) => enc.manifest().id.clone(),
            Err(_) => self.selected_ml_model().ok_or_else(|| bad(C, "no AI embedding model is installed"))?,
        };
        let path = fitted_head_path(&dir, &model_id);
        let removed = if path.is_file() {
            std::fs::remove_file(&path).map_err(|e| bad(C, format!("{}: {e}", path.display())))?;
            true
        } else {
            false
        };
        self.ml.orient.last_fit = None;
        Ok(json!({
            "removed": removed,
            "path": path.display().to_string(),
        }))
    }

    /// `ml.orientation.status {}`.
    pub(crate) fn ml_orientation_status(&mut self, _p: &Value) -> crate::Result<Value> {
        let model_installed = self.selected_ml_model().is_some();
        let head = match self.ensure_ml_encoder(false) {
            Ok(enc) => match self.orientation_head(&*enc) {
                Ok((h, origin, path)) => {
                    let fitted_at = path
                        .as_deref()
                        .and_then(|p| std::fs::metadata(p).ok())
                        .and_then(|m| m.modified().ok())
                        .map(|t| DateTime::<Utc>::from(t).format("%Y-%m-%d").to_string());
                    json!({
                        "available": true,
                        "modelInstalled": true,
                        "origin": origin,
                        "embedder": h.embedder,
                        "minConfidence": h.min_confidence,
                        "source": h.source,
                        "report": h.report,
                        "path": path.map(|p| p.display().to_string()),
                        "fittedAt": fitted_at,
                    })
                }
                Err(why) => json!({"available": false, "modelInstalled": true, "reason": why}),
            },
            Err(why) => json!({"available": false, "modelInstalled": model_installed, "reason": why}),
        };
        let running = self.ml.orient.run.as_ref().map(|r| json!({"checked": r.total.saturating_sub(r.waiting.len()), "total": r.total}));
        let fitting = self.ml.orient.fit.as_ref().map(|f| {
            json!({
                "phase": if f.training { "fitting" } else { "embedding" },
                "checked": f.total.saturating_sub(f.waiting.len()),
                "total": f.total,
                "failed": f.failed,
            })
        });
        let library_photos = self.catalog.photos().filter(|ph| ph.in_library()).count();
        Ok(json!({
            "classifier": head,
            "running": running,
            "fitting": fitting,
            "last": self.ml.orient.last,
            "lastFit": self.ml.orient.last_fit,
            "libraryPhotos": library_photos,
        }))
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use lcc_ml::{Config, ModelManifest, Preference};

    use super::*;

    /// A stand-in for CLIP that sees only which edge of the picture is bright: axis `c` is the brightness of the
    /// edge a bright top lands on when the picture is turned `c` quarter turns clockwise (top, right, bottom, left).
    struct EdgeEncoder(ModelManifest);

    impl Encoder for EdgeEncoder {
        fn manifest(&self) -> &ModelManifest {
            &self.0
        }
        fn encode_images(&self, batch: &[RgbImage], _ctx: &Ctx) -> Result<Vec<Vec<f32>>, JobError> {
            Ok(batch
                .iter()
                .map(|img| {
                    let (w, h) = (img.width as usize, img.height as usize);
                    let mut sums = [0f32; 4];
                    let mut counts = [0f32; 4];
                    for y in 0..h {
                        for x in 0..w {
                            let o = (y * w + x) * 3;
                            let l = img.rgb[o..o + 3].iter().map(|&v| f32::from(v)).sum::<f32>() / 765.0;
                            for (edge, on) in [y < h / 4, x >= w - w / 4, y >= h - h / 4, x < w / 4].into_iter().enumerate() {
                                if on {
                                    sums[edge] += l;
                                    counts[edge] += 1.0;
                                }
                            }
                        }
                    }
                    let means: Vec<f32> = sums.iter().zip(counts).map(|(s, c)| s / c.max(1.0)).collect();
                    let avg = means.iter().sum::<f32>() / 4.0;
                    let mut e: Vec<f32> = means.iter().map(|m| m - avg).collect();
                    let n = e.iter().map(|v| v * v).sum::<f32>().sqrt();
                    if n > 1e-6 {
                        e.iter_mut().for_each(|v| *v /= n);
                    } else {
                        e = vec![0.5; 4];
                    }
                    e
                })
                .collect())
        }
        fn encode_text(&self, _text: &str, _ctx: &Ctx) -> Result<Vec<f32>, JobError> {
            Err(JobError::Failed("no text".into()))
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lc-orient-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A landscape picture with a bright band along its top (a sky), turned `turns` quarter turns clockwise.
    fn write_sky_png(path: &Path, turns: u8, shade: u8) {
        let (w, h) = (48usize, 32usize);
        let mut rgb = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let v = if y < h / 3 { 235 } else { shade.saturating_add((x % 7) as u8 * 3) };
                rgb.extend_from_slice(&[v, v, v]);
            }
        }
        let img = orient::rotate(&RgbImage::new(w as u32, h as u32, rgb).unwrap(), turns);
        let data = img.rgb.chunks(3).map(|p| [p[0], p[1], p[2], 255]).collect();
        let out = lcc_raster::Rgba8 { width: img.width as usize, height: img.height as usize, data };
        let bytes = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&out), &lcc_codecs::EncodeMeta::default()).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    /// A library with `photos` (`(name, turns)`), the synthetic CLIP installed and [`EdgeEncoder`] standing in for it.
    fn session_with(tag: &str, photos: &[(&str, u8)]) -> (Session, PathBuf, String) {
        session_on(tag, photos, Preference::Cpu, Box::new(|| Err("cpu test".into())), |m| Arc::new(EdgeEncoder(m)))
    }

    /// [`session_with`] on a queue of `preference` and `probe`, the embedder made by `encoder`.
    fn session_on(
        tag: &str,
        photos: &[(&str, u8)],
        preference: Preference,
        probe: lcc_ml::Probe,
        encoder: impl FnOnce(ModelManifest) -> Arc<dyn Encoder>,
    ) -> (Session, PathBuf, String) {
        let d = temp_dir(tag);
        let models_dir = d.join("ml-models");
        let src = d.join("clip-src");
        lcc_ml::Clip::write_synthetic_dir(&src, "test-clip").unwrap();
        let mut s = Session::new().with_fs();
        s.ml_models_dir = Some(models_dir.clone());
        s.open_library(d.join("lib"), false).unwrap();
        let paths: Vec<String> = photos
            .iter()
            .enumerate()
            .map(|(i, (name, turns))| {
                let p = d.join("photos").join(name);
                write_sky_png(&p, *turns, 30 + i as u8 * 4);
                p.to_string_lossy().to_string()
            })
            .collect();
        s.execute("library.import", &json!({"paths": paths})).unwrap();
        s.execute("ml.models.install", &json!({"path": src.to_string_lossy(), "acknowledged": true})).unwrap();
        s.ml_queue_with(Config { preference, ..Config::default() }, probe);
        let manifest = ModelManifest::read_dir(&models_dir.join("test-clip")).unwrap();
        let tag = manifest.tag();
        s.ml.encoder = Some((tag.clone(), encoder(manifest)));
        (s, models_dir, tag)
    }

    fn id_of(s: &Session, name: &str) -> PhotoId {
        s.catalog.photos().find(|p| p.file_name == name).unwrap().id
    }

    fn orientation(s: &Session, name: &str) -> Orientation {
        s.develop_of(id_of(s, name)).unwrap().orientation
    }

    fn write_head(models_dir: &Path, tag: &str) {
        let w = (0..4).map(|c| (0..4).map(|i| if i == c { 8.0 } else { 0.0 }).collect()).collect();
        let head = Head {
            version: orient::HEAD_VERSION,
            embedder: tag.to_string(),
            embed_dim: 4,
            weights: w,
            bias: vec![0.0; 4],
            min_confidence: 0.8,
            source: "test".into(),
            report: None,
        };
        std::fs::write(fitted_head_path(models_dir, "test-clip"), head.to_json().unwrap()).unwrap();
    }

    #[test]
    fn without_a_classifier_auto_orient_says_how_to_get_one() {
        let (mut s, _, _) = session_with("nohead", &[("a.png", 0)]);
        let err = s.execute("photo.autoOrient", &json!({"ids": [id_of(&s, "a.png").0], "wait": true})).unwrap_err().to_string();
        assert!(err.contains("ml.orientation.fit"), "{err}");
        let st = s.execute("ml.orientation.status", &json!({})).unwrap();
        assert_eq!(st["classifier"]["available"], false, "{st}");
        // a head for another model is not used
        let (mut s, models, _) = session_with("otherhead", &[("a.png", 0)]);
        write_head(&models, "some-other-model@0");
        assert!(s.execute("photo.autoOrient", &json!({"ids": [id_of(&s, "a.png").0], "wait": true})).is_err());
        // nor is a damaged one
        std::fs::write(fitted_head_path(&models, "test-clip"), b"{not json").unwrap();
        assert!(s.execute("photo.autoOrient", &json!({"ids": [id_of(&s, "a.png").0], "wait": true})).is_err());
    }

    #[test]
    fn auto_orient_turns_sideways_photos_upright_in_one_undoable_step() {
        let (mut s, models, tag) = session_with("apply", &[("upright.png", 0), ("cw.png", 1), ("down.png", 2), ("ccw.png", 3)]);
        write_head(&models, &tag);
        let ids: Vec<u64> = ["upright.png", "cw.png", "down.png", "ccw.png"].iter().map(|n| id_of(&s, n).0).collect();
        // a report only changes nothing
        let r = s.execute("photo.autoOrient", &json!({"ids": ids, "wait": true, "apply": false})).unwrap();
        assert_eq!(r["done"], true, "{r}");
        assert_eq!(r["turnedCount"], 0, "{r}");
        let turn_of = |r: &Value, name: &str, s: &Session| {
            r["photos"].as_array().unwrap().iter().find(|p| p["id"] == id_of(s, name).0).map(|p| p["turn"].clone()).unwrap()
        };
        assert_eq!(turn_of(&r, "upright.png", &s), 0, "{r}");
        assert_eq!(turn_of(&r, "cw.png", &s), 270, "{r}");
        assert_eq!(turn_of(&r, "down.png", &s), 180, "{r}");
        assert_eq!(turn_of(&r, "ccw.png", &s), 90, "{r}");
        assert_eq!(orientation(&s, "cw.png"), Orientation::Normal);
        let why_of = |r: &Value, name: &str, s: &Session| {
            r["photos"].as_array().unwrap().iter().find(|p| p["id"] == id_of(s, name).0).map(|p| p["notApplied"].clone()).unwrap()
        };
        assert_eq!(why_of(&r, "cw.png", &s), "applyOff", "{r}");
        assert_eq!(why_of(&r, "upright.png", &s), "noTurnNeeded", "{r}");

        let r = s.execute("photo.autoOrient", &json!({"ids": ids, "wait": true})).unwrap();
        assert_eq!(r["turnedCount"], 3, "{r}");
        assert!(why_of(&r, "cw.png", &s).is_null(), "a turned photo has no reason: {r}");
        assert_eq!(orientation(&s, "upright.png"), Orientation::Normal);
        assert_eq!(orientation(&s, "cw.png"), Orientation::Normal.rotated(false));
        assert_eq!(orientation(&s, "down.png"), Orientation::Rotate180);
        assert_eq!(orientation(&s, "ccw.png"), Orientation::Normal.rotated(true));
        assert!(s.activity.list().iter().all(|t| t.kind != ROW_KIND), "the row goes when the run is done");
        let st = s.execute("ml.orientation.status", &json!({})).unwrap();
        assert_eq!(st["classifier"]["origin"], "fitted", "{st}");
        assert_eq!(st["last"]["turnedCount"], 3, "{st}");

        // once upright, a second run leaves them alone
        let r = s.execute("photo.autoOrient", &json!({"ids": ids, "wait": true})).unwrap();
        assert_eq!(r["turnedCount"], 0, "{r}");

        // one step undoes all three
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(orientation(&s, "cw.png"), Orientation::Normal);
        assert_eq!(orientation(&s, "down.png"), Orientation::Normal);
        assert_eq!(orientation(&s, "ccw.png"), Orientation::Normal);
    }

    /// The queue runs a job again on the CPU when the graphics card fails it: the photo's views, made on the first
    /// run, must still be there for the second (N03), so a failing card changes no answer.
    #[test]
    fn a_photo_the_graphics_card_fails_is_finished_on_the_cpu() {
        let photos = [("upright.png", 0), ("cw.png", 1), ("down.png", 2)];
        let (mut s, models, tag) = session_on("gpufails", &photos, Preference::Auto, Box::new(|| Ok("Test GPU".into())), |m| {
            Arc::new(crate::tests_ml::FailsOnGpu(Arc::new(EdgeEncoder(m))))
        });
        write_head(&models, &tag);
        let ids: Vec<u64> = photos.iter().map(|(n, _)| id_of(&s, n).0).collect();
        let r = s.execute("photo.autoOrient", &json!({"ids": ids, "wait": true, "apply": false})).unwrap();
        assert_eq!(r["done"], true, "{r}");
        let turn_of = |name: &str| r["photos"].as_array().unwrap().iter().find(|p| p["id"] == id_of(&s, name).0).map(|p| p["turn"].clone());
        assert_eq!(turn_of("upright.png"), Some(json!(0)), "{r}");
        assert_eq!(turn_of("cw.png"), Some(json!(270)), "{r}");
        assert_eq!(turn_of("down.png"), Some(json!(180)), "{r}");
        assert_eq!(s.ml_queue().status().device.map(|d| d.kind), Some(lcc_ml::Kind::Cpu), "the card was given up");
    }

    /// Each reason a photo is not turned has its place in the order of the checks, and a turned photo has none.
    #[test]
    fn a_photo_that_is_not_turned_says_why_from_a_closed_list() {
        // (apply, sure, wants_turn, still_shown, clip)
        let of = NotApplied::of;
        assert_eq!(of(true, true, true, true, false), None);
        assert_eq!(of(true, true, false, true, false), Some(NotApplied::NoTurnNeeded));
        assert_eq!(of(true, false, true, true, false), Some(NotApplied::NotSure));
        assert_eq!(of(false, true, true, true, false), Some(NotApplied::ApplyOff));
        assert_eq!(of(true, true, true, false, false), Some(NotApplied::TurnedMeanwhile));
        assert_eq!(of(true, true, true, true, true), Some(NotApplied::VideoClip), "a clip that would be turned says it is a clip");
        // (an upright clip is just upright; an unsure answer on a clip is just unsure)
        assert_eq!(of(true, true, false, true, true), Some(NotApplied::NoTurnNeeded));
        assert_eq!(of(true, false, true, true, true), Some(NotApplied::NotSure));
        let names = [
            NotApplied::NoTurnNeeded,
            NotApplied::NotSure,
            NotApplied::ApplyOff,
            NotApplied::TurnedMeanwhile,
            NotApplied::VideoClip,
            NotApplied::NotSaved,
        ]
        .map(NotApplied::as_str);
        assert_eq!(names.iter().collect::<std::collections::HashSet<_>>().len(), names.len(), "one word each");
    }

    #[test]
    fn an_uncertain_photo_and_hostile_params_change_nothing() {
        let (mut s, models, tag) = session_with("unsure", &[("cw.png", 1)]);
        write_head(&models, &tag);
        let id = id_of(&s, "cw.png").0;
        // a threshold above anything the pooled answer reaches
        let r = s.execute("photo.autoOrient", &json!({"ids": [id], "wait": true, "minConfidence": 1.0})).unwrap();
        assert_eq!(r["turnedCount"], 0, "{r}");
        assert_eq!(r["uncertain"], 1, "{r}");
        assert_eq!(r["photos"][0]["notApplied"], "notSure", "{r}");
        assert_eq!(orientation(&s, "cw.png"), Orientation::Normal);
        for bad in [json!({"ids": [id], "minConfidence": 2}), json!({"ids": [id], "minConfidence": "x"}), json!({"ids": ["x"]}), json!({"ids": []})] {
            assert!(s.execute("photo.autoOrient", &bad).is_err(), "{bad}");
        }
        // a photo that isn't there is skipped
        let r = s.execute("photo.autoOrient", &json!({"ids": [id, 999_999], "wait": true})).unwrap();
        assert_eq!(r["skipped"], 1, "{r}");
    }

    #[test]
    fn fitting_on_upright_photos_makes_a_classifier_auto_orient_uses() {
        let names: Vec<String> = (0..20).map(|i| format!("p{i:02}.png")).collect();
        let photos: Vec<(&str, u8)> = names.iter().map(|n| (n.as_str(), 0)).collect();
        let (mut s, models, tag) = session_with("fit", &photos);
        let r = s.execute("ml.orientation.fit", &json!({"steps": 200})).unwrap();
        assert_eq!(r["photos"], 20, "{r}");
        assert_eq!(r["embedder"], tag.as_str(), "{r}");
        assert!(r["report"]["photoAccuracy"].as_f64().unwrap() > 0.9, "{r}");
        let path = fitted_head_path(&models, "test-clip");
        assert!(Head::from_json(&std::fs::read(&path).unwrap()).is_ok());

        // turn one by hand, and the fitted classifier puts it back
        let id = id_of(&s, "p03.png");
        s.execute("photo.rotateRight", &json!({"ids": [id.0]})).unwrap();
        let r = s.execute("photo.autoOrient", &json!({"ids": [id.0], "wait": true})).unwrap();
        assert_eq!(r["turnedCount"], 1, "{r}");
        assert_eq!(orientation(&s, "p03.png"), Orientation::Normal);
    }

    #[test]
    fn missing_classifier_and_clip_report_model_missing_error_kind() {
        let (mut s, _, _) = session_with("missing-kind", &[("a.png", 0)]);
        let err = s.execute("photo.autoOrient", &json!({"ids": [id_of(&s, "a.png").0], "wait": true})).unwrap_err();
        assert_eq!(err.kind(), crate::ErrorKind::ModelMissing(AiModel::OrientationClassifier), "{err}");

        // without any installed CLIP model, auto orient reports ModelMissing(Clip)
        let d = temp_dir("missing-clip");
        let mut s2 = Session::new().with_fs();
        s2.ml_models_dir = Some(d.join("ml-models"));
        s2.open_library(d.join("lib"), false).unwrap();
        let p = d.join("photos").join("a.png");
        write_sky_png(&p, 0, 40);
        s2.execute("library.import", &json!({"paths": [p.to_string_lossy()]})).unwrap();
        let err = s2.execute("photo.autoOrient", &json!({"ids": [id_of(&s2, "a.png").0], "wait": true})).unwrap_err();
        assert_eq!(err.kind(), crate::ErrorKind::ModelMissing(AiModel::Clip), "{err}");
    }

    #[test]
    fn fit_rejects_too_few_photos_immediately() {
        let (mut s, _, _) = session_with("too-few", &[("a.png", 0), ("b.png", 0)]);
        let err = s.execute("ml.orientation.fit", &json!({"wait": false})).unwrap_err();
        assert!(err.to_string().contains("at least 10"), "{err}");
        assert!(!s.ml.orient.busy(), "failed validation must not leave a fit running");
    }

    #[test]
    fn background_fit_completes_through_ml_pump_and_clear_removes_it() {
        let names: Vec<String> = (0..20).map(|i| format!("bg{i:02}.png")).collect();
        let photos: Vec<(&str, u8)> = names.iter().map(|n| (n.as_str(), 0)).collect();
        let (mut s, models, tag) = session_with("bg-fit", &photos);

        let started = s.execute("ml.orientation.fit", &json!({"steps": 100, "wait": false})).unwrap();
        assert_eq!(started["done"], false, "{started}");
        assert_eq!(started["queued"], 20, "{started}");
        assert!(s.activity.list().iter().any(|t| t.kind == ROW_KIND && t.label == FIT_ROW_LABEL));

        let st = s.execute("ml.orientation.status", &json!({})).unwrap();
        assert!(st["fitting"].is_object(), "{st}");
        assert_eq!(st["libraryPhotos"], 20, "{st}");

        let mut fit_done = None;
        for _ in 0..1500 {
            let pump = s.execute("ml.pump", &json!({})).unwrap();
            if !pump["orientFitDone"].is_null() {
                fit_done = Some(pump["orientFitDone"].clone());
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let fit_done = fit_done.expect("background fit finishes through ml.pump");
        assert_eq!(fit_done["ok"], true, "{fit_done}");
        assert_eq!(fit_done["photos"], 20, "{fit_done}");
        assert_eq!(fit_done["embedder"], tag.as_str(), "{fit_done}");
        assert!(s.activity.list().iter().all(|t| t.kind != ROW_KIND), "activity row goes when fit finishes");

        let st = s.execute("ml.orientation.status", &json!({})).unwrap();
        assert_eq!(st["classifier"]["available"], true, "{st}");
        assert_eq!(st["classifier"]["origin"], "fitted", "{st}");
        assert!(st["classifier"]["path"].is_string(), "{st}");
        assert!(st["classifier"]["fittedAt"].is_string(), "{st}");
        assert!(st["fitting"].is_null(), "{st}");

        let id = id_of(&s, "bg05.png");
        s.execute("photo.rotateLeft", &json!({"ids": [id.0]})).unwrap();
        let r = s.execute("photo.autoOrient", &json!({"ids": [id.0], "wait": true})).unwrap();
        assert_eq!(r["turnedCount"], 1, "{r}");
        assert_eq!(orientation(&s, "bg05.png"), Orientation::Normal);

        // clear removes the fitted head and status returns to not fitted
        let cleared = s.execute("ml.orientation.clear", &json!({})).unwrap();
        assert_eq!(cleared["removed"], true, "{cleared}");
        assert!(!fitted_head_path(&models, "test-clip").exists());
        let st = s.execute("ml.orientation.status", &json!({})).unwrap();
        assert_eq!(st["classifier"]["available"], false, "{st}");
        assert_eq!(st["classifier"]["modelInstalled"], true, "{st}");
    }

    #[test]
    fn cancelling_background_fit_stops_without_writing_classifier() {
        let names: Vec<String> = (0..20).map(|i| format!("cn{i:02}.png")).collect();
        let photos: Vec<(&str, u8)> = names.iter().map(|n| (n.as_str(), 0)).collect();
        let (mut s, models, _) = session_with("bg-cancel", &photos);

        let started = s.execute("ml.orientation.fit", &json!({"steps": 200, "wait": false})).unwrap();
        assert_eq!(started["done"], false, "{started}");
        let task_id = s.activity.list().iter().find(|t| t.kind == ROW_KIND).expect("fit activity row").id;
        s.execute("activity.cancel", &json!({"id": task_id})).unwrap();
        let pump = s.execute("ml.pump", &json!({})).unwrap();
        assert_eq!(pump["orientFitDone"]["cancelled"], true, "{pump}");
        assert!(!s.ml.orient.busy());
        assert!(!fitted_head_path(&models, "test-clip").exists());
    }

    #[test]
    fn a_fitted_orientation_file_is_refused_past_its_cap_and_a_fifo_is_not_opened() {
        let dir = lcc_testkit::TempDir::new("lc-mlorient-head");
        let file = dir.join("orientation-x.json");
        std::fs::write(&file, vec![b' '; usize::try_from(orient::MAX_HEAD_BYTES).unwrap()]).unwrap();
        assert_eq!(read_capped(&file).unwrap().len() as u64, orient::MAX_HEAD_BYTES, "at the cap");
        std::fs::write(&file, vec![b' '; usize::try_from(orient::MAX_HEAD_BYTES).unwrap() + 1]).unwrap();
        assert!(read_capped(&file).is_err(), "one over");
        std::fs::remove_file(&file).unwrap();
        if !lcc_testkit::make_fifo(&file) {
            lcc_testkit::skip!(System, "mkfifo is not available");
            return;
        }
        assert!(lcc_testkit::within(10, move || read_capped(&file).map(|_| ())).expect("a FIFO must not be opened").is_err());
    }
}
