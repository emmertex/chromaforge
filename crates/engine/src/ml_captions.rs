//! AI captions (issue #1945) in the session: `photo.aiCaption` writes a caption for the selected photos with
//! Florence-2 (`lcc_ml::caption`) through ONNX Runtime on this machine; `ml.captions.download`, `ml.captions.status`
//! and `ml.captions.remove` manage the model (MIT, about 275 MB, `<models>/florence2-base-ft`).
//!
//! Each photo is rendered as it looks now (its edits, not cropped) at 768 px and captioned on the shared AI queue
//! (`caption:<id>`, never the UI thread). The model is loaded by the first job and kept: on the graphics card when ONNX
//! Runtime has one for it, else on the CPU. Photos that already have a caption are skipped unless `overwrite`. All the
//! captions of one run are one undoable "AI Captions" step; they reach the XMP sidecars with `writeFiles` or when XMP
//! auto-write is on (a sidecar another app changed that the library hasn't read is left as it is, reported in
//! `fileErrors`, and its photo's id in `leftAsIs`, as every automatic write leaves it). The run has its own row in the activity stack ("Writing captions · 3 of 20"); its ✕ stops it
//! and nothing is written. ONNX Runtime is desktop-only, so the web and Android builds say captions are unavailable.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use lcc_catalog::{Op, PhotoId};
use lcc_ml::caption::{self, Detail, Florence2};
use lcc_ml::{Ctx, Job, JobError, Outcome, Priority, RgbImage};
use serde_json::{Value, json};

use crate::activity::{Activity, Cancel, TaskGuard, TaskHandle, Unit};
use crate::cmd::bad;
use crate::ml::Output;
use crate::sidecar::{ForeignChange, LEFT_AS_IS_REASON, SidecarSaveOutcome};
use crate::{AiModel, EngineError, Session};

pub(crate) const ROW_KIND: &str = "mlCaptions";
const ROW_LABEL: &str = lcc_brand::msgid("Writing captions");
const DOWNLOAD_LABEL: &str = lcc_brand::msgid("Downloading the caption model");
pub(crate) const KEY: &str = "caption:";
const STEP: &str = "AI Captions";
/// The long edge each photo is rendered at: Florence-2's input.
const VIEW_EDGE: usize = caption::INPUT_EDGE;
const WAIT_MS: u64 = 300_000;
const WAIT_MAX_MS: u64 = 6 * 3_600_000;
/// Longest caption kept (characters).
const MAX_CAPTION_CHARS: usize = 2_000;

struct CaptionOutput {
    id: PhotoId,
    text: String,
    device: String,
}

#[derive(Debug, Clone, PartialEq)]
enum DownloadState {
    Running { bytes: u64, total: u64 },
    Done,
    Failed(String),
    Cancelled,
}

struct Download {
    state: Arc<Mutex<DownloadState>>,
    cancel: Arc<AtomicBool>,
}

struct Run {
    serial: u64,
    originals: HashMap<PhotoId, String>,
    waiting: HashSet<PhotoId>,
    total: usize,
    apply: bool,
    write_files: bool,
    detail: Detail,
    skipped: usize,
    found: Vec<(PhotoId, String)>,
    failed: Vec<(PhotoId, String)>,
    device: Option<String>,
    row: TaskGuard,
    cancel: Arc<AtomicBool>,
}

#[derive(Default)]
pub(crate) struct State {
    serial: u64,
    /// The loaded model, shared with the jobs (loaded by the first one).
    model: Arc<Mutex<Option<Arc<Florence2>>>>,
    download: Option<Download>,
    run: Option<Run>,
    last: Option<Value>,
    /// The answer of a run that finished in the background, until `ml.pump` reports it (once).
    pub(crate) done_unseen: Option<Value>,
}

impl State {
    pub(crate) fn library_changed(&mut self) {
        if let Some(run) = self.run.take() {
            run.cancel.store(true, Ordering::Relaxed);
        }
        self.last = None;
        self.done_unseen = None;
    }

    fn downloading(&self) -> bool {
        self.download.as_ref().is_some_and(|d| matches!(*lock(&d.state), DownloadState::Running { .. }))
    }

