//! The library couldn't be opened at launch (issue #100): never a silent in-memory session. A
//! blocking window says which library and why, and offers Try Again, Choose Another Library…,
//! Continue Without Saving and Quit. Continuing shows a banner under the top bar for as long as the
//! session is temporary.
//!
//! The same window lists the recent libraries to choose from when Settings ▸ General ▸ At launch
//! is *Ask me*, or when Alt/Option is held as the window first appears (issue #1290): Open, Open
//! Another…, New Library… and Quit (an X on each row removes it from the list), with the arrow keys,
//! Return and Esc.
//! [`launch_plan`] decides at launch which of the two the desktop app starts with.
//!
//! Whether each recent library can be opened is checked on a worker ([`RecentChecks`]), never on
//! the UI thread: a library on a network share whose server is gone, or on a disk that has to
//! spin up, can take seconds to answer. Until its answer comes the list shows the row as
//! "Checking…" (it can still be opened: opening says why if it can't), and File ▸ Open Recent
//! Library keeps it enabled; the same answers grey out the menu's entries.

use crate::dialog_window::HoldWidth as _;
use crate::widgets::FollowFocus as _;
use std::path::{Path, PathBuf};

use egui::{RichText, vec2};
use serde_json::json;

use crate::LccApp;
use crate::state::{AppSettings, LaunchLibrary};
use crate::theme::Tokens;
use crate::widgets::register;

/// How long after the window appears holding Alt/Option still asks (egui time, seconds). The
/// modifier keys can't be read before the first frame, and macOS reports one held since before
/// launch only once it changes, so it is watched over the first frames.
pub const ALT_SECONDS: f64 = 2.0;

/// What the desktop app opens at launch (issue #1290).
#[derive(Clone, Debug, PartialEq)]
pub enum Launch {
    /// Open this library folder (`None`: there is nowhere to keep one; the problem window says
    /// so). `alt_asks`: holding Alt/Option as the window appears offers the recent libraries.
    Open { dir: Option<PathBuf>, alt_asks: bool },
    /// Open nothing yet: the window lists the recent libraries ([`LibraryProblem::choose`]).
    Ask,
}

/// What to open at launch: `--library` (`flag`), else `$<PREFIX>_LIBRARY` (`env`), else with
/// *Ask me* the list, else the library last opened, else `default` (the default location).
/// `settings` is `None` without a settings file; `memory` (`--memory`) never asks.
pub fn launch_plan(memory: bool, flag: Option<PathBuf>, env: Option<PathBuf>, settings: Option<&AppSettings>, default: Option<PathBuf>) -> Launch {
    if memory {
        return Launch::Open { dir: None, alt_asks: false };
    }
    if let Some(dir) = flag.or(env) {
        return Launch::Open { dir: Some(dir), alt_asks: false };
    }
    if settings.is_some_and(|s| s.at_launch == LaunchLibrary::Ask) {
        return Launch::Ask;
    }
    let last = settings.map(|s| s.library_path.clone()).filter(|p| !p.is_empty()).map(PathBuf::from);
    Launch::Open { dir: last.or(default), alt_asks: true }
}

/// One library in the launch window's list.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RecentLibrary {
    pub path: String,
    /// When it was last opened (ISO 8601), if known.
    pub opened: Option<String>,
    /// Why it can't be opened (`None`: it can, or it is still being checked), as checked when
    /// the window opened or when opening it failed.
    pub unavailable: Option<String>,
    /// Its check hasn't answered yet ([`RecentChecks`]).
    pub checking: bool,
    /// Its check has gone on for longer than [`SLOW_AFTER`] (the drive may be asleep or offline).
    pub slow: bool,
}

/// The launch window's list of recent libraries (issue #1290).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Chooser {
    /// Newest first, as File ▸ Open Recent Library lists them.
    pub libraries: Vec<RecentLibrary>,
    /// The highlighted row (`None`: the list is empty).
    pub selected: Option<usize>,
    /// The person moved the highlight: answers arriving later don't move it again.
    pub touched: bool,
    /// Its rows' checks were started ([`logic`]).
    pub asked: bool,
    /// The library open behind the window (Alt/Option held at launch), by
    /// [`lcc_engine::Session::library_generation`]: Esc keeps it. `None`: no library is open.
    pub over: Option<u64>,
}

/// A library that failed to open (set by the host at launch).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LibraryProblem {
    /// The library folder ("" when there was none to try, e.g. no home folder).
    pub path: String,
    /// Why it didn't open.
    pub error: String,
    /// Continue Without Saving was chosen: the banner shows instead of the window.
    pub dismissed: bool,
    /// Files from the command line, imported once a library opens.
    pub pending_import: Vec<String>,
    /// Try Again reopens `path` as a library folder (`false` in the browser, whose storage isn't
    /// a folder: reloading the page tries again).
    pub can_retry: bool,
    /// Not a problem (yet): the library's catalog is being upgraded to the current format on a
    /// worker thread ([`start_upgrade`]); a progress window shows until it opens.
    pub upgrading: bool,
    /// Not a problem (yet): the library's catalog is being opened on a worker thread
    /// ([`start_open`]), a format upgrade on the way; a small window shows until it opens.
    pub opening: bool,
    /// The window lists the recent libraries to choose from instead (issue #1290); `error` then
    /// says why the last one tried didn't open.
    pub chooser: Option<Chooser>,
    /// The library remembered by the settings was not there at launch (an unmounted drive, say): Try Again
    /// opens it only once a library is found there again, and never creates an empty one.
    pub never_create: bool,
    /// A restore of the library at `path` did not finish (read from its journal, by [`LibraryProblem::new`]: a typed fact, not
    /// something found in the error's words).
    pub restore_unfinished: bool,
    /// The catalog at `path` has a restore that can be undone, and backups that can be restored: offered for one that
    /// will not open.
    pub can_undo_restore: bool,
    pub has_backups: bool,
    /// The engine closed the library at `path` after an internal error left the catalog in memory half changed, and did not
    /// open it again (a typed fact from the session, not found in the error's words).
    pub torn: Option<lcc_engine::torn::LeftClosedWhy>,
}

/// Why a library didn't open, from its error: each gets its own words and actions. Only a catalog
/// that failed an integrity check is called damaged (a first start used to call another app's
/// library "corrupt").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProblemKind {
    /// No folder to try (e.g. no home folder).
    NoLocation,
    /// The catalog's data failed its integrity check.
    Damaged,
    /// Another program has it open.
    InUse,
    /// Written by a newer version of the app.
    Newer,
    /// Another app's catalog (e.g. the upstream app's).
    Foreign,
    /// The folder or a file of it isn't there.
    Missing,
    /// Not allowed to read or write it.
    Permission,
    /// A restore of it was begun and did not finish: its files are part the backup's and part its own.
    RestoreUnfinished,
    /// The engine closed it after an internal error left the catalog in memory half changed.
    TornClosed,
    Other,
}

impl ProblemKind {
    pub fn of(path: &str, error: &str) -> ProblemKind {
        let e = error.to_lowercase();
        let has = |words: &[&str]| words.iter().any(|w| e.contains(w));
        if path.is_empty() {
            ProblemKind::NoLocation
        } else if has(&["corrupt catalog data"]) {
            ProblemKind::Damaged
        } else if has(&["already open in"]) {
            ProblemKind::InUse
        } else if has(&["newer version of the app"]) {
            ProblemKind::Newer
        } else if has(&["made by another app"]) {
            ProblemKind::Foreign
        } else if has(&["permission denied", "access is denied", "os error 13", "read-only file system", "os error 30"]) {
            ProblemKind::Permission
        } else if has(&["no such file", "not found", "cannot find", "os error 2)", "os error 3)"]) || !std::path::Path::new(path).exists() {
            ProblemKind::Missing
        } else {
            ProblemKind::Other
        }
    }

    /// `ui.inspect` → `libraryProblem.kind`.
    pub fn id(self) -> &'static str {
        match self {
            ProblemKind::NoLocation => "noLocation",
            ProblemKind::Damaged => "damaged",
            ProblemKind::InUse => "inUse",
            ProblemKind::Newer => "newer",
            ProblemKind::Foreign => "foreign",
            ProblemKind::Missing => "missing",
            ProblemKind::Permission => "permission",
            ProblemKind::RestoreUnfinished => "restoreUnfinished",
            ProblemKind::TornClosed => "tornClosed",
            ProblemKind::Other => "other",
        }
    }

    /// The window's title (English source; translated when shown).
    pub fn title(self) -> &'static str {
        match self {
            ProblemKind::Damaged => "Your catalog is damaged",
            ProblemKind::InUse => "Your catalog is open in another program",
            ProblemKind::Newer => "Your catalog needs a newer version",
            ProblemKind::Foreign => "This catalog belongs to another app",
            ProblemKind::Missing => "Your catalog can't be found",
            ProblemKind::Permission => "Your catalog can't be accessed",
            ProblemKind::RestoreUnfinished => "Your catalog's restore did not finish",
            ProblemKind::TornClosed => "Your catalog was closed after an internal error",
            ProblemKind::NoLocation | ProblemKind::Other => "Your catalog couldn't be opened",
        }
    }

    /// What it means and what to do (English source; translated when shown).
    pub fn advice(self) -> &'static str {
        match self {
            ProblemKind::Damaged => {
                "The catalog failed its integrity check. Restore it from a backup (the message above says where the newest one is), or open or create another catalog."
            }
            ProblemKind::InUse => "Close {app} or the other program that has it open, then try again.",
            ProblemKind::Newer => "It was saved by a newer version of {app}. Update {app} to open it; it was left unchanged.",
            ProblemKind::Foreign => {
                "It was made by another app, whose format {app} can't open. It was left unchanged. Create a new catalog, or open another one."
            }
            ProblemKind::Missing => "If it is on a drive that isn't connected, connect it and try again. Otherwise open or create another catalog.",
            ProblemKind::Permission => "{app} isn't allowed to read or write its folder. Check the folder's permissions, then try again.",
            ProblemKind::RestoreUnfinished => {
                "A restore of this catalog was begun and did not finish, so its files are part the backup's and part the original's. Nothing was deleted: what the restore replaced is in the catalog's `before-restore` folder. Finish the restore to carry it on to the end, or roll it back to put the catalog back as it was."
            }
            ProblemKind::TornClosed => {
                "An internal error left the catalog in memory half changed, so {app} did not save it and closed it. Everything saved earlier is untouched. Try Again opens the catalog from what is on disk; if that fails, restore it from a backup or open another catalog."
            }
            ProblemKind::NoLocation | ProblemKind::Other => {
                "Your photos and edits in it are untouched. You can try again (e.g. after closing another program that has it open or reconnecting its drive), open a different catalog or create a new one, or continue without a catalog, though then nothing you do is saved."
            }
        }
    }

    /// Try Again can help.
    pub fn retryable(self) -> bool {
        !matches!(self, ProblemKind::Foreign | ProblemKind::Newer | ProblemKind::NoLocation | ProblemKind::RestoreUnfinished)
    }
}

