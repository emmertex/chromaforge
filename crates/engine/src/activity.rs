//! Background tasks in flight (issue #345): imports, exports, preview builds, downloads, the face scan… Each one
//! registers here while it runs, so every frontend can show them in one place (the desktop app's activity stack) and
//! cancel the ones that can be cancelled (`activity.list`, `activity.cancel`).
//!
//! A job holds a [`TaskGuard`] for as long as it runs; dropping it — when the job ends, fails or its thread unwinds
//! from a panic — removes the row, so a dead worker never leaves a stuck bar. Jobs keep the cancel flag they already
//! check between files or photos: the guard adopts it ([`Cancel::Flag`]), so the stack's ✕, `activity.cancel` and the
//! job's own Cancel all set the same atomic. Numbers are worded by the frontend from `done`, `total` and [`Unit`]; a
//! detail set here is a name (a file, a model), never a sentence, so the frontend can translate everything else.
//!
//! **Batches**: a job that works through many photos (AI Denoise, export…)
//! holds one parent row made with [`Activity::start_batch`]. It counts the photos done and failed
//! ([`TaskGuard::item_done`], [`TaskGuard::item_failed`]), estimates the time left from the measured time per photo
//! ([`TaskInfo::eta_ms`]), and leaves a [`BatchSummary`] when it ends ("200 done, 2 failed", with the reasons). The
//! per-photo rows under it are children ([`TaskGuard::child`], [`Activity::start_child`]): the stack folds them under
//! the parent, and cancelling the parent stops them too.
//!
//! **Names in the text**: a label, detail or stop warning may say `{key}` where a name goes that no catalog
//! translates (a program's, a plug-in's: [`TaskGuard::name`]). `activity.list` gives the English with the names in;
//! [`TaskInfo::templates`] keeps the text as written, so a frontend translates it first and then puts the names in
//! ([`fill`]).
//!
//! **Stopping that throws work away**: a task whose stop loses what it would still bring back (a plug-in's wait for
//! a program) carries a warning ([`TaskGuard::warn_on_stop`], `stopWarning`). Frontends ask before they stop it;
//! `activity.cancel` still stops it at once.
//!
//! **Pause and settings**: a continuous background job the user may want to hold (the face scan, search indexing)
//! carries [`Controls`] ([`TaskGuard::set_controls`]): the commands that pause and resume it and the Settings page with
//! its options. Frontends show a pause (or resume) button and a gear on its row; `activity.pause` runs the same commands.
//!
//! **Why it was stopped**: a stop carries a [`StopReason`] (✕ and `activity.cancel` are [`StopReason::User`], Switch
//! Anyway (opening another catalog) [`StopReason::Switch`], Quit Anyway [`StopReason::Shutdown`]), so a plug-in can
//! tell a quit or a catalog switch from the user. A task that winds down under a plug-in's code
//! ([`TaskGuard::wind_down`]) gets [`PLUGIN_QUIT_WINDOW`] after a shutdown or a switch; past it,
//! [`Activity::abandon_lapsed`] gives up on it and the wait stops waiting for it.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::Serialize;

/// The longest label or detail kept, in characters (a file name can be anything).
const MAX_TEXT: usize = 200;
/// Reasons kept per batch for its summary (the first ones; `failed` says how many there were).
const MAX_REASONS: usize = 20;
/// Summaries of finished batches kept for the frontends ([`Activity::finished`]).
const MAX_FINISHED: usize = 20;

/// The background tasks in flight. Cheap to clone (one `Arc`), so worker threads can hold it.
#[derive(Clone, Default)]
pub struct Activity {
    inner: Arc<Inner>,
}

#[derive(Default)]
struct Inner {
    /// Oldest first.
    tasks: Mutex<Vec<Arc<Entry>>>,
    next: AtomicU64,
    /// Batches that ended, newest last (at most [`MAX_FINISHED`]).
    finished: Mutex<VecDeque<BatchSummary>>,
    /// [`Activity::set_plugin_window`] in ms; 0 is [`PLUGIN_QUIT_WINDOW`].
    plugin_window_ms: AtomicU64,
    /// Quit Anyway or Switch Anyway asked tasks to stop ([`Activity::cancel_all_for`] with [`StopReason::Shutdown`] or
    /// [`StopReason::Switch`]): the strongest reason's number, 0 while neither did.
    winding_down: AtomicU8,
}

/// Why a task was asked to stop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopReason {
    /// The user or an agent: the row's ✕, `activity.cancel`, the job's own Cancel.
    User,
    /// Another catalog is being opened (Switch Anyway): the task's catalog is about to close.
    Switch,
    /// The app is quitting (Quit Anyway).
    Shutdown,
}

impl StopReason {
    /// Ordered: a stronger reason outranks one asked before it.
    fn to_u8(self) -> u8 {
        match self {
            StopReason::User => 1,
            StopReason::Switch => 2,
            StopReason::Shutdown => 3,
        }
    }

    fn from_u8(n: u8) -> Option<StopReason> {
        match n {
            1 => Some(StopReason::User),
            2 => Some(StopReason::Switch),
            3 => Some(StopReason::Shutdown),
            _ => None,
        }
    }

    /// The app asked, not the user: the task is told why, it may be stopped even where the user can't
    /// ([`TaskGuard::stop_only_for_quit`]), and a plug-in's code gets [`PLUGIN_QUIT_WINDOW`] to wind down.
    pub fn by_app(self) -> bool {
        self != StopReason::User
    }
}

/// [`Entry::end`]: the task still runs.
const RUNNING: u8 = 0;
/// [`Entry::end`]: it finished within its window after a shutdown ([`TaskGuard::finish_in_time`]).
const FINISHING: u8 = 1;
/// [`Entry::end`]: its window lapsed first ([`Activity::abandon_lapsed`]).
const ABANDONED: u8 = 2;

/// What a batch did, kept when its row goes (`activity.list` → `finished`; the desktop app shows it once as a
/// message: "AI Denoise: 198 done, 2 failed").
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchSummary {
    pub id: u64,
    /// Increases with every summary: a frontend shows the ones above the last `seq` it saw.
    pub seq: u64,
    pub kind: &'static str,
    pub label: String,
    /// Items (photos) finished, failed ones included.
    pub done: u64,
    pub failed: u64,
    /// Items the batch had when it ended (more than `done` when it was cancelled or stopped early).
    pub total: u64,
    pub cancelled: bool,
    /// Why items failed: the first few, each a name and a reason.
    pub reasons: Vec<String>,
    pub seconds: f64,
    /// The job says how it went itself (an export's own message): frontends don't repeat it.
    pub reported: bool,
}

pub enum Cancel {
    /// Not at all (no ✕), and cutting it off loses or breaks something: another program or the OS is doing the work
    /// (Photos importing), or a write that has to complete (moving files with the catalog). Quit names it, says it
    /// can't be stopped, and Quit Anyway waits for it up to [`QUIT_DRAIN`]. The text is why it can't be stopped.
    MustFinish(&'static str),
    /// Not at all (no ✕), and cutting it off loses nothing: it writes nothing (a read, a model run whose result the
    /// UI thread applies later), or it is a row with no work of its own (a paused queue). Quit neither asks about it
    /// nor waits for it. The text is why it can't be stopped.
    Drop(&'static str),
    /// With a flag of its own ([`TaskGuard::cancel_flag`]).
    Yes,
    /// With the job's existing flag.
    Flag(Arc<AtomicBool>),
}

/// How the frontend words `done` / `total`: "3 of 25", "12 of 340 MB", "40 %".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Unit {
    #[default]
    Count,
    Bytes,
    Percent,
}

impl Unit {
    fn from_u8(v: u8) -> Unit {
        match v {
            1 => Unit::Bytes,
            2 => Unit::Percent,
            _ => Unit::Count,
        }
    }

