//! Plug-ins' background work (host features `watch` and `timers`, [`lcc_plugins::background`]):
//! the folders they watch and the timers they run, served by one thread the engine owns (not the
//! UI's frame loop).
//!
//! The plug-in manager keeps what each plug-in asked for (in `plugins.json`, so it resumes at the
//! next start); this service runs what may run now ([`lcc_plugins::Manager::background_plan`]: the
//! plug-in enabled, the folder still granted), planning again whenever the list changes
//! ([`lcc_plugins::background::generation`]) and every [`REPLAN`] anyway.
//!
//! A watched folder is looked at as Auto Import and tethered capture look at theirs
//! (`lcc_tether::fresh`): change notifications ([`OsWatch`]) say when to look, polling covers
//! folders the OS can't watch (and shares whose server sends nothing, every [`POLL_NOTIFIED`]), and
//! a file is reported once it kept its size and modification time across two looks
//! [`SETTLE_GAP`] apart and was left alone for [`lcc_watch::QUIET`] (a file still being written
//! waits). Files already there when a watch
//! starts (or resumes at start) are not reported; a file written again later is.
//!
//! What is due is handed to the plug-in's hook on a worker of its own
//! ([`crate::cmd::plugin_programs::BackgroundTo::deliver`]): `{"hook": "watch", ...}` with up to
//! [`lcc_plugins::background::MAX_WATCH_FILES`] files (lent for reading), or `{"hook": "timer"}`,
//! with an activity row while the hook runs and its catalog requests relayed to the session's
//! thread, as a `program.end` hook's are. One hook per watch or timer runs at a time: files that
//! settle meanwhile wait for the next call; a timer that comes round while its last call still
//! runs skips that turn. A hook that fails is logged in the plug-in's log; its files are not
//! offered again.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use lcc_plugins::background::{MAX_WATCH_FILES, Planned, TimerSpec, WatchSpec, matches};

use crate::Session;
use crate::cmd::plugin_programs::{BackgroundTo, background_log, background_plan};
use crate::folder_notify::OsWatch;

/// How often the service looks at what is due.
pub const TICK: Duration = Duration::from_millis(500);
/// How often it plans again even when nothing said the list changed.
pub const REPLAN: Duration = Duration::from_secs(5);
/// How far apart the two looks are that a file must keep its size across.
pub const SETTLE_GAP: Duration = Duration::from_secs(2);
/// How long after a change notification the folder is looked at (more changes come together).
pub const DEBOUNCE: Duration = Duration::from_secs(1);
/// How often a folder with change notifications is looked at anyway.
pub const POLL_NOTIFIED: Duration = Duration::from_secs(60);
/// How often a folder without them is looked at (and one that can't be read is tried again).
pub const POLL_UNWATCHED: Duration = Duration::from_secs(10);
/// Most files one look lists; past it the rest of the folder is left for later looks.
pub const MAX_SCAN_FILES: usize = 50_000;
/// Most entries (files and folders) one look reads.
pub const MAX_SCAN_ENTRIES: usize = 200_000;
/// How long the service waits for a look it just started; one taking longer is taken at a later
/// tick, so a folder that stopped answering holds up nothing else.
pub const SCAN_WAIT: Duration = Duration::from_secs(1);
/// Deepest subfolder a recursive watch looks in.
pub const MAX_DEPTH: usize = 32;
/// Most settled files one watch keeps waiting for its hook.
const MAX_HELD: usize = 10 * MAX_WATCH_FILES;

/// What a plug-in's hook is called for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// Files in watch `id` (on folder `path`) that settled: `(path, size)`.
    Watch { id: String, path: String, files: Vec<(PathBuf, u64)> },
    /// Timer `id` came round.
    Timer { id: String },
}

/// One hook call that is due ([`Service::due`]). `busy` is set until the call has ended.
pub struct Due {
    pub plugin: String,
    pub plugin_name: String,
    pub event: Event,
    pub busy: Arc<AtomicBool>,
}

/// A file's size and modification time: it settled when two looks agree.
/// What a look sees of a file (size and modification time): the shared watched-folder signature.
type Sig = lcc_watch::Sig;

/// Most unreadable places one look names ([`Listing::gaps`]); past it the whole folder is named.
const MAX_GAPS: usize = 256;

/// One look at a folder: its files with their [`Sig`], and whether the look stopped at
/// [`MAX_SCAN_FILES`] or [`MAX_SCAN_ENTRIES`] (the listing is then not the whole folder).
struct Listing {
    files: Vec<(PathBuf, Sig)>,
    truncated: bool,
    /// Folders the look could not read all of (a subfolder that refused, an entry that couldn't be
    /// read): what is below them is not in `files` though it may be there, so it is not forgotten.
    gaps: Vec<PathBuf>,
}

/// Notes that `dir` could not be read all of (the whole of `root` once there are many such places).
fn note_gap(gaps: &mut Vec<PathBuf>, root: &Path, dir: &Path) {
    if gaps.last().is_some_and(|g| g == dir || g == root) {
        return;
    }
    gaps.push(if gaps.len() < MAX_GAPS { dir.to_path_buf() } else { root.to_path_buf() });
}