impl LibraryProblem {
    /// The window for a library at `path` that failed to open with `error`.
    pub fn new(path: impl Into<String>, error: impl Into<String>) -> LibraryProblem {
        let mut problem = LibraryProblem { error: error.into(), can_retry: true, ..Default::default() };
        problem.set_path(path.into());
        problem
    }

    /// The folder the problem is about, with what its records say can be done for it.
    pub(crate) fn set_path(&mut self, path: String) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let dir = Path::new(&path);
            let there = !path.is_empty() && dir.is_dir();
            self.restore_unfinished = there && lcc_catalog::restore_journal::unfinished(dir);
            self.can_undo_restore = there && lcc_catalog::restore_apply::latest_restore(dir).is_ok_and(|s| s.is_some());
            self.has_backups = there && lcc_catalog::library::list_backups(dir).iter().any(|b| b.problem.is_none());
        }
        self.path = path;
    }

    /// The window for a library the engine closed after an internal error (`why`), whose folder is `path`.
    pub fn torn(path: impl Into<String>, why: lcc_engine::torn::LeftClosedWhy) -> LibraryProblem {
        let mut problem = LibraryProblem::new(path, crate::torn_notice::closed_reason(why));
        problem.torn = Some(why);
        problem
    }

    pub fn kind(&self) -> ProblemKind {
        if self.restore_unfinished {
            return ProblemKind::RestoreUnfinished;
        }
        if self.torn.is_some() {
            return ProblemKind::TornClosed;
        }
        ProblemKind::of(&self.path, &self.error)
    }

    /// The window listing the recent libraries, each checked now without writing anything
    /// ([`unavailable`]): one that is gone, isn't one of the app's libraries any more or can't be read
    /// is greyed out with the reason. The last library opened is selected, or else the first one
    /// that can be opened.
    #[cfg(test)]
    pub(crate) fn choose(settings: &AppSettings) -> LibraryProblem {
        let mut p = LibraryProblem::choose_later(settings);
        if let Some(c) = p.chooser.as_mut() {
            for l in &mut c.libraries {
                l.unavailable = unavailable(&l.path).map(|u| u.text());
                l.checking = false;
            }
            c.selected = initial_selection(&c.libraries, &settings.library_path);
            c.asked = true;
        }
        p
    }

    /// [`LibraryProblem::choose`] without looking at any folder: every row is "Checking…" until
    /// [`logic`] has the answers from a worker ([`RecentChecks`]). The last library opened is
    /// selected meanwhile (or the first row); once every answer is in, the selection follows the
    /// same rule as [`LibraryProblem::choose`] unless the person moved it.
    pub fn choose_later(settings: &AppSettings) -> LibraryProblem {
        // as many as File ▸ Open Recent Library keeps (a hand-edited settings file may hold more)
        let libraries: Vec<RecentLibrary> = settings
            .recent_libraries
            .iter()
            .take(crate::state::RECENT_LIBRARIES)
            .map(|path| RecentLibrary {
                path: path.clone(),
                opened: settings.recent_opened.get(path).cloned(),
                unavailable: None,
                checking: true,
                slow: false,
            })
            .collect();
        let selected = libraries.iter().position(|l| l.path == settings.library_path).or((!libraries.is_empty()).then_some(0));
        LibraryProblem { chooser: Some(Chooser { libraries, selected, over: None, touched: false, asked: false }), ..Default::default() }
    }

    /// The session promises to save nothing (the failed-library window or Continue Without
    /// Saving): the host writes no settings meanwhile. The launch list is not such a session.
    pub fn saves_nothing(&self) -> bool {
        self.chooser.is_none()
    }

    /// `ui.inspect` → `libraryProblem`.
    pub fn to_json(&self) -> serde_json::Value {
        let chooser = self.chooser.as_ref().map(|c| {
            let libraries: Vec<serde_json::Value> = c
                .libraries
                .iter()
                .map(|l| json!({"path": l.path, "lastOpened": l.opened, "available": l.unavailable.is_none(), "checking": l.checking, "reason": l.unavailable}))
                .collect();
            json!({"libraries": libraries, "selected": c.selected, "libraryOpen": c.over.is_some()})
        });
        json!({
            "path": self.path,
            "error": self.error,
            "temporarySession": self.dismissed,
            "pendingImport": self.pending_import.len(),
            "upgrading": self.upgrading,
            "opening": self.opening,
            "kind": self.kind().id(),
            "upgrade": lcc_engine::library::migration_progress(),
            "chooser": chooser,
        })
    }
}

/// The row first selected: the last library opened if it can be opened, else the first one that
/// can, else the first row.
fn initial_selection(libraries: &[RecentLibrary], last: &str) -> Option<usize> {
    let can = |l: &RecentLibrary| l.unavailable.is_none();
    libraries.iter().position(|l| l.path == last && can(l)).or_else(|| libraries.iter().position(can)).or((!libraries.is_empty()).then_some(0))
}

/// Why a recent library can't be opened, found on a worker and put into words on the UI thread
/// (the interface language is per thread).
#[derive(Clone, Debug, PartialEq)]
pub enum Unavailable {
    /// Nothing at that path (moved, renamed, or on a disconnected drive).
    NotFound,
    /// A file, not a folder.
    NotAFolder,
    /// The folder can't be listed (the system's reason).
    Unreadable(String),
    /// The folder holds none of the app's libraries any more.
    NoLibrary,
    /// The library's catalog file can't be opened (the system's reason).
    CatalogUnreadable(String),
    /// The check itself failed (its worker stopped, or couldn't start).
    CheckFailed(String),
    /// Looking at the path failed without saying it is gone (a parent folder it may not read, a
    /// share that timed out; the system's reason).
    LookupFailed(String),
}

impl Unavailable {
    /// The folder isn't a library that is there to open (gone, a file, or not a library any more):
    /// what greys out File ▸ Open Recent Library and makes `app.recentLibraries` say `exists: false`.
    /// A folder that can't be listed, an unreadable catalog or a check that failed doesn't say the
    /// library is gone (the launch window still shows why, and offers Open only for one it checked).
    pub fn is_missing(&self) -> bool {
        // a folder that refuses to list is there (permissions, macOS privacy): opening it says why
        matches!(self, Unavailable::NotFound | Unavailable::NotAFolder | Unavailable::NoLibrary)
    }

    /// In the interface language.
    pub fn text(&self) -> String {
        match self {
            Unavailable::NotFound => crate::i18n::tr("Not found: moved, renamed or on a disconnected drive").to_string(),
            Unavailable::NotAFolder => crate::i18n::tr("This is a file, not a catalog folder").to_string(),
            Unavailable::Unreadable(e) => format!("{} {e}", crate::i18n::tr("This folder can't be read:")),
            Unavailable::NoLibrary => crate::i18n::tr("There is no {app} catalog in this folder any more").to_string(),
            Unavailable::CatalogUnreadable(e) => format!("{} {e}", crate::i18n::tr("The catalog can't be read:")),
            Unavailable::CheckFailed(e) => e.clone(),
            Unavailable::LookupFailed(e) => format!("{} {e}", crate::i18n::tr("This catalog couldn't be checked:")),
        }
    }
}

/// How old an answer must be to be asked again: a library not found, on its own (a drive plugged
/// back in); any other, when the window comes back to the front (a library moved away meanwhile).
/// Only "not found" goes on a timer: looking again at the others would wake every external drive
/// and network share in the list over and over.
pub const RECHECK_AFTER: std::time::Duration = std::time::Duration::from_secs(30);
/// How long a row stays "Checking…" before it says the drive isn't answering (it can still be
/// opened: opening says why if it can't).
pub const SLOW_AFTER: std::time::Duration = std::time::Duration::from_secs(5);

/// The activity stack's row for a check (English: the stack translates it).
const CHECK_LABEL: &str = "Checking recent catalogs";

/// One path's answer and when it came.
#[derive(Clone, Debug)]
struct Answer {
    why: Option<Unavailable>,
    at: web_time::Instant,
}