    fn to_u8(self) -> u8 {
        match self {
            Unit::Count => 0,
            Unit::Bytes => 1,
            Unit::Percent => 2,
        }
    }
}

/// Pause / resume and a Settings page for a continuous background job (the face scan, search indexing): its row gets a
/// pause button (resume while `paused`) and a gear that opens Settings there. The commands are engine command ids, so
/// every frontend runs the same ones.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Controls {
    /// The job is paused: the row offers resume.
    pub paused: bool,
    pub pause: &'static str,
    pub resume: &'static str,
    /// The Settings tab with its options (`app.settings {tab}`).
    pub settings_tab: &'static str,
    /// A section of that tab to bring into view (`app.settings {section}`), if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings_section: Option<&'static str>,
}

/// One task as the frontends see it (`activity.list`).
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskInfo {
    pub id: u64,
    /// A stable id: `import`, `export`, `scan`, `previews`, `smartPreviews`, `lightroom`, `merge`, `download`,
    /// `faces`, `denoise`, `findMissing`, `applePhotos`, `renderDng`, `cache`, `focus`, `saveMetadata`, `readMetadata`,
    /// `embeddedCheck`, `embeddedRead`, `embeddedWrite` and `embeddedSync` (metadata in image files), `mlIndex`, `mlOrient`,
    /// `sensorMaps` (camera sensor map builds and Remove Dust).
    pub kind: &'static str,
    /// English; the frontend translates it.
    pub label: String,
    pub done: u64,
    /// 0 while the amount of work isn't known yet (an indeterminate bar).
    pub total: u64,
    pub unit: Unit,
    /// The file, photo or model being worked on, if any.
    pub detail: String,
    pub cancellable: bool,
    /// Cancel was asked for; the job stops at its next check.
    pub cancelling: bool,
    pub age_ms: u64,
    /// The batch row this one belongs to (a photo of an AI Denoise batch); the stack folds it under its parent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<u64>,
    /// A batch row ([`Activity::start_batch`]): counts photos, with `failed` and `etaMs`.
    pub batch: bool,
    /// Items that failed so far (counted in `done` too).
    pub failed: u64,
    /// Why the first of them failed ("IMG_2.CR3: the file is damaged"), for the row's hover while it still runs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_failure: Option<String>,
    /// Time left (ms), estimated from the measured time per item; none until an item is done, or while the total
    /// isn't known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eta_ms: Option<u64>,
    /// Stopping the task throws work away (a plug-in's wait for a program: what the program makes afterwards never
    /// comes back): what to tell the user before stopping it, in English. Frontends ask first; `activity.cancel`
    /// stops it at once.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_warning: Option<String>,
    /// Pause / resume and the Settings page, for a job that has them ([`TaskGuard::set_controls`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub controls: Option<Controls>,
    /// The label, detail and stop warning as written, before the names went in (`None`: the task has no names),
    /// for frontends that translate.
    #[serde(skip)]
    pub templates: Option<Templates>,
}

/// A task's texts as written, with `{key}` where each name goes, and the names ([`TaskGuard::name`]). A frontend
/// translates a text and then puts the names in with [`fill`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Templates {
    pub label: String,
    pub detail: String,
    pub stop_warning: Option<String>,
    pub names: Vec<(&'static str, String)>,
}

