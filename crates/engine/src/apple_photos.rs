//! Add exported files to Apple Photos (macOS; issue #236).
//!
//! Photos is asked through its scripting interface, the way Apple documents for importing: a
//! constant AppleScript ([`SCRIPT`]) run by `/usr/bin/osascript` imports the files, into an album
//! (made when missing) if one is named, and returns the new media items' ids. Album names and file
//! paths are never written into the script: they reach it as separate arguments (`on run argv`),
//! so no name or path can change what the script does and nothing needs escaping.
//!
//! This sends Apple Events to Photos' import command; it does not synthesize keystrokes or clicks.
//! The first time, macOS asks the user whether the app may control Photos (System Settings ›
//! Privacy & Security › Automation). A packaged app needs the `com.apple.security.automation.
//! apple-events` entitlement and an `NSAppleEventsUsageDescription` for that (packaging/macos).
//!
//! An import can take minutes (and waits for the user to answer that prompt), so each one is a job
//! ([`ImportJob`], kept in [`Imports`]) that a front end may run on a worker and look at later
//! (`export.photosImports`). One runs at a time, and an export that will add its files reserves
//! the slot before it writes them ([`Reservation`]): a retry while one is reserved or running is
//! refused, not queued, so files are never sent twice by accident and an export is never turned
//! away after writing its files.
//!
//! The process runner is injectable ([`Runner`]): [`crate::Session::apple_photos`] holds the real one
//! on macOS (installed by [`crate::Session::with_fs`]) and nothing elsewhere; tests use fakes and
//! never start osascript. Not in the web build.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};

use crate::activity::{Activity, Cancel, TaskGuard};

/// Run by osascript with `argv` = [`MARKER`], the album name (empty: none), then the files' POSIX
/// paths. Prints the imported media items' ids, one per line.
///
/// The album is looked for by its exact name among the albums at the top level of the library
/// (Photos' `album` elements are every album, folders included, in no set order): albums inside
/// folders are never used. None there: a new top-level album is made. More than one: nothing is
/// imported (error [`AMBIGUOUS_ALBUM`]).
pub const SCRIPT: &str = r#"on run argv
	if (count of argv) < 3 then error "Photos import: no files to import" number -50
	set albumName to item 2 of argv
	set mediaFiles to {}
	repeat with i from 3 to (count of argv)
		set end of mediaFiles to (POSIX file (item i of argv)) as alias
	end repeat
	set importedItems to {}
	tell application "Photos"
		with timeout of 7200 seconds
			if albumName is not "" then
				set topLevel to {}
				repeat with candidate in (every album whose name is albumName)
					set candidateName to name of candidate
					set candidateParent to missing value
					try
						set candidateParent to parent of candidate
					on error errText number errNum
						-- no parent folder: the album is at the top level
						if {-1728, -2763} does not contain errNum then error errText number errNum
					end try
					considering case
						set sameName to (candidateName is albumName)
					end considering
					if sameName and candidateParent is missing value then set end of topLevel to contents of candidate
				end repeat
				if (count of topLevel) > 1 then error "Photos import: several top-level albums have this name" number 23601
				if (count of topLevel) is 1 then
					set targetAlbum to item 1 of topLevel
				else
					set targetAlbum to make new album named albumName
				end if
			end if
			try
				if albumName is "" then
					set importedItems to import mediaFiles skip check duplicates false
				else
					set importedItems to import mediaFiles into targetAlbum skip check duplicates false
				end if
			on error errText number errNum
				-- -2763: Photos returned nothing (it imported nothing); anything else is a real error
				if errNum is not -2763 then error errText number errNum
			end try
		end timeout
	end tell
	try
		if importedItems is missing value then set importedItems to {}
	on error
		set importedItems to {}
	end try
	set mediaIds to {}
	tell application "Photos"
		repeat with mediaItem in importedItems
			set end of mediaIds to (id of mediaItem)
		end repeat
	end tell
	set AppleScript's text item delimiters to linefeed
	set output to mediaIds as text
	set AppleScript's text item delimiters to ""
	return output
end run"#;

/// The first script argument, always the same: osascript's option parsing stops at the first
/// argument that isn't an option, so an album name or path starting with `-` is never read as one.
pub const MARKER: &str = "photos-import";

/// The error number [`SCRIPT`] raises when more than one top-level album has the name asked for.
pub const AMBIGUOUS_ALBUM: i64 = 23601;

/// Where macOS keeps Photos.
pub const PHOTOS_APP: &str = "/System/Applications/Photos.app";

/// How many finished imports a session remembers (`export.photosImports`).
pub const KEPT_JOBS: usize = 32;

/// Why there is no Photos runner in this session.
pub fn unavailable() -> &'static str {
    if cfg!(target_os = "macos") {
        "Apple Photos isn't connected in this session (it is in the desktop app and the command-line tool)"
    } else {
        "Apple Photos is only available on macOS"
    }
}

/// What osascript gave back.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Output {
    /// The exit code (`None`: ended by a signal).
    pub status: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// Why osascript gave nothing back.
#[derive(Clone, Debug, PartialEq)]
pub enum RunError {
    /// Photos isn't installed.
    NoPhotos,
    /// osascript couldn't be started.
    Spawn(String),
    /// Still running after this long: stopped.
    Timeout(Duration),
}

/// Runs osascript with these arguments, stopping it after the timeout.
pub type Runner = Arc<dyn Fn(&[String], Duration) -> Result<Output, RunError> + Send + Sync>;

/// osascript's arguments: the script, one `-e` per line, then [`MARKER`], the album name and the
/// paths, each a whole argument of its own, unchanged.
pub fn osascript_args(album: &str, paths: &[String]) -> Vec<String> {
    let mut args = Vec::with_capacity(SCRIPT.lines().count() * 2 + 2 + paths.len());
    for line in SCRIPT.lines() {
        args.push("-e".to_string());
        args.push(line.to_string());
    }
    args.push(MARKER.to_string());
    args.push(album.to_string());
    args.extend(paths.iter().cloned());
    args
}

/// The media item ids the script printed (one per line; blank lines ignored).
pub fn parse_ids(stdout: &str) -> Vec<String> {
    stdout.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect()
}

/// The AppleScript error number at the end of osascript's message (`… (-1743)`).
fn error_number(stderr: &str) -> Option<i64> {
    let s = stderr.trim_end();
    let open = s.rfind('(')?;
    s.get(open + 1..)?.strip_suffix(')')?.trim().parse().ok()
}

/// What to tell the user when osascript failed importing into `album`.
pub fn explain(out: &Output, album: &str) -> String {
    match error_number(&out.stderr) {
        Some(-1743 | -1744) => format!(
            "{app} isn't allowed to control Photos. Allow it in System Settings › Privacy & Security › Automation \
             (turn on Photos under {app}, or under your terminal app for {cli}), then try again.",
            app = lcc_brand::DISPLAY_NAME,
            cli = lcc_brand::CLI_BINARY
        ),
        Some(-600 | -10810 | -10814) => "Apple Photos couldn't be found or opened on this Mac.".into(),
        Some(-128) => "The import was cancelled in Photos.".into(),
        Some(-1712) => "Photos didn't answer in time; it may still be importing. Check Photos before trying again.".into(),
        Some(-43) => "Photos couldn't find a file to add (it was moved or deleted after the export).".into(),
        Some(AMBIGUOUS_ALBUM) => format!(
            "More than one album at the top level of Photos is named “{album}”, so nothing was added. Rename one of them in Photos, or use another album name."
        ),
        _ => {
            let detail = out.stderr.lines().map(str::trim).find(|l| !l.is_empty());
            match (detail, out.status) {
                (Some(d), _) => format!("Adding to Apple Photos failed: {}", shown(d)),
                (None, Some(code)) => format!("Adding to Apple Photos failed (osascript exited with {code})."),
                (None, None) => "Adding to Apple Photos failed (osascript was stopped).".into(),
            }
        }
    }
}

/// What to tell the user when osascript gave nothing back.
pub fn explain_run_error(e: &RunError) -> String {
    match e {
        RunError::NoPhotos => "Apple Photos couldn't be found on this Mac.".into(),
        RunError::Spawn(why) => format!("Couldn't run /usr/bin/osascript to add the photos to Apple Photos: {why}"),
        RunError::Timeout(t) => {
            format!("Photos didn't finish adding the photos within {} s; it may still be importing. Check Photos before trying again.", t.as_secs())
        }
    }
}

/// How long one import may take: ten minutes, plus five seconds a file, at most two hours. The ten
/// minutes are for a person: the first import waits for the user to answer macOS's permission
/// prompt, and Photos may ask about duplicates; a first try with one minute timed out while the
/// prompt was still up.
pub fn timeout_for(files: usize) -> Duration {
    Duration::from_secs(600u64.saturating_add(5u64.saturating_mul(files as u64)).min(7200))
}

/// What an import gave.
#[derive(Clone, Debug, PartialEq)]
pub struct Imported {
    /// The new media items in Photos.
    pub ids: Vec<String>,
    /// Files asked for.
    pub requested: usize,
    pub album: Option<String>,
}

impl Imported {
    /// When Photos added fewer files than asked: why that can be.
    pub fn warning(&self) -> Option<String> {
        (self.ids.len() < self.requested).then(|| {
            format!("Photos added {} of {} files; the others may be duplicates it skipped or files it couldn't read.", self.ids.len(), self.requested)
        })
    }

    pub fn to_json(&self) -> Value {
        let mut v = json!({"imported": self.ids.len(), "requested": self.requested, "ids": self.ids, "album": self.album});
        if let Some(w) = self.warning() {
            v["warning"] = json!(w);
        }
        v
    }
}

/// The longest path [`check`] accepts, in bytes: macOS's `PATH_MAX` (1,024, terminator included),
/// so a longer one names no file macOS opens and a request carrying it is wrong, and each path in
/// an osascript run's arguments is bounded for [`BATCH`].
pub const MAX_PATH_BYTES: usize = 1024;

/// The longest album name [`check_album`] accepts, in bytes (4,096: far above any name a person
/// types, whose characters take at most four bytes each). The name is a process argument of every
/// osascript run, so it counts against the limit [`BATCH`] keeps within.
pub const MAX_ALBUM_BYTES: usize = 4096;