/// Answers to "can this recent library be opened?", each found on a worker thread of its own (a
/// library on a network share whose server is gone, or on a sleeping disk, can take seconds or
/// never answer; the others don't wait for it).
pub struct RecentChecks {
    known: std::collections::HashMap<String, Answer>,
    /// Paths being checked, and since when.
    pending: std::collections::HashMap<String, web_time::Instant>,
    /// How one path is checked ([`unavailable`]; tests put a slow one here).
    check: std::sync::Arc<dyn Fn(&str) -> Option<Unavailable> + Send + Sync>,
    /// [`RECHECK_AFTER`] (shorter in tests).
    recheck_after: std::time::Duration,
    /// Whether the window had the focus on the last frame: answers are refreshed when it comes back.
    pub(crate) focused: bool,
}

impl Default for RecentChecks {
    /// Nothing known yet, checking with [`unavailable`].
    fn default() -> Self {
        RecentChecks {
            known: Default::default(),
            pending: Default::default(),
            check: std::sync::Arc::new(unavailable),
            recheck_after: RECHECK_AFTER,
            focused: false,
        }
    }
}

impl RecentChecks {
    /// Why `path` can't be opened, if a check said so (`None`: it can, or it isn't known yet).
    pub fn reason(&self, path: &str) -> Option<&Unavailable> {
        self.known.get(path).and_then(|a| a.why.as_ref())
    }

    /// Whether the library at `path` is there: `Some(false)` when a check found it missing
    /// ([`Unavailable::is_missing`]), `Some(true)` when one found it, `None` when no check could tell.
    pub fn exists(&self, path: &str) -> Option<bool> {
        match self.known.get(path)?.why.as_ref() {
            None => Some(true),
            Some(why) if why.is_missing() => Some(false),
            Some(_) => None,
        }
    }

    /// Whether a check of `path` has answered.
    pub fn is_known(&self, path: &str) -> bool {
        self.known.contains_key(path)
    }

    /// Whether `path` is being checked.
    pub fn is_checking(&self, path: &str) -> bool {
        self.pending.contains_key(path)
    }

    /// Since when `path` has been checked, if it is.
    fn checking_since(&self, path: &str) -> Option<web_time::Instant> {
        self.pending.get(path).copied()
    }

    /// A check is running.
    pub fn is_running(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Check paths with another function (tests).
    pub fn with_check(check: impl Fn(&str) -> Option<Unavailable> + Send + Sync + 'static) -> RecentChecks {
        RecentChecks { check: std::sync::Arc::new(check), ..Default::default() }
    }

    /// Ask again about answers older than `after` when the window comes back (tests).
    #[cfg(test)]
    pub fn recheck_after(mut self, after: std::time::Duration) -> RecentChecks {
        self.recheck_after = after;
        self
    }

    /// `path` was just opened (or made): it can be opened.
    pub fn opened(&mut self, path: &str) {
        self.known.insert(path.to_string(), Answer { why: None, at: web_time::Instant::now() });
    }

    /// Opening `path` from the launch window failed. That says nothing about whether it is there
    /// (another program may have it open): its answer is dropped, so it is checked again on the next
    /// frame. The launch list keeps the open's error on that row for as long as it shows.
    pub fn failed(&mut self, path: &str) {
        self.known.remove(path);
    }

    /// `path` left the list: forget its answer.
    pub fn forget(&mut self, path: &str) {
        self.known.remove(path);
    }
}

/// Check each of `paths` on a worker of its own (one that is being checked already is left to
/// finish). The activity stack lists each check while it runs (a quick one doesn't show: rows
/// appear after half a second); none can be stopped, as a stat that hangs can't be.
fn start_checks(app: &mut LccApp, paths: Vec<String>) {
    for path in paths {
        if app.recent_checks.pending.contains_key(&path) {
            continue;
        }
        // asked again about an answer it has (not after a failed open, which dropped it and says why
        // on its row)
        let recheck = app.recent_checks.known.contains_key(&path);
        let check = app.recent_checks.check.clone();
        let p = path.clone();
        let started = crate::tasks::spawn(
            app,
            CHECK_LABEL,
            crate::tasks::Row::Show("library", lcc_engine::activity::Cancel::Drop("reads the catalog's folder; writes nothing")),
            move || check(&p),
            {
                let path = path.clone();
                move |app, ctx, why| {
                    app.recent_checks.pending.remove(&path);
                    app.recent_checks.known.insert(path, Answer { why, at: web_time::Instant::now() });
                    apply_answers(app);
                    ctx.request_repaint();
                }
            },
        );
        match started {
            Ok(()) => {
                // a row of the launch list waits for this answer again (a library not found looked for
                // again, a window back to the front): without it, the row kept its old answer
                if recheck
                    && let Some(l) =
                        app.library_problem.as_mut().and_then(|p| p.chooser.as_mut()).and_then(|c| c.libraries.iter_mut().find(|l| l.path == path))
                {
                    l.checking = true;
                    l.slow = false;
                    l.unavailable = None;
                }
                app.recent_checks.pending.insert(path, web_time::Instant::now());
            }
            // no worker thread: say so on the row, and don't try again every frame
            Err(e) => {
                log::warn!("{e}");
                app.recent_checks.known.insert(path, Answer { why: Some(Unavailable::CheckFailed(e)), at: web_time::Instant::now() });
                apply_answers(app);
            }
        }
    }
}

/// Checks whose worker stopped without answering (it panicked: `tasks::poll` already said so)
/// end as failed, so the row and the menu don't wait for them forever.
fn reap_checks(app: &mut LccApp) {
    // (every check has the same label: when none is listed any more, the ones still pending died)
    if app.recent_checks.pending.is_empty() || app.tasks.is_running(CHECK_LABEL) {
        return;
    }
    let dead: Vec<String> = app.recent_checks.pending.keys().cloned().collect();
    for path in dead {
        app.recent_checks.pending.remove(&path);
        let why = Unavailable::CheckFailed(crate::i18n::tr("This catalog couldn't be checked").to_string());
        app.recent_checks.known.insert(path, Answer { why: Some(why), at: web_time::Instant::now() });
    }
    apply_answers(app);
}

/// Put the answers in into the launch list; once none is missing, select as
/// [`LibraryProblem::choose`] does unless the person moved the highlight.
fn apply_answers(app: &mut LccApp) {
    let last = app.ui.settings.library_path.clone();
    let checks = &app.recent_checks;
    let Some(c) = app.library_problem.as_mut().and_then(|p| p.chooser.as_mut()) else { return };
    let checking_before = c.libraries.iter().any(|l| l.checking);
    for l in &mut c.libraries {
        if l.checking && !checks.is_checking(&l.path) && checks.is_known(&l.path) {
            l.unavailable = checks.reason(&l.path).map(Unavailable::text);
            l.checking = false;
        }
    }
    if checking_before && !c.libraries.iter().any(|l| l.checking) && !c.touched {
        c.selected = initial_selection(&c.libraries, &last);
    }
}

/// Why the library at `path` can't be opened (`None`: as far as can be told without opening it).
///
/// Read-only: the folder and its catalog file are looked at, never locked or written (the list
/// may name libraries on other drives, network shares or sleeping disks). A library another
/// program has open is therefore found when Open is pressed: the open fails and the window says
/// who has it. Runs on a worker: the reason is put into words on the UI thread.
fn unavailable(path: &str) -> Option<Unavailable> {
    let dir = Path::new(path);
    // only a definite answer marks it missing: a lookup that fails otherwise (a parent folder it may
    // not read, a share that timed out) is "couldn't check", and the library can still be opened
    match std::fs::metadata(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(Unavailable::NotFound),
        Err(e) => return Some(Unavailable::LookupFailed(e.to_string())),
        Ok(m) if !m.is_dir() => return Some(Unavailable::NotAFolder),
        Ok(_) => {}
    }
    match std::fs::read_dir(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => return Some(Unavailable::Unreadable(e.to_string())),
        Err(e) => return Some(Unavailable::LookupFailed(e.to_string())),
        Ok(_) => {}
    }
    // opening would make a new, empty library in it
    if !lcc_engine::library::is_library(dir) {
        return Some(Unavailable::NoLibrary);
    }
    // the catalog the open reads first: the snapshot, else the log alone (opened to read, not read)
    let snapshot = dir.join(lcc_catalog::journal::SNAPSHOT);
    let catalog = if snapshot.is_file() { snapshot } else { dir.join(lcc_catalog::journal::LOG) };
    if let Err(e) = std::fs::File::open(&catalog) {
        return Some(Unavailable::CatalogUnreadable(e.to_string()));
    }
    None
}

/// What the user chose.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Choice {
    Retry,
    Choose,
    Temporary,
    Quit,
    /// The launch list: open the selected library.
    Open,
    /// The launch list: forget the selected library.
    Remove,
    /// The launch list: make a library (New Library…).
    New,
    /// The launch list over a library already open: close the window and keep it.
    Keep,
    /// The problem window: the New Library dialog.
    NewCatalog,
    /// A restore that stopped: carry it on to the end.
    FinishRestore,
    /// A restore that stopped: put the catalog back as it was before it.
    RollBackRestore,
    UndoRestore,
    RestoreBackup,
}

/// Whether dropped photos wait for a library ([`hold_dropped`]): none is open and the window
/// asking for one is up (not dismissed by Continue Without Saving).
/// Import the files that waited for a library, in the background like files dropped on the window
/// (issue #374). While another import or a Synchronize Folder runs they keep waiting and are
/// imported as soon as it ends, instead of being dropped (upstream #3403).
pub(crate) fn import_waiting(app: &mut LccApp, ctx: &egui::Context) {
    if app.waiting_import.is_empty() {
        return;
    }
    let files = std::mem::take(&mut app.waiting_import);
    if crate::import::start_paths(app, files.clone()).is_err() {
        app.waiting_import = files;
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
    }
}

pub fn holds_drops(app: &LccApp) -> bool {
    app.session.library.is_none() && app.library_problem.as_ref().is_some_and(|p| !p.dismissed)
}