    pub(crate) fn busy(&self) -> bool {
        self.run.is_some()
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn model_dir(models_dir: &Path) -> PathBuf {
    models_dir.join(caption::FLORENCE2_ID)
}

/// The model from `dir`: on the graphics card when ONNX Runtime can, else the CPU.
fn load_model(dir: &Path) -> Result<Florence2, String> {
    match Florence2::load(dir, lcc_onnxrt::Want::Gpu) {
        Ok(m) => Ok(m),
        Err(gpu) => Florence2::load(dir, lcc_onnxrt::Want::Cpu { threads: 0 })
            .map_err(|cpu| if gpu == cpu { cpu } else { format!("{cpu} (graphics card: {gpu})") }),
    }
}

fn run_download(staging: &Path, dest: &Path, state: &Mutex<DownloadState>, cancel: &AtomicBool, task: &TaskHandle) {
    let files = caption::download_files();
    let total: u64 = files.iter().map(|f| f.size_bytes).sum();
    let mut done_before = 0u64;
    let opts = lcc_fetch::Options::default();
    for f in &files {
        let spec = lcc_fetch::FileSpec { name: f.name, size: Some(f.size_bytes), sha256: f.sha256, max: f.size_bytes };
        let r = lcc_fetch::download_url(&spec, &f.url(), staging, &opts, cancel, &mut |p| {
            let bytes = done_before.saturating_add(p.done).min(total);
            *lock(state) = DownloadState::Running { bytes, total };
            task.progress(bytes, total);
        });
        match r {
            Ok(()) => done_before = done_before.saturating_add(f.size_bytes),
            Err(lcc_fetch::DownloadError::Cancelled) => {
                let _ = std::fs::remove_dir_all(staging);
                *lock(state) = DownloadState::Cancelled;
                return;
            }
            Err(e) => {
                *lock(state) = DownloadState::Failed(format!("{}: {e}", f.name));
                return;
            }
        }
    }
    // the record of what was fetched: revision, licence, and every file's SHA-256 as it arrived
    let mut sums = serde_json::Map::new();
    for f in &files {
        match lcc_ml::sha256_file(&staging.join(f.name), f.size_bytes) {
            Ok(h) => {
                sums.insert(f.name.into(), json!(h.1));
            }
            Err(e) => {
                *lock(state) = DownloadState::Failed(format!("{}: {e}", f.name));
                return;
            }
        }
    }
    let record = json!({"id": caption::FLORENCE2_ID, "revision": caption::REVISION, "licence": caption::LICENCE, "url": caption::CARD_URL, "attribution": caption::ATTRIBUTION, "sha256": sums});
    let written = serde_json::to_vec_pretty(&record)
        .map_err(|e| e.to_string())
        .and_then(|b| std::fs::write(staging.join("source.json"), b).map_err(|e| e.to_string()));
    if let Err(e) = written {
        *lock(state) = DownloadState::Failed(format!("source.json: {e}"));
        return;
    }
    match crate::ml::replace_model_dir(staging, dest) {
        Ok(()) => *lock(state) = DownloadState::Done,
        Err(e) => *lock(state) = DownloadState::Failed(format!("could not move the model into place: {e}")),
    }
}

fn start_download(models_dir: &Path, activity: &Activity) -> Result<Download, String> {
    let staging = models_dir.join(crate::ml::STAGING_DIR).join(caption::FLORENCE2_ID);
    std::fs::create_dir_all(&staging).map_err(|e| format!("could not create the download folder: {e}"))?;
    let dest = model_dir(models_dir);
    let total: u64 = caption::download_files().iter().map(|f| f.size_bytes).sum();
    let cancel = Arc::new(AtomicBool::new(false));
    let task = activity.start("download", DOWNLOAD_LABEL, Cancel::Flag(Arc::clone(&cancel)));
    task.set_unit(Unit::Bytes);
    task.progress(0, total);
    let state = Arc::new(Mutex::new(DownloadState::Running { bytes: 0, total }));
    let (w_state, w_cancel, handle) = (Arc::clone(&state), Arc::clone(&cancel), task.handle());
    std::thread::Builder::new()
        .name("caption-model-download".into())
        .spawn(move || {
            let _task = task;
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_download(&staging, &dest, &w_state, &w_cancel, &handle)));
            if r.is_err() {
                *lock(&w_state) = DownloadState::Failed("the download stopped unexpectedly".into());
            }
        })
        .map_err(|e| format!("could not start the download: {e}"))?;
    Ok(Download { state, cancel })
}

