//! AI keywords (issue #1945) in the session: `photo.aiKeywords` gives the selected photos keywords chosen on this
//! machine by the active CLIP model, and `ml.keywords.settings` keeps the user's own words, banned words and
//! thresholds.
//!
//! A run has two parts, both on the shared AI queue (`lcc_ml::Queue`, never the UI thread):
//!
//! 1. the vocabulary's words are embedded by CLIP's text tower (`aikw:words`), once per model and word list: the
//!    vectors are kept for the session;
//! 2. each photo's image embedding is taken from the semantic search index (`ml-embeddings-<id>.bin`); photos not
//!    indexed yet are indexed first, ahead of the background work.
//!
//! Then `lcc_ml::tags::pick` chooses each photo's words, and they are added to its keywords in one undoable "AI
//! Keywords" step. Photos that already have keywords are skipped unless asked (`skipTagged: false`), so a second run
//! over a folder only does the new photos. The keywords reach the files' XMP sidecars when `writeFiles` is set or
//! XMP auto-write is on (a sidecar another app changed that the library hasn't read is left as it is, reported in
//! `fileErrors`, and its photo's id in `leftAsIs`, as every automatic write leaves it). The run has its own row in the activity stack ("Finding keywords · 3 of 20"); its ✕ stops it
//! and nothing is written. See `docs/ml-backend.md`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use lcc_catalog::{Op, PhotoId};
use lcc_ml::tags::{self, Options};
use lcc_ml::{Ctx, Encoder, Job, JobError, Outcome, Priority};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::activity::{Cancel, TaskGuard};
use crate::cmd::bad;
use crate::ml::Output;
use crate::sidecar::{ForeignChange, LEFT_AS_IS_REASON, SidecarSaveOutcome};
use crate::{AiModel, EngineError, Session};

/// The activity row's kind and label.
pub(crate) const ROW_KIND: &str = "mlKeywords";
const ROW_LABEL: &str = lcc_brand::msgid("Finding keywords");
/// The job that embeds the vocabulary.
pub(crate) const WORDS_KEY: &str = "aikw:words";
/// The settings file beside the models.
const SETTINGS_FILE: &str = "ai-keywords.json";
const MAX_SETTINGS_BYTES: u64 = 1024 * 1024;
const WAIT_MS: u64 = 120_000;
const WAIT_MAX_MS: u64 = 3_600_000;
/// The history step's name.
const STEP: &str = "AI Keywords";

/// What `ml.keywords.settings` keeps (`<models>/ai-keywords.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct KeywordSettings {
    /// Use the built-in word list.
    pub builtin: bool,
    /// The user's own words, tried as well.
    pub extra: Vec<String>,
    /// Words never given.
    pub banned: Vec<String>,
    pub max_keywords: usize,
    pub min_score: f32,
    pub min_z: f32,
    /// A keyword the AI keywords are put inside (`AI` makes `AI|dog`); empty: top level.
    pub parent: String,
}

impl Default for KeywordSettings {
    fn default() -> Self {
        KeywordSettings {
            builtin: true,
            extra: Vec::new(),
            banned: Vec::new(),
            max_keywords: tags::DEFAULT_MAX_KEYWORDS,
            min_score: tags::DEFAULT_MIN_SCORE,
            min_z: tags::DEFAULT_MIN_Z,
            parent: String::new(),
        }
    }
}

impl KeywordSettings {
    fn options(&self) -> Options {
        Options { max_keywords: self.max_keywords, min_score: self.min_score, min_z: self.min_z }
    }

    fn json(&self) -> Value {
        json!({
            "builtin": self.builtin,
            "builtinWords": tags::BUILTIN.len(),
            "extra": self.extra,
            "banned": self.banned,
            "maxKeywords": self.max_keywords,
            "minScore": self.min_score,
            "minZ": self.min_z,
            "parent": self.parent,
        })
    }
}

fn settings_path(models_dir: &Path) -> PathBuf {
    models_dir.join(SETTINGS_FILE)
}