/// Photos dropped on the window while no library is open (the launch list, or the window of a
/// library that failed to open): kept with the command line's files and imported once a library
/// opens, instead of going into the session the next library replaces. Gives the photos back when
/// a library is open or Continue Without Saving was chosen.
pub fn hold_dropped(app: &mut LccApp, ctx: &egui::Context, photos: Vec<String>) -> Option<Vec<String>> {
    // called every frame, with nothing dropped most of the time: only a real drop is held (and toasted)
    if photos.is_empty() || !holds_drops(app) {
        return Some(photos);
    }
    let problem = app.library_problem.as_mut()?;
    problem.pending_import.extend(photos);
    app.toast(ctx, crate::i18n::tr("The photos are imported once a catalog is open"));
    None
}

/// A catalog chosen in this window is open (at once, or after Switch Anyway): the problem is over, and photos held for
/// it are imported, in the background like files dropped on the window (issue #374).
pub(crate) fn opened(app: &mut LccApp) {
    let files = app.library_problem.take().map(|p| p.pending_import).unwrap_or_default();
    app.waiting_import.extend(files);
}

/// Open `path` (`None`: ask for a folder) through `app.openLibrary`, seeding a library created
/// by the open with the demo photos when `demo`; on success the problem is over (and
/// command-line files are imported), else it shows the new error.
fn open(app: &mut LccApp, path: Option<String>, demo: bool) {
    let params = match &path {
        Some(p) => json!({"path": p, "demo": demo}),
        None => json!({}),
    };
    match app.run("app.openLibrary", params) {
        Ok(serde_json::Value::Null) => {} // folder dialog cancelled
        // tasks are running in the catalog open behind the list: the question about them is up, and the list stays
        // until the switch is made ([`opened`]) or cancelled
        Ok(v) if v.get("asking").and_then(serde_json::Value::as_bool) == Some(true) => {}
        Ok(_) => opened(app),
        Err(e) => open_failed(app, path, e),
    }
}

/// [`open`] for the catalog a launch read (or upgraded) on a worker: no catalog is open, so there is none to close, and
/// a row running meanwhile (the ML queue's indexing starts a moment after launch) must not turn the open into the
/// question about closing one, which would leave the "couldn't be opened" window up with no error.
#[cfg(not(target_arch = "wasm32"))]
fn open_at_launch(app: &mut LccApp, path: String, demo: bool) {
    let before = std::mem::replace(&mut app.switch_answered, true);
    // (a panic in the open must not leave later switches unasked: the flag is put back either way)
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| open(app, Some(path), demo)));
    app.switch_answered = before;
    if r.is_err() {
        log::error!("opening the catalog at launch failed unexpectedly");
        if let Some(p) = app.library_problem.as_mut() {
            p.error = crate::i18n::tr("Opening the catalog stopped unexpectedly. Try again, or choose another one.").to_string();
        }
    }
}

/// A catalog chosen in this window didn't open (at once, or after Switch Anyway): the window shows why, and marks its
/// row. A failed switch reopens the library that was open behind the launch list, so the list stays over that one.
pub(crate) fn open_failed(app: &mut LccApp, path: Option<String>, e: String) {
    let generation = app.session.library.as_ref().map(|_| app.session.library_generation());
    if let Some(path) = path.as_deref() {
        app.recent_checks.failed(path);
    }
    if let Some(p) = app.library_problem.as_mut() {
        if let Some(c) = p.chooser.as_mut() {
            if c.over.is_some() {
                c.over = generation;
            }
            if let Some(l) = c.libraries.iter_mut().find(|l| path.as_deref() == Some(l.path.as_str())) {
                l.unavailable = Some(e.clone());
                l.checking = false;
            }
        }
        if let Some(path) = path {
            p.set_path(path);
        }
        p.error = e;
        p.dismissed = false;
    }
}