/// `template` with each `{key}` of `names` replaced by its name, in one pass (a name that contains `{…}` stays as
/// it is); any other `{…}` is kept.
pub fn fill(template: &str, names: &[(&'static str, String)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        let (before, from) = rest.split_at(open);
        out.push_str(before);
        let found = from.find('}').and_then(|close| {
            let key = from.get(1..close)?;
            let (_, name) = names.iter().find(|(k, _)| *k == key)?;
            Some((name, close))
        });
        match found {
            Some((name, close)) => {
                out.push_str(name);
                rest = from.get(close + 1..).unwrap_or("");
            }
            None => {
                out.push('{');
                rest = from.get(1..).unwrap_or("");
            }
        }
    }
    out.push_str(rest);
    out
}

/// Names a task's texts can say (more is a mistake: the rest are dropped).
const MAX_NAMES: usize = 8;

struct Entry {
    id: u64,
    kind: &'static str,
    label: String,
    started: web_time::Instant,
    done: AtomicU64,
    total: AtomicU64,
    unit: AtomicU8,
    detail: Mutex<String>,
    cancel: Option<Arc<AtomicBool>>,
    cancellable: AtomicBool,
    /// [`Cancel::MustFinish`]: cutting it off loses or breaks something.
    must_finish: bool,
    /// Held while a cancel is decided ([`Activity::cancel`], [`Activity::cancel_all`]) and while
    /// cancelling is switched ([`TaskGuard::set_cancellable`], [`TaskHandle::set_cancellable`]): a
    /// step that turns it off and then reads the cancel flag either sees a cancel that was
    /// accepted, or makes the cancel fail. Without it a cancel could pass the check, the step
    /// start, and the flag be set after the step's last look at it: accepted but ignored.
    gate: Mutex<()>,
    parent: Option<u64>,
    batch: bool,
    failed: AtomicU64,
    reasons: Mutex<Vec<String>>,
    /// When the first item was done, and how many were done then: the time per item is measured from there,
    /// so a slow start (loading a model) doesn't stretch the estimate for the rest.
    first: Mutex<Option<(web_time::Instant, u64)>>,
    reported: AtomicBool,
    /// [`TaskGuard::name`]: what `{key}` stands for in the label, detail and stop warning.
    names: Mutex<Vec<(&'static str, String)>>,
    /// [`TaskGuard::warn_on_stop`], as written (names not in).
    stop_warning: Mutex<Option<String>>,
    controls: Mutex<Option<Controls>>,
    /// The strongest [`StopReason`] asked so far (0: none asked through the registry).
    reason: AtomicU8,
    /// User may stop it (✕, `activity.cancel`); off, only a shutdown does ([`TaskGuard::stop_only_for_quit`]).
    user_stops: AtomicBool,
    /// When it was told the app is shutting down or switching catalogs.
    shutdown_at: Mutex<Option<web_time::Instant>>,
    /// [`TaskGuard::wind_down`] was called: the task gets the plug-in window after a shutdown.
    winds_down: AtomicBool,
    /// What to do if the window lapses ([`TaskGuard::wind_down`]); taken once.
    on_lapse: Mutex<Option<Box<dyn FnOnce(StopReason) + Send>>>,
    /// [`RUNNING`], [`FINISHING`] or [`ABANDONED`].
    end: AtomicU8,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn capped(text: &str) -> String {
    text.chars().take(MAX_TEXT).collect()
}

/// A failure's reason as a row and its summary show it: paths plain (never Windows verbatim
/// ones, [`lcc_plugins::paths::plain_in_text`]) and, when too long, cut in the middle, so both
/// what failed and why stay (a message's cause comes last: "fs.copy …: access denied").
fn capped_reason(text: &str) -> String {
    const HEAD: usize = 60;
    #[cfg(not(target_arch = "wasm32"))]
    let text = lcc_plugins::paths::plain_in_text(text);
    #[cfg(target_arch = "wasm32")]
    let text = text.to_string();
    let n = text.chars().count();
    if n <= MAX_TEXT {
        return text;
    }
    let tail = MAX_TEXT - HEAD - 1;
    let mut out: String = text.chars().take(HEAD).collect();
    out.push('…');
    out.extend(text.chars().skip(n - tail));
    out
}

impl Entry {
    fn set_cancellable(&self, yes: bool) {
        let _gate = lock(&self.gate);
        self.cancellable.store(yes, Ordering::Relaxed);
    }

    /// Set the cancel flag if the task can be cancelled now (see [`Entry::gate`]). A shutdown or a switch outranks a
    /// user's stop asked before it: the task is told the app is quitting, or its catalog closing.
    fn try_cancel(&self, why: StopReason) -> bool {
        let _gate = lock(&self.gate);
        match &self.cancel {
            Some(flag) if self.is_cancellable() && (why.by_app() || self.user_stops.load(Ordering::Relaxed)) => {
                self.reason.fetch_max(why.to_u8(), Ordering::Relaxed);
                if why.by_app() {
                    lock(&self.shutdown_at).get_or_insert_with(web_time::Instant::now);
                }
                // Release: whoever sees the flag (Acquire, in `stop_reason`) sees the reason too
                flag.store(true, Ordering::Release);
                true
            }
            _ => false,
        }
    }

    /// Why it was asked to stop; `None` while it wasn't. A flag set outside the registry (a job's own Cancel) is the user's.
    fn stop_reason(&self) -> Option<StopReason> {
        // the flag first: once it reads true, the reason set before it in `try_cancel` is visible
        let cancelled = self.cancel.as_ref().is_some_and(|c| c.load(Ordering::Acquire));
        match StopReason::from_u8(self.reason.load(Ordering::Relaxed)) {
            Some(why) if why.by_app() => Some(why),
            _ if cancelled => Some(StopReason::User),
            _ => None,
        }
    }

    fn is_abandoned(&self) -> bool {
        self.end.load(Ordering::Acquire) == ABANDONED
    }

    fn is_cancellable(&self) -> bool {
        self.cancel.is_some() && self.cancellable.load(Ordering::Relaxed)
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed))
    }

    /// Can't be stopped now, and cutting it off loses or breaks something: a [`Cancel::MustFinish`] task, or a
    /// cancellable one in a step that has turned cancelling off ([`TaskGuard::set_cancellable`]).
    fn must_finish_now(&self) -> bool {
        if self.cancel.is_some() { !self.cancellable.load(Ordering::Relaxed) } else { self.must_finish }
    }

    fn progress(&self, done: u64, total: u64) {
        self.total.store(total, Ordering::Relaxed);
        let done = if total > 0 { done.min(total) } else { done };
        self.done.store(done, Ordering::Relaxed);
        self.mark_first(done);
    }

    fn mark_first(&self, done: u64) {
        if done > 0 {
            let mut first = lock(&self.first);
            if first.is_none() {
                *first = Some((web_time::Instant::now(), done));
            }
        }
    }

    /// One more item finished (`why`: it failed, and why). A total that was short grows with it.
    fn item(&self, why: Option<&str>) {
        let done = self.done.fetch_add(1, Ordering::Relaxed).saturating_add(1);
        let _ = self.total.try_update(Ordering::Relaxed, Ordering::Relaxed, |t| (t > 0 && t < done).then_some(done));
        self.mark_first(done);
        if let Some(why) = why {
            self.count_failed(why);
        }
    }

    fn count_failed(&self, why: &str) {
        self.failed.fetch_add(1, Ordering::Relaxed);
        let mut r = lock(&self.reasons);
        if r.len() < MAX_REASONS {
            r.push(capped_reason(why));
        }
    }

    /// Time left: the time per item measured since the first one was done (or since the start, while only the first
    /// ones are), times the items left.
    fn eta_ms(&self, done: u64, total: u64) -> Option<u64> {
        if total == 0 || done == 0 || done >= total {
            return None;
        }
        let left = (total - done) as f64;
        let (at, first_done) = (*lock(&self.first))?;
        let per_item = if done > first_done {
            at.elapsed().as_secs_f64() / (done - first_done) as f64
        } else {
            self.started.elapsed().as_secs_f64() / done as f64
        };
        let ms = per_item * left * 1000.0;
        ms.is_finite().then(|| ms.clamp(0.0, 1e15) as u64)
    }

    fn summary(&self, seq: u64) -> BatchSummary {
        BatchSummary {
            id: self.id,
            seq,
            kind: self.kind,
            label: self.label(),
            done: self.done.load(Ordering::Relaxed),
            failed: self.failed.load(Ordering::Relaxed),
            total: self.total.load(Ordering::Relaxed),
            cancelled: self.is_cancelled(),
            reasons: lock(&self.reasons).clone(),
            seconds: self.started.elapsed().as_secs_f64(),
            reported: self.reported.load(Ordering::Relaxed),
        }
    }

    fn detail(&self, text: &str) {
        *lock(&self.detail) = capped(text);
    }

    fn name(&self, key: &'static str, value: &str) {
        let mut names = lock(&self.names);
        if let Some(at) = names.iter().position(|(k, _)| *k == key) {
            if let Some(slot) = names.get_mut(at) {
                slot.1 = capped(value);
            }
        } else if names.len() < MAX_NAMES {
            names.push((key, capped(value)));
        }
    }

    fn label(&self) -> String {
        fill(&self.label, &lock(&self.names))
    }

    fn info(&self) -> TaskInfo {
        let (done, total) = (self.done.load(Ordering::Relaxed), self.total.load(Ordering::Relaxed));
        let unit = Unit::from_u8(self.unit.load(Ordering::Relaxed));
        // each read once, so the filled texts and the templates agree; one lock at a time
        let names = lock(&self.names).clone();
        let raw_detail = lock(&self.detail).clone();
        let raw_warning = lock(&self.stop_warning).clone();
        let detail = fill(&raw_detail, &names);
        let stop_warning = raw_warning.as_deref().map(|w| fill(w, &names));
        let label = fill(&self.label, &names);
        let templates = (!names.is_empty()).then(|| Templates { label: self.label.clone(), detail: raw_detail, stop_warning: raw_warning, names });
        TaskInfo {
            id: self.id,
            kind: self.kind,
            label,
            done,
            total,
            unit,
            detail,
            cancellable: self.is_cancellable() && self.user_stops.load(Ordering::Relaxed),
            cancelling: self.is_cancelled(),
            age_ms: u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX),
            parent: self.parent,
            batch: self.batch,
            failed: self.failed.load(Ordering::Relaxed),
            first_failure: lock(&self.reasons).first().cloned(),
            eta_ms: if self.batch && unit == Unit::Count { self.eta_ms(done, total) } else { None },
            stop_warning,
            controls: lock(&self.controls).clone(),
            templates,
        }
    }
}