/// A caption as kept: whitespace collapsed, at most [`MAX_CAPTION_CHARS`].
fn clean_caption(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(MAX_CAPTION_CHARS).collect()
}

impl Session {
    fn caption_model_dir(&self) -> Option<PathBuf> {
        self.ml_models_dir.as_deref().map(model_dir)
    }

    fn caption_download_json(&self) -> Value {
        match self.ml.captions.download.as_ref().map(|d| lock(&d.state).clone()) {
            Some(DownloadState::Running { bytes, total }) => json!({"state": "running", "bytes": bytes, "total": total}),
            Some(DownloadState::Failed(why)) => json!({"state": "failed", "error": why}),
            Some(DownloadState::Cancelled) => json!({"state": "cancelled"}),
            Some(DownloadState::Done) => json!({"state": "done"}),
            None => Value::Null,
        }
    }

    pub(crate) fn ml_captions_enabled(&mut self, p: &Value) -> crate::Result<Value> {
        const C: &str = "ml.captions.enabled";
        let dir = self.caption_model_dir();
        let installed = dir.as_deref().is_some_and(caption::installed);
        if let Some(value) = p.get("enabled") {
            let enabled = value.as_bool().ok_or_else(|| bad(C, "enabled must be true or false"))?;
            if self.ml.captions.downloading() || self.ml.captions.busy() {
                return Err(bad(C, "wait for the caption task to finish"));
            }
            let path = dir.as_ref().ok_or_else(|| bad(C, "no models folder"))?.join(".enabled");
            if enabled {
                if !installed {
                    return Err(bad(C, "download Florence-2 first"));
                }
                if !path.is_file() {
                    std::fs::File::create_new(path).map_err(|e| bad(C, e.to_string()))?;
                }
            } else {
                if let Err(e) = std::fs::remove_file(path)
                    && e.kind() != std::io::ErrorKind::NotFound
                {
                    return Err(bad(C, e.to_string()));
                }
                self.ml.captions.model = Arc::default();
            }
        }
        Ok(json!({"installed":installed,"enabled":installed && dir.is_some_and(|d|d.join(".enabled").is_file())}))
    }

    /// `ml.captions.status {}`.
    pub(crate) fn ml_captions_status(&mut self, _p: &Value) -> crate::Result<Value> {
        let dir = self.caption_model_dir();
        let installed = dir.as_deref().is_some_and(caption::installed);
        // `peek`, not `runtime`: a status query must not load the library (the user may still choose another one)
        let runtime = match lcc_onnxrt::peek() {
            Some(Ok(_)) => json!({"available": true}),
            Some(Err(e)) => json!({"available": false, "reason": e.to_string()}),
            // nothing was loaded yet: this build can use ONNX Runtime, it just has not been asked to. Whether it
            // really can is not known without loading it, so `available` stays out until it is.
            None if lcc_onnxrt::compiled_in() => json!({"reason": "ONNX Runtime is not loaded yet"}),
            None => json!({"available": false, "reason": "ONNX Runtime is not available in this build"}),
        };
        let size: u64 = caption::download_files().iter().map(|f| f.size_bytes).sum();
        Ok(json!({
            "enabled": installed && dir.as_ref().is_some_and(|d|d.join(".enabled").is_file()),
            "modelId": caption::FLORENCE2_ID,
            "installed": installed,
            "path": dir.map(|d| d.display().to_string()),
            "licence": caption::LICENCE,
            "url": caption::CARD_URL,
            "attribution": caption::ATTRIBUTION,
            "sizeBytes": size,
            "download": self.caption_download_json(),
            "onnxRuntime": runtime,
            "running": self.ml.captions.run.as_ref().map(|r| json!({"checked": r.total.saturating_sub(r.waiting.len()), "total": r.total})),
            "last": self.ml.captions.last.clone(),
        }))
    }