/// Clear the problem once a library is open (e.g. through Settings → Open Library…) — another
/// one than the launch list was opened over; offer the list when Alt/Option is held as the window
/// appears; and the list's keys.
pub fn logic(app: &mut LccApp, ctx: &egui::Context) {
    import_waiting(app, ctx);
    if let Some(p) = &app.library_problem
        && app.session.library.is_some()
        && p.chooser.as_ref().and_then(|c| c.over) != Some(app.session.library_generation())
    {
        // files from the command line go into the library opened another way (New Library…,
        // File ▸ Open Library…), as through the window's own buttons
        let files = app.library_problem.take().map(|p| p.pending_import).unwrap_or_default();
        app.waiting_import.extend(files);
    }
    alt_at_launch(app, ctx);
    #[cfg(not(target_arch = "wasm32"))]
    reap_opening(app);
    reap_checks(app);
    // the launch list asks for fresh answers once
    let listed: Option<Vec<String>> =
        app.library_problem.as_mut().and_then(|p| p.chooser.as_mut()).and_then(|c| {
            (!std::mem::replace(&mut c.asked, true)).then(|| c.libraries.iter().filter(|l| l.checking).map(|l| l.path.clone()).collect())
        });
    if let Some(listed) = listed {
        for path in &listed {
            if !app.recent_checks.is_checking(path) {
                app.recent_checks.forget(path);
            }
        }
        start_checks(app, listed);
        apply_answers(app);
    }
    // File ▸ Open Recent Library: paths never checked; libraries not found, every RECHECK_AFTER (a
    // drive plugged back in; looking at a path that isn't there wakes nothing); the others when the
    // window comes back to the front and their answer is that old. The list as shown (at most
    // RECENT_LIBRARIES).
    let focused = ctx.input(|i| i.focused);
    let regained = focused && !std::mem::replace(&mut app.recent_checks.focused, focused);
    let after = app.recent_checks.recheck_after;
    let stale: Vec<String> = app
        .ui
        .settings
        .recent_libraries
        .iter()
        .take(crate::state::RECENT_LIBRARIES)
        .filter(|p| {
            !app.recent_checks.is_checking(p)
                && app
                    .recent_checks
                    .known
                    .get(*p)
                    .is_none_or(|a| (regained || matches!(a.why, Some(Unavailable::NotFound))) && a.at.elapsed() > after)
        })
        .cloned()
        .collect();
    start_checks(app, stale);
    if app.recent_checks.is_running() {
        // rows still checking say so once it takes long
        let checks = &app.recent_checks;
        if let Some(c) = app.library_problem.as_mut().and_then(|p| p.chooser.as_mut()) {
            for l in c.libraries.iter_mut().filter(|l| l.checking) {
                l.slow = checks.checking_since(&l.path).is_some_and(|t| t.elapsed() > SLOW_AFTER);
            }
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
    }
    chooser_keys(app, ctx);
}

/// Alt/Option held during the first [`ALT_SECONDS`] after the window appears opens the launch list
/// once, over the library that opened (opening another one closes it). Not while files from the
/// command line are importing into that library. The list waits for a catalog still opening (or
/// being upgraded) on a worker — it comes over the library once it is there.
fn alt_at_launch(app: &mut LccApp, ctx: &egui::Context) {
    if !app.alt_asks_for_library {
        return;
    }
    let (alt, time) = ctx.input(|i| (i.modifiers.alt, i.time));
    let starting = app.library_problem.as_ref().is_some_and(|p| p.opening || p.upgrading);
    if time > ALT_SECONDS || (app.library_problem.is_some() && !starting) {
        app.alt_asks_for_library = false;
        return;
    }
    if starting || !alt {
        return;
    }
    app.alt_asks_for_library = false;
    if offer_list(app).is_ok() {
        ctx.request_repaint();
    }
}

/// The launch list over the library open now (Alt/Option held at launch, `catalog.chooser`): Esc
/// keeps that library. Refused while an import runs (as every switch is), while a library that
/// couldn't be opened still waits for an answer, and over a temporary session (Continue Without
/// Saving), which must keep saving nothing; nothing changes when the list is already up (a dialog
/// it opened may be over it).
pub fn offer_list(app: &mut LccApp) -> Result<(), String> {
    crate::panels::settings::can_switch_library(app)?;
    match &app.library_problem {
        None => {}
        Some(p) if p.chooser.is_some() => return Ok(()),
        Some(_) => return Err("the catalog that couldn't be opened comes first: open or create a catalog from its window or the File menu".into()),
    }
    let mut p = LibraryProblem::choose_later(&app.ui.settings);
    if let Some(c) = p.chooser.as_mut() {
        c.over = app.session.library.as_ref().map(|_| app.session.library_generation());
    }
    app.library_problem = Some(p);
    Ok(())
}

/// Something the launch list gives way to: the window restoring a catalog, and the restore itself.
#[cfg(not(target_arch = "wasm32"))]
fn restoring(app: &LccApp) -> bool {
    app.session.restore_running() || matches!(app.catalog_ui.dialog, Some(crate::catalog_ui::CatalogDialog::RestoreCatalog(_)))
}

#[cfg(target_arch = "wasm32")]
fn restoring(_: &LccApp) -> bool {
    false
}

/// A card of [`crate::panels::notices::show`], the module's key list or Getting Started is over the launch list: the keys
/// aren't the list's.
fn card_over(app: &LccApp) -> bool {
    app.help.open
        || app.onboarding.wizard.is_some()
        || app.quit_prompt.is_some()
        || app.task_drain.is_some()
        || !app.notices.is_empty()
        || app.session.backup_running()
}

/// The launch list on screen with nothing over it (New Library's name, a quit question, a notice).
fn chooser_shown(app: &LccApp) -> Option<&Chooser> {
    let p = app.library_problem.as_ref().filter(|p| !p.dismissed && !p.opening && !p.upgrading)?;
    if restoring(app) || card_over(app) {
        return None;
    }
    p.chooser.as_ref().filter(|_| app.ui.dialog.is_none())
}

/// ↑ / ↓ move the selection, Return opens it (unless a button has the keyboard focus: it acts
/// itself), Esc quits — or, over a library already open, keeps it. Taken before the shortcuts.
fn chooser_keys(app: &mut LccApp, ctx: &egui::Context) {
    let Some(c) = chooser_shown(app) else { return };
    let (n, selected, over) = (c.libraries.len(), c.selected, c.over.is_some());
    let focused = ctx.memory(|m| m.focused().is_some());
    use egui::{Key, Modifiers};
    let (up, down, enter, esc) = ctx.input_mut(|i| {
        let up = i.consume_key(Modifiers::NONE, Key::ArrowUp);
        let down = i.consume_key(Modifiers::NONE, Key::ArrowDown);
        let enter = !focused && i.consume_key(Modifiers::NONE, Key::Enter);
        (up, down, enter, i.consume_key(Modifiers::NONE, Key::Escape))
    });
    if (up || down) && n > 0 {
        let at = match selected {
            Some(s) if up => s.saturating_sub(1),
            Some(s) => (s + 1).min(n - 1),
            None => 0,
        };
        select(app, at);
    }
    if enter {
        act(app, Choice::Open);
    } else if esc {
        act(app, if over { Choice::Keep } else { Choice::Quit });
    }
}

/// Highlight row `at` of the launch list.
fn select(app: &mut LccApp, at: usize) {
    if let Some(c) = app.library_problem.as_mut().and_then(|p| p.chooser.as_mut())
        && at < c.libraries.len()
    {
        c.selected = Some(at);
        c.touched = true;
    }
}

/// The activity label of the catalog upgrade ([`start_upgrade`]); its worker is watched for one
/// that stops without an answer ([`reap_opening`]).
#[cfg(not(target_arch = "wasm32"))]
const UPGRADE_LABEL: &str = lcc_brand::msgid("Upgrade catalog");
/// The activity label of the catalog open ([`start_open`]).
#[cfg(not(target_arch = "wasm32"))]
const OPEN_LABEL: &str = lcc_brand::msgid("Open catalog");

/// Upgrade the catalog of the library in `dir` (an older format, see
/// [`lcc_engine::library::needs_migration`]) on a worker thread, then open it; the window shows
/// the progress meanwhile (a library of hundreds of thousands of photos takes tens of seconds,
/// once). `files` are imported once it is open. A failure shows the usual problem window.
#[cfg(not(target_arch = "wasm32"))]
pub fn start_upgrade(app: &mut LccApp, dir: std::path::PathBuf, files: Vec<String>) {
    let path = dir.to_string_lossy().to_string();
    let empty_start = files.is_empty();
    app.library_problem = Some(LibraryProblem { upgrading: true, pending_import: files, ..LibraryProblem::new(path.clone(), "") });
    let started = crate::tasks::spawn(
        app,
        UPGRADE_LABEL,
        crate::tasks::Row::Show("library", lcc_engine::activity::Cancel::MustFinish("upgrades the catalog's format on disk")),
        move || lcc_engine::library::migrate_library(&dir).map_err(|e| e.to_string()),
        move |app, ctx, res: Result<bool, String>| {
            // (the gated background readers start on the next frame)
            ctx.request_repaint();
            if let Some(p) = app.library_problem.as_mut() {
                p.upgrading = false;
            }
            match res {
                Ok(_) => {
                    open_at_launch(app, path, false);
                    opened_start_view(app, empty_start);
                }
                Err(e) => {
                    if let Some(p) = app.library_problem.as_mut() {
                        p.error = e;
                    }
                }
            }
        },
    );
    if let Err(e) = started
        && let Some(p) = app.library_problem.as_mut()
    {
        p.upgrading = false;
        p.error = e;
    }
}

/// Open the catalog of the library in `dir` on a worker thread once the window is up, then open
/// it in the session on the interface's thread: the open used to run before the first frame,
/// where a store left in an older format by an update (its byte-verified backup copy), or simply
/// a large one being read, kept the window silent. The worker does only what must not happen
/// there — [`lcc_engine::library::prepare_library`], then reading the catalog
/// ([`lcc_engine::library::load_catalog`], staged for the open) — so the window shows the opening meanwhile,
/// with the phase and progress of an upgrade on the way
/// ([`lcc_engine::library::migration_progress`]). `files` are imported once it is open; `demo`
/// seeds a library the open creates with the procedural demo photos; `by_argument`: the library
/// was named on the command line (its catalog file double-clicked), so the one the settings
/// remembered goes into the recent list as the library is opened. A failure shows the usual
/// problem window.
#[cfg(not(target_arch = "wasm32"))]
pub fn start_open(app: &mut LccApp, dir: std::path::PathBuf, files: Vec<String>, demo: bool, by_argument: bool) {
    let path = dir.to_string_lossy().to_string();
    let empty_start = files.is_empty();
    app.library_problem = Some(LibraryProblem { opening: true, pending_import: files, ..LibraryProblem::new(path.clone(), "") });
    let started = crate::tasks::spawn_with_handle(
        app,
        OPEN_LABEL,
        // an activity row (TaskGuard) for the open's work off the interface's thread, which says how far the read has
        // come: the window above it can be left behind (another app in front), and the row stays (issue #2244)
        ("library", lcc_engine::activity::Cancel::MustFinish("may upgrade the catalog's format on disk first"), lcc_engine::activity::Unit::Percent),
        // the catalog is read here too, off the interface's thread: on a large library that read
        // was a frame of seconds once the worker was done (#979)
        move |task| {
            let open = move || {
                // (asked before the read, which is what makes the catalog)
                let new_catalog = lcc_engine::library::resolve_dir(&dir).is_ok_and(|d| crate::catalog_ui::is_new_catalog(&d));
                lcc_engine::library::prepare_library(&dir).map_err(|e| e.to_string())?;
                lcc_engine::library::load_catalog(&dir).map(|loaded| (loaded, new_catalog)).map_err(|e| e.to_string())
            };
            with_open_progress(&task, open)
        },
        move |app, ctx, res: Result<(lcc_engine::library::LoadedCatalog, bool), String>| {
            // (the gated background readers start on the next frame)
            ctx.request_repaint();
            if let Some(p) = app.library_problem.as_mut() {
                p.opening = false;
            }
            // a library opened from its catalog file is the one in use from now on, as Open
            // Library makes it: the one the settings remembered is kept in the recent list first
            // (the open below puts the new one at its top)
            let previous = app.ui.settings.library_path.clone();
            if by_argument && !previous.is_empty() && previous != path {
                crate::panels::settings::remember_library(&mut app.ui.settings.recent_libraries, &previous);
            }
            match res {
                Ok((loaded, new_catalog)) => {
                    if new_catalog {
                        crate::catalog_ui::apply_new_catalog_defaults(app, loaded.dir());
                    }
                    app.session.stage_catalog(loaded);
                    open_at_launch(app, path, demo);
                    opened_start_view(app, empty_start);
                }
                Err(e) => {
                    if let Some(p) = app.library_problem.as_mut() {
                        p.error = e;
                    }
                }
            }
        },
    );
    if let Err(e) = started
        && let Some(p) = app.library_problem.as_mut()
    {
        p.opening = false;
        p.error = e;
    }
}

/// Run `open` (on the open's worker), keeping `task`'s row at how far the catalog's read has come
/// ([`lcc_engine::library::open_progress`], or an upgrade's own progress) until it returns.
fn with_open_progress<T>(task: &lcc_engine::activity::TaskHandle, open: impl FnOnce() -> T) -> T {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let stop = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            // (a thread that can't start leaves the row sweeping, as before)
            let _ = std::thread::Builder::new().name("lc-open-progress".into()).spawn_scoped(scope, || {
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    let fraction = match (lcc_engine::library::migration_progress(), lcc_engine::library::open_progress()) {
                        (Some(m), _) => Some(m.fraction()),
                        // (nothing measured: the row keeps what it last showed)
                        (None, Some(o)) => o.measured().then(|| o.fraction()),
                        (None, None) => None,
                    };
                    if let Some(f) = fraction.filter(|f| f.is_finite()) {
                        task.progress((f.clamp(0.0, 1.0) * 1000.0).round() as u64, 1000);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
            });
            // (set however `open` ends, a panic included: the scope waits for the thread above)
            let _stop = StopOnDrop(&stop);
            open()
        })
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = task;
        open()
    }
}

/// Sets its flag when dropped.
#[cfg(not(target_arch = "wasm32"))]
struct StopOnDrop<'a>(&'a std::sync::atomic::AtomicBool);

#[cfg(not(target_arch = "wasm32"))]
impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// What an empty library opens on once it is open at launch (a grid with the sidebar, where the
/// way in is) — after the open, so a library with photos keeps the view it was left in.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn opened_start_view(app: &mut LccApp, empty_start: bool) {
    if empty_start && app.library_problem.is_none() {
        crate::panels::empty_library::open_on_empty_library(app);
    }
}

/// An opening or upgrade whose worker stopped without an answer (it panicked: `tasks::poll`
/// already said so) ends as the usual problem, never a window without a way out.
#[cfg(not(target_arch = "wasm32"))]
fn reap_opening(app: &mut LccApp) {
    let (opening, upgrading) = match app.library_problem.as_ref() {
        Some(p) => (p.opening, p.upgrading),
        None => return,
    };
    let label = match (opening, upgrading) {
        (true, _) if !app.tasks.is_running(OPEN_LABEL) => OPEN_LABEL,
        (_, true) if !app.tasks.is_running(UPGRADE_LABEL) => UPGRADE_LABEL,
        _ => return,
    };
    log::error!("{label}: its worker stopped without an answer");
    if let Some(p) = app.library_problem.as_mut() {
        p.opening = false;
        p.upgrading = false;
        p.error = crate::i18n::tr("Opening the catalog stopped unexpectedly. Try again, or choose another one.").to_string();
    }
}