impl Activity {
    /// Work the user started that the background preparation ([`crate::prep`]) gives way to while
    /// it runs (preparing photos competed with an export, which could hardly start): an export, an
    /// import, any batch over photos (AI Denoise, AI masks, finding eyes…). Its kind, or `None`.
    pub fn user_work(&self) -> Option<&'static str> {
        const KINDS: [&str; 5] = ["export", "import", "merge", "benchmark", "lightroom"];
        lock(&self.inner.tasks).iter().find(|e| e.parent.is_none() && (e.batch || KINDS.contains(&e.kind))).map(|e| e.kind)
    }

    /// Whether a task of `kind` that is not a photo's row under a batch is in flight (one being stopped counts: it
    /// holds its files until it ends).
    pub fn is_running(&self, kind: &str) -> bool {
        lock(&self.inner.tasks).iter().any(|e| e.parent.is_none() && e.kind == kind)
    }

    /// The kind of the first top-level task in flight whose kind is one of `kinds`, or `None` ([`crate::sched`]).
    pub fn running_kind(&self, kinds: &[&str]) -> Option<&'static str> {
        lock(&self.inner.tasks).iter().find(|e| e.parent.is_none() && kinds.contains(&e.kind)).map(|e| e.kind)
    }

    /// Register a task; it is listed until the returned guard is dropped. `label` is English (the frontend
    /// translates it).
    pub fn start(&self, kind: &'static str, label: &str, cancel: Cancel) -> TaskGuard {
        self.register(kind, label, cancel, None, false)
    }

    /// Register a batch: one row for a job over many photos, counting them ([`TaskGuard::item_done`],
    /// [`TaskGuard::item_failed`]) with the time left, and leaving a [`BatchSummary`] when it ends.
    pub fn start_batch(&self, kind: &'static str, label: &str, cancel: Cancel) -> TaskGuard {
        self.register(kind, label, cancel, None, true)
    }

    /// Register a row under row `parent` (one photo of a batch). A `parent` that has ended meanwhile makes it a row
    /// of its own.
    pub fn start_child(&self, parent: u64, kind: &'static str, label: &str, cancel: Cancel) -> TaskGuard {
        let parent = lock(&self.inner.tasks).iter().any(|e| e.id == parent).then_some(parent);
        self.register(kind, label, cancel, parent, false)
    }

    fn register(&self, kind: &'static str, label: &str, cancel: Cancel, parent: Option<u64>, batch: bool) -> TaskGuard {
        let id = self.inner.next.fetch_add(1, Ordering::Relaxed).saturating_add(1);
        let (cancel, must_finish) = match cancel {
            Cancel::MustFinish(_) => (None, true),
            Cancel::Drop(_) => (None, false),
            Cancel::Yes => (Some(Arc::new(AtomicBool::new(false))), false),
            Cancel::Flag(flag) => (Some(flag), false),
        };
        let entry = Arc::new(Entry {
            id,
            kind,
            label: capped(label),
            started: web_time::Instant::now(),
            done: AtomicU64::new(0),
            total: AtomicU64::new(0),
            unit: AtomicU8::new(Unit::Count.to_u8()),
            detail: Mutex::new(String::new()),
            cancellable: AtomicBool::new(cancel.is_some()),
            cancel,
            must_finish,
            gate: Mutex::new(()),
            parent,
            batch,
            failed: AtomicU64::new(0),
            reasons: Mutex::new(Vec::new()),
            first: Mutex::new(None),
            reported: AtomicBool::new(false),
            names: Mutex::new(Vec::new()),
            stop_warning: Mutex::new(None),
            controls: Mutex::new(None),
            reason: AtomicU8::new(0),
            user_stops: AtomicBool::new(true),
            shutdown_at: Mutex::new(None),
            winds_down: AtomicBool::new(false),
            on_lapse: Mutex::new(None),
            end: AtomicU8::new(RUNNING),
        });
        lock(&self.inner.tasks).push(entry.clone());
        TaskGuard { activity: self.clone(), entry }
    }

    /// Whether `other` is this registry (a clone of it), not just another one like it.
    pub fn is(&self, other: &Activity) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// Every task in flight, oldest first.
    pub fn list(&self) -> Vec<TaskInfo> {
        lock(&self.inner.tasks).iter().map(|e| e.info()).collect()
    }

    /// Ask task `id` to stop (it stops at its next check). An unknown id (the task may have just ended) or a task
    /// that can't be cancelled is an error.
    pub fn cancel(&self, id: u64) -> Result<(), String> {
        let tasks = lock(&self.inner.tasks);
        let entry = tasks.iter().find(|e| e.id == id).ok_or_else(|| format!("no task {id}"))?;
        if entry.try_cancel(StopReason::User) { Ok(()) } else { Err(format!("{} can't be cancelled", entry.label())) }
    }

    /// Task `id`'s pause / resume controls: `Ok(None)` for a task without them, an error for an unknown id.
    pub fn controls(&self, id: u64) -> Result<Option<Controls>, String> {
        let tasks = lock(&self.inner.tasks);
        let entry = tasks.iter().find(|e| e.id == id).ok_or_else(|| format!("no task {id}"))?;
        Ok(lock(&entry.controls).clone())
    }

    /// Ask every cancellable task to stop; returns how many were asked.
    pub fn cancel_all(&self) -> usize {
        self.cancel_all_for(StopReason::User)
    }

    /// [`Self::cancel_all`], saying why: Quit Anyway's is [`StopReason::Shutdown`], Switch Anyway's
    /// [`StopReason::Switch`].
    pub fn cancel_all_for(&self, why: StopReason) -> usize {
        if why.by_app() {
            self.inner.winding_down.fetch_max(why.to_u8(), Ordering::AcqRel);
        }
        let tasks = lock(&self.inner.tasks);
        tasks.iter().filter(|e| e.try_cancel(why)).count()
    }

    /// Quit Anyway asked tasks to stop: work that would start now (a plug-in background hook) doesn't.
    pub fn shutting_down(&self) -> bool {
        self.winding_down() == Some(StopReason::Shutdown)
    }

    /// Quit Anyway or Switch Anyway asked tasks to stop, and which (the quit when both did): work that would start
    /// now for the catalog open (a plug-in background hook) doesn't.
    pub fn winding_down(&self) -> Option<StopReason> {
        StopReason::from_u8(self.inner.winding_down.load(Ordering::Acquire))
    }

    /// Quit called off after Quit Anyway (Cancel at a later question): work may start again; already-stopped tasks
    /// stay stopped. A switch under way stays (it ends with [`Self::switch_over`]).
    pub fn quit_called_off(&self) {
        let shutdown = StopReason::Shutdown.to_u8();
        let _ = self.inner.winding_down.compare_exchange(shutdown, 0, Ordering::AcqRel, Ordering::Acquire);
    }

    /// The catalog switch Switch Anyway began is over, made or not (its wait ended): work may start again, for the
    /// catalog open now; already-stopped tasks stay stopped. A quit asked meanwhile still stands.
    pub fn switch_over(&self) {
        let switch = StopReason::Switch.to_u8();
        let _ = self.inner.winding_down.compare_exchange(switch, 0, Ordering::AcqRel, Ordering::Acquire);
    }

    /// How long a task that winds down ([`TaskGuard::wind_down`]) gets after a shutdown: [`PLUGIN_QUIT_WINDOW`], or
    /// what [`Self::set_plugin_window`] set.
    pub fn plugin_window(&self) -> std::time::Duration {
        match self.inner.plugin_window_ms.load(Ordering::Relaxed) {
            0 => PLUGIN_QUIT_WINDOW,
            ms => std::time::Duration::from_millis(ms),
        }
    }

    /// A window other than [`PLUGIN_QUIT_WINDOW`] for this registry (a test's short one).
    pub fn set_plugin_window(&self, window: std::time::Duration) {
        let ms = u64::try_from(window.as_millis()).unwrap_or(u64::MAX).max(1);
        self.inner.plugin_window_ms.store(ms, Ordering::Relaxed);
    }

    /// Gives up on each task told of the shutdown (or switch) whose window ([`TaskGuard::wind_down`]) has lapsed while it still
    /// runs: it is abandoned (its own lapse action runs here, outside the registry's lock), and Quit Anyway stops
    /// waiting for it. The tasks given up on now.
    pub fn abandon_lapsed(&self) -> Vec<TaskInfo> {
        let window = self.plugin_window();
        let lapsed: Vec<Arc<Entry>> = lock(&self.inner.tasks)
            .iter()
            .filter(|e| {
                e.winds_down.load(Ordering::Relaxed)
                    && lock(&e.shutdown_at).is_some_and(|at| at.elapsed() >= window)
                    && e.end.compare_exchange(RUNNING, ABANDONED, Ordering::AcqRel, Ordering::Acquire).is_ok()
            })
            .cloned()
            .collect();
        lapsed
            .iter()
            .map(|e| {
                let act = lock(&e.on_lapse).take();
                if let Some(act) = act {
                    act(e.stop_reason().unwrap_or(StopReason::Shutdown));
                }
                e.info()
            })
            .collect()
    }

    /// Summaries of the batches that ended lately, oldest first (at most [`MAX_FINISHED`]).
    pub fn finished(&self) -> Vec<BatchSummary> {
        lock(&self.inner.finished).iter().cloned().collect()
    }

    /// Tasks that were asked to stop and still hold their row (not those given up on, [`Self::abandon_lapsed`]): what
    /// Quit Anyway (and Switch Anyway) waits for.
    pub fn stopping(&self) -> Vec<TaskInfo> {
        lock(&self.inner.tasks).iter().filter(|e| e.is_cancellable() && e.is_cancelled() && !e.is_abandoned()).map(|e| e.info()).collect()
    }

    /// Tasks that quitting would cut short: cancellable ones not already stopping.
    pub fn running_cancellable(&self) -> Vec<TaskInfo> {
        lock(&self.inner.tasks).iter().filter(|e| e.is_cancellable() && !e.is_cancelled()).map(|e| e.info()).collect()
    }

    /// Tasks that can't be stopped now and that quitting would cut off with something lost ([`Cancel::MustFinish`],
    /// or a step that turned cancelling off): Quit names them, and Quit Anyway waits for them.
    pub fn running_must_finish(&self) -> Vec<TaskInfo> {
        lock(&self.inner.tasks).iter().filter(|e| e.must_finish_now()).map(|e| e.info()).collect()
    }

    /// What Quit Anyway (and Switch Anyway) waits for, up to [`QUIT_DRAIN`]: the tasks asked to stop that still hold their row
    /// ([`Self::stopping`]), and those that must finish ([`Self::running_must_finish`]); never one given up on
    /// ([`Self::abandon_lapsed`]).
    pub fn quit_waits_for(&self) -> Vec<TaskInfo> {
        lock(&self.inner.tasks)
            .iter()
            .filter(|e| !e.is_abandoned() && ((e.is_cancellable() && e.is_cancelled()) || e.must_finish_now()))
            .map(|e| e.info())
            .collect()
    }
}

