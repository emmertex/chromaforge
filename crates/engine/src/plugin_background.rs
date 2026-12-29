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
//! waits). Files already there when a watch starts (or resumes at start) are not reported; a file
//! written again later is. "Already there" is what the first look that could read the folder sees,
//! with the parts of it that look could not read (a subfolder that refused, an entry that could not
//! be examined) taken as there too, once they can be read; and a folder too big for one look
//! ([`MAX_SCAN_FILES`] files, [`MAX_SCAN_ENTRIES`] entries) reports nothing, and what it holds
//! beyond the look is taken as already there when a whole look comes.
//!
//! What is due is handed to the plug-in's hook on a worker of its own
//! ([`crate::cmd::plugin_programs::BackgroundTo::deliver`]): `{"hook": "watch", ...}` with up to
//! [`lcc_plugins::background::MAX_WATCH_FILES`] files (lent for reading), or `{"hook": "timer"}`,
//! with an activity row while the hook runs and its catalog requests relayed to the session's
//! thread, as a `program.end` hook's are. One hook per watch or timer runs at a time: files that
//! settle meanwhile wait for the next call (up to [`MAX_HELD`]; past that they wait for a later
//! look); a timer that comes round while its last call still runs skips that turn. A call that
//! fails, or is refused or never starts (the app is quitting, the plug-in stayed busy, the folder
//! moved), is said in the plug-in's log with the number of files it held; those files are not
//! offered again (until written again), and neither are the settled files a watch still held when
//! it was changed or stopped (the log says that too).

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
/// Most files one look lists; past it the look stops (the folder is too big to follow: nothing is
/// reported while it is, see [`Settle::absorb`]).
pub const MAX_SCAN_FILES: usize = 50_000;
/// Most entries (files and folders) one look reads: the one Auto Import's listing reads.
pub const MAX_SCAN_ENTRIES: usize = crate::import::AUTO_IMPORT_ENTRIES;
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

/// Notes that `place` (a folder, or an entry in one) could not be read all of: the whole of `root`
/// once there are many such places.
fn note_gap(gaps: &mut Vec<PathBuf>, root: &Path, place: &Path) {
    if gaps.last().is_some_and(|g| g == place || g == root) {
        return;
    }
    gaps.push(if gaps.len() < MAX_GAPS { place.to_path_buf() } else { root.to_path_buf() });
}

/// What a directory entry is, as its listing says (links not followed).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    File,
    Folder,
    Link,
    Other,
}

/// One directory entry as the lister asks about it. Each question can fail on its own (an entry
/// that listed but can't be examined), which the lister names as a gap instead of passing over.
struct Item {
    path: PathBuf,
    name: std::ffi::OsString,
    /// Hidden by the rule every watched folder shares ([`crate::walk::is_hidden_entry`]: a leading
    /// `.`, or the operating system's hidden attribute).
    hidden: bool,
    kind: std::io::Result<Kind>,
    /// Its size and modification time (asked only for the files the patterns take).
    sig: Box<dyn FnOnce() -> std::io::Result<Sig>>,
}

/// Where the lister reads folders from: the disk, or (in tests) a place that fails on cue.
trait Source {
    fn read_dir(&self, dir: &Path) -> std::io::Result<Box<dyn Iterator<Item = std::io::Result<Item>>>>;
}

struct Disk;

impl Source for Disk {
    fn read_dir(&self, dir: &Path) -> std::io::Result<Box<dyn Iterator<Item = std::io::Result<Item>>>> {
        let rd = std::fs::read_dir(dir)?;
        Ok(Box::new(rd.map(|e| {
            let e = e?;
            let kind = e.file_type().map(|t| {
                if t.is_symlink() {
                    Kind::Link
                } else if t.is_dir() {
                    Kind::Folder
                } else if t.is_file() {
                    Kind::File
                } else {
                    Kind::Other
                }
            });
            let (path, name, hidden) = (e.path(), e.file_name(), crate::walk::is_hidden_entry(&e));
            let sig: Box<dyn FnOnce() -> std::io::Result<Sig>> = Box::new(move || e.metadata().map(|m| Sig::new(m.len(), m.modified().ok())));
            Ok(Item { path, name, hidden, kind, sig })
        })))
    }
}

/// What one look may read.
#[derive(Clone, Copy)]
struct Caps {
    files: usize,
    entries: usize,
    depth: usize,
}

const CAPS: Caps = Caps { files: MAX_SCAN_FILES, entries: MAX_SCAN_ENTRIES, depth: MAX_DEPTH };