/// The regular files below `root` (in its subfolders too when `recursive`, to [`MAX_DEPTH`])
/// whose names match `patterns`, with their [`Sig`]. Hidden names (a leading `.`, as many programs
/// write their partial files), names that aren't UTF-8 (a plug-in can't be told them) and links
/// are left out. An error when `root` itself can't be read, or now leads elsewhere than it says
/// (it was stored resolved: a folder swapped for a link is not looked in); past
/// [`MAX_SCAN_FILES`] files or [`MAX_SCAN_ENTRIES`] entries the listing stops. A subfolder or
/// entry that can't be read is named in [`Listing::gaps`], not taken for empty.
fn list_files(root: &Path, recursive: bool, patterns: &[String]) -> Result<Listing, String> {
    let real = root.canonicalize().map_err(|e| format!("{}: {e}", root.display()))?;
    let said = root.to_str().map(lcc_plugins::background::plain);
    if said.is_none() || said != real.to_str().map(lcc_plugins::background::plain) {
        return Err(format!("{} now leads to {}; it isn't looked in", root.display(), real.display()));
    }
    let mut out = Vec::new();
    let mut gaps: Vec<PathBuf> = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    let mut entries = 0usize;
    let mut first = true;
    while let Some((dir, depth)) = stack.pop() {
        let rd = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(e) if first => return Err(format!("{}: {e}", dir.display())),
            Err(_) => {
                note_gap(&mut gaps, root, &dir);
                continue;
            }
        };
        first = false;
        for e in rd {
            let Ok(e) = e else {
                note_gap(&mut gaps, root, &dir);
                continue;
            };
            entries += 1;
            if entries > MAX_SCAN_ENTRIES || out.len() >= MAX_SCAN_FILES {
                return Ok(Listing { files: out, truncated: true, gaps });
            }
            let name = e.file_name();
            // a name a plug-in can't be told (it gets text) is left out
            let Some(name) = name.to_str() else { continue };
            if name.starts_with('.') {
                continue;
            }
            // the entry itself, links not followed
            let Ok(ft) = e.file_type() else {
                note_gap(&mut gaps, root, &dir);
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                if recursive && depth < MAX_DEPTH {
                    stack.push((e.path(), depth + 1));
                }
                continue;
            }
            if !ft.is_file() || !matches(patterns, name) {
                continue;
            }
            let Ok(m) = e.metadata() else {
                note_gap(&mut gaps, root, &dir);
                continue;
            };
            out.push((e.path(), Sig::new(m.len(), m.modified().ok())));
        }
    }
    Ok(Listing { files: out, truncated: false, gaps })
}

/// One folder's files already reported (or there when the watch began), and the shared
/// watched-folder rule ([`lcc_watch`]) for the rest.
#[derive(Default)]
struct Settle {
    /// Files reported (or there when the watch began), as last seen.
    known: HashMap<PathBuf, Sig>,
    /// Files new or changed since: reported once they settle.
    settle: lcc_watch::Settle<PathBuf>,
}

impl Settle {
    /// What is there now is not news.
    fn baseline(&mut self, listing: Vec<(PathBuf, Sig)>) {
        self.known = listing.into_iter().collect();
        self.settle = lcc_watch::Settle::default();
    }

    /// A look that didn't list the whole folder: which files it shows shifts from look to look,
    /// so it says nothing about what is new or gone. What it shows is taken as known (never
    /// reported), nothing is forgotten.
    fn absorb(&mut self, listing: Vec<(PathBuf, Sig)>) {
        self.known.extend(listing);
        self.settle = lcc_watch::Settle::default();
    }

    /// The files of `listing` (a whole folder) that settled since the last look (not empty, size
    /// and time as the last look saw them): `(path, size)`. Files that went are forgotten, so one
    /// written there again is news again; but not those below a folder of `gaps` (a place the look
    /// couldn't read, whose files only seem to have gone: they are not news when it can be read).
    fn fresh(&mut self, listing: Vec<(PathBuf, Sig)>, gaps: &[PathBuf]) -> Vec<(PathBuf, u64)> {
        let present: HashSet<PathBuf> = listing.iter().map(|(p, _)| p.clone()).collect();
        let changed: Vec<(PathBuf, Sig)> = listing.into_iter().filter(|(p, sig)| self.known.get(p) != Some(sig)).collect();
        let out = self.settle.look(changed);
        self.known.extend(out.iter().cloned());
        self.known.retain(|p, _| present.contains(p) || gaps.iter().any(|g| p.starts_with(g)));
        out.into_iter().map(|(p, sig)| (p, sig.size)).collect()
    }

    /// Something is waiting for a second look (an empty file waits for its contents, which a
    /// change notification or the next poll brings).
    fn pending(&self) -> bool {
        self.settle.pending()
    }
}

/// A look running on a thread of its own ([`LiveWatch::look`]): a folder on a share that stopped
/// answering holds up only its own watch, never the service's other watches and timers.
type Scanning = Receiver<Result<Listing, String>>;