/// How long Quit Anyway waits for the tasks it asked to stop and those that must finish, before the process ends
/// anyway; and Switch Anyway, before it gives up and leaves the catalog open.
pub const QUIT_DRAIN: std::time::Duration = std::time::Duration::from_secs(5);

/// How long a plug-in gets to wind down once quitting tells it to: shorter than [`QUIT_DRAIN`], so a plug-in that
/// stalls can't hold the app past its own limit.
pub const PLUGIN_QUIT_WINDOW: std::time::Duration = std::time::Duration::from_secs(2);

/// How long the drain may take before the quit prompt swaps its buttons for a spinner.
pub const QUIT_SPINNER_AFTER: std::time::Duration = std::time::Duration::from_millis(500);

/// A task's place in the list, held by whoever owns the job; dropping it removes the row.
pub struct TaskGuard {
    activity: Activity,
    entry: Arc<Entry>,
}

impl TaskGuard {
    pub fn id(&self) -> u64 {
        self.entry.id
    }

    /// `done` of `total` (`total` 0 = not known yet). `done` is kept at most `total`.
    pub fn progress(&self, done: u64, total: u64) {
        self.entry.progress(done, total);
    }

    /// The file, photo or model being worked on (a name, not a sentence).
    pub fn detail(&self, text: &str) {
        self.entry.detail(text);
    }

    pub fn set_unit(&self, unit: Unit) {
        self.entry.unit.store(unit.to_u8(), Ordering::Relaxed);
    }

    /// The label, detail and stop warning say `{key}` where `value` goes: a name no catalog translates (a
    /// program's, a plug-in's), so the frontend translates the text around it ("Waiting for {program} to finish").
    pub fn name(&self, key: &'static str, value: &str) {
        self.entry.name(key, value);
    }

    /// Stopping this task throws work away: `text` (English, may say `{key}` names) is what the user is told before
    /// a frontend stops it. Only for a task that waits on something outside the app; a job that stops between
    /// files loses nothing already done and needs none.
    pub fn warn_on_stop(&self, text: &str) {
        *lock(&self.entry.stop_warning) = Some(capped(text));
    }

    /// A step that must not be cut short (the Lightroom import's commit) turns cancelling off for its duration.
    pub fn set_cancellable(&self, yes: bool) {
        self.entry.set_cancellable(yes);
    }

    /// From now on only a shutdown (or a catalog switch) stops the task: row loses its ✕, `activity.cancel` refuses it,
    /// Quit Anyway and Switch Anyway still tell it the app is quitting or switching (a plug-in background hook once its call runs: uninterruptible, but its host calls
    /// fail from then on). A stop asked before still holds; read the flag after.
    pub fn stop_only_for_quit(&self) {
        let _gate = lock(&self.entry.gate);
        self.entry.user_stops.store(false, Ordering::Relaxed);
    }

    /// Give the row pause / resume and a Settings page ([`Controls`]); `None` takes them away.
    pub fn set_controls(&self, controls: Option<Controls>) {
        *lock(&self.entry.controls) = controls;
    }

    pub fn cancel_flag(&self) -> Option<Arc<AtomicBool>> {
        self.entry.cancel.clone()
    }

    pub fn is_cancelled(&self) -> bool {
        self.entry.is_cancelled()
    }

    /// Why the task was asked to stop; `None` while it wasn't.
    pub fn stop_reason(&self) -> Option<StopReason> {
        self.entry.stop_reason()
    }

    /// The task runs a plug-in's code, which gets [`Activity::plugin_window`] to wind down after a shutdown. Past it,
    /// [`Activity::abandon_lapsed`] gives up on the task and runs `on_lapse` with the reason it was stopped for (to say
    /// so in the plug-in's log).
    pub fn wind_down(&self, on_lapse: impl FnOnce(StopReason) + Send + 'static) {
        *lock(&self.entry.on_lapse) = Some(Box::new(on_lapse));
        self.entry.winds_down.store(true, Ordering::Relaxed);
    }

    /// The task is about to keep what it did (its writes): `true` unless its window lapsed first
    /// ([`Activity::abandon_lapsed`]); from then on it can't be abandoned. Always `true` for a task that doesn't wind
    /// down.
    pub fn finish_in_time(&self) -> bool {
        match self.entry.end.compare_exchange(RUNNING, FINISHING, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => true,
            Err(now) => now != ABANDONED,
        }
    }

    /// The window after a shutdown lapsed and the app gave up on it ([`Activity::abandon_lapsed`]).
    pub fn is_abandoned(&self) -> bool {
        self.entry.is_abandoned()
    }

    /// A batch: one item (photo) finished. `done` counts up by one; a total that was short grows with it.
    pub fn item_done(&self) {
        self.entry.item(None);
    }

    /// A batch: one item failed (`why`: its name and the reason, kept for the summary). Counted in `done` too.
    pub fn item_failed(&self, why: &str) {
        self.entry.item(Some(why));
    }

    /// Items done so far (as [`TaskInfo::done`]).
    pub fn done(&self) -> u64 {
        self.entry.done.load(Ordering::Relaxed)
    }

    /// A batch whose progress is set with [`TaskGuard::progress`] (done counts every item): one of them failed.
    pub fn count_failed(&self, why: &str) {
        self.entry.count_failed(why);
    }

    /// The job says how it went itself (an export's message): its summary is marked `reported`.
    pub fn reports_itself(&self) {
        self.entry.reported.store(true, Ordering::Relaxed);
    }

    /// A row under this one (one photo of the batch), sharing its cancel flag: cancelling the batch stops it too.
    pub fn child(&self, kind: &'static str, label: &str) -> TaskGuard {
        let cancel = match &self.entry.cancel {
            Some(flag) => Cancel::Flag(flag.clone()),
            None => Cancel::Drop("the batch's row stands for it at Quit"),
        };
        self.activity.register(kind, label, cancel, Some(self.entry.id), false)
    }

    /// For progress from another thread; it does not keep the row.
    pub fn handle(&self) -> TaskHandle {
        TaskHandle { entry: self.entry.clone() }
    }
}