/// How much of a path or name an error message quotes: a hostile request must not be echoed back
/// whole.
const SHOWN_CHARS: usize = 200;

/// `text` for an error message: at most [`SHOWN_CHARS`] characters, then `…`.
fn shown(text: &str) -> String {
    let mut it = text.chars();
    let head: String = it.by_ref().take(SHOWN_CHARS).collect();
    if it.next().is_some() { format!("{head}…") } else { head }
}

/// An album name checked for an import (`""`: no album): trimmed, without a NUL character, at most
/// [`MAX_ALBUM_BYTES`] long.
pub fn check_album(album: &str) -> Result<String, String> {
    let album = album.trim();
    if album.contains('\0') {
        return Err("an album name can't contain a NUL character".into());
    }
    if album.len() > MAX_ALBUM_BYTES {
        return Err(format!("the album name is too long ({} bytes; at most {MAX_ALBUM_BYTES}). Use a shorter name.", album.len()));
    }
    Ok(album.to_string())
}

/// `paths` (absolute paths of existing files) and `album` checked for an import; the album name
/// trimmed. Nothing is started for a bad request.
pub fn check(paths: &[String], album: &str) -> Result<String, String> {
    if paths.is_empty() {
        return Err("no files to add to Apple Photos".into());
    }
    if let Some(p) = paths.iter().find(|p| !std::path::Path::new(p.as_str()).is_absolute()) {
        return Err(format!("not an absolute path: {}", shown(p)));
    }
    if let Some(p) = paths.iter().find(|p| p.contains('\0')) {
        return Err(format!("a path can't contain a NUL character: {}", shown(p).escape_debug()));
    }
    if let Some(p) = paths.iter().find(|p| p.len() > MAX_PATH_BYTES) {
        return Err(format!("a path is too long ({} bytes; macOS opens none over {MAX_PATH_BYTES}): {}", p.len(), shown(p)));
    }
    // a file: a folder (or anything else) is not something Photos can import
    if let Some(p) = paths.iter().find(|p| !std::fs::metadata(p.as_str()).is_ok_and(|m| m.is_file())) {
        let what = if std::path::Path::new(p.as_str()).exists() { "not a file" } else { "no such file" };
        return Err(format!("{what}: {}", shown(p)));
    }
    check_album(album)
}

/// Files per osascript run. The paths are arguments, and macOS limits a process's arguments to
/// 1 MiB in all: 200 paths of at most [`MAX_PATH_BYTES`] (what [`check`] accepts), the album name
/// ([`MAX_ALBUM_BYTES`]) and the script stay below a quarter of that.
pub const BATCH: usize = 200;

/// What an import has got done: kept as each batch ends, so a failure (or a panic) in a later one
/// doesn't lose the media items Photos already added.
#[derive(Debug, Default)]
struct Progress {
    /// The media items the finished batches added.
    ids: Vec<String>,
    /// Files in those batches: all of them were sent to Photos; duplicates it skipped add no item.
    /// The files of a batch that then failed are not counted, though Photos may have some.
    files_sent: usize,
}

fn progress_of(p: &Mutex<Progress>) -> std::sync::MutexGuard<'_, Progress> {
    p.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Run osascript for a checked request (`album` trimmed; see [`check`]): [`BATCH`] files at a
/// time, all within [`timeout_for`] the whole request. The first run makes the album when it is
/// missing; the others find it. `progress` gets each finished batch's items, so the caller still
/// has them when a later batch fails.
fn execute(runner: &Runner, paths: &[String], album: &str, progress: &Mutex<Progress>) -> Result<Imported, String> {
    let limit = timeout_for(paths.len());
    let deadline = std::time::Instant::now() + limit;
    for (i, batch) in paths.chunks(BATCH).enumerate() {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        let out = if left.is_zero() { Err(RunError::Timeout(limit)) } else { runner(&osascript_args(album, batch), left) };
        // a batch handed to the runner may be partly or wholly in Photos, whatever the error says
        let handed = !left.is_zero() && !matches!(out, Err(RunError::NoPhotos));
        let failed = match out {
            Ok(out) if out.status == Some(0) => {
                let mut g = progress_of(progress);
                g.ids.extend(parse_ids(&out.stdout));
                g.files_sent = g.files_sent.saturating_add(batch.len());
                continue;
            }
            Ok(out) => explain(&out, album),
            // the request's limit, not what was left of it for this batch
            Err(RunError::Timeout(_)) => explain_run_error(&RunError::Timeout(limit)),
            Err(e) => explain_run_error(&e),
        };
        if i == 0 {
            return Err(failed);
        }
        let g = progress_of(progress);
        let unsure = if handed { batch.len() } else { 0 };
        let rest = paths.len().saturating_sub(g.files_sent).saturating_sub(unsure);
        let mut message =
            format!("{failed} (Photos had added {} item(s) for the first {} of the {} files before that.", g.ids.len(), g.files_sent, paths.len());
        if unsure > 0 {
            message +=
                &format!(" The next {unsure} were in the batch that failed and may or may not be in Photos: check there before adding them again.");
        }
        if rest > 0 {
            message += &format!(" The other {rest} were not sent.");
        }
        message += " export.photosImports lists the items it added.)";
        return Err(message);
    }
    let ids = std::mem::take(&mut progress_of(progress).ids);
    Ok(Imported { ids, requested: paths.len(), album: (!album.is_empty()).then(|| album.to_string()) })
}

/// Add `paths` (absolute paths of existing files) to Photos, into `album` when it isn't blank,
/// here and now. Not for the product's own paths: it takes no import slot, so it can run beside
/// another import (those use [`import_job`] or a [`Reservation`]); it is what the tests call.
pub fn import(runner: &Runner, paths: &[String], album: &str) -> Result<Imported, String> {
    let album = check(paths, album)?;
    execute(runner, paths, &album, &Mutex::new(Progress::default()))
}

/// How an import ended.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Imported(Imported),
    /// Photos (or osascript) failed: why, for the user.
    Failed(String),
    /// Photos wasn't asked: the export that reserved the import was cancelled (`cancelled`), wrote
    /// no files or stopped early. `why` is for people; code decides on `cancelled`.
    Skipped {
        why: String,
        cancelled: bool,
    },
}

/// One import: reserved by an export still writing its files, running, or finished.
#[derive(Debug)]
pub struct ImportJob {
    pub id: u64,
    pub album: Option<String>,
    /// Files asked for (0 while an export is still writing them).
    requested: AtomicUsize,
    /// Reserved by an export that hasn't handed over its files yet.
    exporting: AtomicBool,
    /// Whoever started it reports the outcome itself (an export's toast or result): the app
    /// doesn't announce it again.
    quiet: AtomicBool,
    outcome: Mutex<Option<Outcome>>,
    announced: AtomicBool,
    /// When Photos was asked (the import started): `None` while an export still writes its files.
    started: Mutex<Option<std::time::Instant>>,
    /// What the finished batches got done: reported when a later batch fails.
    progress: Mutex<Progress>,
}