/// The settings file, and why it was not used when it is there but could not be (`None`: used, or no file).
///
/// A file that is there and not used must never be replaced by a save of the defaults (it holds the user's words):
/// [`move_unreadable_aside`] keeps it first.
fn load_settings(models_dir: &Path) -> (KeywordSettings, Option<String>) {
    let path = settings_path(models_dir);
    let bytes = match lcc_readcap::read(&path, MAX_SETTINGS_BYTES) {
        Ok(b) => b,
        // (no file is no settings; one that is not a plain file, or too large, is not read, and says so)
        Err(lcc_readcap::ReadError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => return (KeywordSettings::default(), None),
        Err(e) => {
            log::warn!("ml: {} is not used: {e}", path.display());
            return (KeywordSettings::default(), Some(e.to_string()));
        }
    };
    match serde_json::from_slice::<KeywordSettings>(&bytes) {
        Ok(s) => (sanitized(s), None),
        Err(e) => {
            log::warn!("ml: {} is not used: {e}", path.display());
            (KeywordSettings::default(), Some(e.to_string()))
        }
    }
}

#[cfg(test)]
fn read_settings(models_dir: &Path) -> KeywordSettings {
    load_settings(models_dir).0
}

/// How many `ai-keywords.unreadable*.json` names are tried before giving up on a free one.
const ASIDE_TRIES: u32 = 1000;

/// Moves a settings file that could not be used out of the way (to `ai-keywords.unreadable.json`, or the first free
/// `ai-keywords.unreadable-N.json`) so that saving settings does not destroy it; returns where it went.
fn move_unreadable_aside(models_dir: &Path) -> std::io::Result<PathBuf> {
    let from = settings_path(models_dir);
    let stem = SETTINGS_FILE.strip_suffix(".json").unwrap_or(SETTINGS_FILE);
    for n in 0..ASIDE_TRIES {
        let name = if n == 0 { format!("{stem}.unreadable.json") } else { format!("{stem}.unreadable-{n}.json") };
        let to = models_dir.join(name);
        // (`symlink_metadata`: a dangling link or a FIFO there is a name taken too)
        if std::fs::symlink_metadata(&to).is_ok() {
            continue;
        }
        std::fs::rename(&from, &to)?;
        return Ok(to);
    }
    Err(std::io::Error::other(format!("{ASIDE_TRIES} unreadable settings files are already kept beside it")))
}

/// Settings read from a file someone may have edited: numbers back in range, words cleaned.
fn sanitized(mut s: KeywordSettings) -> KeywordSettings {
    let d = KeywordSettings::default();
    s.max_keywords = s.max_keywords.clamp(1, tags::MAX_KEYWORDS);
    if !(s.min_score.is_finite() && (-1.0..=1.0).contains(&s.min_score)) {
        s.min_score = d.min_score;
    }
    if !(s.min_z.is_finite() && (0.0..=10.0).contains(&s.min_z)) {
        s.min_z = d.min_z;
    }
    s.extra = clean_list(&s.extra);
    s.banned = clean_list(&s.banned);
    s.parent = clean_parent(&s.parent);
    s
}

fn clean_list(words: &[String]) -> Vec<String> {
    tags::vocabulary(false, words, &[])
}

fn clean_parent(p: &str) -> String {
    lcc_catalog::keywords::clean(p).chars().take(256).collect()
}

/// A list param: an array of strings, or one comma- or line-separated string.
fn word_list(p: &Value, key: &str, c: &'static str) -> crate::Result<Option<Vec<String>>> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(t)) => Ok(Some(t.split([',', '\n']).map(str::to_string).collect())),
        Some(Value::Array(a)) => {
            if a.len() > tags::MAX_VOCABULARY {
                return Err(bad(c, format!("`{key}` may hold at most {} words", tags::MAX_VOCABULARY)));
            }
            a.iter()
                .map(|v| v.as_str().map(str::to_string).ok_or_else(|| bad(c, format!("`{key}` must be a list of words"))))
                .collect::<crate::Result<Vec<_>>>()
                .map(Some)
        }
        Some(_) => Err(bad(c, format!("`{key}` must be a list of words"))),
    }
}

fn number(p: &Value, key: &str, lo: f64, hi: f64, c: &'static str) -> crate::Result<Option<f64>> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => match v.as_f64() {
            Some(x) if x.is_finite() && (lo..=hi).contains(&x) => Ok(Some(x)),
            _ => Err(bad(c, format!("`{key}` must be a number from {lo} to {hi}"))),
        },
    }
}

/// `settings` with the fields `p` names changed.
fn apply_settings(mut s: KeywordSettings, p: &Value, c: &'static str) -> crate::Result<KeywordSettings> {
    if let Some(b) = p.get("builtin") {
        s.builtin = b.as_bool().ok_or_else(|| bad(c, "`builtin` must be true or false"))?;
    }
    if let Some(w) = word_list(p, "extra", c)? {
        s.extra = clean_list(&w);
    }
    if let Some(w) = word_list(p, "banned", c)? {
        s.banned = clean_list(&w);
    }
    if let Some(n) = number(p, "maxKeywords", 1.0, tags::MAX_KEYWORDS as f64, c)? {
        s.max_keywords = n as usize;
    }
    if let Some(n) = number(p, "minScore", -1.0, 1.0, c)? {
        s.min_score = n as f32;
    }
    if let Some(n) = number(p, "minZ", 0.0, 10.0, c)? {
        s.min_z = n as f32;
    }
    if let Some(v) = p.get("parent") {
        s.parent = match v {
            Value::Null => String::new(),
            Value::String(t) => clean_parent(t),
            _ => return Err(bad(c, "`parent` must be a keyword or null")),
        };
    }
    Ok(s)
}