impl Drop for TaskGuard {
    fn drop(&mut self) {
        let id = self.entry.id;
        lock(&self.activity.inner.tasks).retain(|e| e.id != id);
        // a batch that did something leaves its summary
        if self.entry.batch && self.entry.done.load(Ordering::Relaxed) > 0 {
            let mut finished = lock(&self.activity.inner.finished);
            let seq = finished.back().map_or(1, |b| b.seq.saturating_add(1));
            finished.push_back(self.entry.summary(seq));
            while finished.len() > MAX_FINISHED {
                finished.pop_front();
            }
        }
    }
}

impl std::fmt::Debug for TaskGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskGuard").field("id", &self.entry.id).field("kind", &self.entry.kind).finish()
    }
}

/// Progress for a task from another thread (see [`TaskGuard::handle`]).
#[derive(Clone)]
pub struct TaskHandle {
    entry: Arc<Entry>,
}

impl TaskHandle {
    pub fn progress(&self, done: u64, total: u64) {
        self.entry.progress(done, total);
    }

    pub fn detail(&self, text: &str) {
        self.entry.detail(text);
    }

    pub fn is_cancelled(&self) -> bool {
        self.entry.is_cancelled()
    }

    /// [`TaskGuard::stop_reason`] from another thread.
    pub fn stop_reason(&self) -> Option<StopReason> {
        self.entry.stop_reason()
    }

    /// [`TaskGuard::is_abandoned`] from another thread.
    pub fn is_abandoned(&self) -> bool {
        self.entry.is_abandoned()
    }

    /// [`TaskGuard::set_controls`] from another thread.
    pub fn set_controls(&self, controls: Option<Controls>) {
        *lock(&self.entry.controls) = controls;
    }

    /// [`TaskGuard::item_done`] from another thread.
    pub fn item_done(&self) {
        self.entry.item(None);
    }

    /// [`TaskGuard::item_failed`] from another thread.
    pub fn item_failed(&self, why: &str) {
        self.entry.item(Some(why));
    }

    /// The row's id (the parent of rows a worker starts with [`Activity::start_child`]).
    pub fn id(&self) -> u64 {
        self.entry.id
    }