    /// `ml.captions.download {acknowledged: true, cancel?: false}`.
    pub(crate) fn ml_captions_download(&mut self, p: &Value) -> crate::Result<Value> {
        const C: &str = "ml.captions.download";
        if p.get("cancel").and_then(Value::as_bool) == Some(true) {
            if let Some(d) = &self.ml.captions.download {
                d.cancel.store(true, Ordering::Relaxed);
            }
            return self.ml_captions_status(p);
        }
        if p.get("acknowledged").and_then(Value::as_bool) != Some(true) {
            return Err(bad(
                C,
                format!(
                    "the caption model is {} ({}, {}); pass `acknowledged: true` to download it",
                    caption::ATTRIBUTION,
                    caption::LICENCE,
                    caption::CARD_URL
                ),
            ));
        }
        if matches!(self.ml.captions.download.as_ref().map(|d| lock(&d.state).clone()), Some(DownloadState::Running { .. })) {
            return self.ml_captions_status(p);
        }
        let models_dir = self.ml_models_dir.clone().ok_or_else(|| bad(C, "no AI models folder is configured"))?;
        if self.ml.captions.busy() || self.ml.captions.downloading() {
            return Err(bad(C, "wait for the current caption task to finish"));
        }
        self.ml.captions.model = Arc::default();
        self.ml.captions.download = Some(start_download(&models_dir, &self.activity).map_err(|e| bad(C, e))?);
        self.ml_captions_status(p)
    }

    /// `ml.captions.remove {}`.
    pub(crate) fn ml_captions_remove(&mut self, _p: &Value) -> crate::Result<Value> {
        const C: &str = "ml.captions.remove";
        if self.ml.captions.busy() || self.ml.captions.downloading() {
            return Err(bad(C, "wait for the current caption task to finish"));
        }
        self.ml.captions.model = Arc::default();
        let dir = self.caption_model_dir().ok_or_else(|| bad(C, "no AI models folder is configured"))?;
        let removed = dir.is_dir();
        if removed {
            std::fs::remove_dir_all(&dir).map_err(|e| bad(C, format!("{}: {e}", dir.display())))?;
        }
        Ok(json!({"removed": removed}))
    }

    /// Queues photo `id`'s caption job. `false` when it can't be (not in the catalogue, queue full).
    fn queue_caption(&mut self, dir: &Path, id: PhotoId, detail: Detail, priority: Priority) -> bool {
        let Some(dev) = self.develop_of(id) else { return false };
        let Some(job) = self.preview_job(id, VIEW_EDGE, VIEW_EDGE, false, &dev) else { return false };
        let name = self.catalog.photo(id).map(|p| p.file_name.clone()).unwrap_or_default();
        let model = Arc::clone(&self.ml.captions.model);
        let dir = dir.to_path_buf();
        let mut job = Some(job);
        let serial = self.ml.captions.serial;
        let work = Job::new(format!("{KEY}{serial}:{}", id.0), move |ctx: &Ctx| -> Result<Output, JobError> {
            ctx.check()?;
            let m = {
                let mut slot = lock(&model);
                match slot.as_ref() {
                    Some(m) => Arc::clone(m),
                    None => {
                        let m = Arc::new(load_model(&dir).map_err(JobError::Failed)?);
                        *slot = Some(Arc::clone(&m));
                        m
                    }
                }
            };
            ctx.check()?;
            let rendered = job
                .take()
                .ok_or_else(|| JobError::Failed("the photo's render was already used".into()))?
                .run()
                .rendered
                .map_err(|e| JobError::Failed(format!("the photo could not be rendered: {e}")))?;
            let img = &rendered.image;
            let mut rgb = Vec::with_capacity(img.data.len() * 3);
            for px in &img.data {
                rgb.extend_from_slice(&[px[0], px[1], px[2]]);
            }
            let rgb = RgbImage::new(img.width as u32, img.height as u32, rgb).map_err(JobError::Failed)?;
            let text = m.caption(&rgb, detail, ctx)?;
            Ok(Box::new(CaptionOutput { id, text, device: m.describe() }))
        })
        .name(name)
        .priority(priority);
        self.ml_submit(work).is_ok()
    }