/// The vocabulary's vectors for one model.
struct Words {
    tag: String,
    key: u64,
    words: Vec<String>,
    vectors: Vec<Vec<f32>>,
}

/// What the words job gives back.
struct WordsOutput {
    tag: String,
    key: u64,
    words: Vec<String>,
    vectors: Vec<Vec<f32>>,
}

struct Run {
    targets: Vec<PhotoId>,
    tag: String,
    key: u64,
    settings: KeywordSettings,
    apply: bool,
    write_files: bool,
    skipped: usize,
    words_failed: Option<String>,
    /// Why the settings file was not used (the run used the defaults and this call's values), when it was there.
    settings_unreadable: Option<String>,
    row: TaskGuard,
    cancel: Arc<AtomicBool>,
}

#[derive(Default)]
pub(crate) struct State {
    words: Option<Words>,
    run: Option<Run>,
    last: Option<Value>,
    /// The answer of a run that finished in the background, until `ml.pump` reports it (once).
    pub(crate) done_unseen: Option<Value>,
}

impl State {
    pub(crate) fn busy(&self) -> bool {
        self.run.is_some()
    }
}

impl Session {
    fn keyword_settings(&self) -> (KeywordSettings, Option<String>) {
        self.ml_models_dir.as_deref().map(load_settings).unwrap_or_default()
    }

    /// `ml.keywords.settings {builtin?, extra?, banned?, maxKeywords?, minScore?, minZ?, parent?, reset?}`.
    pub(crate) fn ml_keywords_settings(&mut self, p: &Value) -> crate::Result<Value> {
        const C: &str = "ml.keywords.settings";
        let reset = p.get("reset").and_then(Value::as_bool).unwrap_or(false);
        let (loaded, unreadable) = self.keyword_settings();
        let current = if reset { KeywordSettings::default() } else { loaded };
        let next = apply_settings(current.clone(), p, C)?;
        let mut moved_aside = None;
        if reset || next != current {
            let dir = self.ml_models_dir.clone().ok_or_else(|| bad(C, "no AI models folder is configured"))?;
            std::fs::create_dir_all(&dir).map_err(|e| bad(C, format!("{}: {e}", dir.display())))?;
            // a file that could not be used holds the user's words: keep it, then save
            if unreadable.is_some() {
                let kept = move_unreadable_aside(&dir)
                    .map_err(|e| bad(C, format!("{}: could not keep the unreadable file: {e}", settings_path(&dir).display())))?;
                moved_aside = Some(kept.display().to_string());
            }
            let bytes = serde_json::to_vec_pretty(&next).map_err(|e| bad(C, e.to_string()))?;
            crate::denoise::write_atomic(&settings_path(&dir), &bytes).map_err(|e| bad(C, format!("{}: {e}", settings_path(&dir).display())))?;
        }
        let mut v = next.json();
        if let Some(o) = v.as_object_mut() {
            o.insert("words".into(), json!(tags::vocabulary(next.builtin, &next.extra, &next.banned).len()));
            o.insert("running".into(), json!(self.ml.tags.busy()));
            o.insert("last".into(), self.ml.tags.last.clone().unwrap_or(Value::Null));
            // (typed: the file was there and not used, so these are the defaults plus this call; where it was kept)
            if let Some(why) = &unreadable {
                o.insert("fileNotUsed".into(), json!(why));
            }
            if let Some(kept) = &moved_aside {
                o.insert("fileKeptAs".into(), json!(kept));
            }
        }
        Ok(v)
    }

