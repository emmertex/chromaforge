//! AI aesthetic score (issue #488) in the session: every photo indexed for semantic search gets a score 1..10 from
//! its CLIP embedding (`lcc_ml::aesthetic`), kept as `Analysis.ai_aesthetic` so the grid sorts by it (Sort ▸ AI
//! Aesthetic) and smart albums filter on it (AI Aesthetic Score).
//!
//! - The head: the one fitted to the user's ratings (`<models>/aesthetic-<model id>.json`, `ml.aesthetic.fit`) when
//!   there is one for the active model, else the zero-shot prompts head, made once per model by encoding
//!   `aesthetic::PROMPTS` with the text tower (a background job, `aesthetic:prompts`).
//! - Scoring is a dot product on an embedding the index already holds, so it rides along with indexing: `ml.pump`
//!   scores photos as their embeddings arrive, and every indexed photo again when the head changes, a bounded slice
//!   per pump ([`TICK_PHOTOS`]). Scores are derived data the app keeps up by itself: written without an undo step.
//! - `ml.aesthetic.score` scores photos now (indexing the ones that aren't, within a budget); `ml.aesthetic.fit`
//!   fits the head to the library's star ratings and rejects on the AI queue, with its own activity row ("Fitting
//!   the aesthetic score", its ✕ stops it); `ml.aesthetic.clear` goes back to the prompts head; `ml.aesthetic.status`
//!   says which head is used and how the fit went. See `docs/ml-backend.md`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use lcc_catalog::{Op, PhotoId};
use lcc_ml::aesthetic::{self, Example, Head, Origin};
use lcc_ml::{Ctx, Encoder, Job, JobError, Outcome, Priority};
use serde_json::{Value, json};

use crate::activity::{Cancel, TaskGuard};
use crate::cmd::bad;
use crate::ml::Output;
use crate::{AiModel, EngineError, Session};

/// The job keys.
pub(crate) const PROMPTS_KEY: &str = "aesthetic:prompts";
pub(crate) const FIT_KEY: &str = "aesthetic:fit";
/// The fit's activity row.
pub(crate) const ROW_KIND: &str = "mlAesthetic";
const FIT_ROW_LABEL: &str = lcc_brand::msgid("Fitting the aesthetic score");
/// Photos scored per `ml.pump` at most (a dot product each, plus the op).
const TICK_PHOTOS: usize = 20_000;
/// How long the commands wait by default, and at most.
const WAIT_MS: u64 = 120_000;
const WAIT_MAX_MS: u64 = 6 * 3_600_000;
/// Scores closer than this to the stored one aren't rewritten.
const SAME_SCORE: f32 = 0.005;

struct PromptsOutput {
    tag: String,
    head: Result<Head, String>,
}

struct FitOutput(Head);

struct FitRun {
    path: PathBuf,
    photos: usize,
    not_indexed: usize,
    row: TaskGuard,
    cancel: Arc<AtomicBool>,
}

#[derive(Default)]
pub(crate) struct State {
    /// The model tag the heads below belong to.
    tag: Option<String>,
    /// The zero-shot head, once made.
    prompts: Option<Arc<Head>>,
    /// The fitted head and its file, when there is one for `tag`.
    fitted: Option<(Arc<Head>, PathBuf)>,
    /// Whether the fitted file was looked for since `tag` changed (or the file was written / removed).
    fitted_checked: bool,
    /// The prompts job is on the queue.
    prompts_queued: bool,
    /// Why the prompts head could not be made (not retried until a command asks).
    prompts_error: Option<String>,
    /// Photos to score on the next pumps (new embeddings, or everything after the head changed).
    backlog: Vec<PhotoId>,
    /// The head changed: every indexed photo is rescored.
    rescore_all: bool,
    fit: Option<FitRun>,
    last_fit: Option<Value>,
    /// A finished background fit not yet reported by `ml.pump`.
    pub(crate) fit_done_unseen: Option<Value>,
}

impl State {
    /// The head scores come from: the fitted one, else the prompts one.
    fn active(&self) -> Option<Arc<Head>> {
        self.fitted.as_ref().map(|(h, _)| Arc::clone(h)).or_else(|| self.prompts.clone())
    }

    pub(crate) fn busy(&self) -> bool {
        self.fit.is_some()
    }

    /// A photo's embedding was stored: it is scored on the next pump.
    pub(crate) fn embedded(&mut self, id: PhotoId) {
        self.backlog.push(id);
    }
}