struct LiveWatch {
    spec: WatchSpec,
    plugin_name: String,
    os: Option<OsWatch>,
    settle: Settle,
    /// The first look (what is there when the watch starts) has come back.
    baselined: bool,
    next_scan: Instant,
    /// The look running now.
    scanning: Option<Scanning>,
    /// Its hook is running.
    busy: Arc<AtomicBool>,
    /// Settled files waiting for the hook.
    held: Vec<(PathBuf, u64)>,
    /// The folder couldn't be read at the last look (said once in the plug-in's log).
    failing: bool,
    /// The last look stopped short of the whole folder (said once in the plug-in's log).
    truncated: bool,
    /// The last look couldn't read all of the folder (said once in the plug-in's log).
    gapped: bool,
}

impl LiveWatch {
    fn start(plugin: &str, plugin_name: &str, spec: WatchSpec, now: Instant) -> LiveWatch {
        let mut w = LiveWatch {
            os: None,
            settle: Settle::default(),
            baselined: false,
            next_scan: now + POLL_UNWATCHED,
            scanning: None,
            busy: Arc::new(AtomicBool::new(false)),
            held: Vec::new(),
            failing: false,
            truncated: false,
            gapped: false,
            plugin_name: plugin_name.to_string(),
            spec,
        };
        w.watch_os();
        w.look(plugin, now);
        w
    }

    /// Change notifications for its folder, when the OS gives them.
    fn watch_os(&mut self) {
        self.os =
            OsWatch::start_with(std::slice::from_ref(&self.spec.path), self.spec.recursive, &AtomicBool::new(false)).ok().filter(|w| !w.is_empty());
    }

    fn poll(&self) -> Duration {
        if self.os.is_some() { POLL_NOTIFIED } else { POLL_UNWATCHED }
    }

    fn fail(&mut self, plugin: &str, e: &str) {
        if !self.failing {
            let secs = POLL_UNWATCHED.as_secs();
            background_log(plugin, &format!("watch {:?}: {e}; looked at again every {secs} s", self.spec.id));
        }
        self.failing = true;
        self.os = None;
    }

    /// Starts a look at the folder on a thread of its own, and takes its answer if it comes within
    /// [`SCAN_WAIT`] (a folder that answers at all does); [`LiveWatch::collect`] takes it later
    /// otherwise.
    fn look(&mut self, plugin: &str, now: Instant) {
        let (tx, rx) = mpsc::channel();
        let (path, recursive, patterns) = (self.spec.path.clone(), self.spec.recursive, self.spec.patterns.clone());
        let work = move || {
            // the watch may have stopped meanwhile: then nobody is told
            let _ = tx.send(list_files(Path::new(&path), recursive, &patterns));
        };
        match std::thread::Builder::new().name("plugin-watch-look".into()).spawn(work) {
            Ok(_) => {
                self.scanning = Some(rx);
                self.collect(plugin, now, SCAN_WAIT);
            }
            Err(e) => {
                self.fail(plugin, &format!("no thread to look at its folder ({e})"));
                self.next_scan = now + POLL_UNWATCHED;
            }
        }
    }

    /// Takes the running look's answer, waiting up to `wait` for it.
    fn collect(&mut self, plugin: &str, now: Instant, wait: Duration) {
        let Some(rx) = &self.scanning else { return };
        let got = match rx.recv_timeout(wait) {
            Ok(r) => r,
            Err(RecvTimeoutError::Timeout) => return,
            Err(RecvTimeoutError::Disconnected) => Err("the look at its folder stopped".to_string()),
        };
        self.scanning = None;
        self.scanned(plugin, got, now);
    }

    fn scanned(&mut self, plugin: &str, got: Result<Listing, String>, now: Instant) {
        match got {
            Ok(l) => {
                // the first look that could read the folder is what is there when the watch begins
                // (a folder not there yet at the start: its files are not news when it appears)
                let first = !self.baselined;
                self.baselined = true;
                if self.failing {
                    self.failing = false;
                    background_log(plugin, &format!("watch {:?}: its folder can be read again", self.spec.id));
                    self.watch_os();
                }
                if l.truncated && !self.truncated {
                    let id = &self.spec.id;
                    background_log(
                        plugin,
                        &format!("watch {id:?}: its folder holds more than {MAX_SCAN_FILES} files; new files there may not be reported"),
                    );
                }
                self.truncated = l.truncated;
                if !l.gaps.is_empty() && !self.gapped {
                    let id = &self.spec.id;
                    background_log(plugin, &format!("watch {id:?}: part of its folder can't be read; files there are left alone until it can"));
                }
                self.gapped = !l.gaps.is_empty();
                if first {
                    self.settle.baseline(l.files);
                } else if l.truncated {
                    self.settle.absorb(l.files);
                } else {
                    let fresh = self.settle.fresh(l.files, &l.gaps);
                    let room = MAX_HELD.saturating_sub(self.held.len());
                    if fresh.len() > room {
                        background_log(plugin, &format!("watch {:?}: {} new files left out (too many waiting)", self.spec.id, fresh.len() - room));
                    }
                    self.held.extend(fresh.into_iter().take(room));
                }
                self.next_scan = now + if self.settle.pending() { SETTLE_GAP } else { self.poll() };
            }
            Err(e) => {
                self.fail(plugin, &e);
                self.next_scan = now + POLL_UNWATCHED;
            }
        }
    }
}