    /// `photo.aiCaption {ids?, detail?: short | detailed | paragraph, overwrite?: false, apply?: true, writeFiles?, wait?, budgetMs?}`.
    pub(crate) fn photo_ai_caption(&mut self, p: &Value) -> crate::Result<Value> {
        const C: &str = "photo.aiCaption";
        let targets = self.targets(p).map_err(|e| bad(C, e.to_string()))?;
        if targets.is_empty() {
            return Err(bad(C, "no photos are selected"));
        }
        let detail = match p.get("detail") {
            None | Some(Value::Null) => Detail::default(),
            Some(Value::String(s)) => Detail::parse(s).ok_or_else(|| bad(C, "`detail` is short, detailed or paragraph"))?,
            Some(_) => return Err(bad(C, "`detail` is short, detailed or paragraph")),
        };
        let overwrite = p.get("overwrite").and_then(Value::as_bool).unwrap_or(false);
        let apply = p.get("apply").and_then(Value::as_bool).unwrap_or(true);
        let write_files = p.get("writeFiles").and_then(Value::as_bool).unwrap_or(false);
        let wait = p.get("wait").and_then(Value::as_bool).unwrap_or(false);
        let budget = p.get("budgetMs").and_then(Value::as_u64).unwrap_or(WAIT_MS).clamp(1, WAIT_MAX_MS);
        if self.ml.captions.busy() {
            return Err(bad(C, "captions are already being written; wait for them, or stop it in the activity stack"));
        }
        if let Err(e) = lcc_onnxrt::runtime() {
            return Err(bad(C, format!("AI captions need ONNX Runtime, which this build or computer does not have: {e}")));
        }
        let dir = self.caption_model_dir().filter(|d| caption::installed(d)).ok_or_else(|| EngineError::ModelMissing {
            model: AiModel::Captioner,
            msg: bad(C, "the caption model is not installed: download it in Settings ▸ AI Models (or with `ml.captions.download`)").to_string(),
        })?;

        if self.ml.captions.downloading() || !dir.join(".enabled").is_file() {
            return Err(bad(C, "Enable Write Captions with AI in Settings ▸ AI Models first"));
        }
        self.ml.captions.serial = self.ml.captions.serial.wrapping_add(1);
        let serial = self.ml.captions.serial;
        let mut originals = HashMap::new();
        let cancel = Arc::new(AtomicBool::new(false));
        let row = self.activity.start(ROW_KIND, ROW_LABEL, Cancel::Flag(Arc::clone(&cancel)));
        let priority = if wait { Priority::Interactive } else { Priority::Background };
        let mut waiting = HashSet::new();
        let mut skipped = 0usize;
        for id in targets {
            if waiting.contains(&id) {
                continue;
            }
            let eligible = self.catalog.photo(id).is_some_and(|ph| ph.in_library() && (overwrite || ph.meta.caption.trim().is_empty()));
            if eligible && self.queue_caption(&dir, id, detail, priority) {
                if let Some(ph) = self.catalog.photo(id) {
                    originals.insert(id, ph.meta.caption.clone());
                }
                waiting.insert(id);
            } else {
                skipped += 1;
            }
        }
        if waiting.is_empty() {
            let v = json!({"done": true, "checked": 0, "total": 0, "captionedCount": 0, "skipped": skipped, "photos": [], "failed": []});
            self.captions_done(v.clone());
            return Ok(v);
        }
        let total = waiting.len();
        row.progress(0, total as u64);
        self.ml.captions.last = None;
        self.ml.captions.run = Some(Run {
            serial,
            originals,
            waiting,
            total,
            apply,
            write_files,
            detail,
            skipped,
            found: Vec::new(),
            failed: Vec::new(),
            device: None,
            row,
            cancel,
        });
        if wait {
            let started = web_time::Instant::now();
            while self.ml.captions.run.is_some() && started.elapsed() < Duration::from_millis(budget) {
                self.drain_ml_results();
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        Ok(match (&self.ml.captions.run, &self.ml.captions.last) {
            (None, Some(last)) => last.clone(),
            (Some(run), _) => {
                json!({"done": false, "queued": run.total, "checked": run.total.saturating_sub(run.waiting.len()), "skipped": run.skipped})
            }
            (None, None) => json!({"done": false, "queued": 0, "skipped": skipped}),
        })
    }

    /// A finished `caption:` job (`crate::ml`'s drain hands them here).
    pub(crate) fn caption_finished(&mut self, serial: u64, id: PhotoId, outcome: Outcome<Output>) {
        let name = self.catalog.photo(id).map(|p| p.file_name.clone());
        let Some(run) = self.ml.captions.run.as_mut() else { return };
        if run.serial != serial || !run.waiting.remove(&id) {
            return;
        }
        match outcome {
            Outcome::Done(any) => match any.downcast::<CaptionOutput>() {
                Ok(out) => {
                    run.device.get_or_insert(out.device);
                    run.found.push((out.id, clean_caption(&out.text)));
                }
                Err(_) => run.failed.push((id, "an answer of the wrong kind".into())),
            },
            Outcome::Failed(why) => run.failed.push((id, why)),
            Outcome::Cancelled => run.failed.push((id, "cancelled".into())),
        }
        let done = run.total.saturating_sub(run.waiting.len());
        run.row.progress(done as u64, run.total as u64);
        if let Some(name) = name {
            run.row.detail(&name);
        }
        if run.waiting.is_empty() {
            if run.cancel.load(Ordering::Relaxed) {
                self.captions_check_cancel();
            } else {
                self.finish_caption_run();
            }
        }
    }

    /// Called on every drain: a run whose ✕ was clicked stops here (its waiting jobs cancelled, nothing written).
    pub(crate) fn captions_check_cancel(&mut self) {
        if self.ml.captions.run.as_ref().is_some_and(|r| r.cancel.load(Ordering::Relaxed))
            && let Some(run) = self.ml.captions.run.take()
        {
            if let Some(q) = self.ml.queue.as_ref() {
                for id in &run.waiting {
                    q.cancel(&format!("{KEY}{}:{}", run.serial, id.0));
                }
            }
            self.captions_done(json!({"done": true, "cancelled": true, "total": run.total, "captionedCount": 0}));
        }
    }

    fn finish_caption_run(&mut self) {
        let Some(run) = self.ml.captions.run.take() else { return };
        let mut ops = Vec::new();
        let mut changed = Vec::new();
        let mut photos = Vec::new();
        for (id, text) in &run.found {
            let mut applied = false;
            if run.apply
                && !text.is_empty()
                && let Some(ph) = self.catalog.photo(*id)
                && ph.in_library()
                && run.originals.get(id) == Some(&ph.meta.caption)
            {
                let mut meta = ph.meta.clone();
                if meta.caption != *text {
                    meta.caption = text.clone();
                    ops.push(Op::SetMeta { id: *id, meta: Box::new(meta) });
                    changed.push(*id);
                    applied = true;
                }
            }
            photos.push(json!({"id": id.0, "caption": text, "applied": applied}));
        }
        let mut error = None;
        if !ops.is_empty()
            && let Err(e) = self.commit(STEP, Op::Batch { ops })
        {
            log::warn!("ml: the AI captions could not be saved: {e}");
            error = Some(e.to_string());
            changed.clear();
            for p in &mut photos {
                p["applied"] = json!(false);
            }
        }
        let mut written = Vec::new();
        let mut file_errors = Vec::new();
        // the photos whose sidecar another app changed that the library hasn't read, left as it is (also named in `fileErrors`)
        let mut left_as_is = Vec::new();
        if !changed.is_empty() && (run.write_files || self.xmp.auto_write) {
            self.skip_auto_write = true;
            // As every automatic write: a sidecar another app changed that the library hasn't read is left as it is (merging
            // over it would replace that app's rating, title, caption and keywords); the photo shows as a conflict for the
            // person to settle with Read or Save Metadata. The caption itself is in the catalog.
            let owners = self.stem_owners();
            match self.save_sidecars_settled(&changed, &owners, ForeignChange::Respect) {
                Ok(results) => {
                    for (id, result) in results {
                        match result {
                            Ok(SidecarSaveOutcome::Written(saved)) => written.push(saved.path.display().to_string()),
                            Ok(SidecarSaveOutcome::LeftAsIs) => {
                                left_as_is.push(id.0);
                                file_errors.push(json!({"id": id.0, "error": LEFT_AS_IS_REASON}));
                            }
                            Err(e) => file_errors.push(json!({"id": id.0, "error": e.to_string()})),
                        }
                    }
                }
                // (an automatic write still queued would land after these, and one is stuck)
                Err(e) => file_errors.extend(changed.iter().map(|id| json!({"id": id.0, "error": e.to_string()}))),
            }
        }
        let failed: Vec<Value> = run.failed.iter().map(|(id, why)| json!({"id": id.0, "error": why})).collect();
        let mut v = json!({
            "done": true,
            "checked": run.found.len(),
            "total": run.total,
            "captionedCount": changed.len(),
            "skipped": run.skipped,
            "detail": run.detail.as_str(),
            "device": run.device,
            "photos": photos,
            "failed": failed,
            "written": written,
            "fileErrors": file_errors,
            "leftAsIs": left_as_is,
        });
        if let (Some(e), Some(o)) = (error, v.as_object_mut()) {
            o.insert("ok".into(), json!(false));
            o.insert("error".into(), json!(e));
        } else if run.found.is_empty()
            && let (Some((_, why)), Some(o)) = (run.failed.first(), v.as_object_mut())
        {
            // every photo failed (most likely the model): say why once
            o.insert("ok".into(), json!(false));
            o.insert("error".into(), json!(why));
        }
        drop(run.row);
        self.captions_done(v);
    }

    fn captions_done(&mut self, v: Value) {
        self.ml.captions.last = Some(v.clone());
        self.ml.captions.done_unseen = Some(v);
    }
}

/// Photos by id → their captions, for tests.
#[cfg(test)]
pub(crate) fn captions_of(s: &Session, ids: &[PhotoId]) -> std::collections::HashMap<u64, String> {
    ids.iter().filter_map(|id| s.catalog.photo(*id).map(|p| (id.0, p.meta.caption.clone()))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captions_are_kept_tidy_and_bounded() {
        assert_eq!(clean_caption("  A dog\n on a  beach. "), "A dog on a beach.");
        assert_eq!(clean_caption(&"x".repeat(10_000)).chars().count(), MAX_CAPTION_CHARS);
    }

    #[test]
    fn without_the_model_it_says_so_and_changes_nothing() {
        let d = std::env::temp_dir().join(format!("lc-aicap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let path = d.join("p.png");
        std::fs::create_dir_all(&d).unwrap();
        let img = lcc_raster::Rgba8 { width: 8, height: 8, data: vec![[10, 20, 30, 255]; 64] };
        std::fs::write(&path, lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap()).unwrap();
        let mut s = Session::new().with_fs();
        s.ml_models_dir = Some(d.join("models"));
        s.open_library(d.join("lib"), false).unwrap();
        s.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
        let id = s.catalog.photos().next().unwrap().id;
        let err = s.execute("photo.aiCaption", &json!({"ids": [id.0], "wait": true})).unwrap_err();
        assert!(!err.to_string().is_empty());
        assert_eq!(captions_of(&s, &[id]).get(&id.0).map(String::as_str), Some(""));
        assert!(s.execute("photo.aiCaption", &json!({"ids": [id.0], "detail": "huge"})).is_err());
        let st = s.execute("ml.captions.status", &json!({})).unwrap();
        assert_eq!(st["installed"], false, "{st}");
        assert_eq!(st["enabled"], false);
        assert!(s.execute("ml.captions.enabled", &json!({"enabled":true})).is_err());
        assert!(s.execute("ml.captions.download", &json!({})).is_err(), "the licence must be acknowledged");
        assert_eq!(s.execute("ml.captions.remove", &json!({})).unwrap()["removed"], false);
        let dir = s.caption_model_dir().unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        for f in caption::download_files() {
            std::fs::File::create(dir.join(f.name)).unwrap().set_len(f.size_bytes).unwrap();
        }
        for (params, expected) in [(json!({}), false), (json!({"enabled":true}), true), (json!({}), true), (json!({"enabled":false}), false)] {
            let status = s.execute("ml.captions.enabled", &params).unwrap();
            assert_eq!(status["installed"], true);
            assert_eq!(status["enabled"], expected);
        }
        for (cancelled, original) in [(true, ""), (false, "changed during inference")] {
            let cancel = Arc::new(AtomicBool::new(cancelled));
            let row = s.activity.start(ROW_KIND, ROW_LABEL, Cancel::Flag(cancel.clone()));
            s.ml.captions.run = Some(Run {
                serial: 2,
                originals: HashMap::from([(id, original.to_owned())]),
                waiting: HashSet::from([id]),
                total: 1,
                apply: true,
                write_files: false,
                detail: Detail::default(),
                skipped: 0,
                found: vec![],
                failed: vec![],
                device: None,
                row,
                cancel,
            });
            s.caption_finished(1, id, Outcome::Cancelled);
            assert!(s.ml.captions.busy());
            s.caption_finished(2, id, Outcome::Done(Box::new(CaptionOutput { id, text: "Generated".into(), device: "CPU".into() })));
            assert!(!s.ml.captions.busy());
            assert_eq!(s.catalog.photo(id).unwrap().meta.caption, "");
        }
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A run that writes sidecars says, in a typed list, which photos' sidecar it left as it was because another app changed
    /// it and the library has not read it (`leftAsIs`, the photos' ids), beside the `fileErrors` text, and writes the others
    /// (as `photo.aiKeywords` does).
    #[test]
    fn a_run_names_the_photos_whose_sidecar_it_left_as_another_app_saved_it() {
        let d = std::env::temp_dir().join(format!("lc-aicap-leftasis-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let photos = d.join("photos");
        std::fs::create_dir_all(&photos).unwrap();
        crate::tests_xmp::write_png(&photos.join("a.png"), 3);
        crate::tests_xmp::write_png(&photos.join("b.png"), 9);
        let mut s = Session::new().with_fs();
        s.open_library(d.join("lib"), false).unwrap();
        s.execute("library.xmpPreferences", &json!({"autoWrite": false})).unwrap();
        s.execute("library.import", &json!({"paths": [photos.to_string_lossy()]})).unwrap();
        let id_of = |s: &Session, name: &str| s.catalog.photos().find(|p| p.file_name == name).unwrap().id;
        let (a, b) = (id_of(&s, "a.png"), id_of(&s, "b.png"));
        // both photos have a sidecar the library is in step with; another app then saves the first one's
        s.execute("photo.saveMetadataToFile", &json!({"ids": [a.0, b.0]})).unwrap();
        let theirs_path = photos.join("a.xmp");
        let theirs = std::fs::read_to_string(&theirs_path).unwrap() + "\n<!-- another app's edit -->\n";
        std::fs::write(&theirs_path, &theirs).unwrap();

        // the run's captions are in (the model's part is not what is under test here)
        let cancel = Arc::new(AtomicBool::new(false));
        let row = s.activity.start(ROW_KIND, ROW_LABEL, Cancel::Flag(cancel.clone()));
        s.ml.captions.run = Some(Run {
            serial: 1,
            originals: HashMap::from([(a, String::new()), (b, String::new())]),
            waiting: HashSet::from([a, b]),
            total: 2,
            apply: true,
            write_files: true,
            detail: Detail::default(),
            skipped: 0,
            found: vec![],
            failed: vec![],
            device: None,
            row,
            cancel,
        });
        for id in [a, b] {
            s.caption_finished(1, id, Outcome::Done(Box::new(CaptionOutput { id, text: "A caption".into(), device: "CPU".into() })));
        }
        let r = s.ml.captions.last.clone().unwrap();
        assert_eq!(r["captionedCount"], 2, "{r}");
        assert_eq!(r["leftAsIs"], json!([a.0]), "{r}");
        assert_eq!(r["written"].as_array().map(Vec::len), Some(1), "{r}");
        assert_eq!(r["fileErrors"].as_array().map(Vec::len), Some(1), "{r}");
        assert_eq!(std::fs::read_to_string(&theirs_path).unwrap(), theirs, "left as the other app saved it");
        assert!(std::fs::read_to_string(photos.join("b.xmp")).unwrap().contains("A caption"), "the other photo's caption was written");
        let _ = std::fs::remove_dir_all(&d);
    }
}