/// The head fitted for an embedding model, beside the models (`<models>/aesthetic-<model id>.json`).
fn fitted_head_path(models_dir: &Path, model_id: &str) -> PathBuf {
    models_dir.join(format!("aesthetic-{model_id}.json"))
}

fn read_head(path: &Path) -> Result<Head, String> {
    let bytes = lcc_readcap::read(path, aesthetic::MAX_HEAD_BYTES).map_err(|e| format!("{}: {e}", path.display()))?;
    Head::from_json(&bytes)
}

fn round2(v: f32) -> f64 {
    (f64::from(v) * 100.0).round() / 100.0
}

fn head_json(h: &Head, path: Option<&Path>) -> Value {
    json!({
        "available": true,
        "origin": h.origin.as_str(),
        "embedder": h.embedder,
        "source": h.source,
        "report": h.report,
        "path": path.map(|p| p.display().to_string()),
    })
}

impl Session {
    /// Loads the active CLIP encoder, flagging a missing download as [`AiModel::Clip`] when a models folder exists.
    fn aesthetic_encoder(&mut self, cmd: &'static str, fresh: bool) -> crate::Result<Arc<dyn Encoder>> {
        self.ensure_ml_encoder(fresh).map_err(|why| {
            if self.ml_models_dir.is_some() && self.selected_ml_model().is_none() {
                EngineError::ModelMissing { model: AiModel::Clip, msg: bad(cmd, why).to_string() }
            } else {
                bad(cmd, why)
            }
        })
    }

    /// Brings the heads up to `enc`'s model: forgets them when the model changed, reads the fitted file once, and
    /// queues the prompts job when the zero-shot head is missing. The active head, when there is one now.
    fn aesthetic_head(&mut self, enc: &Arc<dyn Encoder>) -> Option<Arc<Head>> {
        let tag = enc.manifest().tag();
        let st = &mut self.ml.aesthetic;
        if st.tag.as_deref() != Some(tag.as_str()) {
            let (fit, last_fit) = (st.fit.take(), st.last_fit.take());
            *st = State { tag: Some(tag.clone()), last_fit, fit, ..State::default() };
        }
        if !self.ml.aesthetic.fitted_checked {
            self.ml.aesthetic.fitted_checked = true;
            let had = self.ml.aesthetic.fitted.take().is_some();
            if let Some(dir) = &self.ml_models_dir {
                let path = fitted_head_path(dir, &enc.manifest().id);
                if path.is_file() {
                    match read_head(&path) {
                        Ok(h) if h.embedder == tag => self.ml.aesthetic.fitted = Some((Arc::new(h), path)),
                        Ok(h) => log::warn!("ml: {} was fitted for {}, not {tag}; it is not used", path.display(), h.embedder),
                        Err(e) => log::warn!("ml: {} is not used: {e}", path.display()),
                    }
                }
            }
            if had || self.ml.aesthetic.fitted.is_some() {
                self.ml.aesthetic.rescore_all = true;
            }
        }
        if self.ml.aesthetic.prompts.is_none() && !self.ml.aesthetic.prompts_queued && self.ml.aesthetic.prompts_error.is_none() {
            let penc = Arc::clone(enc);
            let ptag = tag.clone();
            let job = Job::new(PROMPTS_KEY, move |ctx: &Ctx| -> Result<Output, JobError> {
                let mut good = Vec::with_capacity(aesthetic::PROMPTS.len());
                let mut bad = Vec::with_capacity(aesthetic::PROMPTS.len());
                for (g, b) in aesthetic::PROMPTS {
                    good.push(penc.encode_text(g, ctx)?);
                    bad.push(penc.encode_text(b, ctx)?);
                }
                let head = Head::from_prompts(&ptag, &good, &bad);
                Ok(Box::new(PromptsOutput { tag: ptag.clone(), head }))
            })
            .priority(Priority::Interactive);
            match self.ml_submit(job) {
                Ok(()) => self.ml.aesthetic.prompts_queued = true,
                Err(e) => self.ml.aesthetic.prompts_error = Some(e.to_string()),
            }
        }
        self.ml.aesthetic.active()
    }