    /// `photo.aiKeywords {ids?, skipTagged?: true, apply?: true, writeFiles?, maxKeywords?, minScore?, minZ?, wait?, budgetMs?}`.
    pub(crate) fn photo_ai_keywords(&mut self, p: &Value) -> crate::Result<Value> {
        const C: &str = "photo.aiKeywords";
        let targets = self.targets(p).map_err(|e| bad(C, e.to_string()))?;
        if targets.is_empty() {
            return Err(bad(C, "no photos are selected"));
        }
        if self.ml.tags.busy() {
            return Err(bad(C, "AI keywords are already being found; wait for them, or stop it in the activity stack"));
        }
        let (loaded, settings_unreadable) = self.keyword_settings();
        let settings = apply_settings(loaded, p, C)?;
        let skip_tagged = p.get("skipTagged").and_then(Value::as_bool).unwrap_or(true);
        let apply = p.get("apply").and_then(Value::as_bool).unwrap_or(true);
        let write_files = p.get("writeFiles").and_then(Value::as_bool).unwrap_or(false);
        let wait = p.get("wait").and_then(Value::as_bool).unwrap_or(false);
        let budget = p.get("budgetMs").and_then(Value::as_u64).unwrap_or(WAIT_MS).clamp(1, WAIT_MAX_MS);

        let words = tags::vocabulary(settings.builtin, &settings.extra, &settings.banned);
        if words.len() < 3 {
            return Err(bad(C, "the word list has fewer than 3 words: turn the built-in words on or add your own (`ml.keywords.settings`)"));
        }
        let enc = match self.ensure_ml_encoder(true) {
            Ok(enc) => enc,
            Err(why) if self.ml_models_dir.is_some() && self.selected_ml_model().is_none() => {
                return Err(EngineError::ModelMissing { model: AiModel::Clip, msg: bad(C, why).to_string() });
            }
            Err(why) => return Err(bad(C, why)),
        };
        let tag = enc.manifest().tag();
        let key = tags::vocabulary_key(&words);

        let mut chosen = Vec::new();
        let mut seen = HashSet::new();
        let mut skipped = 0usize;
        for id in targets {
            if !seen.insert(id) {
                continue;
            }
            match self.catalog.photo(id) {
                Some(ph) if ph.in_library() && !(skip_tagged && !ph.meta.keywords.is_empty()) => chosen.push(id),
                _ => skipped += 1,
            }
        }
        if chosen.is_empty() {
            let mut v = json!({"done": true, "checked": 0, "total": 0, "taggedCount": 0, "skipped": skipped, "photos": [], "failed": []});
            note_unreadable(&mut v, settings_unreadable.as_deref());
            self.tags_done(v.clone());
            return Ok(v);
        }

        let cancel = Arc::new(AtomicBool::new(false));
        let row = self.activity.start(ROW_KIND, ROW_LABEL, Cancel::Flag(Arc::clone(&cancel)));
        row.progress(0, chosen.len() as u64);
        // the words, unless this model has them for this list already
        let have_words = self.ml.tags.words.as_ref().is_some_and(|w| w.tag == tag && w.key == key);
        if !have_words {
            self.ml.tags.words = None;
            self.queue_keyword_words(&enc, words, key, &row)?;
        }
        // the photos, unless indexed already
        self.drain_ml_results();
        let _ = self.queue_ml_photos(&enc, Some(&chosen), Priority::Interactive);
        self.ml.tags.last = None;
        self.ml.tags.run =
            Some(Run { targets: chosen, tag, key, settings, apply, write_files, skipped, words_failed: None, settings_unreadable, row, cancel });
        self.tags_progress();
        if wait {
            let started = web_time::Instant::now();
            while self.ml.tags.run.is_some() && started.elapsed() < Duration::from_millis(budget) {
                self.drain_ml_results();
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        Ok(match (&self.ml.tags.run, &self.ml.tags.last) {
            (None, Some(last)) => last.clone(),
            (Some(run), _) => json!({"done": false, "queued": run.targets.len(), "skipped": run.skipped}),
            (None, None) => json!({"done": false, "queued": 0, "skipped": skipped}),
        })
    }

    fn queue_keyword_words(&mut self, enc: &Arc<dyn Encoder>, words: Vec<String>, key: u64, row: &TaskGuard) -> crate::Result<()> {
        let enc = Arc::clone(enc);
        let handle = row.handle();
        // The queue runs a job again on the CPU when the graphics card fails it (`JobError::Device`), so the list is
        // kept, not taken, and the vectors are made afresh.
        let job = Job::new(WORDS_KEY, move |ctx: &Ctx| -> Result<Output, JobError> {
            let mut vectors = Vec::with_capacity(words.len());
            for w in &words {
                ctx.check()?;
                if handle.is_cancelled() {
                    return Err(JobError::Cancelled);
                }
                let mut v = enc.encode_text(&tags::prompt(w), ctx)?;
                if !lcc_ml::l2_normalize(&mut v) {
                    v.clear();
                }
                vectors.push(v);
            }
            Ok(Box::new(WordsOutput { tag: enc.manifest().tag(), key, words: words.clone(), vectors }))
        })
        .name("Word list")
        .priority(Priority::Interactive);
        self.ml_submit(job).map_err(|e| bad("photo.aiKeywords", format!("could not start: {e}")))
    }

    /// The finished words job (`crate::ml`'s drain hands it here).
    pub(crate) fn tags_words_finished(&mut self, outcome: Outcome<Output>) {
        match outcome {
            Outcome::Done(any) => match any.downcast::<WordsOutput>() {
                Ok(out) => {
                    let out = *out;
                    self.ml.tags.words = Some(Words { tag: out.tag, key: out.key, words: out.words, vectors: out.vectors });
                }
                Err(_) => self.tags_words_failed("an answer of the wrong kind".into()),
            },
            Outcome::Failed(why) => self.tags_words_failed(why),
            Outcome::Cancelled => self.tags_words_failed("cancelled".into()),
        }
    }

    fn tags_words_failed(&mut self, why: String) {
        if let Some(run) = self.ml.tags.run.as_mut() {
            run.words_failed = Some(why);
        }
    }

    /// Called on every drain: moves a run on (stopped by its ✕, waiting for its words or photos, or finished).
    pub(crate) fn tags_progress(&mut self) {
        let Some(run) = self.ml.tags.run.as_ref() else { return };
        if run.cancel.load(Ordering::Relaxed) {
            if let Some(q) = self.ml.queue.as_ref() {
                q.cancel(WORDS_KEY);
            }
            let total = run.targets.len();
            self.ml.tags.run = None;
            self.tags_done(json!({"done": true, "cancelled": true, "total": total, "taggedCount": 0}));
            return;
        }
        if let Some(why) = run.words_failed.clone() {
            let total = run.targets.len();
            self.ml.tags.run = None;
            self.tags_done(
                json!({"done": true, "ok": false, "total": total, "taggedCount": 0, "error": format!("the word list could not be read: {why}")}),
            );
            return;
        }
        let words_ready = self.ml.tags.words.as_ref().is_some_and(|w| w.tag == run.tag && w.key == run.key);
        let pending = run.targets.iter().filter(|id| self.ml.in_flight.contains(id)).count();
        let done = run.targets.len().saturating_sub(pending);
        run.row.progress(done as u64, run.targets.len() as u64);
        if !words_ready || pending > 0 {
            return;
        }
        self.finish_tags_run();
    }

    fn finish_tags_run(&mut self) {
        let Some(run) = self.ml.tags.run.take() else { return };
        let Some(words) = self.ml.tags.words.as_ref() else { return };
        let word_count = words.words.len();
        let opts = run.settings.options();
        let mut ops = Vec::new();
        let mut photos = Vec::new();
        let mut failed = Vec::new();
        let mut changed = Vec::new();
        for &id in &run.targets {
            let Some(ph) = self.catalog.photo(id) else {
                failed.push(json!({"id": id.0, "error": "the photo left the library"}));
                continue;
            };
            let fp = crate::ml::photo_fingerprint(ph);
            let Some(image) = self.ml.store.as_ref().and_then(|st| st.get(id.0, fp)) else {
                failed.push(json!({"id": id.0, "error": "the photo could not be read"}));
                continue;
            };
            let picks = tags::pick(image, &words.words, &words.vectors, &opts);
            let keywords: Vec<String> = picks
                .iter()
                .map(|p| if run.settings.parent.is_empty() { p.word.clone() } else { format!("{}|{}", run.settings.parent, p.word) })
                .collect();
            let mut meta = ph.meta.clone();
            let mut have: HashSet<String> = meta.keywords.iter().map(|k| k.to_lowercase()).collect();
            let mut added = Vec::new();
            for k in &keywords {
                let k = lcc_catalog::keywords::clean(k);
                if !k.is_empty() && have.insert(k.to_lowercase()) {
                    meta.keywords.push(k.clone());
                    added.push(k);
                }
            }
            photos.push(json!({
                "id": id.0,
                "keywords": picks.iter().map(|p| json!({"keyword": p.word, "score": p.score, "z": p.z})).collect::<Vec<_>>(),
                "added": added,
            }));
            if run.apply && !added.is_empty() {
                ops.push(Op::SetMeta { id, meta: Box::new(meta) });
                changed.push(id);
            }
        }
        let mut tagged = changed.len();
        let mut error = None;
        if !ops.is_empty()
            && let Err(e) = self.commit(STEP, Op::Batch { ops })
        {
            log::warn!("ml: the AI keywords could not be saved: {e}");
            error = Some(e.to_string());
            changed.clear();
            tagged = 0;
        }
        let mut written = Vec::new();
        let mut file_errors = Vec::new();
        // the photos whose sidecar another app changed that the library hasn't read, left as it is (also named in `fileErrors`)
        let mut left_as_is = Vec::new();
        if !changed.is_empty() && (run.write_files || self.xmp.auto_write) {
            // written here, once, rather than again by auto-write after the command
            self.skip_auto_write = true;
            // As every automatic write: a sidecar another app changed that the library hasn't read is left as it is (merging
            // over it would replace that app's rating, title, caption and keywords); the photo shows as a conflict for the
            // person to settle with Read or Save Metadata. The tagging itself is in the catalog.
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
        let mut v = json!({
            "done": true,
            "checked": photos.len(),
            "total": run.targets.len(),
            "taggedCount": tagged,
            "skipped": run.skipped,
            "words": word_count,
            "photos": photos,
            "failed": failed,
            "written": written,
            "fileErrors": file_errors,
            "leftAsIs": left_as_is,
        });
        if let (Some(e), Some(o)) = (error, v.as_object_mut()) {
            o.insert("ok".into(), json!(false));
            o.insert("error".into(), json!(e));
        }
        note_unreadable(&mut v, run.settings_unreadable.as_deref());
        drop(run.row);
        self.tags_done(v);
    }

    fn tags_done(&mut self, v: Value) {
        self.ml.tags.last = Some(v.clone());
        self.ml.tags.done_unseen = Some(v);
    }
}

/// Says in a reply that the settings file was there and was not used (`fileNotUsed`, the reason).
fn note_unreadable(v: &mut Value, why: Option<&str>) {
    if let (Some(why), Some(o)) = (why, v.as_object_mut()) {
        o.insert("fileNotUsed".into(), json!(why));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_from_params_are_checked_and_cleaned() {
        const C: &str = "test";
        let s = apply_settings(
            KeywordSettings::default(),
            &json!({"extra": "red kite, |  , harbour seal\nkite", "banned": ["person"], "maxKeywords": 3, "parent": " AI "}),
            C,
        )
        .unwrap();
        assert_eq!(s.extra, vec!["red kite", "harbour seal", "kite"]);
        assert_eq!(s.banned, vec!["person"]);
        assert_eq!(s.max_keywords, 3);
        assert_eq!(s.parent, "AI");
        for bad in [
            json!({"maxKeywords": 0}),
            json!({"maxKeywords": 1000}),
            json!({"minScore": 2}),
            json!({"minZ": -1}),
            json!({"extra": 5}),
            json!({"extra": [1]}),
            json!({"builtin": "yes"}),
            json!({"parent": 3}),
        ] {
            assert!(apply_settings(KeywordSettings::default(), &bad, C).is_err(), "{bad}");
        }
    }

    #[test]
    fn edited_settings_files_are_brought_back_in_range() {
        let s = sanitized(KeywordSettings {
            max_keywords: 0,
            min_score: f32::NAN,
            min_z: 99.0,
            extra: vec!["  a  b ".into(), "A B".into()],
            ..KeywordSettings::default()
        });
        assert_eq!(s.max_keywords, 1);
        assert_eq!(s.min_score, tags::DEFAULT_MIN_SCORE);
        assert_eq!(s.min_z, tags::DEFAULT_MIN_Z);
        assert_eq!(s.extra, vec!["a b"]);
        // junk on disk is ignored, not a crash
        let d = std::env::temp_dir().join(format!("lc-aikw-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(settings_path(&d), b"{not json").unwrap();
        assert_eq!(read_settings(&d), KeywordSettings::default());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Issue #079: a run that writes sidecars says, in a typed list, which photos' sidecar it left as it was because another
    /// app changed it and the library has not read it (`leftAsIs`, the photos' ids), beside the `fileErrors` text, and
    /// writes the others.
    #[test]
    fn a_run_names_the_photos_whose_sidecar_it_left_as_another_app_saved_it() {
        let d = std::env::temp_dir().join(format!("lc-aikw-leftasis-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (src, photos) = (d.join("synthetic-src"), d.join("photos"));
        std::fs::create_dir_all(&photos).unwrap();
        lcc_ml::Clip::write_synthetic_dir(&src, "test-clip").unwrap();
        crate::tests_xmp::write_png(&photos.join("a.png"), 3);
        crate::tests_xmp::write_png(&photos.join("b.png"), 9);
        let mut s = Session::new().with_fs();
        s.ml_models_dir = Some(d.join("ml-models"));
        s.open_library(d.join("lib"), false).unwrap();
        s.execute("library.xmpPreferences", &json!({"autoWrite": false})).unwrap();
        s.execute("library.import", &json!({"paths": [photos.to_string_lossy()]})).unwrap();
        let id_of = |s: &Session, name: &str| s.catalog.photos().find(|p| p.file_name == name).unwrap().id;
        let (a, b) = (id_of(&s, "a.png"), id_of(&s, "b.png"));
        s.execute("ml.models.install", &json!({"path": src.to_string_lossy(), "acknowledged": true})).unwrap();
        s.execute("ml.keywords.settings", &json!({"builtin": false, "extra": "golden sunset, deep blue ocean, green forest, purple flower", "minScore": -1, "minZ": 0, "maxKeywords": 1}))
            .unwrap();
        // both photos have a sidecar the library is in step with; another app then saves the first one's
        s.execute("photo.saveMetadataToFile", &json!({"ids": [a.0, b.0]})).unwrap();
        let theirs_path = photos.join("a.xmp");
        let theirs = std::fs::read_to_string(&theirs_path).unwrap() + "\n<!-- another app's edit -->\n";
        std::fs::write(&theirs_path, &theirs).unwrap();

        let r = s.execute("photo.aiKeywords", &json!({"ids": [a.0, b.0], "wait": true, "writeFiles": true})).unwrap();
        assert_eq!(r["taggedCount"], 2, "{r}");
        assert_eq!(r["leftAsIs"], json!([a.0]), "{r}");
        assert_eq!(r["written"].as_array().map(Vec::len), Some(1), "{r}");
        assert_eq!(std::fs::read_to_string(&theirs_path).unwrap(), theirs, "left as the other app saved it");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The queue runs a job again on the CPU when the graphics card fails it: the word list, taken by the first run,
    /// must still be there for the second (N03), so a failing card does not end the run.
    #[test]
    fn a_word_list_the_graphics_card_fails_is_finished_on_the_cpu() {
        let d = std::env::temp_dir().join(format!("lc-aikw-gpufails-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (src, photos, models) = (d.join("synthetic-src"), d.join("photos"), d.join("ml-models"));
        std::fs::create_dir_all(&photos).unwrap();
        lcc_ml::Clip::write_synthetic_dir(&src, "test-clip").unwrap();
        crate::tests_xmp::write_png(&photos.join("a.png"), 3);
        let mut s = Session::new().with_fs();
        s.ml_models_dir = Some(models.clone());
        s.open_library(d.join("lib"), false).unwrap();
        s.execute("library.import", &json!({"paths": [photos.to_string_lossy()]})).unwrap();
        s.execute("ml.models.install", &json!({"path": src.to_string_lossy(), "acknowledged": true})).unwrap();
        s.ml_queue_with(lcc_ml::Config::default(), Box::new(|| Ok("Test GPU".into())));
        let clip = lcc_ml::Clip::load_lazy(&models.join("test-clip")).unwrap();
        let tag = clip.manifest().tag();
        s.ml.encoder = Some((tag, Arc::new(crate::tests_ml::FailsOnGpu(Arc::new(clip)))));
        s.execute(
            "ml.keywords.settings",
            &json!({"builtin": false, "extra": "golden sunset, deep blue ocean, green forest, purple flower", "minScore": -1, "minZ": 0}),
        )
        .unwrap();
        let a = s.catalog.photos().find(|p| p.file_name == "a.png").unwrap().id;
        let r = s.execute("photo.aiKeywords", &json!({"ids": [a.0], "wait": true})).unwrap();
        assert_eq!(r["done"], true, "{r}");
        assert!(r.get("error").is_none(), "the word list was made on the CPU: {r}");
        assert_eq!(r["taggedCount"], 1, "{r}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_keyword_settings_file_that_is_a_fifo_or_too_large_is_not_used() {
        let dir = lcc_testkit::TempDir::new("lc-mltags-settings");
        let file = settings_path(&dir);
        std::fs::write(&file, vec![b' '; usize::try_from(MAX_SETTINGS_BYTES).unwrap() + 1]).unwrap();
        let big = serde_json::to_value(read_settings(&dir)).unwrap();
        assert_eq!(big, serde_json::to_value(KeywordSettings::default()).unwrap(), "past the cap");
        std::fs::remove_file(&file).unwrap();
        if !lcc_testkit::make_fifo(&file) {
            lcc_testkit::skip!(System, "mkfifo is not available");
            return;
        }
        let d = dir.to_path_buf();
        let got = lcc_testkit::within(10, move || serde_json::to_value(read_settings(&d)).unwrap()).expect("a FIFO must not be opened");
        assert_eq!(got, serde_json::to_value(KeywordSettings::default()).unwrap());
    }

    /// M8-IC32: a settings file that is there and cannot be used is neither silently replaced by the defaults nor
    /// overwritten by the next save: the reply says it was not used, and a save keeps it beside the new file.
    #[test]
    fn a_settings_file_that_cannot_be_used_is_reported_and_kept_when_settings_are_saved() {
        let dir = lcc_testkit::TempDir::new("lc-mltags-unreadable");
        let file = settings_path(&dir);
        let mine = br#"{"banned": ["person", "dog"], "extra": "red kite", "maxKeywords": 7,"#; // a syntax error: cut short
        std::fs::write(&file, mine).unwrap();
        let mut s = Session::new().with_fs();
        s.ml_models_dir = Some(dir.to_path_buf());

        // nothing changed: reported, file untouched
        let r = s.execute("ml.keywords.settings", &json!({})).unwrap();
        assert!(r["fileNotUsed"].is_string(), "{r}");
        assert!(r.get("fileKeptAs").is_none(), "{r}");
        assert_eq!(std::fs::read(&file).unwrap(), mine);

        // a change: the old file is kept under its own name, the new one holds the change
        let r = s.execute("ml.keywords.settings", &json!({"maxKeywords": 3})).unwrap();
        assert!(r["fileNotUsed"].is_string(), "{r}");
        let kept = std::path::PathBuf::from(r["fileKeptAs"].as_str().expect("where it was kept"));
        assert_eq!(std::fs::read(&kept).unwrap(), mine, "the user's words are kept");
        assert_eq!(read_settings(&dir).max_keywords, 3);
        // the file is good now, so the next call reports nothing
        let r = s.execute("ml.keywords.settings", &json!({"maxKeywords": 4})).unwrap();
        assert!(r.get("fileNotUsed").is_none() && r.get("fileKeptAs").is_none(), "{r}");

        // a second bad file does not replace the first one that was kept
        std::fs::write(&file, b"not json either").unwrap();
        let r = s.execute("ml.keywords.settings", &json!({"reset": true})).unwrap();
        let second = std::path::PathBuf::from(r["fileKeptAs"].as_str().unwrap());
        assert_ne!(second, kept);
        assert_eq!(std::fs::read(&kept).unwrap(), mine);
        assert_eq!(std::fs::read(&second).unwrap(), b"not json either");
    }

    /// A run that used the defaults because the settings file was unusable says so in its answer.
    #[test]
    fn a_run_says_when_the_settings_file_was_not_used() {
        let d = std::env::temp_dir().join(format!("lc-aikw-notused-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (src, photos, models) = (d.join("synthetic-src"), d.join("photos"), d.join("ml-models"));
        std::fs::create_dir_all(&photos).unwrap();
        lcc_ml::Clip::write_synthetic_dir(&src, "test-clip").unwrap();
        crate::tests_xmp::write_png(&photos.join("a.png"), 3);
        let mut s = Session::new().with_fs();
        s.ml_models_dir = Some(models.clone());
        s.open_library(d.join("lib"), false).unwrap();
        s.execute("library.import", &json!({"paths": [photos.to_string_lossy()]})).unwrap();
        s.execute("ml.models.install", &json!({"path": src.to_string_lossy(), "acknowledged": true})).unwrap();
        std::fs::write(settings_path(&models), b"{not json").unwrap();
        let a = s.catalog.photos().find(|p| p.file_name == "a.png").unwrap().id;
        let r = s.execute("photo.aiKeywords", &json!({"ids": [a.0], "wait": true})).unwrap();
        assert_eq!(r["done"], true, "{r}");
        assert!(r["fileNotUsed"].is_string(), "{r}");
        assert_eq!(std::fs::read(settings_path(&models)).unwrap(), b"{not json", "a run does not touch the file");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_settings_file_of_exactly_the_cap_is_used_and_one_byte_more_is_not() {
        let dir = lcc_testkit::TempDir::new("lc-mltags-cap");
        let file = settings_path(&dir);
        let padded = |len: u64| {
            let mut text = String::from("{\"parent\":\"Zebra\"}");
            text.push_str(&" ".repeat(usize::try_from(len).unwrap() - text.len()));
            text
        };
        for (len, used) in [(MAX_SETTINGS_BYTES - 1, true), (MAX_SETTINGS_BYTES, true), (MAX_SETTINGS_BYTES + 1, false)] {
            std::fs::write(&file, padded(len)).unwrap();
            assert_eq!(read_settings(&dir).parent == "Zebra", used, "{len} bytes");
        }
    }
}