/// Dim everything behind a blocking window; clicks there go nowhere.
pub(crate) fn dim(ctx: &egui::Context) {
    let screen = ctx.content_rect();
    egui::Area::new(egui::Id::new("library-problem-dim")).order(egui::Order::Middle).fixed_pos(screen.min).interactable(true).show(ctx, |ui| {
        // swallows clicks: nothing behind the window can be used meanwhile
        ui.allocate_rect(screen, egui::Sense::click_and_drag());
        ui.painter().rect_filled(screen, 0.0, egui::Color32::from_black_alpha(160));
    });
}

/// The catalog upgrade's progress window.
fn upgrade_window(ctx: &egui::Context, path: &str) {
    let t = Tokens::get(ctx);
    dim(ctx);
    let progress = lcc_engine::library::migration_progress();
    let frame = crate::dialog_frame::card_frame(ctx);
    egui::Window::new(crate::i18n::tr("Upgrading your catalog"))
        .title_bar(false)
        .order(egui::Order::Foreground)
        .collapsible(false)
        .frame(frame)
        .held(crate::dialog_window::Kind::Question, egui::Id::new("library-upgrade"), 476.0)
        .show(ctx, |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            crate::dialog_frame::card_header(ui, crate::i18n::tr("Upgrading your catalog"), None);
            ui.label(RichText::new(crate::i18n::tr("{app} is moving the catalog at")).color(t.text_label));
            ui.label(RichText::new(path).font(t.semibold(12.5)).color(t.text));
            ui.label(
                RichText::new(crate::i18n::tr(
                    "to its new catalog format. This happens once; a large library takes a minute. The old files are kept in the \
                     library's backups folder.",
                ))
                .color(t.text_dim),
            );
            let (frac, text) = match &progress {
                Some(p) => (p.fraction(), crate::i18n::tr(p.phase.label()).to_string()),
                None => (0.0, crate::i18n::tr("Starting…").to_string()),
            };
            let text = match &progress {
                Some(p) if p.phase == lcc_engine::catalog::progress::MigrationPhase::Writing => {
                    format!("{text}… {} / {}", p.done, p.total)
                }
                _ => format!("{text}…"),
            };
            let r = ui.add(egui::ProgressBar::new(frac).desired_width(440.0).text(RichText::new(text).font(t.font(11.5))));
            register(ui.ctx(), "progress:libraryUpgrade", r.rect);
        });
    ctx.request_repaint_after(std::time::Duration::from_millis(100));
}

/// The window shown while the catalog opens on a worker thread ([`start_open`]): what would
/// otherwise be a silent wait (a window that doesn't answer) while a format upgrade after an
/// update makes its byte-verified copy, or a large store is read. An upgrade on the way moves
/// the bar by its bytes copied; a read by the store's bytes and then its photo records, counted
/// ([`opening_bar`]); before either it sweeps. The update's copy is mentioned only while one is
/// made (issue #2244: every open of a large catalog said so).
fn opening_window(ctx: &egui::Context, path: &str) {
    let t = Tokens::get(ctx);
    dim(ctx);
    let progress = lcc_engine::library::migration_progress();
    let frame = crate::dialog_frame::card_frame(ctx);
    egui::Window::new(crate::i18n::tr("Opening your catalog"))
        .title_bar(false)
        .order(egui::Order::Foreground)
        .collapsible(false)
        .frame(frame)
        .held(crate::dialog_window::Kind::Question, egui::Id::new("library-opening"), 476.0)
        .show(ctx, |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            crate::dialog_frame::card_header(ui, crate::i18n::tr("Opening your catalog"), None);
            ui.label(RichText::new(crate::i18n::tr("{app} is opening the catalog at")).color(t.text_label));
            ui.label(RichText::new(path).font(t.semibold(12.5)).color(t.text));
            // (the update's copy is said only while an update makes one: every other open is a read of the catalog)
            let note = if progress.is_some() {
                crate::i18n::tr(
                    "One moment. After an update, a copy of the catalog is kept and checked first; a large catalog takes a little \
                     while.",
                )
            } else {
                crate::i18n::tr("One moment: the catalog is being read. A large catalog takes a while, longer on an external or network drive.")
            };
            ui.label(RichText::new(note).color(t.text_dim));
            let (frac, text) = opening_bar(&progress, lcc_engine::library::open_progress().as_ref(), ctx.input(|i| i.time));
            let r = ui.add(egui::ProgressBar::new(frac).desired_width(440.0).text(RichText::new(text).font(t.font(11.5))));
            register(ui.ctx(), "progress:libraryOpening", r.rect);
        });
    ctx.request_repaint_after(std::time::Duration::from_millis(100));
}

/// The opening window's bar (fraction, text): an upgrade's own progress, else how far the read of the catalog has come
/// (its bytes, then its photo records, counted), else (nothing measured yet, `time` in seconds) a sweep: with what is read
/// while the read has nothing to count (a store read in pieces before its photos, its tables after them).
pub(crate) fn opening_bar(
    migration: &Option<lcc_engine::catalog::progress::MigrationProgress>,
    open: Option<&lcc_engine::catalog::progress::OpenProgress>,
    time: f64,
) -> (f32, String) {
    use lcc_engine::catalog::progress::{MigrationPhase, OpenPhase};
    let count = |n: u64| crate::panels::grid::group_digits(usize::try_from(n).unwrap_or(usize::MAX));
    let sweep = || {
        // the bar sweeps back and forth so it is alive (the window repaints while it is up)
        let x = if time.is_finite() { (time * 0.4).rem_euclid(1.0) as f32 } else { 0.0 };
        if x < 0.5 { x * 2.0 } else { (1.0 - x) * 2.0 }
    };
    match (migration, open) {
        (Some(p), _) => {
            let label = crate::i18n::tr(p.phase.label());
            let text =
                if p.phase == MigrationPhase::Writing { format!("{label}… {} / {}", count(p.done), count(p.total)) } else { format!("{label}…") };
            (p.fraction(), text)
        }
        (None, Some(o)) if !o.measured() => (sweep(), format!("{}…", crate::i18n::tr(o.phase.label()))),
        (None, Some(o)) => {
            let label = crate::i18n::tr(o.phase.label());
            let text = match o.phase {
                OpenPhase::Photos if o.total > 0 => format!("{label}… {} / {}", count(o.done), count(o.total)),
                _ => {
                    let pct = if o.total == 0 { 0.0 } else { (o.done as f64 / o.total as f64 * 100.0).clamp(0.0, 100.0) };
                    format!("{label}… {pct:.0} %")
                }
            };
            (o.fraction(), text)
        }
        (None, None) => (sweep(), crate::i18n::tr("Starting…").to_string()),
    }
}

/// The blocking window (until a choice is made).
pub fn show(app: &mut LccApp, ctx: &egui::Context) {
    let Some(problem) = app.library_problem.clone() else { return };
    if problem.opening {
        opening_window(ctx, &problem.path);
        return;
    }
    if problem.upgrading {
        upgrade_window(ctx, &problem.path);
        return;
    }
    if problem.dismissed {
        return;
    }
    // (the restore window it opened, and the restore itself, go first; this comes back if the catalog still isn't open)
    if restoring(app) {
        return;
    }
    if let Some(chooser) = &problem.chooser {
        // a dialog it opened (New Library's name) goes first; the list comes back after it
        if app.ui.dialog.is_none() {
            show_chooser(app, ctx, &problem, chooser);
        }
        return;
    }
    let t = Tokens::get(ctx);
    dim(ctx);
    let mut choice = None;
    // a card, as every dialog: rounded, the title inside it, the main action in the accent colour
    let frame = egui::Frame::window(&ctx.global_style())
        .inner_margin(egui::Margin { left: 20, right: 20, top: 16, bottom: 16 })
        .corner_radius(16.0)
        .stroke(egui::Stroke::new(1.0, egui::Color32::from_white_alpha(26)))
        .shadow(egui::epaint::Shadow { offset: [0, 10], blur: 32, spread: 0, color: egui::Color32::from_black_alpha(110) });
    let kind = problem.kind();
    let window_id = egui::Id::new("library-problem");
    let shown = egui::Window::new(crate::i18n::tr(kind.title()))
        .title_bar(false)
        .order(egui::Order::Foreground)
        .collapsible(false)
        .frame(frame)
        .held(crate::dialog_window::Kind::Question, window_id, 500.0)
        .page(kind.title())
        .show(ctx, |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            let mut layout = crate::dialog_frame::ModalLayout::begin(ui, window_id);
            layout.body(ui, |ui| {
                crate::dialog_frame::title_label(ui, RichText::new(crate::i18n::tr(kind.title())).font(t.semibold(17.0)).color(t.text));
                ui.add_space(2.0);
                if problem.path.is_empty() {
                    ui.label(RichText::new(crate::i18n::tr("{app} couldn't find where to keep your catalog.")).color(t.text_label));
                } else {
                    let said = if problem.torn.is_some() { "{app} closed the catalog at" } else { "{app} couldn't open the catalog at" };
                    ui.label(RichText::new(crate::i18n::tr(said)).color(t.text_label));
                    ui.add(egui::Label::new(RichText::new(&problem.path).font(t.semibold(13.0)).color(t.text)).wrap());
                }
                // what went wrong, in a soft caution box
                if !problem.error.is_empty() {
                    egui::Frame::NONE.fill(t.caution.gamma_multiply(0.12)).corner_radius(10.0).inner_margin(egui::Margin::same(10)).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.add(egui::Label::new(RichText::new(&problem.error).color(t.caution)).wrap());
                    });
                }
                ui.add(egui::Label::new(RichText::new(crate::i18n::tr(kind.advice())).color(t.text_dim)).wrap());
            });
            layout.footer(ui, |ui| {
                use crate::button::{Button, Kind};
                ui.add_space(6.0);
                let mut button = |ui: &mut egui::Ui, id: &str, label: &str, enabled: bool, kind: Kind, c: Choice| {
                    if Button::new(label).kind(kind).enabled(enabled).widget(format!("button:{id}")).show(ui).clicked() {
                        choice = Some(c);
                    }
                };
                // the other ways on, wrapping on a narrow window
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                    button(ui, "libraryChoose", "Choose Another Catalog…", app.services.pick_folder.is_some(), Kind::Secondary, Choice::Choose);
                    button(ui, "libraryNew", "New Catalog…", true, Kind::Secondary, Choice::NewCatalog);
                    button(ui, "libraryTemporary", "Continue Without Saving", true, Kind::Secondary, Choice::Temporary);
                });
                ui.add_space(4.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if problem.restore_unfinished {
                        button(ui, "libraryFinishRestore", "Finish the Restore", true, Kind::Primary, Choice::FinishRestore);
                        button(ui, "libraryRollBackRestore", "Roll Back", true, Kind::Secondary, Choice::RollBackRestore);
                    } else if app.session.library.is_none() {
                        // a catalog that won't open: what a restore did to it can be undone, and a backup can be put back
                        if problem.can_undo_restore {
                            button(ui, "libraryUndoRestore", "Undo Last Restore", true, Kind::Secondary, Choice::UndoRestore);
                        }
                        if problem.has_backups {
                            button(ui, "libraryRestoreBackup", "Restore Catalog from Backup…", true, Kind::Secondary, Choice::RestoreBackup);
                        }
                    }
                    button(ui, "libraryRetry", "Try Again", problem.can_retry && kind.retryable(), Kind::Primary, Choice::Retry);
                    button(ui, "libraryQuit", "Quit", true, Kind::Ghost, Choice::Quit);
                });
            });
        });
    crate::dialog_frame::ModalLayout::finish(ctx, window_id, shown.as_ref().map(|w| w.response.rect));
    if let Some(c) = choice {
        act(app, c);
    }
}