    /// The prompts job finished (from `drain_ml_results`).
    pub(crate) fn aesthetic_prompts_finished(&mut self, outcome: Outcome<Output>) {
        let st = &mut self.ml.aesthetic;
        st.prompts_queued = false;
        match outcome {
            Outcome::Done(any) => match any.downcast::<PromptsOutput>() {
                Ok(out) if st.tag.as_deref() == Some(out.tag.as_str()) => match out.head {
                    Ok(h) => {
                        st.prompts = Some(Arc::new(h));
                        st.prompts_error = None;
                        if st.fitted.is_none() {
                            st.rescore_all = true;
                        }
                    }
                    Err(why) => st.prompts_error = Some(why),
                },
                Ok(_) => {} // made for a model no longer active
                Err(_) => st.prompts_error = Some("an answer of the wrong kind".into()),
            },
            Outcome::Failed(why) => st.prompts_error = Some(why),
            Outcome::Cancelled => {}
        }
    }

    /// Scores up to `limit` photos of the backlog (all indexed photos first when the head changed) and writes the
    /// changed scores in one batch without an undo step. Returns how many scores changed.
    fn aesthetic_score_backlog(&mut self, head: &Head, limit: usize) -> usize {
        if std::mem::take(&mut self.ml.aesthetic.rescore_all) {
            let mut all: Vec<PhotoId> = self.catalog.photos().filter(|p| p.in_library()).map(|p| p.id).collect();
            all.reverse(); // popped from the end: oldest ids first
            self.ml.aesthetic.backlog = all;
        }
        let take = self.ml.aesthetic.backlog.len().min(limit);
        let at = self.ml.aesthetic.backlog.len() - take;
        let ids: Vec<PhotoId> = self.ml.aesthetic.backlog.split_off(at);
        self.aesthetic_write(head, &ids).0
    }

    /// Scores `ids` that have an embedding; writes the ones that changed. `(changed, scored [(id, score)])`.
    fn aesthetic_write(&mut self, head: &Head, ids: &[PhotoId]) -> (usize, Vec<(PhotoId, f32)>) {
        let Some(store) = &self.ml.store else { return (0, Vec::new()) };
        if store.tag() != head.embedder {
            return (0, Vec::new());
        }
        let mut ops = Vec::new();
        let mut scored = Vec::new();
        let mut seen = HashSet::new();
        for &id in ids {
            if !seen.insert(id) {
                continue;
            }
            let Some(photo) = self.catalog.photo(id).filter(|p| p.in_library()) else { continue };
            let Some(score) = store.get(id.0, super::photo_fingerprint(photo)).and_then(|e| head.score(e)) else { continue };
            scored.push((id, score));
            let mut analysis = photo.analysis.unwrap_or_default();
            if analysis.ai_aesthetic.is_some_and(|old| (old - score).abs() < SAME_SCORE) {
                continue;
            }
            analysis.ai_aesthetic = Some(score);
            ops.push(Op::SetAnalysis { id, analysis: Some(analysis) });
        }
        let changed = ops.len();
        if changed > 0
            && let Err(e) = self.apply_unrecorded(Op::Batch { ops })
        {
            log::warn!("ml: AI aesthetic scores could not be saved: {e}");
            return (0, scored);
        }
        (changed, scored)
    }

    /// `ml.pump`'s turn: keep the scores up with the index. Returns how many scores changed.
    pub(crate) fn aesthetic_pump(&mut self, enc: &Arc<dyn Encoder>) -> usize {
        self.aesthetic_check_cancel();
        match self.aesthetic_head(enc) {
            Some(head) => self.aesthetic_score_backlog(&head, TICK_PHOTOS),
            None => 0,
        }
    }