/// The regular files below `root` (in its subfolders too when `recursive`, to [`MAX_DEPTH`])
/// whose names match `patterns`, with their [`Sig`]. Hidden entries (by the rule Auto Import and
/// tethered capture use: a leading `.`, as many programs write their partial files, or the
/// operating system's hidden attribute), names that aren't UTF-8 (a plug-in can't be told them) and
/// links are left out. An error when `root` itself can't be read, or now leads elsewhere than it
/// says (it was stored resolved: a folder swapped for a link is not looked in); past
/// [`MAX_SCAN_FILES`] files or [`MAX_SCAN_ENTRIES`] entries the listing stops. A subfolder or
/// entry that can't be read is named in [`Listing::gaps`], not taken for empty.
fn list_files(root: &Path, recursive: bool, patterns: &[String]) -> Result<Listing, String> {
    let real = root.canonicalize().map_err(|e| format!("{}: {e}", root.display()))?;
    let said = root.to_str().map(lcc_plugins::background::plain);
    if said.is_none() || said != real.to_str().map(lcc_plugins::background::plain) {
        return Err(format!("{} now leads to {}; it isn't looked in", root.display(), real.display()));
    }
    scan(&Disk, root, recursive, patterns, CAPS)
}

/// [`list_files`] over `src`, within `caps`.
fn scan(src: &dyn Source, root: &Path, recursive: bool, patterns: &[String], caps: Caps) -> Result<Listing, String> {
    let mut out = Vec::new();
    let mut gaps: Vec<PathBuf> = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    let mut entries = 0usize;
    let mut first = true;
    while let Some((dir, depth)) = stack.pop() {
        let rd = match src.read_dir(&dir) {
            Ok(rd) => rd,
            Err(e) if first => return Err(format!("{}: {e}", dir.display())),
            Err(_) => {
                note_gap(&mut gaps, root, &dir);
                continue;
            }
        };
        first = false;
        for item in rd {
            // (an entry that failed to list has no name: what is in this folder is not all known)
            let Ok(item) = item else {
                note_gap(&mut gaps, root, &dir);
                continue;
            };
            entries += 1;
            if entries > caps.entries || out.len() >= caps.files {
                return Ok(Listing { files: out, truncated: true, gaps });
            }
            // a name a plug-in can't be told (it gets text) is left out
            let Some(name) = item.name.to_str() else { continue };
            if item.hidden {
                continue;
            }
            // the entry itself, links not followed
            let kind = match item.kind {
                Ok(k) => k,
                Err(_) => {
                    note_gap(&mut gaps, root, &item.path);
                    continue;
                }
            };
            match kind {
                Kind::Link | Kind::Other => continue,
                Kind::Folder => {
                    if recursive && depth < caps.depth {
                        stack.push((item.path, depth + 1));
                    }
                    continue;
                }
                Kind::File => {}
            }
            if !matches(patterns, name) {
                continue;
            }
            match (item.sig)() {
                Ok(sig) => out.push((item.path, sig)),
                Err(_) => note_gap(&mut gaps, root, &item.path),
            }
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
    /// Places no look has read all of yet (the first look's gaps, then what still refuses below
    /// them): a file first seen at or below one of them was there when the watch began, so it is
    /// taken as known, not reported; unless it shows up in a folder that already holds known files
    /// (that folder was listed before, so the file is new: a place that never reads whole, or more
    /// unreadable places than a look names, does not silence the folders that do read).
    unread: Vec<PathBuf>,
    /// No look has listed the whole folder yet (every look so far stopped at the caps): a file
    /// first seen by the first whole look may have been there all along, so it is taken as known.
    partial: bool,
}

impl Settle {
    /// What is there now is not news: the files listed, and what a place of `gaps` or the part of
    /// the folder past a `truncated` look holds, whenever it is first seen.
    fn baseline(&mut self, listing: Vec<(PathBuf, Sig)>, gaps: &[PathBuf], truncated: bool) {
        self.known = listing.into_iter().collect();
        self.settle = lcc_watch::Settle::default();
        self.unread = gaps.to_vec();
        self.partial = truncated;
    }

    /// A look that didn't list the whole folder: which files it shows shifts from look to look,
    /// so it says nothing about what is new or gone. What it shows is taken as known (never
    /// reported), nothing is forgotten, and what the whole look that follows shows for the first
    /// time is taken as known too (it may have been there all along): nothing is reported while the
    /// folder is too big to list.
    fn absorb(&mut self, listing: Vec<(PathBuf, Sig)>) {
        self.known.extend(listing);
        self.settle = lcc_watch::Settle::default();
        self.partial = true;
    }

    /// The files of `listing` (a whole folder) that settled since the last look (not empty, size
    /// and time as the last look saw them): `(path, size)`. Files that went are forgotten, so one
    /// written there again is news again; but not those below a folder of `gaps` (a place the look
    /// couldn't read, whose files only seem to have gone: they are not news when it can be read).
    /// A file first seen below a place no look has read yet ([`Settle::unread`]) and in a folder
    /// none of whose files is known, or by the first whole look after truncated ones
    /// ([`Settle::partial`]), is taken as known, not reported.
    fn fresh(&mut self, listing: Vec<(PathBuf, Sig)>, gaps: &[PathBuf]) -> Vec<(PathBuf, u64)> {
        if self.partial || !self.unread.is_empty() {
            // folders a look has listed before (they hold known files): a file new in one is news
            let listed: HashSet<PathBuf> =
                if self.partial { HashSet::new() } else { self.known.keys().filter_map(|p| p.parent().map(Path::to_path_buf)).collect() };
            let mut old = Vec::new();
            for (p, sig) in &listing {
                if self.known.contains_key(p) {
                    continue;
                }
                let seen_before = p.parent().is_some_and(|d| listed.contains(d));
                if self.partial || (!seen_before && self.unread.iter().any(|g| p.starts_with(g))) {
                    old.push((p.clone(), *sig));
                }
            }
            self.known.extend(old);
        }
        // all of the folder listed, or a place read now, is read for good: a place stays unread
        // only while it (or a folder above it) still refuses; once it reads, what still refuses
        // below it is what no look has read
        self.partial = false;
        let unread = std::mem::take(&mut self.unread);
        for g in unread {
            if gaps.iter().any(|c| g.starts_with(c)) {
                self.unread.push(g);
            } else {
                for c in gaps.iter().filter(|c| c.starts_with(&g)) {
                    if !self.unread.contains(c) {
                        self.unread.push(c.clone());
                    }
                }
            }
        }
        let present: HashSet<PathBuf> = listing.iter().map(|(p, _)| p.clone()).collect();
        let changed: Vec<(PathBuf, Sig)> = listing.into_iter().filter(|(p, sig)| self.known.get(p) != Some(sig)).collect();
        let out = self.settle.look(changed);
        self.known.extend(out.iter().cloned());
        self.known.retain(|p, _| present.contains(p) || gaps.iter().any(|g| p.starts_with(g)));
        out.into_iter().map(|(p, sig)| (p, sig.size)).collect()
    }

    /// Files [`Settle::fresh`] gave that nobody took (too many waiting for the hook): not reported
    /// after all, so seen afresh by the next looks and offered then.
    fn give_back(&mut self, files: &[(PathBuf, u64)]) {
        for (p, _) in files {
            self.known.remove(p);
        }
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
    /// More files settled than the hook can be given ([`MAX_HELD`]); the rest wait for a later
    /// look (said once in the plug-in's log).
    crowded: bool,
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
            crowded: false,
            plugin_name: plugin_name.to_string(),
            spec,
        };
        w.watch_os();
        w.look(plugin, now);
        w
    }

    /// Says in the plug-in's log that the settled files this watch still held (waiting for its
    /// hook) are not handed over, as the watch `why` (changed: it looks afresh; stopped).
    fn say_unhanded(&self, plugin: &str, why: &str) {
        if !self.held.is_empty() {
            let (id, n) = (&self.spec.id, self.held.len());
            background_log(plugin, &format!("watch {id:?} {why}: {n} new files that were waiting for its hook are not handed over"));
        }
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
                        &format!(
                            "watch {id:?}: its folder holds more than {MAX_SCAN_FILES} files or {MAX_SCAN_ENTRIES} entries, too many to follow; \
                             new files there are not reported while it does, nor are those that arrive meanwhile once it holds fewer"
                        ),
                    );
                }
                self.truncated = l.truncated;
                if !l.gaps.is_empty() && !self.gapped {
                    let id = &self.spec.id;
                    background_log(plugin, &format!("watch {id:?}: part of its folder can't be read; files there are left alone until it can"));
                }
                self.gapped = !l.gaps.is_empty();
                if first {
                    self.settle.baseline(l.files, &l.gaps, l.truncated);
                } else if l.truncated {
                    self.settle.absorb(l.files);
                } else {
                    let mut fresh = self.settle.fresh(l.files, &l.gaps);
                    let room = MAX_HELD.saturating_sub(self.held.len());
                    // (the crowd is over once its hook took what waited, not at a look that settled nothing)
                    if self.held.is_empty() {
                        self.crowded = false;
                    }
                    if fresh.len() > room {
                        // not dropped: given back, they are seen again and offered when there is room
                        let rest = fresh.split_off(room);
                        self.settle.give_back(&rest);
                        if !std::mem::replace(&mut self.crowded, true) {
                            let id = &self.spec.id;
                            background_log(
                                plugin,
                                &format!("watch {id:?}: more new files than its hook can be given at once; {} wait for a later look", rest.len()),
                            );
                        }
                    }
                    self.held.extend(fresh);
                }
                // (a crowd waits for its hook, not for a second look of every few seconds)
                let soon = self.settle.pending() && !self.crowded;
                self.next_scan = now + if soon { SETTLE_GAP } else { self.poll() };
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
                        if let Some(old) = self.watches.get(&key) {
                            old.say_unhanded(&p.plugin, "was changed");
                        }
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
        for ((plugin, _), w) in self.watches.iter().filter(|(k, _)| !want_w.contains(*k)) {
            w.say_unhanded(plugin, "stopped");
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
                    None => {
                        say_failed(&d, "the app has no session to run it in");
                        d.busy.store(false, Ordering::Release);
                    }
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

/// Calls the hook for `d` and says in the plug-in's log, with the app's, when it failed.
pub(crate) fn deliver_logged(to: &BackgroundTo, d: &Due) {
    if let Err(e) = to.deliver(&d.plugin, &d.plugin_name, &d.event) {
        log::info!("plug-in {}: background hook: {e}", d.plugin);
        say_failed(d, &e);
    }
}

/// Says in plug-in `d.plugin`'s log that the call for `d` failed (or never ran), and, for a watch,
/// which files it held: they are not offered again. (The manager logs a call that began and
/// failed; one refused or never started, or a busy plug-in that stayed busy, leaves no other trace
/// the plug-in's author or the user sees.)
fn say_failed(d: &Due, why: &str) {
    let line = match &d.event {
        Event::Watch { id, files, .. } => {
            format!("watch {id:?}: the call for {} new files failed ({why}); they are not offered again unless written again", files.len())
        }
        Event::Timer { id } => format!("timer {id:?}: its call failed ({why})"),
    };
    background_log(&d.plugin, &line);
}

/// Runs `d` on a worker of its own.
pub(crate) fn dispatch(to: BackgroundTo, d: Due) {
    let busy = Busy(d.busy.clone());
    let plugin = d.plugin.clone();
    let work = move || {
        let _busy = busy;
        deliver_logged(&to, &d);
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
    /// listing shifted, are never reported. The whole look afterwards takes what it shows for the
    /// first time as there already; only files written after it are news.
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
        // whole again: what arrived while the looks stopped short can't be told from what was
        // there, so nothing is reported; a file written after is
        let whole = vec![(a.clone(), sig(1)), (b.clone(), sig(1)), (c.clone(), sig(1)), (new.clone(), sig(5))];
        w.scanned("test.bg", Ok(Listing { files: whole.clone(), truncated: false, gaps: vec![] }), t0 + SETTLE_GAP * 10);
        w.scanned("test.bg", Ok(Listing { files: whole.clone(), truncated: false, gaps: vec![] }), t0 + SETTLE_GAP * 11);
        assert!(w.held.is_empty(), "{:?}", w.held);
        let late = d.join("late");
        let mut with_late = whole;
        with_late.push((late.clone(), sig(6)));
        w.scanned("test.bg", Ok(Listing { files: with_late.clone(), truncated: false, gaps: vec![] }), t0 + SETTLE_GAP * 12);
        w.scanned("test.bg", Ok(Listing { files: with_late, truncated: false, gaps: vec![] }), t0 + SETTLE_GAP * 13);
        assert_eq!(w.held, vec![(late, 6)]);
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

    /// A look at a folder that isn't there yet: a watch with nothing baselined, whose first look
    /// is the one the test hands it.
    fn unbaselined(tag: &str, recursive: bool) -> (LiveWatch, PathBuf, Instant) {
        let d = dir(tag);
        let missing = d.join("missing");
        let t0 = Instant::now();
        let w = LiveWatch::start("test.bg", "Bg", planned(&missing, recursive, &[], None)[0].watches[0].clone(), t0);
        assert!(!w.baselined, "the folder isn't there");
        (w, d, t0)
    }

    fn sig(n: u64) -> Sig {
        Sig::new(n, Some(std::time::SystemTime::UNIX_EPOCH))
    }

    fn look(files: &[(&PathBuf, u64)], gaps: &[&PathBuf], truncated: bool) -> Result<Listing, String> {
        Ok(Listing {
            files: files.iter().map(|(p, n)| ((*p).clone(), sig(*n))).collect(),
            truncated,
            gaps: gaps.iter().map(|g| (*g).clone()).collect(),
        })
    }

    /// The first successful look with a subfolder that refused: the files it holds when it can be
    /// read were there when the watch began, so they are not news; a file written after is (also
    /// one written elsewhere while the subfolder still refused). A place that still refuses
    /// further down keeps its files quiet until it is read too.
    #[test]
    fn files_of_a_subfolder_unreadable_at_the_first_look_are_not_news() {
        let (mut w, d, t0) = unbaselined("gapfirst", true);
        let (sub, deep) = (d.join("sub"), d.join("sub").join("deep"));
        let (b, a, a2, new, y, later) =
            (d.join("b.jpg"), sub.join("a.jpg"), sub.join("a2.jpg"), d.join("new.jpg"), deep.join("y.jpg"), sub.join("later.jpg"));
        // the first look: sub refuses
        w.scanned("test.bg", look(&[(&b, 1)], &[&sub], false), t0);
        // sub reads (deep still refuses): a and a2 were there; new is news
        for k in 1..4u32 {
            w.scanned("test.bg", look(&[(&b, 1), (&a, 1), (&a2, 1), (&new, 5)], &[&deep], false), t0 + SETTLE_GAP * k);
        }
        assert_eq!(w.held, vec![(new.clone(), 5)], "only what arrived elsewhere is news");
        w.held.clear();
        // deep reads: y was there under the place nobody had read
        for k in 4..8u32 {
            w.scanned("test.bg", look(&[(&b, 1), (&a, 1), (&a2, 1), (&new, 5), (&y, 1)], &[], false), t0 + SETTLE_GAP * k);
        }
        assert!(w.held.is_empty(), "{:?}", w.held);
        // everything is read now: a file written below it is news
        for k in 8..11u32 {
            w.scanned("test.bg", look(&[(&b, 1), (&a, 1), (&a2, 1), (&new, 5), (&y, 1), (&later, 7)], &[], false), t0 + SETTLE_GAP * k);
        }
        assert_eq!(w.held, vec![(later, 7)]);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A subfolder that refused at the first look and reads later, but for a place inside it that
    /// goes on refusing: once it has been read, a file written into it is news; only the place
    /// that still refuses stays quiet.
    #[test]
    fn a_place_that_goes_on_refusing_does_not_silence_the_folder_above_it() {
        let (mut w, d, t0) = unbaselined("gapstays", true);
        let (sub, private) = (d.join("sub"), d.join("sub").join("private"));
        let (b, a, later, p) = (d.join("b.jpg"), sub.join("a.jpg"), sub.join("later.jpg"), private.join("p.jpg"));
        w.scanned("test.bg", look(&[(&b, 1)], &[&sub], false), t0);
        // sub reads, private never does: a was there
        for k in 1..4u32 {
            w.scanned("test.bg", look(&[(&b, 1), (&a, 1)], &[&private], false), t0 + SETTLE_GAP * k);
        }
        assert!(w.held.is_empty(), "{:?}", w.held);
        // a file written into sub while private still refuses is news
        for k in 4..8u32 {
            w.scanned("test.bg", look(&[(&b, 1), (&a, 1), (&later, 7)], &[&private], false), t0 + SETTLE_GAP * k);
        }
        assert_eq!(w.held, vec![(later.clone(), 7)]);
        w.held.clear();
        // private reads at last: what it holds was there all along
        for k in 8..12u32 {
            w.scanned("test.bg", look(&[(&b, 1), (&a, 1), (&later, 7), (&p, 1)], &[], false), t0 + SETTLE_GAP * k);
        }
        assert!(w.held.is_empty(), "{:?}", w.held);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The whole folder named as a gap at the first look and at every look after (an entry of it
    /// that never lists, or more unreadable places than a look names): the watch still reports a
    /// file written into a folder it has listed before; a file first seen in a folder it knows
    /// nothing of may have been there all along and stays quiet.
    #[test]
    fn a_gap_at_the_top_that_never_clears_does_not_silence_the_watch() {
        let (mut w, d, t0) = unbaselined("gaptop", true);
        let (sub, other) = (d.join("sub"), d.join("other"));
        let (b, a, new, new_below, unknown) = (d.join("b.jpg"), sub.join("a.jpg"), d.join("new.jpg"), sub.join("new.jpg"), other.join("x.jpg"));
        w.scanned("test.bg", look(&[(&b, 1), (&a, 1)], &[&d], false), t0);
        for k in 1..5u32 {
            w.scanned("test.bg", look(&[(&b, 1), (&a, 1), (&new, 5), (&new_below, 6), (&unknown, 1)], &[&d], false), t0 + SETTLE_GAP * k);
        }
        let mut held = w.held.clone();
        held.sort();
        assert_eq!(held, vec![(new, 5), (new_below, 6)], "the folders it has listed are followed; the one it knew nothing of is not news");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A first look that stopped at the caps lists only part of the folder: the files a later
    /// whole look shows beyond it were there all along, not news; nothing is reported while the
    /// looks stop short; a file written once the folder can be listed whole is news.
    #[test]
    fn files_past_the_cap_at_the_first_look_are_not_news_when_a_whole_look_comes() {
        let (mut w, d, t0) = unbaselined("capfirst", false);
        let (a, b, c, e, f) = (d.join("a"), d.join("b"), d.join("c"), d.join("e"), d.join("f"));
        w.scanned("test.bg", look(&[(&a, 1), (&b, 1)], &[], true), t0);
        w.scanned("test.bg", look(&[(&a, 1), (&b, 1), (&f, 3)], &[], true), t0 + SETTLE_GAP);
        assert!(w.held.is_empty() && w.truncated);
        // whole at last: c and e were never listed, f arrived meanwhile: none is reported
        for k in 2..6u32 {
            w.scanned("test.bg", look(&[(&a, 1), (&b, 1), (&c, 1), (&e, 1), (&f, 3)], &[], false), t0 + SETTLE_GAP * k);
        }
        assert!(w.held.is_empty(), "{:?}", w.held);
        // and from then on a new file is news
        let g = d.join("g");
        for k in 6..9u32 {
            w.scanned("test.bg", look(&[(&a, 1), (&b, 1), (&c, 1), (&e, 1), (&f, 3), (&g, 9)], &[], false), t0 + SETTLE_GAP * k);
        }
        assert_eq!(w.held, vec![(g, 9)]);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The first look stopped at the caps and the very next one is whole: what only the whole look
    /// shows was there at the start, so it is not news.
    #[test]
    fn a_whole_look_right_after_a_truncated_first_one_reports_nothing_old() {
        let (mut w, d, t0) = unbaselined("capdirect", false);
        let (a, b, c) = (d.join("a"), d.join("b"), d.join("c"));
        w.scanned("test.bg", look(&[(&a, 1)], &[], true), t0);
        for k in 1..4u32 {
            w.scanned("test.bg", look(&[(&a, 1), (&b, 1), (&c, 1)], &[], false), t0 + SETTLE_GAP * k);
        }
        assert!(w.held.is_empty(), "{:?}", w.held);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A truncated look *after* the first still ends with a whole look that takes what it first
    /// shows as known.
    #[test]
    fn a_look_that_stops_short_later_hides_nothing_old_when_it_is_whole_again() {
        let (mut w, d, t0) = unbaselined("capmid", false);
        let (a, b, c) = (d.join("a"), d.join("b"), d.join("c"));
        w.scanned("test.bg", look(&[(&a, 1), (&b, 1)], &[], false), t0);
        w.scanned("test.bg", look(&[(&a, 1)], &[], true), t0 + SETTLE_GAP);
        for k in 2..5u32 {
            w.scanned("test.bg", look(&[(&a, 1), (&b, 1), (&c, 2)], &[], false), t0 + SETTLE_GAP * k);
        }
        assert!(w.held.is_empty(), "c arrived while the look stopped short; it is not reported: {:?}", w.held);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// More files settle than the hook can be given: the excess are not forgotten, they are offered
    /// by a later look once there is room.
    #[test]
    fn files_past_the_most_held_wait_for_a_later_look() {
        let (mut w, d, t0) = unbaselined("held", false);
        w.scanned("test.bg", look(&[], &[], false), t0);
        w.held = (0..MAX_HELD - 1).map(|n| (PathBuf::from(format!("/queued/{n}")), 1)).collect();
        let (x, y, z) = (d.join("x"), d.join("y"), d.join("z"));
        let all = [(&x, 4), (&y, 4), (&z, 4)];
        for k in 1..4u32 {
            w.scanned("test.bg", look(&all, &[], false), t0 + SETTLE_GAP * k);
        }
        assert_eq!(w.held.len(), MAX_HELD, "room for exactly one");
        assert!(w.crowded);
        // the hook took them: the two left over are offered, not lost
        w.held.clear();
        for k in 4..7u32 {
            w.scanned("test.bg", look(&all, &[], false), t0 + SETTLE_GAP * k);
        }
        assert_eq!(w.held.len(), 2, "{:?}", w.held);
        assert!(!w.crowded);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A lister that fails on cue: each folder's entries, or no listing at all.
    #[derive(Clone)]
    enum Spec {
        File(&'static str, u64),
        Folder(&'static str),
        Hidden(&'static str),
        Link(&'static str),
        /// An entry that fails to list at all.
        Lost,
        /// An entry whose type can't be had.
        KindFails(&'static str),
        /// A file whose size and time can't be had.
        MetaFails(&'static str),
    }

    struct Fake(HashMap<PathBuf, Vec<Spec>>);

    impl Source for Fake {
        fn read_dir(&self, dir: &Path) -> std::io::Result<Box<dyn Iterator<Item = std::io::Result<Item>>>> {
            let specs = self.0.get(dir).ok_or_else(|| std::io::Error::other("refused"))?;
            let items: Vec<std::io::Result<Item>> = specs
                .iter()
                .map(|sp| {
                    let item = |name: &str, hidden: bool, kind: std::io::Result<Kind>, sig: std::io::Result<Sig>| {
                        Ok(Item { path: dir.join(name), name: name.into(), hidden, kind, sig: Box::new(move || sig) })
                    };
                    let no_sig = || Err(std::io::Error::other("failed"));
                    let no_kind = || Err(std::io::Error::other("failed"));
                    match sp {
                        Spec::File(n, size) => item(n, false, Ok(Kind::File), Ok(Sig::sized(*size))),
                        Spec::Folder(n) => item(n, false, Ok(Kind::Folder), no_sig()),
                        Spec::Hidden(n) => item(n, true, Ok(Kind::File), Ok(Sig::sized(1))),
                        Spec::Link(n) => item(n, false, Ok(Kind::Link), Ok(Sig::sized(1))),
                        Spec::Lost => Err(std::io::Error::other("lost")),
                        Spec::KindFails(n) => item(n, false, no_kind(), Ok(Sig::sized(1))),
                        Spec::MetaFails(n) => item(n, false, Ok(Kind::File), no_sig()),
                    }
                })
                .collect();
            Ok(Box::new(items.into_iter()))
        }
    }

    /// The names of a look's files under `root`, with `/` between the parts on every platform:
    /// the paths a `PathBuf::join` builds carry the platform's own separator (`\` on Windows).
    fn names(l: &Listing, root: &Path) -> Vec<String> {
        l.files.iter().map(|(p, _)| p.strip_prefix(root).unwrap().display().to_string().replace(std::path::MAIN_SEPARATOR, "/")).collect()
    }

    /// Every way a single entry can fail to be examined is named as a gap (the entry's own path, or
    /// its folder when it has no name to give), and a folder that refuses is one too; none is
    /// taken for empty or passed over. The rest of the folder is listed as ever.
    #[test]
    fn each_entry_that_cannot_be_examined_is_a_gap() {
        let root = PathBuf::from("/w");
        let fake = Fake(HashMap::from([
            (
                root.clone(),
                vec![
                    Spec::File("a.jpg", 1),
                    Spec::KindFails("k"),
                    Spec::MetaFails("m.jpg"),
                    Spec::Folder("refuses"),
                    Spec::Folder("ok"),
                    Spec::File("z.jpg", 2),
                ],
            ),
            (root.join("ok"), vec![Spec::File("inner.jpg", 3), Spec::Lost]),
        ]));
        let l = scan(&fake, &root, true, &[], CAPS).unwrap();
        // (the stack pops the folders last-pushed first: ok is read, then refuses; an entry that fails to list
        // names its folder)
        assert_eq!(l.gaps, vec![root.join("k"), root.join("m.jpg"), root.join("ok"), root.join("refuses")]);
        let mut got = names(&l, &root);
        got.sort();
        assert_eq!(got, ["a.jpg", "ok/inner.jpg", "z.jpg"]);
        assert!(!l.truncated);
        // each site alone
        for (spec, gap) in [(Spec::Lost, "/w"), (Spec::KindFails("k"), "/w/k"), (Spec::MetaFails("m.jpg"), "/w/m.jpg")] {
            let fake = Fake(HashMap::from([(root.clone(), vec![Spec::File("a.jpg", 1), spec])]));
            let l = scan(&fake, &root, false, &[], CAPS).unwrap();
            assert_eq!(l.gaps, vec![PathBuf::from(gap)]);
            assert_eq!(names(&l, &root), ["a.jpg"]);
        }
        // a root that refuses is an error, not a gap
        assert!(scan(&Fake(HashMap::new()), &root, true, &[], CAPS).is_err());
    }

    /// Hidden entries, links and entries other than files and folders are left out; a pattern
    /// leaves out names it doesn't take, without asking their size.
    #[test]
    fn hidden_entries_links_and_unmatched_names_are_left_out() {
        let root = PathBuf::from("/w");
        let fake = Fake(HashMap::from([(
            root.clone(),
            vec![
                Spec::File("a.cr3", 1),
                Spec::Hidden("b.cr3"),
                Spec::Link("c.cr3"),
                Spec::File("d.txt", 1),
                Spec::MetaFails("e.txt"),
                Spec::Folder("sub"),
            ],
        )]));
        let l = scan(&fake, &root, false, &["*.cr3".to_string()], CAPS).unwrap();
        assert_eq!(names(&l, &root), ["a.cr3"]);
        assert!(l.gaps.is_empty(), "e.txt isn't taken by the patterns, so nothing is asked of it: {:?}", l.gaps);
    }

    /// The caps, each at, below and above: a look stops (truncated) when it meets the entry after
    /// the last file it may keep, or the entry after the most it may read; the depth cap stops
    /// the descent without calling the look truncated.
    #[test]
    fn caps_are_pinned_at_below_and_above() {
        let root = PathBuf::from("/w");
        let files = |n: usize| (0..n).map(|i| Spec::File(["f0", "f1", "f2", "f3", "f4", "f5"][i], 1)).collect::<Vec<_>>();
        let at = |specs: Vec<Spec>, caps: Caps| scan(&Fake(HashMap::from([(root.clone(), specs)])), &root, false, &[], caps).unwrap();
        let caps = Caps { files: 3, entries: 5, depth: 1 };
        // files: 2 and 3 (the cap) fit; a fourth entry after 3 files is where it stops
        assert!(!at(files(2), caps).truncated);
        let l = at(files(3), caps);
        assert!(!l.truncated && l.files.len() == 3, "exactly the cap is the whole folder");
        let l = at(files(4), caps);
        assert!(l.truncated && l.files.len() == 3);
        // (any entry after the cap shows there is more, a hidden one included)
        let mut hid = files(3);
        hid.push(Spec::Hidden("h"));
        assert!(at(hid, caps).truncated);
        // entries: 5 hidden entries are the cap; a sixth stops it
        let hidden = |n: usize| (0..n).map(|_| Spec::Hidden("h")).collect::<Vec<_>>();
        assert!(!at(hidden(4), caps).truncated);
        assert!(!at(hidden(5), caps).truncated);
        assert!(at(hidden(6), caps).truncated);
        // depth 1: the folder below the root is looked in, the one below it is not
        let tree = HashMap::from([
            (root.clone(), vec![Spec::Folder("one")]),
            (root.join("one"), vec![Spec::File("a.jpg", 1), Spec::Folder("two")]),
            (root.join("one").join("two"), vec![Spec::File("b.jpg", 1)]),
        ]);
        let l = scan(&Fake(tree), &root, true, &[], caps).unwrap();
        assert_eq!(names(&l, &root), ["one/a.jpg"]);
        assert!(!l.truncated && l.gaps.is_empty());
    }

    /// The listing leaves out what the rule every watched folder shares ([`crate::walk::is_hidden_entry`])
    /// calls hidden: here the entries a real folder holds, each checked against that rule itself.
    #[test]
    fn hidden_is_decided_by_the_shared_rule() {
        let d = dir("hidden");
        std::fs::create_dir_all(d.join(".dotdir")).unwrap();
        std::fs::create_dir_all(d.join("shown")).unwrap();
        for f in [".dot.jpg", "shown.jpg", ".dotdir/in.jpg", "shown/in.jpg"] {
            std::fs::write(d.join(f), b"x").unwrap();
        }
        let mut expected: Vec<String> = Vec::new();
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let hidden = crate::walk::is_hidden_entry(&e);
            assert_eq!(hidden, e.file_name().to_string_lossy().starts_with('.'), "(a dot name is hidden on every platform)");
            if !hidden && e.file_type().unwrap().is_file() {
                expected.push(e.file_name().to_string_lossy().into_owned());
            }
        }
        expected.push("shown/in.jpg".into());
        expected.sort();
        let l = list_files(&d, true, &[]).unwrap();
        let mut got = names(&l, &d);
        got.sort();
        assert_eq!(got, expected);
        assert_eq!(got, ["shown.jpg", "shown/in.jpg"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// macOS's hidden flag (Finder's "hidden", as `chflags hidden` sets it) hides a folder and what
    /// is below it, as it does for Auto Import and tethered capture.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_folder_hidden_by_the_system_flag_is_not_looked_in() {
        let d = dir("flag");
        std::fs::create_dir_all(d.join("flagged")).unwrap();
        std::fs::write(d.join("flagged").join("in.jpg"), b"x").unwrap();
        std::fs::write(d.join("shown.jpg"), b"x").unwrap();
        let ok = std::process::Command::new("/usr/bin/chflags").arg("hidden").arg(d.join("flagged")).status().map(|s| s.success());
        assert_eq!(ok.ok(), Some(true), "chflags hidden");
        assert_eq!(names(&list_files(&d, true, &[]).unwrap(), &d), ["shown.jpg"]);
        let _ = std::process::Command::new("/usr/bin/chflags").arg("nohidden").arg(d.join("flagged")).status();
        let _ = std::fs::remove_dir_all(&d);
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