/// Carry out `choice` (a button or key of either window).
fn act(app: &mut LccApp, choice: Choice) {
    let Some(problem) = app.library_problem.clone() else { return };
    let chosen = problem.chooser.as_ref().and_then(|c| c.selected.and_then(|i| c.libraries.get(i)).map(|l| (l.clone(), c.over)));
    match choice {
        Choice::Retry => {
            // a remembered library that is still not there stays a problem; nothing is created in its place
            let at = lcc_engine::library::resolve_dir(Path::new(&problem.path)).unwrap_or_else(|_| problem.path.clone().into());
            if problem.never_create && !lcc_engine::library::is_library(&at) {
                return;
            }
            open(app, Some(problem.path), false)
        }
        Choice::Choose => open(app, None, false),
        Choice::Open => {
            let Some((library, over)) = chosen.filter(|(l, _)| l.unavailable.is_none()) else { return };
            // the library already open behind the list: nothing to switch
            let open_now = app.session.library.as_ref().filter(|l| l.on_disk).is_some_and(|l| l.dir == Path::new(&library.path));
            if over.is_some() && open_now {
                app.library_problem = None;
            } else {
                open(app, Some(library.path), false);
            }
        }
        Choice::Remove => {
            let Some((library, _)) = chosen else { return };
            crate::panels::settings::forget_library(&mut app.ui.settings, &library.path);
            app.recent_checks.forget(&library.path);
            if let Some(c) = app.library_problem.as_mut().and_then(|p| p.chooser.as_mut()) {
                c.libraries.retain(|l| l.path != library.path);
                c.selected = c.selected.map(|s| s.min(c.libraries.len().saturating_sub(1))).filter(|_| !c.libraries.is_empty());
            }
        }
        Choice::New => {
            // asks for the name, then the place; the list shows again if that's cancelled
            match app.run("app.newLibrary", json!({})) {
                Ok(_) => {}
                Err(e) => {
                    if let Some(p) = app.library_problem.as_mut() {
                        p.error = e;
                    }
                }
            }
        }
        Choice::NewCatalog => {
            // the New Library dialog (it opens the library it creates, which ends the problem)
            if let Some(p) = app.library_problem.as_mut() {
                p.dismissed = true;
            }
            new_catalog_dialog(app);
        }
        Choice::Keep => app.library_problem = None,
        Choice::UndoRestore => match app.run("catalog.restoreUndo", json!({"library": problem.path})) {
            Ok(_) => open(app, Some(problem.path), false),
            Err(e) => {
                if let Some(p) = app.library_problem.as_mut() {
                    p.error = e;
                }
            }
        },
        Choice::RestoreBackup => {
            #[cfg(not(target_arch = "wasm32"))]
            if let Err(e) = crate::restore_ui::open_dialog(app, Some(problem.path))
                && let Some(p) = app.library_problem.as_mut()
            {
                p.error = e;
            }
        }
        Choice::FinishRestore | Choice::RollBackRestore => {
            let finish = choice == Choice::FinishRestore;
            let dir = std::path::PathBuf::from(&problem.path);
            #[cfg(not(target_arch = "wasm32"))]
            let done = if finish { lcc_engine::restore_session::finish_restore(&dir) } else { lcc_engine::restore_session::roll_back_restore(&dir) };
            #[cfg(target_arch = "wasm32")]
            let done: Result<(), lcc_engine::EngineError> = Err(lcc_engine::EngineError::Other("not available here".into()));
            match done {
                // the library is whole again: open it as any other (a failure to open says why in this window)
                Ok(_) => open(app, Some(problem.path), false),
                Err(e) => {
                    if let Some(p) = app.library_problem.as_mut() {
                        p.error = e.to_string();
                    }
                }
            }
        }
        Choice::Temporary => {
            #[cfg(not(target_arch = "wasm32"))]
            app.session.abandon_stopped_restore();
            if let Some(p) = app.library_problem.as_mut() {
                p.dismissed = true;
            }
            let files = app.library_problem.as_mut().map(|p| std::mem::take(&mut p.pending_import)).unwrap_or_default();
            // in the background, like files dropped on the window (issue #374)
            app.waiting_import.extend(files);
        }
        Choice::Quit => app.ui.quit = true,
    }
}

/// A button of the problem window, pressed by a test.
#[cfg(test)]
pub(crate) fn choose_for_test(app: &mut LccApp, which: &str) {
    let choice = match which {
        "finishRestore" => Choice::FinishRestore,
        "rollBackRestore" => Choice::RollBackRestore,
        other => panic!("no such choice {other}"),
    };
    act(app, choice);
}

/// New Library… from the problem window: the New Library dialog, under the Pictures folder by default.
fn new_catalog_dialog(app: &mut LccApp) {
    let parent = lcc_engine::library::default_dir().and_then(|d| d.parent().map(std::path::Path::to_path_buf));
    let params = json!({"parent": parent.map(|d| d.to_string_lossy().into_owned())});
    if let Err(e) = app.run("catalog.new", params) {
        log::warn!("new catalog: {e}");
    }
}

/// The launch list (issue #1290): the recent libraries, greyed out with the reason when they
/// can't be opened, and Open / Open Another… / New Library… / Quit; an X on a row removes it from the list.
fn show_chooser(app: &mut LccApp, ctx: &egui::Context, problem: &LibraryProblem, chooser: &Chooser) {
    let t = Tokens::get(ctx);
    dim(ctx);
    let mut choice = None;
    let mut clicked_row = None;
    let mut removed_row = None;
    // a finger has no hover to show the X with (the phone build; a computer's Modern layout can't tell a finger
    // from a mouse before the first press, and would show every X until then)
    let touch = crate::modern::phone(app);
    let today = chrono::Local::now().date_naive();
    let can_pick = app.services.pick_folder.is_some();
    let open_now = app.session.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.clone());
    let frame = crate::dialog_frame::card_frame(ctx);
    let window_id = egui::Id::new("library-chooser");
    let shown = egui::Window::new(crate::i18n::tr("Open a Catalog"))
        .title_bar(false)
        .order(egui::Order::Foreground)
        .collapsible(false)
        .frame(frame)
        .held(crate::dialog_window::Kind::Content, window_id, 536.0)
        .show(ctx, |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            crate::dialog_frame::card_header(ui, crate::i18n::tr("Open a Catalog"), None);
            if chooser.libraries.is_empty() {
                let r = ui.label(RichText::new(crate::i18n::tr("No recent catalogs. Open one from a folder, or make a new one.")).color(t.text_dim));
                register(ui.ctx(), "indicator:noRecentLibraries", r.rect);
            }
            let mut layout = crate::dialog_frame::ModalLayout::begin(ui, window_id);
            layout.body(ui, |ui| {
                let list_h = crate::panels::dialogs::list_height(ui, 300.0);
                egui::ScrollArea::vertical().max_height(list_h).min_scrolled_height(list_h).auto_shrink([false, true]).show_following(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    for (i, library) in chooser.libraries.iter().enumerate() {
                        let open = open_now.as_deref() == Some(Path::new(&library.path));
                        let (r, remove) = recent_row(ui, &t, i, library, RowState { selected: chooser.selected == Some(i), open, touch, today });
                        // one click opens it, as Return does for the highlighted row (one that can't be opened is only highlighted)
                        if remove.clicked() {
                            removed_row = Some(i);
                        } else if r.clicked() {
                            clicked_row = Some(i);
                        }
                    }
                });
            });
            layout.footer(ui, |ui| {
                if !problem.error.is_empty() {
                    ui.add(egui::Label::new(RichText::new(&problem.error).color(t.caution)).wrap());
                }
                let selected = chooser.selected.and_then(|i| chooser.libraries.get(i));
                let mut button = |ui: &mut egui::Ui, id: &str, label: &str, enabled: bool, c: Choice| {
                    let r = ui.add_enabled(enabled, egui::Button::new(crate::i18n::tr(label)).min_size(vec2(0.0, 26.0)));
                    register(ui.ctx(), format!("button:{id}"), r.rect);
                    if r.clicked() {
                        choice = Some(c);
                    }
                };
                ui.horizontal_wrapped(|ui| {
                    button(ui, "libraryOpen", "Open", selected.is_some_and(|l| l.unavailable.is_none()), Choice::Open);
                    button(ui, "libraryOpenAnother", "Open Another…", can_pick, Choice::Choose);
                    button(ui, "libraryNew", "New Catalog…", can_pick, Choice::New);
                    // (in a window made narrow it goes under the others)
                    if ui.available_size_before_wrap().x < crate::dialog_frame::key_width(ui, "Quit") {
                        ui.end_row();
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        button(ui, "libraryQuit", "Quit", true, Choice::Quit);
                    });
                });
            });
        });
    crate::dialog_frame::ModalLayout::finish(ctx, window_id, shown.as_ref().map(|w| w.response.rect));
    if let Some(i) = removed_row {
        // the X forgets that row; the catalog's folder is not touched
        select(app, i);
        act(app, Choice::Remove);
    } else if let Some(i) = clicked_row {
        select(app, i);
        act(app, Choice::Open);
    }
    if let Some(c) = choice {
        act(app, c);
    }
}