    /// Waits (draining the queue) until `done` or the budget runs out.
    fn aesthetic_wait(&mut self, budget: Duration, done: impl Fn(&Session) -> bool) {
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

    /// The active head, made or read now (waiting up to `budget` for the prompts job).
    fn aesthetic_head_now(&mut self, cmd: &'static str, enc: &Arc<dyn Encoder>, budget: Duration) -> crate::Result<Arc<Head>> {
        // a command asks again for a prompts head that failed before
        self.ml.aesthetic.prompts_error = None;
        if let Some(h) = self.aesthetic_head(enc) {
            return Ok(h);
        }
        self.aesthetic_wait(budget, |s| !s.ml.aesthetic.prompts_queued);
        if let Some(h) = self.ml.aesthetic.active() {
            return Ok(h);
        }
        Err(bad(
            cmd,
            match &self.ml.aesthetic.prompts_error {
                Some(why) => format!("the aesthetic score could not be set up: {why}"),
                None => "the aesthetic score is still being set up; try again in a moment".to_string(),
            },
        ))
    }

    /// `ml.aesthetic.score {ids?, wait?: true, budgetMs?: 120000}`.
    pub(crate) fn ml_aesthetic_score(&mut self, p: &Value) -> crate::Result<Value> {
        const C: &str = "ml.aesthetic.score";
        let ids: Vec<PhotoId> = match p.get("ids") {
            None | Some(Value::Null) => self.catalog.photos().filter(|ph| ph.in_library()).map(|ph| ph.id).collect(),
            Some(_) => self.targets(p).map_err(|e| bad(C, e.to_string()))?,
        };
        let wait = p.get("wait").and_then(Value::as_bool).unwrap_or(true);
        let budget = Duration::from_millis(p.get("budgetMs").and_then(Value::as_u64).unwrap_or(WAIT_MS).clamp(1, WAIT_MAX_MS));
        let started = web_time::Instant::now();
        let enc = self.aesthetic_encoder(C, true)?;
        self.ml.paused_by_user = false;
        let priority = if wait { Priority::Interactive } else { Priority::Background };
        let queued = self.queue_ml_photos(&enc, Some(&ids), priority);
        if !wait {
            self.ml.aesthetic.prompts_error = None;
            self.aesthetic_head(&enc);
            self.ml.aesthetic.backlog.extend(ids.iter().copied());
            return Ok(json!({"done": false, "queued": queued, "photos": ids.len()}));
        }
        let head = self.aesthetic_head_now(C, &enc, budget)?;
        let left = budget.saturating_sub(started.elapsed());
        let want: HashSet<PhotoId> = ids.iter().copied().collect();
        self.aesthetic_wait(left, |s| s.ml.in_flight.is_disjoint(&want));
        self.ml.save_store_now();
        let (changed, scored) = self.aesthetic_write(&head, &ids);
        let scored_ids: HashSet<PhotoId> = scored.iter().map(|(id, _)| *id).collect();
        let not_indexed = ids.iter().filter(|id| !scored_ids.contains(id)).count();
        let mut out = json!({
            "done": true,
            "photos": ids.len(),
            "scored": scored.len(),
            "changed": changed,
            "notIndexed": not_indexed,
            "head": head_json(&head, self.ml.aesthetic.fitted.as_ref().map(|(_, p)| p.as_path())),
        });
        // (each photo's score when the photos were named)
        if p.get("ids").is_some_and(|v| !v.is_null())
            && let Some(o) = out.as_object_mut()
        {
            o.insert("scores".into(), scored.iter().map(|(id, s)| json!({"id": id.0, "score": round2(*s)})).collect());
        }
        Ok(out)
    }

    /// `ml.aesthetic.fit {wait?: true, budgetMs?: 120000}`: fits the head to the library's ratings on the AI queue.
    pub(crate) fn ml_aesthetic_fit(&mut self, p: &Value) -> crate::Result<Value> {
        const C: &str = "ml.aesthetic.fit";
        let wait = p.get("wait").and_then(Value::as_bool).unwrap_or(true);
        let budget = Duration::from_millis(p.get("budgetMs").and_then(Value::as_u64).unwrap_or(WAIT_MS).clamp(1, WAIT_MAX_MS));
        if self.ml.aesthetic.busy() {
            return Err(bad(C, "the aesthetic score is already being fitted; wait for it, or stop it in the activity stack"));
        }
        let enc = self.aesthetic_encoder(C, true)?;
        let dir = self.ml_models_dir.clone().ok_or_else(|| bad(C, "no AI models folder is configured"))?;
        // the fit starts from (and is pulled towards) the prompts head
        self.ml.aesthetic.prompts_error = None;
        self.aesthetic_head(&enc);
        if self.ml.aesthetic.prompts.is_none() {
            self.aesthetic_wait(budget, |s| !s.ml.aesthetic.prompts_queued);
        }
        let prior = self.ml.aesthetic.prompts.clone().ok_or_else(|| {
            bad(
                C,
                self.ml.aesthetic.prompts_error.clone().unwrap_or_else(|| "the aesthetic score is still being set up; try again in a moment".into()),
            )
        })?;
        let Some(store) = &self.ml.store else { return Err(bad(C, "the photos are not indexed yet")) };
        let mut examples = Vec::new();
        let mut not_indexed = 0usize;
        for photo in self.catalog.photos().filter(|ph| ph.in_library()) {
            let Some(target) = aesthetic::rating_target(photo.rating, photo.flag == lcc_catalog::Flag::Reject) else { continue };
            match store.get(photo.id.0, super::photo_fingerprint(photo)) {
                Some(e) => examples.push(Example { group: photo.id.0, embedding: e.to_vec(), target }),
                None => not_indexed += 1,
            }
        }
        if examples.len() < aesthetic::MIN_FIT_PHOTOS {
            return Err(bad(
                C,
                format!(
                    "{} rated photos are indexed ({not_indexed} more are waiting to be indexed); fitting the aesthetic score needs at least {}: rate more photos (stars, or reject the bad ones)",
                    examples.len(),
                    aesthetic::MIN_FIT_PHOTOS
                ),
            ));
        }
        let photos = examples.len();
        let lib_dir = self.library.as_ref().map(|l| l.dir.display().to_string()).unwrap_or_default();
        let source = format!("{photos} rated photos in {lib_dir}");
        let row = self.activity.start(ROW_KIND, FIT_ROW_LABEL, Cancel::Yes);
        let cancel = row.cancel_flag().unwrap_or_default();
        let job = Job::new(FIT_KEY, move |ctx: &Ctx| -> Result<Output, JobError> {
            ctx.check()?;
            let head = aesthetic::fit(&examples, &prior, &source, &|| ctx.cancelled()).map_err(JobError::Failed)?;
            Ok(Box::new(FitOutput(head)))
        })
        .priority(if wait { Priority::Interactive } else { Priority::Background });
        self.ml_submit(job).map_err(|e| bad(C, e.to_string()))?;
        self.ml.aesthetic.last_fit = None;
        self.ml.aesthetic.fit_done_unseen = None;
        let path = fitted_head_path(&dir, &enc.manifest().id);
        self.ml.aesthetic.fit = Some(FitRun { path, photos, not_indexed, row, cancel });
        if !wait {
            return Ok(json!({"done": false, "photos": photos, "notIndexed": not_indexed}));
        }
        self.aesthetic_wait(budget, |s| s.ml.aesthetic.fit.is_none());
        if self.ml.aesthetic.fit.is_some() {
            if let Some(q) = self.ml.queue.as_ref() {
                q.cancel(FIT_KEY);
            }
            self.ml.aesthetic.fit = None;
            return Err(bad(C, "fitting the aesthetic score timed out"));
        }
        self.ml.aesthetic.fit_done_unseen = None;
        let out = self.ml.aesthetic.last_fit.clone().unwrap_or(Value::Null);
        if out.get("ok").and_then(Value::as_bool) == Some(false) {
            return Err(bad(C, out.get("error").and_then(Value::as_str).unwrap_or("the fit failed").to_string()));
        }
        Ok(out)
    }

    /// The fit job finished (from `drain_ml_results`): save the head and rescore everything with it.
    pub(crate) fn aesthetic_fit_finished(&mut self, outcome: Outcome<Output>) {
        let Some(run) = self.ml.aesthetic.fit.take() else { return };
        let summary = match outcome {
            Outcome::Done(any) => match any.downcast::<FitOutput>() {
                Ok(out) => {
                    let head = out.0;
                    let saved = head.to_json().and_then(|bytes| {
                        if let Some(parent) = run.path.parent() {
                            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
                        }
                        crate::denoise::write_atomic(&run.path, &bytes)
                    });
                    match saved {
                        Ok(()) => {
                            let v = json!({
                                "done": true,
                                "ok": true,
                                "path": run.path.display().to_string(),
                                "embedder": head.embedder,
                                "photos": run.photos,
                                "notIndexed": run.not_indexed,
                                "report": head.report,
                            });
                            self.ml.aesthetic.fitted = Some((Arc::new(head), run.path.clone()));
                            self.ml.aesthetic.fitted_checked = true;
                            self.ml.aesthetic.rescore_all = true;
                            v
                        }
                        Err(why) => json!({"done": true, "ok": false, "error": why}),
                    }
                }
                Err(_) => json!({"done": true, "ok": false, "error": "an answer of the wrong kind"}),
            },
            Outcome::Cancelled => json!({"done": true, "cancelled": true}),
            Outcome::Failed(why) => json!({"done": true, "ok": false, "error": why}),
        };
        drop(run.row);
        self.ml.aesthetic.last_fit = Some(summary.clone());
        self.ml.aesthetic.fit_done_unseen = Some(summary);
    }

    /// A fit whose ✕ was clicked stops here.
    pub(crate) fn aesthetic_check_cancel(&mut self) {
        if self.ml.aesthetic.fit.as_ref().is_some_and(|f| f.cancel.load(Ordering::Relaxed)) {
            if let Some(q) = self.ml.queue.as_ref() {
                q.cancel(FIT_KEY);
            }
            self.ml.aesthetic.fit = None;
            let v = json!({"done": true, "cancelled": true});
            self.ml.aesthetic.last_fit = Some(v.clone());
            self.ml.aesthetic.fit_done_unseen = Some(v);
        }
    }

    /// `ml.aesthetic.clear`: delete the fitted head; scores go back to the prompts head.
    pub(crate) fn ml_aesthetic_clear(&mut self, _p: &Value) -> crate::Result<Value> {
        const C: &str = "ml.aesthetic.clear";
        let dir = self.ml_models_dir.clone().ok_or_else(|| bad(C, "no AI models folder is configured"))?;
        let model_id = self.selected_ml_model().ok_or_else(|| bad(C, "no AI embedding model is installed"))?;
        let path = fitted_head_path(&dir, &model_id);
        let removed = match std::fs::remove_file(&path) {
            Ok(()) => true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => return Err(bad(C, format!("{}: {e}", path.display()))),
        };
        if self.ml.aesthetic.fitted.take().is_some() {
            self.ml.aesthetic.rescore_all = true;
        }
        self.ml.aesthetic.fitted_checked = true;
        Ok(json!({"removed": removed, "path": removed.then(|| path.display().to_string())}))
    }

    /// `ml.aesthetic.status`.
    pub(crate) fn ml_aesthetic_status(&mut self, _p: &Value) -> crate::Result<Value> {
        let model_installed = self.selected_ml_model().is_some();
        let head = match self.ensure_ml_encoder(false) {
            Ok(enc) => match self.aesthetic_head(&enc) {
                Some(h) => {
                    let path = self.ml.aesthetic.fitted.as_ref().filter(|_| h.origin == Origin::Fitted).map(|(_, p)| p.clone());
                    head_json(&h, path.as_deref())
                }
                None => json!({
                    "available": false,
                    "reason": self.ml.aesthetic.prompts_error.clone().unwrap_or_else(|| "being set up".into()),
                }),
            },
            Err(why) => json!({"available": false, "reason": why}),
        };
        let (mut scored, mut rated) = (0usize, 0usize);
        for ph in self.catalog.photos().filter(|ph| ph.in_library()) {
            scored += usize::from(ph.analysis.and_then(|a| a.ai_aesthetic).is_some());
            rated += usize::from(aesthetic::rating_target(ph.rating, ph.flag == lcc_catalog::Flag::Reject).is_some());
        }
        Ok(json!({
            "modelInstalled": model_installed,
            "head": head,
            "scoredPhotos": scored,
            "ratedPhotos": rated,
            "minRatedPhotos": aesthetic::MIN_FIT_PHOTOS,
            "backlog": self.ml.aesthetic.backlog.len(),
            "fitting": self.ml.aesthetic.busy(),
            "lastFit": self.ml.aesthetic.last_fit,
        }))
    }
}

#[cfg(test)]
#[path = "tests_ml_aesthetic.rs"]
mod tests;

#[cfg(test)]
mod tests_hostile_reads {
    use super::*;

    #[test]
    fn a_fitted_head_file_is_refused_past_its_cap_and_a_fifo_is_not_opened() {
        let dir = lcc_testkit::TempDir::new("lc-mlaes-head");
        let file = dir.join("aesthetic-x.json");
        std::fs::write(&file, vec![b' '; usize::try_from(aesthetic::MAX_HEAD_BYTES).unwrap() + 1]).unwrap();
        assert!(read_head(&file).is_err(), "one over the cap");
        std::fs::remove_file(&file).unwrap();
        if !lcc_testkit::make_fifo(&file) {
            lcc_testkit::skip!(System, "mkfifo is not available");
            return;
        }
        assert!(lcc_testkit::within(10, move || read_head(&file).map(|_| ())).expect("a FIFO must not be opened").is_err());
    }
}