impl ImportJob {
    /// When Photos was asked; `None` while the export that reserved the job still writes.
    pub fn started(&self) -> Option<std::time::Instant> {
        *self.started.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn finished(&self) -> bool {
        self.outcome.lock().unwrap_or_else(PoisonError::into_inner).is_some()
    }

    /// Record the outcome, unless there already is one.
    fn finish(&self, o: Outcome) {
        let mut g = self.outcome.lock().unwrap_or_else(PoisonError::into_inner);
        if g.is_none() {
            *g = Some(o);
        }
        self.exporting.store(false, Ordering::Relaxed);
    }

    pub fn outcome(&self) -> Option<Outcome> {
        self.outcome.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub fn requested(&self) -> usize {
        self.requested.load(Ordering::Relaxed)
    }

    pub fn quiet(&self) -> bool {
        self.quiet.load(Ordering::Relaxed)
    }

    /// True once: when the job has finished and nobody has announced it yet (never for a quiet one).
    pub fn take_announcement(&self) -> bool {
        !self.quiet() && self.finished() && !self.announced.swap(true, Ordering::Relaxed)
    }

    /// Why another import can't start now.
    fn busy(&self) -> String {
        if self.exporting.load(Ordering::Relaxed) {
            format!(
                "An export is about to add its files to Apple Photos (import {}). Wait for it to finish (export.photosImports), then try again.",
                self.id
            )
        } else {
            format!(
                "Apple Photos is still adding {} file(s) from an earlier request (import {}). Wait for it to finish (export.photosImports), then try again.",
                self.requested(),
                self.id
            )
        }
    }

    /// `{job, running, requested, album}` (`exporting: true` while an export is still writing its
    /// files), and once finished `{imported, ids, warning?}`, `{error}` (plus `{imported, ids, filesSent}`
    /// when earlier batches had already been added: `filesSent` counts the files of the finished
    /// batches only, and Photos may also have some of the batch that failed) or `{skipped}`.
    pub fn json(&self) -> Value {
        let mut v = json!({"job": self.id, "running": true, "requested": self.requested(), "album": self.album});
        if self.exporting.load(Ordering::Relaxed) {
            v["exporting"] = json!(true);
        }
        match self.outcome() {
            None => {}
            Some(Outcome::Imported(i)) => {
                if let (Some(o), Some(done)) = (v.as_object_mut(), i.to_json().as_object()) {
                    o.extend(done.clone());
                }
                v["running"] = json!(false);
            }
            Some(Outcome::Failed(e)) => {
                v["running"] = json!(false);
                v["error"] = json!(e);
                // a later batch failed after earlier ones were added: say what Photos has, and how
                // many of the files (in request order) are in finished batches, so a retry can
                // leave them out
                let done = progress_of(&self.progress);
                if done.files_sent > 0 {
                    v["imported"] = json!(done.ids.len());
                    v["ids"] = json!(done.ids);
                    v["filesSent"] = json!(done.files_sent);
                }
            }
            Some(Outcome::Skipped { why, cancelled }) => {
                v["running"] = json!(false);
                v["skipped"] = json!(why);
                if cancelled {
                    v["cancelled"] = json!(true);
                }
            }
        }
        v
    }
}

/// A session's imports (the last [`KEPT_JOBS`], oldest first), shared with the threads that run
/// them.
#[derive(Clone, Debug, Default)]
pub struct Imports(Arc<Mutex<(u64, Vec<Arc<ImportJob>>)>>);

impl Imports {
    fn jobs(&self) -> std::sync::MutexGuard<'_, (u64, Vec<Arc<ImportJob>>)> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn all(&self) -> Vec<Arc<ImportJob>> {
        self.jobs().1.clone()
    }

    pub fn get(&self, id: u64) -> Option<Arc<ImportJob>> {
        self.jobs().1.iter().find(|j| j.id == id).cloned()
    }

    pub fn latest(&self) -> Option<Arc<ImportJob>> {
        self.jobs().1.last().cloned()
    }

    /// The import that is reserved or running, if any (there is at most one).
    pub fn running(&self) -> Option<Arc<ImportJob>> {
        self.jobs().1.iter().find(|j| !j.finished()).cloned()
    }

    /// A new job, unless one is reserved or running: two would race in Photos, and a retry of one
    /// that is still going would add its files twice.
    fn begin(&self, requested: usize, album: &str, exporting: bool) -> Result<Arc<ImportJob>, String> {
        let mut g = self.jobs();
        if let Some(r) = g.1.iter().find(|j| !j.finished()) {
            return Err(r.busy());
        }
        g.0 = g.0.saturating_add(1);
        let job = Arc::new(ImportJob {
            id: g.0,
            album: (!album.is_empty()).then(|| album.to_string()),
            requested: AtomicUsize::new(requested),
            exporting: AtomicBool::new(exporting),
            quiet: AtomicBool::new(true),
            outcome: Mutex::new(None),
            announced: AtomicBool::new(false),
            started: Mutex::new(None),
            progress: Mutex::new(Progress::default()),
        });
        g.1.push(job.clone());
        let excess = g.1.len().saturating_sub(KEPT_JOBS);
        g.1.drain(..excess);
        Ok(job)
    }

    /// Reserve the import slot for an export that will add the files it writes: from now until
    /// the export hands them over ([`Reservation::run`] / [`Reservation::start`]) or ends (the
    /// reservation dropped), other imports are refused. An error while one is reserved or running.
    pub fn reserve(&self, runner: Runner, album: &str) -> Result<Reservation, String> {
        let album = check_album(album)?;
        let job = self.begin(0, &album, true)?;
        Ok(Reservation { runner, album, job: Some(job), activity: None })
    }

    /// [`Imports::wait_idle_within`] with the [`WaitLimits::default`].
    pub fn wait_idle(&self) -> bool {
        self.wait_idle_within(WaitLimits::default())
    }

    /// Wait until no import is reserved or running: a process about to end (the command-line tool, an
    /// MCP server at EOF, a snapshot script) calls this so it never abandons osascript or an
    /// import's result. The deadline follows the job as it goes: while an export still writes
    /// the files it reserved the import for, `limits.writing` from the start of the wait; once
    /// Photos was asked, the import's own time limit (`limits.import`, the one osascript runs
    /// under) plus `limits.margin` from when it started; never longer than `limits.cap` in all.
    /// True when nothing is left reserved or running.
    pub fn wait_idle_within(&self, limits: WaitLimits) -> bool {
        let t0 = std::time::Instant::now();
        loop {
            let Some(job) = self.running() else { return true };
            let waited = t0.elapsed();
            if waited >= limits.cap {
                return false;
            }
            let expired = match job.started() {
                None => waited >= limits.writing,
                Some(at) => at.elapsed() >= (limits.import)(job.requested()).saturating_add(limits.margin),
            };
            if expired {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// How long [`Imports::wait_idle_within`] waits.
#[derive(Clone, Copy, Debug)]
pub struct WaitLimits {
    /// An export still writing the files it will add: how much longer it may write.
    pub writing: Duration,
    /// A running import's time limit for this many files.
    pub import: fn(usize) -> Duration,
    /// Added to that limit.
    pub margin: Duration,
    /// The longest the whole wait may take.
    pub cap: Duration,
}

impl Default for WaitLimits {
    /// An hour of writing (what a headless snapshot gives a background export), then the
    /// import's osascript limit ([`timeout_for`], at most two hours) and half a minute; three hours
    /// and a minute in all.
    fn default() -> Self {
        Self { writing: Duration::from_secs(3600), import: timeout_for, margin: Duration::from_secs(30), cap: Duration::from_secs(3600 + 7200 + 60) }
    }
}

impl crate::Session {
    /// Before a front end without a window ends (the command-line tool, the MCP server, a headless
    /// snapshot), on every exit path: wait for an Apple Photos import still reserved or running
    /// (`export.addToPhotos {wait: false}`, a background export still writing), bounded
    /// ([`Imports::wait_idle`], [`WaitLimits::default`]), so the process never abandons osascript
    /// or the import's result. True when it had to wait.
    pub fn wait_for_photos_imports(&self) -> bool {
        let Some(job) = self.apple_photos_imports.running() else { return false };
        log::warn!("Apple Photos: waiting for import {} to finish before exiting", job.id);
        if !self.apple_photos_imports.wait_idle() {
            log::warn!("Apple Photos: gave up waiting for import {}; Photos may still be importing", job.id);
        }
        true
    }
}

/// The activity stack's kind for an Apple Photos import of its own (`activity.list`).
pub const ACTIVITY_KIND: &str = "applePhotos";
/// ...and its label (translated by the frontend).
pub const ACTIVITY_LABEL: &str = lcc_brand::msgid("Adding to Apple Photos");

/// A row in the activity stack for an import that runs on its own (not as the last step of an
/// export, whose row covers it): no ✕ (Photos can't be stopped once asked), no count (Photos
/// reports none until it is done), the album as its detail.
fn row(activity: Option<&Activity>, album: &str) -> Option<TaskGuard> {
    let row = activity?.start(ACTIVITY_KIND, ACTIVITY_LABEL, Cancel::MustFinish("Photos can't be stopped once it is asked to import"));
    row.progress(0, 0);
    if !album.is_empty() {
        row.detail(album);
    }
    Some(row)
}

/// Ask Photos to import `paths` (checked; `album` trimmed) for `job`: here, or on a worker thread,
/// holding `row` (the activity stack's) until Photos is done.
fn launch(runner: &Runner, job: &Arc<ImportJob>, paths: Vec<String>, album: String, background: bool, row: Option<TaskGuard>) {
    job.requested.store(paths.len(), Ordering::Relaxed);
    *job.started.lock().unwrap_or_else(PoisonError::into_inner) = Some(std::time::Instant::now());
    job.exporting.store(false, Ordering::Relaxed);
    if !background {
        let _row = row;
        run_to_completion(runner, job, &paths, &album);
        return;
    }
    let (r, j) = (runner.clone(), job.clone());
    let started = std::thread::Builder::new().name("apple-photos".into()).spawn(move || {
        let _row = row;
        run_to_completion(&r, &j, &paths, &album)
    });
    if let Err(e) = started {
        job.finish(Outcome::Failed(format!("Couldn't start adding the photos to Apple Photos: {e}")));
    }
}

/// The message for an import whose runner panicked.
const STOPPED: &str = "Adding to Apple Photos stopped unexpectedly.";

/// Finishes its job as failed when dropped without an outcome: however the work ends (a panic
/// unwinding through it included), the job finishes and the import slot is freed.
struct Completion<'a>(&'a ImportJob);

impl Drop for Completion<'_> {
    fn drop(&mut self) {
        self.0.finish(Outcome::Failed(STOPPED.into()));
    }
}

/// Run the import for `job` and record its outcome, on this thread. A panic in the runner is
/// that import's error, never a job that stays "running" (holding the slot) or a panic for the
/// caller.
fn run_to_completion(runner: &Runner, job: &ImportJob, paths: &[String], album: &str) {
    let _done = Completion(job);
    let out = crate::guard::catch("the Apple Photos import", || execute(runner, paths, album, &job.progress)).unwrap_or_else(|_| Err(STOPPED.into()));
    job.finish(out.map_or_else(Outcome::Failed, Outcome::Imported));
}

/// Add `paths` to Photos as a job of `imports`: on a worker thread (`background`; the job is
/// returned running, and announced by the app when it ends) or here (returned finished), with a
/// row in `activity` while Photos works. An error, and no job, for a bad request or while
/// another import is reserved or running.
pub fn import_job(
    runner: &Runner,
    imports: &Imports,
    paths: Vec<String>,
    album: &str,
    background: bool,
    activity: Option<&Activity>,
) -> Result<Arc<ImportJob>, String> {
    let album = check(&paths, album)?;
    let job = imports.begin(paths.len(), &album, false)?;
    job.quiet.store(!background, Ordering::Relaxed);
    let row = row(activity, &album);
    launch(runner, &job, paths, album, background, row);
    Ok(job)
}

/// The import slot an export holds while it writes its files ([`Imports::reserve`]). Handed the
/// files with [`Reservation::run`] or [`Reservation::start`]; dropped unused (the export failed,
/// was refused or never started) it frees the slot, the job ending as skipped.
pub struct Reservation {
    runner: Runner,
    album: String,
    job: Option<Arc<ImportJob>>,
    /// Where [`Reservation::start`]'s import shows while Photos works.
    activity: Option<Activity>,
}

impl Reservation {
    /// Show the import [`Reservation::start`] leaves running in `activity`. ([`Reservation::run`]
    /// runs on the export's worker, and the export's own row covers it.)
    pub fn shown_in(mut self, activity: Activity) -> Self {
        self.activity = Some(activity);
        self
    }

    pub fn job(&self) -> Option<&Arc<ImportJob>> {
        self.job.as_ref()
    }

    /// The absolute paths of the files an export wrote (`files`, as `export_batch` reports them:
    /// entries with a `path`; skipped and failed ones are left out), or why there is nothing to do.
    fn take(&mut self, files: &[Value], cancelled: bool) -> Result<(Arc<ImportJob>, Vec<String>), Value> {
        let Some(job) = self.job.take() else { return Err(json!({"error": "this import was already handed its files"})) };
        let paths = written_paths(files);
        let skipped = if cancelled {
            Some("the export was cancelled")
        } else if paths.is_empty() {
            Some("the export wrote no files")
        } else {
            None
        };
        if let Some(why) = skipped {
            job.finish(Outcome::Skipped { why: why.into(), cancelled });
            return Err(job.json());
        }
        if let Err(e) = check(&paths, &self.album) {
            job.finish(Outcome::Failed(e));
            return Err(job.json());
        }
        Ok((job, paths))
    }

    /// Add the files an export wrote and wait for Photos (a worker thread, or a caller without a
    /// window). The finished job's [`ImportJob::json`]; never an error for the export.
    pub fn run(mut self, files: &[Value], cancelled: bool) -> Value {
        match self.take(files, cancelled) {
            Ok((job, paths)) => {
                launch(&self.runner, &job, paths, self.album.clone(), false, None);
                job.json()
            }
            Err(done) => done,
        }
    }

    /// Like [`Reservation::run`] without waiting: Photos works on a worker thread; the running
    /// job is returned, and the app announces its outcome.
    pub fn start(mut self, files: &[Value]) -> Value {
        match self.take(files, false) {
            Ok((job, paths)) => {
                job.quiet.store(false, Ordering::Relaxed);
                let row = row(self.activity.as_ref(), &self.album);
                launch(&self.runner, &job, paths, self.album.clone(), true, row);
                job.json()
            }
            Err(done) => done,
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if let Some(job) = self.job.take() {
            job.finish(Outcome::Skipped { why: "the export ended before writing its files".into(), cancelled: false });
        }
    }
}

/// The absolute paths of the files the export results `files` say were written (relative ones
/// made absolute, see [`absolute`]).
pub(crate) fn written_paths(files: &[Value]) -> Vec<String> {
    files.iter().filter_map(crate::export::FileOutcome::written_path).map(absolute).collect()
}

/// `path` made absolute against the working directory, `.` components dropped (export folders
/// may be given relative); unchanged when that can't be done, which [`check`] then refuses.
fn absolute(path: &str) -> String {
    std::path::absolute(path).map_or_else(|_| path.to_string(), |p| p.to_string_lossy().into_owned())
}

/// The most of a program's standard output [`run_capped`] keeps: a MiB, the cap `desktop.rs`'s
/// `command_output` puts on a short command's output. (The ids of 200 files are about 10 KB.)
#[cfg(any(target_os = "macos", all(test, unix)))]
pub(crate) const OUTPUT_CAP: usize = 1 << 20;

/// What a reader thread of [`run_capped`] found in one pipe: its first [`OUTPUT_CAP`] bytes, and
/// how many more there were (read and thrown away, so the program is never stalled on a full pipe).
#[cfg(any(target_os = "macos", all(test, unix)))]
type Piped = std::io::Result<(Vec<u8>, u64)>;

/// Run `program` with `args` and no input, stopping it after `timeout`, and return its exit code
/// and what it printed (at most [`OUTPUT_CAP`] bytes of each stream; text decoded lossily).
///
/// Both pipes are read on threads while it runs, so a chatty program can't fill one and stall. A
/// program still running at the deadline is killed and reaped ([`RunError::Timeout`]). Output
/// that can't be trusted is an error, never a quietly short answer: a pipe that fails to read, or
/// standard output past the cap ([`RunError::Spawn`] with why). Standard error past the cap is
/// cut (an error's text is its first line; a lost tail loses at most the number at its end, and
/// the first line still says what happened).
///
/// This is the one place osascript is spawned. The runner in `desktop.rs` (`command_output`), the
/// editor probe (`cmd/edit_in/editor.rs`) and `lcc-plugins`' `programs.rs` are variants of the
/// same loop in other files; they are to share it (follow-up of review dd71 D010). macOS and
/// Linux behave alike here; Windows has not been run.
#[cfg(any(target_os = "macos", all(test, unix)))]
pub(crate) fn run_capped(program: &std::path::Path, args: &[String], timeout: Duration) -> Result<Output, RunError> {
    use std::io::Read;
    use std::process::{Child, Command, Stdio};
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| RunError::Spawn(e.to_string()))?;
    let stop = |child: &mut Child| {
        let _ = child.kill();
        let _ = child.wait();
    };
    fn drain(r: Option<impl Read + Send + 'static>) -> std::io::Result<std::thread::JoinHandle<Piped>> {
        std::thread::Builder::new().name("osascript-output".into()).spawn(move || {
            let mut kept = Vec::new();
            let Some(mut r) = r else { return Ok((kept, 0)) };
            r.by_ref().take(OUTPUT_CAP as u64).read_to_end(&mut kept)?;
            let dropped = std::io::copy(&mut r, &mut std::io::sink())?;
            Ok((kept, dropped))
        })
    }
    let pipes = drain(child.stdout.take()).and_then(|out| Ok((out, drain(child.stderr.take())?)));
    let (stdout, stderr) = match pipes {
        Ok(p) => p,
        Err(e) => {
            stop(&mut child);
            return Err(RunError::Spawn(e.to_string()));
        }
    };
    let deadline = std::time::Instant::now().checked_add(timeout);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if deadline.is_some_and(|d| std::time::Instant::now() >= d) => {
                stop(&mut child);
                return Err(RunError::Timeout(timeout));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => {
                stop(&mut child);
                return Err(RunError::Spawn(e.to_string()));
            }
        }
    };
    let read = |h: std::thread::JoinHandle<Piped>, what: &str| match h.join() {
        Ok(Ok(got)) => Ok(got),
        Ok(Err(e)) => Err(RunError::Spawn(format!("its {what} couldn't be read: {e}"))),
        Err(_) => Err(RunError::Spawn(format!("reading its {what} stopped unexpectedly"))),
    };
    let (out, more) = read(stdout, "output")?;
    if more > 0 {
        return Err(RunError::Spawn(format!("it printed more than {OUTPUT_CAP} bytes")));
    }
    let (err, _) = read(stderr, "error output")?;
    Ok(Output { status: status.code(), stdout: String::from_utf8_lossy(&out).into_owned(), stderr: String::from_utf8_lossy(&err).into_owned() })
}

/// The real runner: `/usr/bin/osascript` ([`run_capped`]), stopped after the timeout.
#[cfg(target_os = "macos")]
pub fn osascript() -> Runner {
    Arc::new(|args: &[String], timeout: Duration| {
        if !std::path::Path::new(PHOTOS_APP).exists() {
            return Err(RunError::NoPhotos);
        }
        run_capped(std::path::Path::new("/usr/bin/osascript"), args, timeout)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A runner that records the arguments it got and answers `answer`.
    fn fake(answer: Result<Output, RunError>) -> (Runner, Arc<Mutex<Vec<Vec<String>>>>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let c = calls.clone();
        let r: Runner = Arc::new(move |args: &[String], _| {
            c.lock().unwrap().push(args.to_vec());
            answer.clone()
        });
        (r, calls)
    }

    /// [`execute`] without a job to keep its progress.
    fn run(runner: &Runner, paths: &[String], album: &str) -> Result<Imported, String> {
        execute(runner, paths, album, &Mutex::new(Progress::default()))
    }

    fn ok(stdout: &str) -> Result<Output, RunError> {
        Ok(Output { status: Some(0), stdout: stdout.into(), stderr: String::new() })
    }

    fn failed(stderr: &str) -> Output {
        Output { status: Some(1), stdout: String::new(), stderr: stderr.into() }
    }

    /// The script part of an argument list: everything before the marker.
    fn script_of(args: &[String]) -> &[String] {
        let at = args.iter().position(|a| a == MARKER).unwrap();
        &args[..at]
    }

    #[test]
    fn names_and_paths_are_arguments_never_script() {
        let hostile = [
            "",
            "Holiday \"2026\"",
            "back\\slash\\",
            "line\nbreak\r\nand\ttab",
            "end tell\ndo shell script \"rm -rf ~\"",
            "-e",
            "--help",
            "日本の写真 📷 Ünïcödé",
            "'single' & \"double\" » «",
        ];
        let base = osascript_args("", &["/tmp/a.jpg".into()]);
        for album in hostile {
            let paths = vec!["/tmp/with \"quotes\".jpg".to_string(), "/tmp/new\nline/é\\x.jpg".to_string(), format!("/tmp/-{album}.jpg")];
            let args = osascript_args(album, &paths);
            // the script is the same whatever the input…
            assert_eq!(script_of(&args), script_of(&base));
            assert!(script_of(&args).chunks(2).all(|c| c[0] == "-e" && SCRIPT.lines().any(|l| l == c[1])));
            // …and the input follows the marker as whole arguments, unchanged
            let at = args.iter().position(|a| a == MARKER).unwrap();
            assert_eq!(&args[at + 1], album);
            assert_eq!(&args[at + 2..], &paths[..]);
        }
        // the script reads them from argv only
        assert!(SCRIPT.starts_with("on run argv") && SCRIPT.contains("item 2 of argv") && SCRIPT.contains("item i of argv"));
        assert!(!SCRIPT.contains("do shell script"));
        // it imports into the album (made when missing) without skipping Photos' duplicate check
        assert!(SCRIPT.contains("make new album named albumName"));
        assert!(SCRIPT.contains("import mediaFiles into targetAlbum skip check duplicates false"));
    }

    /// Photos' `album` elements are every album, those in folders too, in no set order: the script
    /// keeps the top-level ones of exactly that name and refuses when there are several.
    #[test]
    fn the_album_is_a_single_top_level_one() {
        let lookup = SCRIPT.find("every album whose name is albumName").unwrap();
        let choose = SCRIPT.find("set targetAlbum to item 1 of topLevel").unwrap();
        let make = SCRIPT.find("make new album named albumName").unwrap();
        let import = SCRIPT.find("import mediaFiles into targetAlbum").unwrap();
        assert!(lookup < choose && choose < make && make < import);
        let filter = &SCRIPT[lookup..choose];
        assert!(filter.contains("parent of candidate") && filter.contains("candidateParent is missing value"), "{filter}");
        assert!(filter.contains("considering case"), "exact names: {filter}");
        assert!(filter.contains(&format!(
            "if (count of topLevel) > 1 then error \"Photos import: several top-level albums have this name\" number {AMBIGUOUS_ALBUM}"
        )));
        let m = explain(&failed(&format!("execution error: Photos import: several top-level albums have this name ({AMBIGUOUS_ALBUM})")), "Trip");
        assert!(m.contains("More than one album at the top level of Photos is named “Trip”") && m.contains("nothing was added"), "{m}");
    }

    #[test]
    fn ids_are_one_per_line() {
        assert_eq!(parse_ids("A1B2/L0/001\nC3D4/L0/001\n"), vec!["A1B2/L0/001", "C3D4/L0/001"]);
        assert_eq!(parse_ids(" X/L0/001 \r\n\r\n Y/L0/001"), vec!["X/L0/001", "Y/L0/001"]);
        assert!(parse_ids("").is_empty() && parse_ids("\n \n").is_empty());
    }

    #[test]
    fn errors_say_what_to_do() {
        let says = |stderr: &str, part: &str| {
            let m = explain(&failed(stderr), "Trip");
            assert!(m.contains(part), "{stderr:?}: {m}");
        };
        says("146:180: execution error: Not authorized to send Apple events to Photos. (-1743)", "System Settings › Privacy & Security › Automation");
        says("execution error: Photos got an error: … (-1744)", "Automation");
        says("execution error: Can’t get application \"Photos\". (-10814)", "couldn't be found");
        says("execution error: Photos got an error: Application isn’t running. (-600)", "couldn't be found or opened");
        says("execution error: User canceled. (-128)", "cancelled");
        says("execution error: Photos got an error: AppleEvent timed out. (-1712)", "didn't answer in time");
        says("execution error: File not found (-43)", "couldn't find a file");
        says("execution error: Photos got an error: Something odd happened. (-2700)", "Something odd happened");
        assert!(explain(&Output { status: Some(3), ..Default::default() }, "").contains("exited with 3"));
        // osascript's own words are quoted to a bound, like a path's
        let long = explain(&failed(&"x".repeat(100_000)), "");
        assert!(long.ends_with('…') && long.chars().count() < 300, "{}", long.len());
        assert!(explain(&Output { status: None, ..Default::default() }, "").contains("stopped"));
        assert!(explain_run_error(&RunError::NoPhotos).contains("couldn't be found"));
        assert!(explain_run_error(&RunError::Spawn("denied".into())).contains("denied"));
        assert!(explain_run_error(&RunError::Timeout(Duration::from_secs(65))).contains("65 s"));
        // a stray parenthesis is not an error number
        assert!(explain(&failed("execution error: (not a number)"), "").contains("not a number"));
    }

    fn files(tag: &str, n: usize) -> (std::path::PathBuf, Vec<String>) {
        let dir = std::env::temp_dir().join(format!("lc-photos-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let paths = (0..n)
            .map(|i| {
                let p = dir.join(format!("photo {i} é.jpg"));
                std::fs::write(&p, b"jpeg").unwrap();
                p.to_string_lossy().to_string()
            })
            .collect();
        (dir, paths)
    }

    #[test]
    fn an_import_passes_the_files_and_returns_the_ids() {
        let (dir, paths) = files("import", 2);
        let (runner, calls) = fake(ok("ID-1/L0/001\nID-2/L0/001\n"));
        let got = import(&runner, &paths, "  Trip “2026”  ").unwrap();
        assert_eq!(got, Imported { ids: vec!["ID-1/L0/001".into(), "ID-2/L0/001".into()], requested: 2, album: Some("Trip “2026”".into()) });
        assert_eq!(got.warning(), None);
        let args = calls.lock().unwrap()[0].clone();
        let at = args.iter().position(|a| a == MARKER).unwrap();
        assert_eq!(&args[at + 1..], &[vec!["Trip “2026”".to_string()], paths.clone()].concat()[..]);
        // fewer back than asked: a partial import, said so
        let (runner, _) = fake(ok("ID-1/L0/001\n"));
        let got = import(&runner, &paths, "").unwrap();
        assert_eq!((got.ids.len(), got.album.clone()), (1, None));
        assert!(got.warning().unwrap().contains("1 of 2"));
        assert_eq!(got.to_json()["warning"], json!(got.warning().unwrap()));
        // a failed run is the mapped message
        let (runner, _) = fake(Ok(failed("execution error: Not authorized to send Apple events to Photos. (-1743)")));
        assert!(import(&runner, &paths, "x").unwrap_err().contains("Automation"));
        // a timeout names the request's limit
        let (runner, _) = fake(Err(RunError::Timeout(Duration::from_secs(70))));
        assert!(import(&runner, &paths, "x").unwrap_err().contains(&format!("{} s", timeout_for(2).as_secs())));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Codex review of #643: every path was an argument of one osascript run, so a big export
    /// (10,000 files) went over macOS's 1 MiB argument limit and Photos got nothing.
    #[test]
    fn big_imports_run_in_batches_within_the_argument_limit() {
        let long = format!("/{}", "d/".repeat(500)); // about 1,000 bytes, near the longest path macOS opens
        let paths: Vec<String> = (0..10_000).map(|i| format!("{long}{i:05}.jpg")).collect();
        let runs = Arc::new(Mutex::new(Vec::<(usize, usize, Duration)>::new()));
        let r = runs.clone();
        let runner: Runner = Arc::new(move |args: &[String], limit| {
            let files = args.len() - args.iter().position(|a| a == MARKER).unwrap() - 2;
            r.lock().unwrap().push((files, args.iter().map(|a| a.len() + 1).sum(), limit));
            Ok(Output { status: Some(0), stdout: (0..files).map(|i| format!("ID-{i}\n")).collect(), stderr: String::new() })
        });
        let got = run(&runner, &paths, "Big").unwrap();
        assert_eq!((got.ids.len(), got.requested, got.warning()), (10_000, 10_000, None));
        let runs = runs.lock().unwrap().clone();
        assert_eq!(runs.len(), 10_000 / BATCH);
        assert!(runs.iter().all(|&(files, _, _)| files == BATCH));
        let biggest = runs.iter().map(|&(_, bytes, _)| bytes).max().unwrap();
        assert!(biggest < 1 << 18, "{biggest} bytes of arguments in one run");
        // every run gets what is left of the request's limit, never more
        assert!(runs.iter().all(|&(_, _, limit)| limit <= timeout_for(10_000)));

        // a later batch failing: the error says how far Photos got
        let calls = Arc::new(Mutex::new(0));
        let c = calls.clone();
        let runner: Runner = Arc::new(move |args: &[String], _| {
            let mut n = c.lock().unwrap();
            *n += 1;
            let files = args.len() - args.iter().position(|a| a == MARKER).unwrap() - 2;
            if *n == 2 {
                return Ok(failed("execution error: Photos got an error: User canceled. (-128)"));
            }
            Ok(Output { status: Some(0), stdout: (0..files).map(|i| format!("ID-{i}\n")).collect(), stderr: String::new() })
        });
        let e = run(&runner, &paths[..450], "Big").unwrap_err();
        // the failed batch was handed to Photos: it is not among the files "not sent"
        assert!(e.contains("cancelled") && e.contains("200 item(s) for the first 200 of the 450 files"), "{e}");
        assert!(e.contains("The next 200 were in the batch that failed and may or may not be in Photos"), "{e}");
        assert!(e.contains("The other 50 were not sent"), "{e}");
        assert_eq!(*calls.lock().unwrap(), 2, "nothing more is sent after a failed batch");

        // the last batch failing: no file is left to call "not sent"
        *calls.lock().unwrap() = 0;
        let e = run(&runner, &paths[..250], "Big").unwrap_err();
        assert!(e.contains("The next 50 were in the batch that failed") && !e.contains("not sent"), "{e}");

        // the batches share the request's one deadline: time a batch takes comes off the next one's
        let limits = Arc::new(Mutex::new(Vec::<Duration>::new()));
        let l = limits.clone();
        let runner: Runner = Arc::new(move |args: &[String], limit| {
            l.lock().unwrap().push(limit);
            std::thread::sleep(Duration::from_millis(300));
            let files = args.len() - args.iter().position(|a| a == MARKER).unwrap() - 2;
            Ok(Output { status: Some(0), stdout: (0..files).map(|i| format!("ID-{i}\n")).collect(), stderr: String::new() })
        });
        run(&runner, &paths[..450], "Big").unwrap();
        let limits = limits.lock().unwrap().clone();
        assert_eq!(limits.len(), 3);
        let whole = timeout_for(450);
        assert!(limits[0] <= whole && limits[0] > whole - Duration::from_millis(250), "{limits:?}");
        assert!(limits[1] <= whole - Duration::from_millis(300) && limits[2] <= whole - Duration::from_millis(600), "{limits:?}");
    }

    /// Review dd71 D004: a batch that fails after earlier ones were added keeps their items on the
    /// job (`export.photosImports`), however it fails: the request is not lost to a bare count, and a
    /// retry can leave out the files already sent.
    #[test]
    fn a_later_batch_failing_keeps_what_the_earlier_ones_added() {
        let (dir, paths) = files("partial", 2 * BATCH + 50);
        let imports = Imports::default();
        let answer = |args: &[String], call: usize| {
            let at = args.iter().position(|a| a == MARKER).unwrap();
            let files = args.len() - at - 2;
            Output { status: Some(0), stdout: (0..files).map(|i| format!("B{call}-{i}\n")).collect(), stderr: String::new() }
        };
        // batch 2 fails with a Photos error: the first batch's 200 items are on the job
        let calls = Arc::new(Mutex::new(0));
        let c = calls.clone();
        let runner: Runner = Arc::new(move |args: &[String], _| {
            let n = {
                let mut g = c.lock().unwrap();
                *g += 1;
                *g
            };
            Ok(if n == 2 { failed("execution error: User canceled. (-128)") } else { answer(args, n) })
        });
        let job = import_job(&runner, &imports, paths.clone(), "Trip", false, None).unwrap();
        let v = job.json();
        assert_eq!(
            (v["running"].as_bool(), v["imported"].as_u64(), v["filesSent"].as_u64(), v["requested"].as_u64()),
            (Some(false), Some(200), Some(200), Some(450)),
            "{v}"
        );
        assert_eq!(v["ids"].as_array().map(Vec::len), Some(200));
        assert_eq!((v["ids"][0].as_str(), v["ids"][199].as_str()), (Some("B1-0"), Some("B1-199")));
        let e = v["error"].as_str().unwrap();
        assert!(e.contains("cancelled") && e.contains("200 item(s) for the first 200 of the 450") && e.contains("export.photosImports"), "{e}");
        // the same when the runner panics in the third batch
        let calls = Arc::new(Mutex::new(0));
        let c = calls.clone();
        let runner: Runner = Arc::new(move |args: &[String], _| {
            let n = {
                let mut g = c.lock().unwrap();
                *g += 1;
                *g
            };
            if n == 3 {
                panic!("runner exploded");
            }
            Ok(answer(args, n))
        });
        let job = import_job(&runner, &imports, paths.clone(), "Trip", false, None).unwrap();
        let v = job.json();
        assert_eq!((v["imported"].as_u64(), v["filesSent"].as_u64()), (Some(400), Some(400)), "{v}");
        assert!(v["error"].as_str().unwrap().contains("stopped unexpectedly"), "{v}");
        // a failure of the first batch has nothing to keep, and says nothing of progress
        let (bad, _) = fake(Ok(failed("execution error: User canceled. (-128)")));
        let v = import_job(&bad, &imports, paths.clone(), "", false, None).unwrap().json();
        assert!(v["error"].is_string() && v.get("ids").is_none() && v.get("filesSent").is_none(), "{v}");
        // a success reports its items as before, and no progress fields beyond them
        let (good, _) = fake(ok("A\n"));
        let v = import_job(&good, &imports, paths[..3].to_vec(), "", false, None).unwrap().json();
        assert_eq!((v["imported"].as_u64(), v.get("filesSent")), (Some(1), None), "{v}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// `/bin/sh -c script`, run by the real process runner osascript goes through.
    #[cfg(unix)]
    fn sh(script: &str, timeout: Duration) -> Result<Output, RunError> {
        run_capped(std::path::Path::new("/bin/sh"), &["-c".to_string(), script.to_string()], timeout)
    }

    /// Review dd71 D010/M4-IB03: the runner osascript goes through, tried on real processes. It
    /// reports the exit code and both streams, reads past a pipe's buffer, kills what outlasts its
    /// limit, caps standard output at the MiB `desktop.rs`'s runner keeps (an error, never a short
    /// answer; the program is never stalled on a full pipe), and a program that isn't there is an error.
    #[cfg(unix)]
    #[test]
    fn the_process_runner_reads_caps_and_stops() {
        let long = Duration::from_secs(60);
        let got = sh("printf 'a\\nb\\n'; echo oops >&2; exit 3", long).unwrap();
        assert_eq!(got, Output { status: Some(3), stdout: "a\nb\n".into(), stderr: "oops\n".into() });
        // killed by a signal: no exit code
        assert_eq!(sh("kill -9 $$", long).unwrap().status, None);
        // far more than a pipe holds (64 KiB), on both streams, while it runs
        let got = sh("head -c 500000 /dev/zero | tr '\\0' 'a'; head -c 300000 /dev/zero | tr '\\0' 'e' >&2", long).unwrap();
        assert_eq!((got.status, got.stdout.len(), got.stderr.len()), (Some(0), 500_000, 300_000));
        // output: the cap itself is kept whole, one byte over is an error (not a truncated answer)
        let got = sh(&format!("head -c {OUTPUT_CAP} /dev/zero"), long).unwrap();
        assert_eq!(got.stdout.len(), OUTPUT_CAP);
        let e = sh(&format!("head -c {} /dev/zero", OUTPUT_CAP + 1), long).unwrap_err();
        assert!(matches!(&e, RunError::Spawn(why) if why.contains("more than")), "{e:?}");
        // ...and a program printing 4 MiB is read to its end (not stalled on the pipe), then refused
        let t0 = std::time::Instant::now();
        assert!(matches!(sh("head -c 4194304 /dev/zero", long), Err(RunError::Spawn(_))));
        assert!(t0.elapsed() < Duration::from_secs(30));
        // standard error past the cap is cut, the exit code and the start of it kept
        let got = sh(&format!("echo first >&2; head -c {} /dev/zero | tr '\\0' 'e' >&2; exit 2", 2 * OUTPUT_CAP), long).unwrap();
        assert_eq!((got.status, got.stderr.len()), (Some(2), OUTPUT_CAP));
        assert!(got.stderr.starts_with("first\n"));
        // one still running at the deadline is stopped, and said so with the limit it was given
        let t0 = std::time::Instant::now();
        let e = sh("exec sleep 30", Duration::from_millis(300)).unwrap_err();
        assert_eq!(e, RunError::Timeout(Duration::from_millis(300)));
        assert!(t0.elapsed() < Duration::from_secs(20), "killed, not waited for");
        // a program that isn't there
        let e = run_capped(std::path::Path::new("/nonexistent/osascript"), &[], long).unwrap_err();
        assert!(matches!(e, RunError::Spawn(_)), "{e:?}");
        // invalid UTF-8 is replaced, not an error
        assert_eq!(sh("printf 'a\\377b'", long).unwrap().stdout, "a\u{fffd}b");
    }

    /// Review dd71 D008/D009: a relative export path becomes an absolute one without `.` components.
    #[test]
    fn relative_export_paths_are_made_absolute() {
        let cwd = std::env::current_dir().unwrap();
        let got = absolute("./out/./a.jpg");
        assert_eq!(std::path::Path::new(&got), cwd.join("out").join("a.jpg"));
        assert!(std::path::Path::new(&got).is_absolute() && !got.contains("/./"), "{got}");
        assert_eq!(std::path::Path::new(&absolute("b.jpg")), cwd.join("b.jpg"));
        let abs = cwd.join("c.jpg").to_string_lossy().into_owned();
        assert_eq!(absolute(&abs), abs, "an absolute path is left as it is");
        assert!(!unavailable().contains("lcc-"), "no legacy binary name in what users see");
    }

    #[test]
    fn bad_requests_never_reach_osascript() {
        let (dir, paths) = files("bad", 1);
        let (runner, calls) = fake(ok(""));
        assert!(import(&runner, &[], "").unwrap_err().contains("no files"));
        assert!(import(&runner, &["relative/a.jpg".into()], "").unwrap_err().contains("absolute"));
        assert!(import(&runner, &[format!("{}/missing.jpg", dir.display())], "").unwrap_err().contains("no such file"));
        assert!(import(&runner, &[format!("{}/a\0b.jpg", dir.display())], "").unwrap_err().contains("NUL"));
        assert!(import(&runner, &paths, "a\0b").unwrap_err().contains("NUL"));
        // a folder is not a file Photos can import (review dd71 T27: `exists()` instead of `is_file()` passed it)
        let e = import(&runner, &[dir.display().to_string()], "").unwrap_err();
        assert!(e.starts_with("not a file: "), "{e}");
        assert!(import(&runner, &[paths[0].clone(), dir.display().to_string()], "").unwrap_err().starts_with("not a file: "));
        assert!(calls.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Review dd71 D003/I002/M4-IB05: the path and album name are process arguments of every
    /// osascript run, so each is bounded and refused by `check` (before anything is started), at a
    /// pinned boundary: the limit itself passes, one byte over does not. (Unix paths: Apple Photos is
    /// a macOS feature, and `/aaa` is not an absolute path on Windows.)
    #[cfg(unix)]
    #[test]
    fn paths_and_album_names_are_bounded() {
        // a path of exactly MAX_PATH_BYTES passes the length rule (and is then missing); one more is too long
        let at = format!("/{}", "a".repeat(MAX_PATH_BYTES - 1));
        let over = format!("/{}", "a".repeat(MAX_PATH_BYTES));
        assert_eq!((at.len(), over.len()), (MAX_PATH_BYTES, MAX_PATH_BYTES + 1));
        assert!(check(&[at], "").unwrap_err().starts_with("no such file"));
        assert!(check(&[over], "").unwrap_err().contains("too long"));
        // bytes, not characters: 512 two-byte characters are 1,024 bytes (+ the slash) and too long
        let wide = format!("/{}", "é".repeat(MAX_PATH_BYTES / 2));
        assert!(check(&[wide], "").unwrap_err().contains("too long"));
        // an error never echoes a hostile path whole
        let huge = format!("/{}", "x".repeat(2_000_000));
        let e = check(std::slice::from_ref(&huge), "").unwrap_err();
        assert!(e.len() < 1000 && e.contains("2000001 bytes"), "{}", e.len());
        let e = check(&["y".repeat(2_000_000)], "").unwrap_err();
        assert!(e.len() < 1000, "{}", e.len());
        let e = check(&[format!("{huge}\0")], "").unwrap_err();
        assert!(e.len() < 1000 && e.contains("NUL"), "{}", e.len());

        // an album name: the limit passes (trimmed first; bytes, not characters), one byte over does not
        let (dir, paths) = files("album-cap", 1);
        let name = "n".repeat(MAX_ALBUM_BYTES);
        assert_eq!(check(&paths, &format!("  {name}  ")).unwrap(), name);
        assert!(check(&paths, &format!("{name}n")).unwrap_err().contains("album name is too long"));
        let wide = "é".repeat(MAX_ALBUM_BYTES / 2);
        assert_eq!(check(&paths, &wide).unwrap(), wide);
        assert!(check(&paths, &format!("{wide}é")).unwrap_err().contains("4098 bytes"));
        let e = check(&paths, &"z".repeat(900_000)).unwrap_err();
        assert!(e.len() < 200, "{e}");
        // an export reserves with the album before it writes: refused there too, nothing reserved
        let (runner, calls) = fake(ok(""));
        let imports = Imports::default();
        assert!(imports.reserve(runner.clone(), &format!("{name}n")).err().unwrap().contains("too long"));
        assert!(imports.running().is_none() && imports.all().is_empty());
        assert!(imports.reserve(runner.clone(), &name).is_ok());
        assert!(import(&runner, &paths, &format!("{name}n")).is_err() && calls.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Review dd71 D012: files per osascript run and the limit's cap, at / just below / just above
    /// their boundaries.
    #[test]
    fn batch_and_timeout_boundaries_are_pinned() {
        let runs_for = |n: usize| {
            let (runner, calls) = fake(ok("ID\n"));
            let paths: Vec<String> = (0..n).map(|i| format!("/x/{i}.jpg")).collect();
            run(&runner, &paths, "").unwrap();
            let sizes: Vec<usize> = calls.lock().unwrap().iter().map(|a| a.len() - a.iter().position(|x| x == MARKER).unwrap() - 2).collect();
            sizes
        };
        assert_eq!(runs_for(BATCH - 1), vec![BATCH - 1]);
        assert_eq!(runs_for(BATCH), vec![BATCH]);
        assert_eq!(runs_for(BATCH + 1), vec![BATCH, 1]);
        assert_eq!(runs_for(2 * BATCH), vec![BATCH, BATCH]);
        assert_eq!(runs_for(2 * BATCH + 1), vec![BATCH, BATCH, 1]);
        // 600 s + 5 s a file reaches the two-hour cap at 1,320 files: below it grows, at it is the cap, above it stays
        assert_eq!(timeout_for(0), Duration::from_secs(600));
        assert_eq!(timeout_for(1319), Duration::from_secs(7195));
        assert_eq!(timeout_for(1320), Duration::from_secs(7200));
        assert_eq!(timeout_for(1321), Duration::from_secs(7200));
    }

    #[test]
    fn after_an_export_the_written_files_are_added() {
        let (dir, paths) = files("after", 2);
        let exported = vec![
            json!({"path": paths[0], "width": 10}),
            json!({"skipped": "/elsewhere/x.jpg"}),
            json!({"photo": 3, "error": "x"}),
            json!({"path": paths[1]}),
        ];
        let (runner, calls) = fake(ok("A/L0/001\nB/L0/001"));
        let imports = Imports::default();
        let out = imports.reserve(runner.clone(), " Album ").unwrap().run(&exported, false);
        assert_eq!(out["imported"], 2);
        assert_eq!(out["album"], "Album");
        assert_eq!((out["job"].as_u64(), out["running"].as_bool()), (Some(1), Some(false)));
        let args = calls.lock().unwrap()[0].clone();
        assert_eq!(&args[args.len() - 2..], &paths[..], "only the files written, in order");
        // nothing written, or cancelled: Photos isn't asked, and the slot is free again
        let out = imports.reserve(runner.clone(), "").unwrap().run(&[json!({"skipped": "x"})], false);
        assert!(out["skipped"].as_str().unwrap().contains("wrote no files"), "{out}");
        assert_eq!(out.get("cancelled"), None, "{out}");
        let out = imports.reserve(runner.clone(), "").unwrap().run(&exported, true);
        assert!(out["skipped"].as_str().unwrap().contains("cancelled"), "{out}");
        assert_eq!(out["cancelled"], true, "the app decides on the flag, not on the words: {out}");
        assert_eq!(calls.lock().unwrap().len(), 1);
        assert!(imports.running().is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// An export that will add its files reserves the slot before writing them: a competing
    /// import is refused, naming the export's job, and the export is never turned away after
    /// writing. Every way the export can end frees the slot.
    #[test]
    fn an_export_reserves_the_import_before_writing() {
        let (dir, paths) = files("reserve", 1);
        let (runner, calls) = fake(ok("A\n"));
        let imports = Imports::default();
        let reserved = imports.reserve(runner.clone(), "Trip").unwrap();
        assert_eq!(reserved.job().map(|j| j.json()), Some(json!({"job": 1, "running": true, "exporting": true, "requested": 0, "album": "Trip"})));
        // while the export writes: other imports and exports are refused, naming it
        let e = import_job(&runner, &imports, paths.clone(), "", false, None).unwrap_err();
        assert!(e.contains("An export is about to add its files to Apple Photos (import 1)"), "{e}");
        assert!(imports.reserve(runner.clone(), "").err().unwrap().contains("(import 1)"));
        assert!(calls.lock().unwrap().is_empty());
        // the export hands over its files: they are imported under its job
        let out = reserved.run(&[json!({"path": paths[0]})], false);
        assert_eq!((out["job"].as_u64(), out["imported"].as_u64(), out.get("exporting")), (Some(1), Some(1), None), "{out}");
        // an export that fails or never runs (its reservation dropped) frees the slot
        let dropped = imports.reserve(runner.clone(), "").unwrap();
        let id = dropped.job().unwrap().id;
        drop(dropped);
        let j = imports.get(id).unwrap();
        assert!(j.finished() && !j.take_announcement(), "skipped quietly");
        assert!(j.json()["skipped"].as_str().unwrap().contains("ended before writing"));
        // a file the export reported but that is gone: Photos isn't asked, the slot is freed
        let out = imports.reserve(runner.clone(), "").unwrap().run(&[json!({"path": format!("{}/gone.jpg", dir.display())})], false);
        assert!(out["error"].as_str().unwrap().contains("no such file"), "{out}");
        assert_eq!(calls.lock().unwrap().len(), 1);
        assert!(imports.running().is_none());
        assert_eq!(import_job(&runner, &imports, paths, "", false, None).unwrap().id, 4);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Review of #236: a runner that panics, here or on a worker, ends its import as failed and
    /// frees the slot; it never stays "running", refusing every later import.
    #[test]
    fn a_panicking_runner_frees_the_slot() {
        let (dir, paths) = files("panic", 1);
        let panicky: Runner = Arc::new(|_: &[String], _| panic!("runner exploded"));
        let (good, _) = fake(ok("A\n"));
        let imports = Imports::default();
        let stopped = |j: &ImportJob| j.json()["error"].as_str().is_some_and(|e| e.contains("stopped unexpectedly"));
        // waiting here
        let job = import_job(&panicky, &imports, paths.clone(), "", false, None).unwrap();
        assert!(job.finished() && stopped(&job), "{}", job.json());
        assert!(imports.running().is_none());
        // on a worker
        let job = import_job(&panicky, &imports, paths.clone(), "", true, None).unwrap();
        let t0 = std::time::Instant::now();
        while !job.finished() {
            assert!(t0.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(stopped(&job), "{}", job.json());
        // an export's reservation, waiting and not
        let out = imports.reserve(panicky.clone(), "").unwrap().run(&[json!({"path": paths[0]})], false);
        assert!(out["error"].as_str().unwrap().contains("stopped unexpectedly"), "{out}");
        assert!(imports.running().is_none());
        let started = imports.reserve(panicky, "").unwrap().start(&[json!({"path": paths[0]})]);
        let job = imports.get(started["job"].as_u64().unwrap()).unwrap();
        while !job.finished() {
            assert!(t0.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(stopped(&job));
        // the slot is free: the next import runs
        assert_eq!(import_job(&good, &imports, paths, "", false, None).unwrap().json()["imported"], 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A process about to end waits for an import still running, so it never abandons osascript.
    #[test]
    fn waiting_for_idle_outlasts_a_running_import() {
        let (dir, paths) = files("idle", 1);
        let (runner, go) = delayed();
        let imports = Imports::default();
        let job = import_job(&runner, &imports, paths, "", true, None).unwrap();
        assert!(!job.finished());
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            go.send(()).unwrap();
        });
        imports.wait_idle();
        assert!(job.finished() && imports.running().is_none());
        release.join().unwrap();
        // nothing running: returns at once
        imports.wait_idle();
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Review of #236: shutdown while an export is still writing the files it reserved the import
    /// for. The deadline follows the job: the write allowance while the export writes, then the
    /// import's own time limit from when Photos was asked, not one deadline fixed at the start
    /// (which gave up with the import still inside its limit). Scaled down: 1 s of writing,
    /// imports limited to 1 s, a 30 s cap. Photos is a gated runner the test releases, so no
    /// step depends on how fast a busy machine schedules a thread: lower bounds are the
    /// deadlines themselves, upper bounds only separate a deadline from a much later one.
    #[test]
    fn shutdown_follows_an_export_into_its_import() {
        let (dir, paths) = files("shutdown", 2);
        let writing = Duration::from_secs(1);
        let limits = WaitLimits { writing, import: |_| Duration::from_secs(1), margin: Duration::ZERO, cap: Duration::from_secs(30) };
        let imports = Arc::new(Imports::default());
        let waiter = |imports: &Arc<Imports>, limits: WaitLimits| {
            let imports = imports.clone();
            std::thread::spawn(move || {
                let t0 = std::time::Instant::now();
                (imports.wait_idle_within(limits), t0.elapsed())
            })
        };
        // the export is still writing when the wait begins and hands its files over at once;
        // Photos then runs past the write allowance (released only after it) but inside the
        // import's own limit, so the wait follows it to the end
        let unlimited = WaitLimits { import: |_| Duration::from_secs(25), ..limits };
        let (photos, go) = delayed();
        let reserved = imports.reserve(photos, "").unwrap();
        let written: Vec<Value> = paths.iter().map(|p| json!({"path": p})).collect();
        let (began, wait) = {
            let imports = imports.clone();
            let (tx, began) = std::sync::mpsc::channel();
            let wait = std::thread::spawn(move || {
                let t0 = std::time::Instant::now();
                let _ = tx.send(t0);
                (imports.wait_idle_within(unlimited), t0.elapsed())
            });
            (began.recv_timeout(Duration::from_secs(20)).unwrap(), wait)
        };
        let exporter = std::thread::spawn(move || reserved.run(&written, false));
        let t0 = std::time::Instant::now();
        while imports.running().is_some_and(|j| j.started().is_none()) {
            assert!(t0.elapsed() < Duration::from_secs(20), "the export hands its files over");
            std::thread::sleep(Duration::from_millis(5));
        }
        // Photos answers only once the wait has run past the write allowance
        let release = began + writing + Duration::from_millis(300);
        std::thread::sleep(release.saturating_duration_since(std::time::Instant::now()));
        go.send(()).unwrap();
        let (idle, waited) = wait.join().unwrap();
        assert!(idle, "waited for the import, not just the write allowance");
        assert!(waited > writing, "{waited:?}");
        assert_eq!(exporter.join().unwrap()["imported"], 2);
        // an import past its own limit is given up on at its deadline (not the cap)
        let (photos, go) = delayed();
        let job = import_job(&photos, &imports, paths.clone(), "", true, None).unwrap();
        let (idle, waited) = waiter(&imports, limits).join().unwrap();
        assert!(!idle);
        assert!(waited < Duration::from_secs(20), "{waited:?}");
        let started = job.started().unwrap();
        assert!(started.elapsed() >= Duration::from_secs(1), "gave up only at the import's deadline");
        go.send(()).unwrap();
        let t0 = std::time::Instant::now();
        while !job.finished() {
            assert!(t0.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(5));
        }
        // an export that never hands its files over: the write allowance, then it's left
        let held = imports.reserve(delayed().0, "").unwrap();
        let (idle, waited) = waiter(&imports, limits).join().unwrap();
        assert!(!idle);
        assert!(waited >= writing && waited < Duration::from_secs(20), "{waited:?}");
        drop(held);
        assert!(imports.wait_idle_within(limits));
        // and the cap holds over everything
        let (photos, go) = delayed();
        let job = import_job(&photos, &imports, paths, "", true, None).unwrap();
        let capped = WaitLimits { cap: Duration::from_millis(100), import: |_| Duration::from_secs(25), ..limits };
        let (idle, waited) = waiter(&imports, capped).join().unwrap();
        assert!(!idle);
        assert!(waited >= Duration::from_millis(100) && waited < Duration::from_secs(20), "{waited:?}");
        assert!(!job.finished(), "left at the cap, the import still inside its limit");
        go.send(()).unwrap();
        let t0 = std::time::Instant::now();
        while !job.finished() {
            assert!(t0.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A runner that waits for `go` (at most 20 s, so a regression fails instead of hanging), then
    /// answers one id per file.
    fn delayed() -> (Runner, std::sync::mpsc::Sender<()>) {
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let wait = Mutex::new(wait);
        let r: Runner = Arc::new(move |args: &[String], _| {
            let _ = wait.lock().unwrap().recv_timeout(Duration::from_secs(20));
            let files = args.len() - args.iter().position(|a| a == MARKER).unwrap() - 2;
            Ok(Output { status: Some(0), stdout: (0..files).map(|i| format!("ID-{i}\n")).collect(), stderr: String::new() })
        });
        (r, go)
    }

    /// Imports run as jobs: in the background the caller gets the job at once and its outcome
    /// later; while one runs a second is refused (a retry must not add the files twice).
    #[test]
    fn a_slow_import_runs_as_a_job_and_refuses_a_second_one() {
        let (dir, paths) = files("job", 2);
        let (runner, go) = delayed();
        let imports = Imports::default();
        let t0 = std::time::Instant::now();
        let job = import_job(&runner, &imports, paths.clone(), " Trip ", true, None).unwrap();
        assert!(t0.elapsed() < Duration::from_secs(5), "the caller doesn't wait for Photos");
        assert_eq!(job.json(), json!({"job": 1, "running": true, "requested": 2, "album": "Trip"}));
        assert_eq!(imports.running().map(|j| j.id), Some(1));
        let e = import_job(&runner, &imports, paths.clone(), "", true, None).unwrap_err();
        assert!(e.contains("still adding 2 file(s) from an earlier request (import 1)"), "{e}");
        let e = imports.reserve(runner.clone(), "").err().unwrap();
        assert!(e.contains("still adding"), "{e}");
        go.send(()).unwrap();
        while !job.finished() {
            assert!(t0.elapsed() < Duration::from_secs(20), "the job finishes");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(job.take_announcement() && !job.take_announcement(), "announced once");
        let done = imports.get(1).unwrap().json();
        assert_eq!((done["running"].as_bool(), done["imported"].as_u64(), done["album"].as_str()), (Some(false), Some(2), Some("Trip")), "{done}");
        // finished: the next one may start; a failed one says why
        let (fails, _) = fake(Err(RunError::Spawn("denied".into())));
        let job = import_job(&fails, &imports, paths, "", false, None).unwrap();
        assert_eq!(job.id, 2);
        assert!(job.json()["error"].as_str().unwrap().contains("denied"));
        assert!(imports.running().is_none() && imports.latest().is_some_and(|j| j.id == 2));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_session_remembers_its_last_imports() {
        let (dir, paths) = files("kept", 1);
        let (runner, _) = fake(ok("A\n"));
        let imports = Imports::default();
        for _ in 0..KEPT_JOBS + 3 {
            import_job(&runner, &imports, paths.clone(), "", false, None).unwrap();
        }
        let all = imports.all();
        assert_eq!(all.len(), KEPT_JOBS);
        assert_eq!((all[0].id, all[KEPT_JOBS - 1].id), (4, KEPT_JOBS as u64 + 3));
        assert!(imports.get(1).is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The activity stack (issue #345): an import of its own shows a row while Photos works (no ✕,
    /// no count, the album as detail) and loses it when Photos is done; an export's own import
    /// shows none of its own, the export's row covers it.
    #[test]
    fn imports_of_their_own_show_in_the_activity_stack() {
        let (dir, paths) = files("activity", 2);
        let activity = Activity::default();
        let seen = Arc::new(Mutex::new(Vec::new()));
        // Photos answers when the test lets it (`go`), so no assertion races the import's end
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let wait = Mutex::new(wait);
        let (a, rows) = (activity.clone(), seen.clone());
        let runner: Runner = Arc::new(move |args: &[String], _| {
            rows.lock().unwrap().push(a.list());
            let _ = wait.lock().unwrap().recv_timeout(Duration::from_secs(20));
            let n = args.len() - args.iter().position(|x| x == MARKER).unwrap() - 2;
            Ok(Output { status: Some(0), stdout: "ID\n".repeat(n), stderr: String::new() })
        });
        let imports = Imports::default();
        let ended = |job: &ImportJob| {
            let deadline = std::time::Instant::now() + Duration::from_secs(20);
            while !(job.finished() && activity.list().is_empty()) {
                assert!(std::time::Instant::now() < deadline, "the import ends and its row goes");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        // waiting for Photos here
        go.send(()).unwrap();
        let job = import_job(&runner, &imports, paths.clone(), "Trip", false, Some(&activity)).unwrap();
        assert_eq!(job.json()["imported"], 2);
        assert!(activity.list().is_empty(), "the row goes when Photos is done");
        let during = seen.lock().unwrap().last().cloned().unwrap();
        assert_eq!(during.len(), 1, "{during:?}");
        assert_eq!((during[0].kind, during[0].label.as_str(), during[0].detail.as_str()), (ACTIVITY_KIND, ACTIVITY_LABEL, "Trip"));
        assert_eq!((during[0].cancellable, during[0].total), (false, 0), "no ✕ and no count");
        // on a worker thread: the row stays while Photos works, and goes once the import ends
        let job = import_job(&runner, &imports, paths.clone(), "", true, Some(&activity)).unwrap();
        assert_eq!(activity.list().first().map(|r| r.kind), Some(ACTIVITY_KIND));
        go.send(()).unwrap();
        ended(&job);
        // an export's own import: the export's row covers it
        let exported: Vec<Value> = paths.iter().map(|p| json!({"path": p})).collect();
        go.send(()).unwrap();
        imports.reserve(runner.clone(), "").unwrap().shown_in(activity.clone()).run(&exported, false);
        assert!(seen.lock().unwrap().last().unwrap().is_empty(), "no row of its own while the export's worker waits");
        // ...unless it is left running on its own once the export is done
        let started = imports.reserve(runner.clone(), "").unwrap().shown_in(activity.clone()).start(&exported);
        assert_eq!(started["running"], true);
        assert_eq!(activity.list().first().map(|r| r.kind), Some(ACTIVITY_KIND));
        go.send(()).unwrap();
        let job = imports.get(started["job"].as_u64().unwrap()).unwrap();
        ended(&job);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn timeouts_grow_with_the_batch_and_stay_bounded() {
        assert_eq!(timeout_for(1), Duration::from_secs(605));
        assert_eq!(timeout_for(100), Duration::from_secs(1100));
        assert_eq!(timeout_for(usize::MAX), Duration::from_secs(7200));
    }

    /// The earlier batches can add no item (all duplicates) and a later one still fail: the files were sent all the same,
    /// and the error and the job say so.
    #[test]
    fn a_failure_after_batches_that_added_nothing_still_says_the_files_were_sent() {
        let (dir, paths) = files("nothing-added", 2 * BATCH + 50);
        let job = import_job(&second_batch_fails(0), &Imports::default(), paths, "Trip", false, None).unwrap();
        let v = job.json();
        assert_eq!((v["imported"].as_u64(), v["filesSent"].as_u64()), (Some(0), Some(200)), "{v}");
        let e = v["error"].as_str().unwrap();
        assert!(e.contains("0 item(s) for the first 200 of the 450 files"), "{e}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A runner whose first batch adds `added` items and whose second fails.
    fn second_batch_fails(added: usize) -> Runner {
        let calls = Arc::new(Mutex::new(0));
        Arc::new(move |_: &[String], _| {
            let mut n = calls.lock().unwrap();
            *n += 1;
            let stdout = (0..added).map(|i| format!("ID-{i}\n")).collect();
            Ok(if *n == 2 { failed("execution error: User canceled. (-128)") } else { Output { status: Some(0), stdout, stderr: String::new() } })
        })
    }

    /// `export.addToPhotos` waiting on an import that fails partway: a one-shot process can't ask about the job afterwards,
    /// so the error itself carries its number and what it added.
    #[test]
    fn a_failed_command_keeps_the_job_and_what_it_added_with_the_error() {
        let (dir, paths) = files("typed", 2 * BATCH + 50);
        let mut s = crate::Session::new();
        s.apple_photos = Some(second_batch_fails(BATCH));
        let params = serde_json::json!({"paths": paths, "album": "Trip", "wait": true});
        let e = s.execute("export.addToPhotos", &params).unwrap_err();
        assert_eq!(e.kind().sent_name(), Some("photosImportFailed"), "{e}");
        assert!(e.to_string().contains("200 item(s) for the first 200 of the 450 files"), "{e}");
        let data = e.wire_data().unwrap();
        assert_eq!((data["job"].as_u64(), data["imported"].as_u64(), data["filesSent"].as_u64()), (Some(1), Some(200), Some(200)), "{data}");
        assert_eq!(data["ids"].as_array().map(Vec::len), Some(200));
        assert_eq!(s.execute("export.photosImports", &serde_json::json!({"job": 1})).unwrap(), data);
        // a request that never reached Photos is still a bad request
        let e = s.execute("export.addToPhotos", &serde_json::json!({"paths": []})).unwrap_err();
        assert_eq!(e.kind(), crate::ErrorKind::BadParams, "{e}");
        let _ = std::fs::remove_dir_all(dir);
    }
}