struct LiveTimer {
    spec: TimerSpec,
    plugin_name: String,
    next: Instant,
    busy: Arc<AtomicBool>,
}

/// What runs now, and when each thing is due next. [`Service::plan`] and [`Service::due`] are the
/// service's thread's steps (tests call them directly).
#[derive(Default)]
pub struct Service {
    watches: BTreeMap<(String, String), LiveWatch>,
    timers: BTreeMap<(String, String), LiveTimer>,
}

impl Service {
    /// Runs what `plan` says should run: new watches start (their folder's files are what is there),
    /// changed ones start again, ones no longer planned stop; likewise timers (a new one first comes
    /// round one interval from `now`).
    pub fn plan(&mut self, plan: &[Planned], now: Instant) {
        let mut want_w = HashSet::new();
        let mut want_t = HashSet::new();
        for p in plan {
            for w in &p.watches {
                let key = (p.plugin.clone(), w.id.clone());
                want_w.insert(key.clone());
                match self.watches.get_mut(&key) {
                    Some(l) if l.spec == *w => l.plugin_name.clone_from(&p.plugin_name),
                    _ => {
                        self.watches.insert(key, LiveWatch::start(&p.plugin, &p.plugin_name, w.clone(), now));
                    }
                }
            }
            for t in &p.timers {
                let key = (p.plugin.clone(), t.id.clone());
                want_t.insert(key.clone());
                match self.timers.get_mut(&key) {
                    Some(l) if l.spec == *t => l.plugin_name.clone_from(&p.plugin_name),
                    _ => {
                        let next = now + Duration::from_secs(t.every_seconds);
                        let live = LiveTimer { spec: t.clone(), plugin_name: p.plugin_name.clone(), next, busy: Arc::new(AtomicBool::new(false)) };
                        self.timers.insert(key, live);
                    }
                }
            }
        }
        self.watches.retain(|k, _| want_w.contains(k));
        self.timers.retain(|k, _| want_t.contains(k));
    }

    /// The hook calls due at `now` (each marked busy until it ends); folders whose look is due
    /// are looked at first.
    pub fn due(&mut self, now: Instant) -> Vec<Due> {
        let mut out = Vec::new();
        for ((plugin, id), w) in &mut self.watches {
            if w.os.as_ref().is_some_and(OsWatch::any_change) {
                w.next_scan = w.next_scan.min(now + DEBOUNCE);
            }
            if w.scanning.is_some() {
                // a look still running from an earlier tick (a slow share)
                w.collect(plugin, now, Duration::ZERO);
            } else if now >= w.next_scan {
                w.look(plugin, now);
            }
            if !w.held.is_empty() && !w.busy.load(Ordering::Acquire) {
                let n = w.held.len().min(MAX_WATCH_FILES);
                let files: Vec<(PathBuf, u64)> = w.held.drain(..n).collect();
                w.busy.store(true, Ordering::Release);
                let event = Event::Watch { id: id.clone(), path: w.spec.path.clone(), files };
                out.push(Due { plugin: plugin.clone(), plugin_name: w.plugin_name.clone(), event, busy: w.busy.clone() });
            }
        }
        for ((plugin, id), t) in &mut self.timers {
            if now < t.next {
                continue;
            }
            t.next = now + Duration::from_secs(t.spec.every_seconds);
            // still running from last time: this turn is skipped
            if !t.busy.swap(true, Ordering::AcqRel) {
                let event = Event::Timer { id: id.clone() };
                out.push(Due { plugin: plugin.clone(), plugin_name: t.plugin_name.clone(), event, busy: t.busy.clone() });
            }
        }
        out
    }

    /// What runs, as `(plugin, kind, id)` (tests, `ui.inspect`).
    pub fn running(&self) -> Vec<(String, &'static str, String)> {
        let w = self.watches.keys().map(|(p, id)| (p.clone(), "watch", id.clone()));
        let t = self.timers.keys().map(|(p, id)| (p.clone(), "timer", id.clone()));
        w.chain(t).collect()
    }
}

/// Where hooks go: the session last attached ([`attach`]).
static TO: Mutex<Option<BackgroundTo>> = Mutex::new(None);
/// The service's thread is running.
static STARTED: AtomicBool = AtomicBool::new(false);

/// Points the service at session `s` (its library, its activity stack, the thread answering its
/// relayed requests) and starts its thread the first time. The app calls it each frame with the
/// relayed requests it answers ([`crate::cmd::plugin_programs::answer_requests`]); cheap when
/// nothing changed. Not under test: tests drive a [`Service`] themselves.
pub fn attach(s: &Session) {
    if cfg!(test) {
        return;
    }
    {
        let mut g = TO.lock().unwrap_or_else(PoisonError::into_inner);
        let same = g.as_ref().is_some_and(|t| t.library_generation() == s.library_generation() && t.library() == s.plugin_library);
        if !same {
            *g = Some(BackgroundTo::of(s));
        }
    }
    if STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    if let Err(e) = std::thread::Builder::new().name("plugin-background".into()).spawn(serve) {
        STARTED.store(false, Ordering::Release);
        log::warn!("plug-ins' background work can't run: no thread for it ({e})");
    }
}