/// How a launch-list row is drawn: highlighted, the catalog open behind the list, a finger's (X always
/// shown) and today (for "Last opened").
#[derive(Clone, Copy)]
struct RowState {
    selected: bool,
    open: bool,
    touch: bool,
    today: chrono::NaiveDate,
}

/// What a row says about when its catalog was last opened: "Last opened today" / "yesterday" / "N days
/// ago" for up to 7 days back, "Last opened 12 Mar 2018" (no weekday) before that. `day` is the first
/// 10 characters of the ISO time; `None` when it isn't a date. A day ahead of `today` (the clock moved)
/// reads as today.
pub(crate) fn last_opened_text(day: &str, today: chrono::NaiveDate) -> Option<String> {
    let opened = chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d").ok()?;
    let ago = today.signed_duration_since(opened).num_days().max(0);
    Some(match ago {
        0 => crate::i18n::tr("Last opened today").to_string(),
        1 => crate::i18n::tr("Last opened yesterday").to_string(),
        2..=7 => crate::i18n::tr_format!("Last opened {n} days ago", n = ago),
        _ => {
            let date = crate::i18n::date_pill(day)?;
            crate::i18n::tr_format!("Last opened {date}", date = date)
        }
    })
}

/// One row of the launch list: the library's name and when it was last opened, the folder it is
/// in, and why it can't be opened (then greyed out). Registered as `libraryRecent:<index>`, with the
/// name as `libraryRecentName:<index>`, the time as `libraryRecentWhen:<index>` and the X (while it
/// shows) as `button:libraryRemove:<index>`. The time sits at the right of the name when both fit on
/// a line, else under it: the name is never cut. Returns the row's response and the X's.
fn recent_row(ui: &mut egui::Ui, t: &Tokens, i: usize, library: &RecentLibrary, state: RowState) -> (egui::Response, egui::Response) {
    const X_SIZE: f32 = 18.0;
    const MARGIN: i8 = 8;
    let dir = Path::new(&library.path);
    let name = crate::panels::settings::library_name(dir);
    let parent = dir.parent().map(|p| p.display().to_string()).unwrap_or_default();
    let ok = library.unavailable.is_none();
    let (main, dim) = if ok { (t.text, t.text_dim) } else { (t.text_disabled, t.text_disabled) };
    let when = if state.open {
        Some(crate::i18n::tr("Open now").to_string())
    } else {
        library.opened.as_deref().and_then(|iso| iso.get(..10)).and_then(|day| last_opened_text(day, state.today))
    };
    let background = ui.painter().add(egui::Shape::Noop);
    let inner = egui::Frame::NONE.inner_margin(egui::Margin { left: MARGIN, right: MARGIN + X_SIZE as i8 + 4, top: 5, bottom: 5 }).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 1.0;
        let name_text = RichText::new(name).font(t.semibold(12.5)).color(main);
        let when_text = when.map(|w| RichText::new(w).size(11.0).color(dim));
        // both on one line only when they fit side by side
        let fits = when_text.as_ref().is_none_or(|w| {
            let width =
                |text: &RichText, font: egui::FontId| ui.painter().layout_no_wrap(text.text().to_string(), font, egui::Color32::WHITE).size().x;
            width(&name_text, t.semibold(12.5)) + width(w, egui::FontId::proportional(11.0)) + 8.0 <= ui.available_width()
        });
        let (name_r, when_r) = if fits {
            ui.horizontal(|ui| {
                let name_r = ui.add(egui::Label::new(name_text).selectable(false));
                let when_r = when_text.map(|w| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.add(egui::Label::new(w).selectable(false))).inner
                });
                (name_r, when_r)
            })
            .inner
        } else {
            let name_r = ui.add(egui::Label::new(name_text).wrap().selectable(false));
            let when_r = when_text.map(|w| ui.add(egui::Label::new(w).wrap().selectable(false)));
            (name_r, when_r)
        };
        register(ui.ctx(), format!("libraryRecentName:{i}"), name_r.rect);
        if let Some(r) = when_r {
            register(ui.ctx(), format!("libraryRecentWhen:{i}"), r.rect);
        }
        ui.add(egui::Label::new(RichText::new(parent).size(11.0).color(dim)).truncate().selectable(false));
        if let Some(why) = &library.unavailable {
            ui.add(egui::Label::new(RichText::new(why).size(11.0).color(t.caution)).wrap().selectable(false));
        } else if library.checking {
            let text =
                if library.slow { crate::i18n::tr("Not answering yet: the drive may be asleep or offline") } else { crate::i18n::tr("Checking…") };
            ui.add(egui::Label::new(RichText::new(text).size(11.0).color(dim)).wrap().selectable(false));
        }
    });
    let rect = inner.response.rect;
    let r = ui.interact(rect, egui::Id::new(("library-recent", i)), egui::Sense::click());
    register(ui.ctx(), format!("libraryRecent:{i}"), r.rect);
    // the X, on top of the row so its click is not the row's (which opens it); shown for the highlighted
    // row, under the pointer, or always for a finger
    let x_rect =
        egui::Rect::from_min_size(egui::pos2(rect.right() - f32::from(MARGIN) - X_SIZE, rect.center().y - X_SIZE / 2.0), egui::vec2(X_SIZE, X_SIZE));
    let pointer_in_row = ui.input(|input| input.pointer.hover_pos()).is_some_and(|p| rect.contains(p));
    let show_x = state.selected || state.touch || pointer_in_row;
    let x = if show_x {
        let x = ui.interact(x_rect, egui::Id::new(("library-recent-remove", i)), egui::Sense::click());
        x.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, crate::i18n::tr("Remove from List")));
        register(ui.ctx(), format!("button:libraryRemove:{i}"), x.rect);
        let x = x.on_hover_text(crate::i18n::tr("Remove from List"));
        let colour = if x.hovered() { t.text } else { t.text_dim };
        let stroke = egui::Stroke::new(1.5, colour);
        let c = x_rect.center();
        let d = 3.5;
        ui.painter().line_segment([c + egui::vec2(-d, -d), c + egui::vec2(d, d)], stroke);
        ui.painter().line_segment([c + egui::vec2(-d, d), c + egui::vec2(d, -d)], stroke);
        x
    } else {
        // no X: a response that never clicks
        ui.interact(egui::Rect::NOTHING, egui::Id::new(("library-recent-remove", i)), egui::Sense::hover())
    };
    let fill = if state.selected {
        Some(t.tool_active)
    } else if r.hovered() || pointer_in_row {
        Some(t.hover)
    } else {
        None
    };
    if let Some(fill) = fill {
        ui.painter().set(background, egui::Shape::rect_filled(r.rect, 4.0, fill));
    }
    (r, x)
}

/// The banner under the top bar while the session is temporary (Continue Without Saving).
pub fn banner(app: &mut LccApp, ui: &mut egui::Ui) {
    if !app.library_problem.as_ref().is_some_and(|p| p.dismissed) {
        return;
    }
    let t = Tokens::get(ui.ctx());
    let mut reopen = false;
    egui::Panel::top("library-problem-banner")
        .exact_size(30.0)
        .frame(egui::Frame::NONE.fill(t.caution).inner_margin(egui::Margin::symmetric(12, 0)))
        .show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                let r = ui.label(
                    RichText::new(crate::i18n::tr("Temporary session: your catalog isn't open, and nothing you do here is saved."))
                        .font(t.semibold(12.5))
                        .color(t.canvas),
                );
                register(ui.ctx(), "indicator:temporarySession", r.rect);
                let b = ui.add(
                    egui::Button::new(RichText::new(crate::i18n::tr("Open Catalog…")).color(t.canvas)).fill(egui::Color32::from_black_alpha(40)),
                );
                register(ui.ctx(), "button:libraryReopen", b.rect);
                reopen = b.clicked();
            });
        });
    if reopen && let Some(p) = app.library_problem.as_mut() {
        p.dismissed = false;
    }
}