    /// [`TaskGuard::set_cancellable`] from the worker, at the moment its step starts (an export
    /// handing its files to Apple Photos, which can't be stopped once asked). Read the cancel flag
    /// after turning it off: a cancel accepted before is seen then, any later one is refused.
    pub fn set_cancellable(&self, yes: bool) {
        self.entry.set_cancellable(yes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn names_go_into_the_texts_and_the_templates_keep_them_apart() {
        let a = Activity::default();
        let flag = Arc::new(AtomicBool::new(false));
        let g = a.start("pluginProgram", "Waiting for {program} to finish ({plugin})", Cancel::Flag(flag.clone()));
        g.name("program", "DxO PureRAW");
        g.name("plugin", "ccb: Edit in DxO PureRAW");
        g.detail("The results come back when {program} closes");
        g.warn_on_stop("{program} keeps running.");
        let t = a.list().remove(0);
        assert_eq!(t.label, "Waiting for DxO PureRAW to finish (ccb: Edit in DxO PureRAW)");
        assert_eq!(t.detail, "The results come back when DxO PureRAW closes");
        assert_eq!(t.stop_warning.as_deref(), Some("DxO PureRAW keeps running."));
        let x = t.templates.clone().unwrap_or_default();
        assert_eq!(x.label, "Waiting for {program} to finish ({plugin})", "the text as written, for translating");
        assert_eq!(x.stop_warning.as_deref(), Some("{program} keeps running."));
        // agents see the English with the names in, and the warning; never the templates
        let json = serde_json::to_value(&t).unwrap();
        assert_eq!(json["label"], "Waiting for DxO PureRAW to finish (ccb: Edit in DxO PureRAW)");
        assert_eq!(json["stopWarning"], "DxO PureRAW keeps running.");
        assert!(json.get("templates").is_none(), "{json}");
        // a warning asks the frontend to ask first; `activity.cancel` still stops the task at once
        a.cancel(g.id()).unwrap();
        assert!(flag.load(Ordering::Relaxed));
        // a name set again replaces the old one
        g.name("program", "Other");
        assert_eq!(a.list()[0].label, "Waiting for Other to finish (ccb: Edit in DxO PureRAW)");
    }

    #[test]
    fn a_task_without_names_or_warning_lists_as_before() {
        let a = Activity::default();
        let _g = a.start("export", "Exporting {n}", Cancel::Yes);
        let t = a.list().remove(0);
        assert_eq!(t.label, "Exporting {n}", "no names: the label is left alone");
        assert!(t.templates.is_none() && t.stop_warning.is_none());
        let json = serde_json::to_value(&t).unwrap();
        assert!(json.get("stopWarning").is_none(), "{json}");
    }

    #[test]
    fn fill_puts_each_name_in_once_and_keeps_the_rest() {
        let names = vec![("a", "{b}".to_string()), ("b", "Bé".to_string())];
        assert_eq!(fill("{a} and {b}", &names), "{b} and Bé", "a name that says {{…}} isn't filled again");
        assert_eq!(fill("{c} {", &names), "{c} {", "unknown keys and a lone brace stay");
        assert_eq!(fill("}{b}{{b}}", &names), "}Bé{Bé}");
        assert_eq!(fill("", &names), "");
        assert_eq!(fill("ünï {b}", &[]), "ünï {b}");
    }

    #[test]
    fn names_are_capped() {
        let a = Activity::default();
        let g = a.start("x", "{k}", Cancel::Drop("test"));
        g.name("k", &"n".repeat(5000));
        for i in 0..20 {
            g.name(["k0", "k1", "k2", "k3", "k4", "k5", "k6", "k7", "k8", "k9"][i % 10], "v");
        }
        let t = a.list().remove(0);
        assert_eq!(t.label.chars().count(), MAX_TEXT);
        assert_eq!(t.templates.unwrap_or_default().names.len(), MAX_NAMES);
    }

    #[test]
    fn guard_drop_removes_the_row() {
        let a = Activity::default();
        let g = a.start("export", "Exporting", Cancel::Yes);
        assert_eq!(a.list().len(), 1);
        drop(g);
        assert!(a.list().is_empty());
    }

    #[test]
    fn guard_drop_on_panic_unwind_removes_the_row() {
        let a = Activity::default();
        let a2 = a.clone();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _g = a2.start("import", "Importing", Cancel::Yes);
            panic!("synthetic worker panic");
        }));
        assert!(r.is_err());
        assert!(a.list().is_empty());
    }

    #[test]
    fn the_plug_in_window_is_shorter_than_the_app_timer() {
        assert!(PLUGIN_QUIT_WINDOW < QUIT_DRAIN, "a stalled plug-in must not hold the app past its own limit");
        assert!(QUIT_SPINNER_AFTER < PLUGIN_QUIT_WINDOW);
    }

    #[test]
    fn stopping_lists_cancelled_tasks_until_they_end() {
        let a = Activity::default();
        let g = a.start("export", "Exporting", Cancel::Yes);
        assert!(a.stopping().is_empty(), "nothing was asked to stop");
        assert_eq!(a.cancel_all(), 1);
        assert_eq!(a.stopping().len(), 1);
        drop(g);
        assert!(a.stopping().is_empty(), "the row goes when the task ends");
    }

    #[test]
    fn cancel_sets_the_adopted_flag() {
        let a = Activity::default();
        let flag = Arc::new(AtomicBool::new(false));
        let g = a.start("export", "Exporting", Cancel::Flag(flag.clone()));
        a.cancel(g.id()).unwrap();
        assert!(flag.load(Ordering::Relaxed) && g.is_cancelled());
        assert!(a.list()[0].cancelling);
    }

    #[test]
    fn cancel_errors_instead_of_panicking() {
        let a = Activity::default();
        assert!(a.cancel(42).is_err());
        let g = a.start("faces", "Finding faces", Cancel::Drop("test"));
        assert!(a.cancel(g.id()).is_err());
        let m = a.start("move", "Moving", Cancel::MustFinish("test"));
        assert!(a.cancel(m.id()).is_err());
        let h = a.start("lightroom", "Importing Lightroom catalog", Cancel::Yes);
        h.set_cancellable(false);
        assert!(a.cancel(h.id()).is_err());
        assert!(!h.is_cancelled());
    }

    #[test]
    fn cancel_all_counts_only_cancellable() {
        let a = Activity::default();
        let (_x, _y, _z) = (a.start("export", "E", Cancel::Yes), a.start("import", "I", Cancel::Yes), a.start("faces", "F", Cancel::Drop("test")));
        assert_eq!(a.cancel_all(), 2);
        assert!(a.running_cancellable().is_empty());
    }

    /// Quit names and waits for what must finish (a `MustFinish` task, a step that turned cancelling off), and
    /// neither names nor waits for a task that loses nothing when cut off.
    #[test]
    fn quit_waits_for_tasks_that_must_finish_and_not_for_those_that_lose_nothing() {
        let a = Activity::default();
        let must = a.start("move", "Moving", Cancel::MustFinish("test"));
        let _drop = a.start("lensDatabase", "Reading", Cancel::Drop("test"));
        let commit = a.start("lightroom", "Importing", Cancel::Yes);
        let stopping = a.start("export", "Exporting", Cancel::Yes);
        let running = a.start("import", "Importing", Cancel::Yes);
        commit.set_cancellable(false);
        a.cancel(stopping.id()).unwrap();
        let ids = |v: Vec<TaskInfo>| v.iter().map(|t| t.id).collect::<Vec<_>>();
        assert_eq!(ids(a.running_must_finish()), vec![must.id(), commit.id()], "the MustFinish row and the step that must finish");
        assert_eq!(ids(a.running_cancellable()), vec![running.id()]);
        assert_eq!(ids(a.quit_waits_for()), vec![must.id(), commit.id(), stopping.id()], "the drain waits for these, not the Drop row");
        // once its step is over, the import can be stopped again, and stops being one that must finish
        commit.set_cancellable(true);
        assert_eq!(ids(a.running_must_finish()), vec![must.id()]);
        // a batch that can't be stopped stands for its photos' rows: they are never named twice
        let batch = a.start_batch("ai", "AI", Cancel::MustFinish("test"));
        let _child = batch.child("ai", "photo");
        assert_eq!(ids(a.running_must_finish()), vec![must.id(), batch.id()]);
    }

    #[test]
    fn progress_is_clamped_and_detail_capped() {
        let a = Activity::default();
        let g = a.start("export", "E", Cancel::Yes);
        g.progress(12, 10);
        g.detail(&"é".repeat(300));
        let t = &a.list()[0];
        assert_eq!((t.done, t.total), (10, 10));
        assert_eq!(t.detail.chars().count(), 200);
        g.progress(5, 0); // indeterminate keeps done as given
        assert_eq!(a.list()[0].total, 0);
        assert_eq!(a.list()[0].unit, Unit::Count);
        g.set_unit(Unit::Bytes);
        assert_eq!(a.list()[0].unit, Unit::Bytes);
    }

    #[test]
    fn poisoned_lock_still_works() {
        let a = Activity::default();
        let a2 = a.clone();
        let _ = std::thread::spawn(move || {
            let _held = a2.inner.tasks.lock().unwrap();
            panic!("synthetic panic while holding the task list");
        })
        .join();
        assert!(a.inner.tasks.is_poisoned());
        let _g = a.start("export", "E", Cancel::Yes);
        assert_eq!(a.list().len(), 1);
    }

    /// Codex review of #643: a worker that turns cancelling off and then reads the cancel flag
    /// (an export handing its files to Apple Photos) must either see a cancel that was accepted or
    /// make it fail, never let one be accepted and then ignored. Here the test holds the task's gate
    /// as a cancel does while it decides: the worker's switch waits for it, and then sees the cancel.
    #[test]
    fn a_step_that_turns_cancelling_off_sees_or_refuses_every_cancel() {
        let a = Activity::default();
        let flag = Arc::new(AtomicBool::new(false));
        let g = a.start("export", "Exporting", Cancel::Flag(flag.clone()));
        let handle = g.handle();
        let gate = lock(&g.entry.gate); // a cancel deciding
        let (tx, rx) = std::sync::mpsc::channel();
        let (h, f) = (handle.clone(), flag.clone());
        let worker = std::thread::spawn(move || {
            h.set_cancellable(false);
            tx.send(f.load(Ordering::Relaxed)).unwrap();
        });
        assert!(rx.recv_timeout(std::time::Duration::from_millis(100)).is_err(), "the switch waits for the cancel");
        flag.store(true, Ordering::Relaxed); // the cancel goes through...
        drop(gate);
        assert!(rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap(), "...and the step sees it");
        worker.join().unwrap();
        // once it is off, cancels are refused
        let g2 = a.start("export", "Exporting", Cancel::Yes);
        g2.handle().set_cancellable(false);
        assert!(a.cancel(g2.id()).is_err());
        assert_eq!(a.cancel_all(), 0, "{:?}", a.list());
    }

    /// a batch counts photos done and failed, estimates the time left from the time per photo,
    /// folds its photos' rows under it, and leaves a summary when it ends.
    #[test]
    fn a_batch_counts_estimates_and_leaves_a_summary() {
        let a = Activity::default();
        let flag = Arc::new(AtomicBool::new(false));
        let b = a.start_batch("denoise", "AI Denoise", Cancel::Flag(flag.clone()));
        b.progress(0, 4);
        let t = a.list()[0].clone();
        assert!(t.batch && t.eta_ms.is_none() && t.failed == 0, "{t:?}");
        let child = b.child("denoise", "AI Denoise");
        assert_eq!(a.list()[1].parent, Some(b.id()));
        assert!(a.list()[1].cancellable, "a child shares the batch's cancel");
        std::thread::sleep(std::time::Duration::from_millis(20));
        b.item_done();
        std::thread::sleep(std::time::Duration::from_millis(20));
        b.handle().item_failed("IMG_2.CR3: the file is damaged");
        let t = a.list()[0].clone();
        assert_eq!((t.done, t.failed, t.total), (2, 1, 4));
        let eta = t.eta_ms.expect("an estimate once photos are done");
        assert!((5..60_000).contains(&eta), "{eta}");
        a.cancel(b.id()).unwrap();
        assert!(child.is_cancelled(), "cancelling the batch stops its photos");
        drop(child);
        drop(b);
        assert!(a.list().is_empty());
        let f = a.finished();
        assert_eq!(f.len(), 1);
        assert_eq!((f[0].done, f[0].failed, f[0].total, f[0].cancelled), (2, 1, 4, true));
        assert_eq!(f[0].reasons, vec!["IMG_2.CR3: the file is damaged".to_string()]);
        // a batch that did nothing leaves nothing; summaries are numbered
        drop(a.start_batch("export", "Exporting", Cancel::Yes));
        let e = a.start_batch("export", "Exporting", Cancel::Yes);
        e.progress(0, 1);
        e.item_done();
        e.item_done(); // more than the total said: it grows
        assert_eq!((a.list()[0].done, a.list()[0].total), (2, 2));
        drop(e);
        let f = a.finished();
        assert_eq!(f.len(), 2);
        assert!(f[1].seq > f[0].seq);
        assert_eq!(f[1].done, 2);
    }

    #[test]
    fn a_child_of_a_batch_that_ended_is_a_row_of_its_own() {
        let a = Activity::default();
        let b = a.start_batch("ai", "Updating AI masks", Cancel::Drop("test"));
        let id = b.id();
        drop(b);
        let c = a.start_child(id, "ai", "Analyzing photo for AI masks", Cancel::Drop("test"));
        assert_eq!(a.list()[0].parent, None);
        drop(c);
        // the estimate is never absurd: total unknown, all done
        let b = a.start_batch("export", "E", Cancel::Yes);
        b.item_done();
        assert_eq!(a.list()[0].eta_ms, None, "total unknown");
        b.progress(1, 1);
        assert_eq!(a.list()[0].eta_ms, None, "all done");
        drop(b);
        // summaries are capped, and so are their reasons
        for _ in 0..(MAX_FINISHED + 5) {
            let g = a.start_batch("export", "E", Cancel::Yes);
            g.item_failed(&"x".repeat(500));
        }
        assert_eq!(a.finished().len(), MAX_FINISHED);
        assert_eq!(a.finished()[0].reasons[0].chars().count(), MAX_TEXT);
    }

    /// A long reason keeps its start and its end (the cause), and a Windows path in it is plain.
    #[test]
    fn long_reasons_keep_the_cause() {
        let a = Activity::default();
        let g = a.start_batch("plugin", "P", Cancel::Drop("test"));
        let long = format!(r"fs.copy failed: the disk is full (copying {}\a.dng)", r"C:\Users\x".repeat(40));
        g.item_failed(&long);
        g.item_failed(r"fs.copy failed: access denied (copying \\?\C:\Users\a.dng)");
        g.item_failed(&format!("{}: the disk is full", "a".repeat(400)));
        drop(g);
        let r = &a.finished()[0].reasons;
        assert_eq!(r[0].chars().count(), MAX_TEXT, "{}", r[0]);
        assert!(r[0].starts_with("fs.copy failed: the disk is full") && r[0].ends_with(r"\a.dng)"), "{}", r[0]);
        assert!(r[2].ends_with(": the disk is full"), "{}", r[2]);
        if cfg!(windows) {
            assert_eq!(r[1], r"fs.copy failed: access denied (copying C:\Users\a.dng)");
        }
    }

    #[test]
    fn handle_updates_from_another_thread() {
        let a = Activity::default();
        let g = a.start("previews", "Building previews", Cancel::Yes);
        let h = g.handle();
        std::thread::spawn(move || h.progress(3, 7)).join().unwrap();
        assert_eq!((a.list()[0].done, a.list()[0].total), (3, 7));
    }

    #[test]
    fn a_stop_says_whether_it_is_the_users_or_a_quit() {
        let a = Activity::default();
        let (crossed, quit, both) = (a.start("x", "X", Cancel::Yes), a.start("y", "Y", Cancel::Yes), a.start("z", "Z", Cancel::Yes));
        assert_eq!(quit.stop_reason(), None, "not asked yet");
        a.cancel(crossed.id()).unwrap();
        a.cancel(both.id()).unwrap();
        assert_eq!(crossed.stop_reason(), Some(StopReason::User), "✕ and activity.cancel are the user's");
        a.cancel_all_for(StopReason::Shutdown);
        assert_eq!(quit.stop_reason(), Some(StopReason::Shutdown));
        assert_eq!(both.stop_reason(), Some(StopReason::Shutdown), "a quit after the user's stop tells the task the app is going");
        // a job's own flag, set outside the registry, is the user's
        let flag = Arc::new(AtomicBool::new(false));
        let own = a.start("w", "W", Cancel::Flag(flag.clone()));
        flag.store(true, Ordering::Relaxed);
        assert_eq!(own.handle().stop_reason(), Some(StopReason::User));
    }

    /// Switch Anyway is told apart from the user's stop and from a quit: it reaches a task only a quit could stop
    /// before, a quit asked after it outranks it, and once the switch is over work may start again (a quit still
    /// stands). A task that winds down gets its window after a switch too, and its lapse hears it was a switch.
    #[test]
    fn a_switch_is_told_apart_from_the_user_and_a_quit_outranks_it() {
        let a = Activity::default();
        let (crossed, plain, hook) = (a.start("x", "X", Cancel::Yes), a.start("y", "Y", Cancel::Yes), a.start("z", "Z", Cancel::Yes));
        hook.stop_only_for_quit();
        a.cancel(crossed.id()).unwrap();
        assert_eq!(a.winding_down(), None, "the user's stop holds nothing back");
        assert_eq!(a.cancel_all_for(StopReason::Switch), 3, "every task, the one only the app may stop too");
        assert_eq!(plain.stop_reason(), Some(StopReason::Switch));
        assert_eq!(hook.stop_reason(), Some(StopReason::Switch), "a switch reaches what the user can't stop");
        assert_eq!(crossed.stop_reason(), Some(StopReason::Switch), "a switch after the user's stop tells the task its catalog is closing");
        assert_eq!(a.winding_down(), Some(StopReason::Switch));
        assert!(!a.shutting_down(), "a switch is not a quit");
        a.switch_over();
        assert_eq!(a.winding_down(), None, "the switch is over: work may start again");
        assert!(plain.is_cancelled(), "a stopped task stays stopped");
        // a quit during a switch outranks it, and the end of the switch leaves the quit standing
        let later = a.start("w", "W", Cancel::Yes);
        a.cancel_all_for(StopReason::Switch);
        a.cancel_all_for(StopReason::Shutdown);
        assert_eq!(later.stop_reason(), Some(StopReason::Shutdown));
        a.switch_over();
        assert!(a.shutting_down(), "the quit still stands");
        // the plug-in window starts at a switch, and the lapse is told why
        let b = Activity::default();
        b.set_plugin_window(std::time::Duration::from_millis(50));
        let heard = Arc::new(Mutex::new(None));
        let g = b.start("pluginJob", "J", Cancel::Yes);
        let h = heard.clone();
        g.wind_down(move |why| *lock(&h) = Some(why));
        b.cancel_all_for(StopReason::Switch);
        std::thread::sleep(std::time::Duration::from_millis(120));
        assert_eq!(b.abandon_lapsed().len(), 1, "given up on after its window");
        assert_eq!(*lock(&heard), Some(StopReason::Switch));
    }

    #[test]
    fn a_task_that_winds_down_is_given_up_on_only_after_a_quit_and_its_window() {
        let a = Activity::default();
        // wide enough that a loaded machine doesn't cross it between two lines
        a.set_plugin_window(std::time::Duration::from_millis(500));
        let lapsed = Arc::new(AtomicU64::new(0));
        let winds = |label: &str| {
            let g = a.start("pluginJob", label, Cancel::Yes);
            let n = lapsed.clone();
            g.wind_down(move |_| {
                n.fetch_add(1, Ordering::Relaxed);
            });
            g
        };
        let (late, in_time, crossed) = (winds("late"), winds("in time"), winds("crossed"));
        let plain = a.start("export", "Export", Cancel::Yes);
        a.cancel(crossed.id()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(600));
        assert!(a.abandon_lapsed().is_empty(), "the user's stop starts no window");
        a.cancel_all_for(StopReason::Shutdown);
        assert!(a.abandon_lapsed().is_empty(), "the window starts at the quit");
        assert!(in_time.finish_in_time(), "it ends within its window");
        std::thread::sleep(std::time::Duration::from_millis(600));
        let gone: Vec<u64> = a.abandon_lapsed().iter().map(|t| t.id).collect();
        // `crossed` was stopped by the user first, then told of the quit: it gets the window from the quit on
        assert_eq!(gone, vec![late.id(), crossed.id()], "only the ones still running past the window");
        assert_eq!(lapsed.load(Ordering::Relaxed), 2, "each one's lapse runs once");
        assert!(a.abandon_lapsed().is_empty(), "and never again");
        assert!(late.is_abandoned() && !in_time.is_abandoned() && !plain.is_abandoned());
        assert!(!late.finish_in_time(), "a task given up on keeps nothing it does after");
        let waits: Vec<u64> = a.quit_waits_for().iter().map(|t| t.id).collect();
        assert_eq!(waits, vec![in_time.id(), plain.id()], "Quit Anyway stops waiting for the ones given up on");
        assert!(!a.stopping().iter().any(|t| t.id == late.id()));
    }
}