/// The service's thread: plans, looks, hands out what is due, every [`TICK`].
fn serve() {
    let mut service = Service::default();
    let mut planned: Option<(u64, Instant)> = None;
    loop {
        let now = Instant::now();
        let generation = lcc_plugins::background::generation();
        if planned.is_none_or(|(g, at)| g != generation || now.duration_since(at) >= REPLAN) {
            planned = Some((generation, now));
            service.plan(&background_plan(), now);
        }
        // while quitting nothing new starts (due work stays due, unrun)
        let quitting = TO.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(BackgroundTo::quitting);
        let due = if quitting { Vec::new() } else { service.due(now) };
        if !due.is_empty() {
            let to = TO.lock().unwrap_or_else(PoisonError::into_inner).clone();
            for d in due {
                match &to {
                    Some(to) => dispatch(to.clone(), d),
                    None => d.busy.store(false, Ordering::Release),
                }
            }
        }
        std::thread::sleep(TICK);
    }
}

/// Clears a due call's `busy` however its worker ends.
struct Busy(Arc<AtomicBool>);

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Runs `d` on a worker of its own.
pub(crate) fn dispatch(to: BackgroundTo, d: Due) {
    let busy = Busy(d.busy.clone());
    let plugin = d.plugin.clone();
    let work = move || {
        let _busy = busy;
        if let Err(e) = to.deliver(&d.plugin, &d.plugin_name, &d.event) {
            log::info!("plug-in {}: background hook: {e}", d.plugin);
        }
    };
    if let Err(e) = std::thread::Builder::new().name("plugin-background-hook".into()).spawn(work) {
        // the closure (and its Busy) is dropped with the error
        log::warn!("plug-in {plugin}: no thread for its background hook ({e})");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lcc-bg-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.canonicalize().unwrap()
    }

    /// Writes `bytes` to `path`, last modified `age` seconds ago (the watched-folder rule waits for
    /// a file to be left alone for [`lcc_watch::QUIET`], measured against the real clock, while
    /// the tests move the service's own clock by hand).
    fn put(path: &Path, bytes: &[u8], age: u64) {
        std::fs::write(path, bytes).unwrap();
        let f = std::fs::File::options().write(true).open(path).unwrap();
        f.set_modified(std::time::SystemTime::now() - Duration::from_secs(age)).unwrap();
    }

    fn planned(path: &Path, recursive: bool, patterns: &[&str], every: Option<u64>) -> Vec<Planned> {
        let watches = vec![WatchSpec {
            id: "in".into(),
            path: path.display().to_string(),
            recursive,
            patterns: patterns.iter().map(|p| p.to_string()).collect(),
        }];
        let timers = every.map(|e| TimerSpec { id: "tick".into(), every_seconds: e }).into_iter().collect();
        vec![Planned { plugin: "test.bg".into(), plugin_name: "Bg".into(), watches, timers }]
    }

    fn files(due: &[Due]) -> Vec<String> {
        let mut out: Vec<String> = due
            .iter()
            .filter_map(|d| match &d.event {
                Event::Watch { files, .. } => Some(files.iter().map(|(p, _)| p.file_name().unwrap().to_string_lossy().into_owned())),
                Event::Timer { .. } => None,
            })
            .flatten()
            .collect();
        out.sort();
        out
    }

    /// A file is handed over once two looks agree on it; what was there at the start, hidden
    /// names, names the patterns leave out and empty files never are; subfolders only when asked.
    #[test]
    fn files_are_reported_once_they_settle() {
        let d = dir("settle");
        put(&d.join("old.cr3"), b"old", 600);
        std::fs::create_dir_all(d.join("sub")).unwrap();
        let t0 = Instant::now();
        let mut s = Service::default();
        s.plan(&planned(&d, false, &["*.cr3", "*.NEF"], None), t0);
        assert_eq!(s.running(), vec![("test.bg".to_string(), "watch", "in".to_string())]);
        put(&d.join("a.cr3"), b"raw", 60);
        put(&d.join("b.nef"), b"raw", 60);
        put(&d.join(".partial.cr3"), b"raw", 60);
        put(&d.join("notes.txt"), b"txt", 60);
        put(&d.join("empty.cr3"), b"", 60);
        put(&d.join("sub").join("deep.cr3"), b"raw", 60);
        // the first look only sees them; the second (SETTLE_GAP later) reports them
        let t1 = t0 + POLL_NOTIFIED.max(POLL_UNWATCHED);
        assert!(files(&s.due(t1)).is_empty());
        let due = s.due(t1 + SETTLE_GAP);
        assert_eq!(files(&due), ["a.cr3", "b.nef"]);
        assert!(matches!(&due[0].event, Event::Watch { id, path, .. } if id == "in" && *path == d.display().to_string()));
        assert!(due[0].busy.load(Ordering::Acquire), "busy until its hook ends");
        // nothing new: nothing due, even once the hook has ended
        due[0].busy.store(false, Ordering::Release);
        assert!(files(&s.due(t1 + SETTLE_GAP * 2)).is_empty());
        // a file still growing waits; one rewritten is news again
        put(&d.join("c.cr3"), b"r", 60);
        let t2 = t1 + SETTLE_GAP * 2 + POLL_NOTIFIED.max(POLL_UNWATCHED);
        assert!(files(&s.due(t2)).is_empty());
        put(&d.join("c.cr3"), b"raw raw", 50);
        assert!(files(&s.due(t2 + SETTLE_GAP)).is_empty(), "it grew since the last look");
        assert_eq!(files(&s.due(t2 + SETTLE_GAP * 2)), ["c.cr3"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A recursive watch finds files in subfolders; a hook still running holds the next files back.
    #[test]
    fn recursive_watches_wait_for_their_hook() {
        let d = dir("deep");
        std::fs::create_dir_all(d.join("a").join("b")).unwrap();
        let t0 = Instant::now();
        let mut s = Service::default();
        s.plan(&planned(&d, true, &[], None), t0);
        put(&d.join("a").join("b").join("x.jpg"), b"jpeg", 60);
        let t1 = t0 + POLL_NOTIFIED.max(POLL_UNWATCHED);
        let _ = s.due(t1);
        let due = s.due(t1 + SETTLE_GAP);
        assert_eq!(files(&due), ["x.jpg"]);
        put(&d.join("y.jpg"), b"jpeg", 60);
        let t2 = t1 + SETTLE_GAP + POLL_NOTIFIED.max(POLL_UNWATCHED);
        let _ = s.due(t2);
        assert!(files(&s.due(t2 + SETTLE_GAP)).is_empty(), "the last hook still runs");
        due[0].busy.store(false, Ordering::Release);
        assert_eq!(files(&s.due(t2 + SETTLE_GAP * 2)), ["y.jpg"], "held until it ended");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Timers come round every interval and skip a turn while their last call runs; a plan without
    /// them stops them, and a folder that goes is tried again without a panic.
    #[test]
    fn timers_come_round_and_plans_stop_work() {
        let d = dir("timer");
        let t0 = Instant::now();
        let mut s = Service::default();
        s.plan(&planned(&d, false, &[], Some(30)), t0);
        assert!(s.due(t0 + Duration::from_secs(29)).iter().all(|d| !matches!(d.event, Event::Timer { .. })));
        let due = s.due(t0 + Duration::from_secs(30));
        assert!(matches!(due.as_slice(), [Due { event: Event::Timer { id }, .. }] if id == "tick"));
        assert!(s.due(t0 + Duration::from_secs(60)).is_empty(), "still running: skipped");
        due[0].busy.store(false, Ordering::Release);
        assert_eq!(s.due(t0 + Duration::from_secs(90)).len(), 1);
        // the folder goes: looked at again later, nothing reported, nothing panics
        let _ = std::fs::remove_dir_all(&d);
        assert!(files(&s.due(t0 + Duration::from_secs(200))).is_empty());
        s.plan(&[], t0 + Duration::from_secs(201));
        assert!(s.running().is_empty());
        assert!(s.due(t0 + Duration::from_secs(1000)).is_empty());
    }

    /// A look that stops short of the whole folder (past the most one look lists) reports nothing
    /// and forgets nothing: files there at the start, which a later look shows only because the
    /// listing shifted, are never reported. A whole look afterwards reports only what is new.
    #[test]
    fn truncated_looks_report_nothing_old() {
        let d = dir("truncated");
        let t0 = Instant::now();
        let mut w = LiveWatch::start("test.bg", "Bg", planned(&d, false, &[], None)[0].watches[0].clone(), t0);
        let sig = |n: u64| Sig::new(n, Some(std::time::SystemTime::UNIX_EPOCH));
        let (a, b, c, new) = (d.join("a"), d.join("b"), d.join("c"), d.join("new"));
        // the first look: a, b and c are there (it saw only a and b)
        w.scanned("test.bg", Ok(Listing { files: vec![(a.clone(), sig(1)), (b.clone(), sig(1))], truncated: true, gaps: vec![] }), t0);
        for k in 1..4u32 {
            let files = vec![(b.clone(), sig(1)), (c.clone(), sig(1))];
            w.scanned("test.bg", Ok(Listing { files, truncated: true, gaps: vec![] }), t0 + SETTLE_GAP * k);
            w.scanned(
                "test.bg",
                Ok(Listing { files: vec![(a.clone(), sig(1)), (c.clone(), sig(1))], truncated: true, gaps: vec![] }),
                t0 + SETTLE_GAP * k,
            );
        }
        assert!(w.held.is_empty(), "{:?}", w.held);
        // whole again: only the new file is reported
        let whole = vec![(a, sig(1)), (b, sig(1)), (c, sig(1)), (new.clone(), sig(5))];
        w.scanned("test.bg", Ok(Listing { files: whole.clone(), truncated: false, gaps: vec![] }), t0 + SETTLE_GAP * 10);
        w.scanned("test.bg", Ok(Listing { files: whole, truncated: false, gaps: vec![] }), t0 + SETTLE_GAP * 11);
        assert_eq!(w.held, vec![(new, 5)]);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A watched folder that goes away (a card taken out) and comes back keeps its watch: files
    /// there before are not news, a new one is.
    #[test]
    fn a_folder_that_comes_back_is_watched_again() {
        let d = dir("back");
        let inn = d.join("in");
        std::fs::create_dir_all(&inn).unwrap();
        let inn = inn.canonicalize().unwrap();
        put(&inn.join("old.jpg"), b"old", 600);
        let t0 = Instant::now();
        let mut s = Service::default();
        s.plan(&planned(&inn, false, &[], None), t0);
        let away = d.join("away");
        std::fs::rename(&inn, &away).unwrap();
        let t1 = t0 + POLL_NOTIFIED.max(POLL_UNWATCHED);
        assert!(files(&s.due(t1)).is_empty());
        std::fs::rename(&away, &inn).unwrap();
        put(&inn.join("shot.jpg"), b"new shot", 60);
        let t2 = t1 + POLL_UNWATCHED;
        assert!(files(&s.due(t2)).is_empty());
        assert_eq!(files(&s.due(t2 + SETTLE_GAP)), ["shot.jpg"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A file whose name isn't UTF-8 is left out (a plug-in can't be told it), and a watched
    /// folder swapped for a link isn't looked in; nothing panics.
    #[cfg(unix)]
    #[test]
    fn odd_names_and_swapped_folders_never_panic() {
        use std::os::unix::ffi::OsStrExt;
        let d = dir("odd");
        let inn = d.join("in");
        std::fs::create_dir_all(&inn).unwrap();
        let t0 = Instant::now();
        let mut s = Service::default();
        s.plan(&planned(&inn, false, &[], None), t0);
        // (a file system that takes only UTF-8 names refuses it: nothing to leave out then)
        let _ = std::fs::write(inn.join(std::ffi::OsStr::from_bytes(b"bad\xff.jpg")), b"raw");
        put(&inn.join("good.jpg"), b"raw", 60);
        let t1 = t0 + POLL_NOTIFIED.max(POLL_UNWATCHED);
        let _ = s.due(t1);
        let due = s.due(t1 + SETTLE_GAP);
        assert_eq!(files(&due), ["good.jpg"]);
        for x in due {
            x.busy.store(false, Ordering::Release);
        }
        // the folder swapped for a link to another: not looked in
        let other = d.join("other");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("secret.jpg"), b"secret").unwrap();
        std::fs::remove_dir_all(&inn).unwrap();
        std::os::unix::fs::symlink(&other, &inn).unwrap();
        assert!(list_files(&inn, false, &[]).is_err());
        let t2 = t1 + SETTLE_GAP + POLL_NOTIFIED.max(POLL_UNWATCHED);
        let _ = s.due(t2);
        assert!(files(&s.due(t2 + SETTLE_GAP)).is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Two looks that agree are not enough for a file written just now (a copy that stalled for a
    /// moment, or a look made right after the first): it is reported once it has been left alone
    /// for the window, and a file rewritten at the same size is news again.
    #[test]
    fn a_file_written_just_now_waits_and_a_same_size_rewrite_is_news() {
        let d = dir("quiet");
        let t0 = Instant::now();
        let mut s = Service::default();
        s.plan(&planned(&d, false, &[], None), t0);
        std::fs::write(d.join("new.jpg"), b"just written").unwrap();
        let t1 = t0 + POLL_NOTIFIED.max(POLL_UNWATCHED);
        assert!(files(&s.due(t1)).is_empty());
        assert!(files(&s.due(t1 + SETTLE_GAP)).is_empty(), "the same size and time on two looks, but written moments ago");
        let f = std::fs::File::options().write(true).open(d.join("new.jpg")).unwrap();
        f.set_modified(std::time::SystemTime::now() - lcc_watch::QUIET - Duration::from_secs(1)).unwrap();
        drop(f);
        assert!(files(&s.due(t1 + SETTLE_GAP * 2)).is_empty(), "its time changed: seen afresh");
        let due = s.due(t1 + SETTLE_GAP * 3);
        assert_eq!(files(&due), ["new.jpg"]);
        for x in due {
            x.busy.store(false, Ordering::Release);
        }
        // rewritten at the same size, a later time: news again
        put(&d.join("new.jpg"), b"JUST WRITTEN", 30);
        let t4 = t1 + SETTLE_GAP * 3 + POLL_NOTIFIED.max(POLL_UNWATCHED);
        assert!(files(&s.due(t4)).is_empty());
        assert_eq!(files(&s.due(t4 + SETTLE_GAP)), ["new.jpg"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A folder that can't be read when the watch starts (a share not mounted yet) has no baseline
    /// yet: the files it holds when it can be read are not news, a file written after is.
    #[test]
    fn a_folder_unreadable_at_the_start_is_baselined_when_it_first_reads() {
        let d = dir("late");
        let inn = d.join("later");
        let t0 = Instant::now();
        let mut s = Service::default();
        s.plan(&planned(&inn, false, &[], None), t0);
        std::fs::create_dir_all(&inn).unwrap();
        put(&inn.join("old.jpg"), b"already there", 600);
        let t1 = t0 + POLL_UNWATCHED;
        assert!(files(&s.due(t1)).is_empty());
        assert!(files(&s.due(t1 + SETTLE_GAP)).is_empty(), "what was there is not news");
        assert!(files(&s.due(t1 + SETTLE_GAP * 2)).is_empty());
        put(&inn.join("shot.jpg"), b"new shot", 60);
        let t2 = t1 + SETTLE_GAP * 2 + POLL_NOTIFIED.max(POLL_UNWATCHED);
        let _ = s.due(t2);
        assert_eq!(files(&s.due(t2 + SETTLE_GAP)), ["shot.jpg"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A subfolder a look couldn't read is not taken for empty: its files are not forgotten, so
    /// they are not news when it can be read again; the rest of the folder is looked at as ever.
    #[test]
    fn files_of_an_unreadable_subfolder_are_not_news_when_it_returns() {
        let d = dir("gap");
        let t0 = Instant::now();
        let mut w = LiveWatch::start("test.bg", "Bg", planned(&d, true, &[], None)[0].watches[0].clone(), t0);
        let sig = |n: u64| Sig::new(n, Some(std::time::SystemTime::UNIX_EPOCH));
        let (a, b, new) = (d.join("sub").join("a.jpg"), d.join("b.jpg"), d.join("new.jpg"));
        let whole = |extra: Option<&PathBuf>| {
            let mut files = vec![(a.clone(), sig(1)), (b.clone(), sig(1))];
            files.extend(extra.map(|p| (p.clone(), sig(5))));
            Listing { files, truncated: false, gaps: vec![] }
        };
        // (the watch began on an empty folder: these are new, and reported once they settle)
        w.scanned("test.bg", Ok(whole(None)), t0 + SETTLE_GAP);
        w.scanned("test.bg", Ok(whole(None)), t0 + SETTLE_GAP * 2);
        assert_eq!(w.held.len(), 2);
        w.held.clear();
        // the subfolder refuses: only b is listed (and a new file shows up in the rest)
        let gapped = |extra: Option<&PathBuf>| {
            let mut l = whole(extra);
            l.files.retain(|(p, _)| *p != a);
            l.gaps = vec![d.join("sub")];
            l
        };
        for k in 3..6u32 {
            w.scanned("test.bg", Ok(gapped(Some(&new))), t0 + SETTLE_GAP * k);
        }
        assert_eq!(w.held, vec![(new.clone(), 5)], "the readable part is looked at as ever");
        w.held.clear();
        // it can be read again: a.jpg is not news
        for k in 6..10u32 {
            w.scanned("test.bg", Ok(whole(Some(&new))), t0 + SETTLE_GAP * k);
        }
        assert!(w.held.is_empty(), "{:?}", w.held);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A subfolder that can't be read is named in the listing, not taken for empty.
    #[cfg(unix)]
    #[test]
    fn an_unreadable_subfolder_is_a_gap_in_the_listing() {
        use std::os::unix::fs::PermissionsExt;
        let d = dir("chmod");
        std::fs::create_dir_all(d.join("locked")).unwrap();
        std::fs::write(d.join("locked").join("x.jpg"), b"x").unwrap();
        std::fs::write(d.join("ok.jpg"), b"x").unwrap();
        std::fs::set_permissions(d.join("locked"), std::fs::Permissions::from_mode(0o000)).unwrap();
        let readable = std::fs::read_dir(d.join("locked")).is_ok();
        let l = list_files(&d, true, &[]).unwrap();
        std::fs::set_permissions(d.join("locked"), std::fs::Permissions::from_mode(0o755)).unwrap();
        // (a process that can read it anyway, as root, has no gap to see)
        if !readable {
            assert_eq!(l.gaps, vec![d.join("locked")]);
            assert_eq!(l.files.len(), 1);
        }
        assert!(list_files(&d, true, &[]).unwrap().gaps.is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Many unreadable places are named as the whole folder, so the list stays small.
    #[test]
    fn gaps_are_bounded() {
        let root = PathBuf::from("/w");
        let mut gaps = Vec::new();
        for i in 0..MAX_GAPS * 3 {
            note_gap(&mut gaps, &root, &root.join(format!("d{i}")));
        }
        assert_eq!(gaps.len(), MAX_GAPS + 1);
        assert_eq!(gaps.last(), Some(&root));
        note_gap(&mut gaps, &root, &root.join("same"));
        assert_eq!(gaps.len(), MAX_GAPS + 1, "the whole folder is named already");
    }

    /// A watch on a folder that isn't there (or a file) starts, reports nothing and never panics.
    #[test]
    fn hostile_watches_never_panic() {
        let d = dir("hostile");
        std::fs::write(d.join("f.jpg"), b"x").unwrap();
        let t0 = Instant::now();
        let mut s = Service::default();
        for path in [d.join("missing"), d.join("f.jpg"), PathBuf::from(""), PathBuf::from("\u{0}")] {
            s.plan(&planned(&path, true, &["*"], Some(lcc_plugins::background::MIN_TIMER_SECONDS)), t0);
            for k in 1..4u64 {
                let due = s.due(t0 + Duration::from_secs(k * 60));
                assert!(files(&due).is_empty(), "{}", path.display());
                for x in due {
                    x.busy.store(false, Ordering::Release);
                }
            }
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}
