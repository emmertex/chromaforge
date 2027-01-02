//! The import review without the wait (the review used to read every file before it opened).
//!
//! [`list_with`] gives the review's candidates from the file list and the library alone: no file
//! content is read. [`Checker`] then works in the background: one small read per file for its
//! capture time and camera (a raw's thumbnail comes from the same read, [`Checker::thumb_loader`]),
//! and after that a whole read of only the files that may be duplicates, which are confirmed by
//! content as [`super::scan_files`] confirms them. The import checks every file by content again,
//! so nothing here decides what gets imported on its own.

use std::collections::{HashMap, HashSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use lcc_catalog::{MediaKind, Photo, PhotoId};

use super::{HeldCompanions, ImportCandidate, ScanInput, ScanOutput, ScanProgress};
use crate::media::{PreviewLoader, ProbeInfo};

/// The one small read: a camera raw's capture time, camera and grid thumbnail are all within it
/// (measured on 300 Z 8 NEFs). A file it isn't enough for is read as before.
pub const HEAD_BYTES: u64 = 384 * 1024;
/// Small reads at once (measured on a CFexpress card: 4 at once take 2 ms a file, 1 takes 7).
const HEAD_THREADS: usize = 4;
/// Whole reads at once (hashing keeps them on the disk; more only competes for the card).
const FULL_THREADS: usize = 2;

/// Whether two capture times leave it open that two files of the same size are the same: they are
/// ruled out only when both have a fraction of a second and the fractions differ.
pub fn may_be_same(a: Option<&str>, b: Option<&str>) -> bool {
    match (fraction(a), fraction(b)) {
        (Some(x), Some(y)) => x == y,
        _ => true,
    }
}

/// The digits after the seconds' decimal point without trailing zeros (`.5`, `.50` and `.500` are
/// the same number), `None` when the time has none.
fn fraction(time: Option<&str>) -> Option<&str> {
    let (_, clock) = time?.split_once('T')?;
    let (_, after) = clock.split_once('.')?;
    let end = after.find(|c: char| !c.is_ascii_digit()).unwrap_or(after.len());
    let digits = after.get(..end).filter(|d| !d.is_empty())?;
    Some(digits.trim_end_matches('0'))
}

/// A capture time to the second, `YYYY-MM-DDTHH:MM:SS`.
fn to_second(time: &str) -> Option<&str> {
    time.get(..19)
}

/// One candidate as the checker sees it.
struct File {
    path: String,
    name: String,
    size: u64,
    video: bool,
    /// The library has a photo at this path: nothing to read or decide.
    known: bool,
    /// The record of a file only browsed in Local, and its hash if it has one.
    record: Option<PhotoId>,
    record_hash: Option<String>,
}

/// What [`list_with`] leaves for [`Checker::start`].
pub struct CheckPlan {
    library: Arc<lcc_catalog::Catalog>,
    skip: Option<PathBuf>,
    waiting: super::Waiting,
    probe: Option<crate::media::FileProbe>,
    companions: bool,
    files: Vec<File>,
    sources: Vec<PathBuf>,
}

/// The candidates of `paths` from the file list and the library: names, sizes, the files the
/// library already lists at their path, and JPEGs beside raws by name. Reads no file contents.
pub fn list_with(input: ScanInput, paths: &[String], progress: &ScanProgress, subfolders: bool) -> (ScanOutput, CheckPlan) {
    let expansion = super::expand_report_subfolders(paths, input.skip.as_deref(), crate::walk::Limits::default(), subfolders);
    let files = expansion.files;
    progress.total.store(files.len(), Ordering::Relaxed);
    let by_path = super::library_files(&input.library, &files);
    let stats = file_stats(&files);
    // a browsed record with a hash is a duplicate or not from the library alone
    let known_hashes: HashMap<String, PhotoId> = super::library_hashes(
        &input.library,
        by_path.values().filter(|(_, c, _)| c.local).filter_map(|(_, _, h)| h.as_deref()),
        input.skip.as_deref(),
        &input.waiting,
    );
    let mut seen: HashMap<String, PhotoId> = HashMap::new();
    let mut candidates = Vec::with_capacity(files.len());
    let mut checked = Vec::with_capacity(files.len());
    for path in files {
        let name = Path::new(&path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.clone());
        let stat = stats.get(&path);
        let (size, modified) = stat.cloned().unwrap_or_default();
        let video = super::is_video_name(&name);
        let mut file = File { path: path.clone(), name: name.clone(), size, video, known: false, record: None, record_hash: None };
        let mut c = match by_path.get(Path::new(&path)) {
            Some((id, c, hash)) => {
                let mut c = c.clone();
                c.name = name;
                file.known = !c.local;
                if c.local {
                    file.record = Some(*id);
                    file.record_hash.clone_from(hash);
                    if let Some(h) = hash {
                        match known_hashes.get(h).copied().or_else(|| seen.get(h).copied()) {
                            Some(existing) => {
                                c.duplicate = Some("content".into());
                                c.existing = Some(existing.0);
                            }
                            None => {
                                seen.insert(h.clone(), *id);
                            }
                        }
                    }
                }
                c
            }
            None => ImportCandidate {
                path: path.clone(),
                format: format_of(&path),
                kind: if video {
                    MediaKind::Video
                } else if super::is_raw_pair_name(&path) {
                    MediaKind::Raw
                } else {
                    MediaKind::default()
                },
                name,
                file_size: size,
                captured: modified,
                ..Default::default()
            },
        };
        // (a path given that is no file: gone since it was picked)
        if stat.is_none()
            && let Err(e) = std::fs::metadata(&path)
        {
            c.error = Some(format!("{path}: {e}"));
            file.known = true;
        }
        candidates.push(c);
        checked.push(file);
    }
    if input.companions {
        super::mark_companions(&input.library, &mut candidates);
    }
    progress.done.store(candidates.len(), Ordering::Relaxed);
    let out = ScanOutput {
        candidates,
        // (an earlier review's reads stay for the import; each is checked against its file there)
        probes: input.cache,
        truncated: expansion.truncated,
        unreadable: expansion.unreadable,
        unsupported: expansion.unsupported,
    };
    let plan = CheckPlan {
        library: input.library,
        skip: input.skip,
        waiting: input.waiting,
        probe: input.probe,
        companions: input.companions,
        files: checked,
        sources: paths.iter().map(PathBuf::from).collect(),
    };
    (out, plan)
}

fn format_of(path: &str) -> String {
    let ext = Path::new(path).extension().map(|e| e.to_string_lossy().to_uppercase()).unwrap_or_default();
    if ext == "JPG" { "JPEG".into() } else { ext }
}

/// Size and modification time (as a probe records it) of each file, from one listing per folder:
/// opening every file of a card to ask takes seconds.
fn file_stats(files: &[String]) -> HashMap<String, (u64, Option<String>)> {
    let mut folders: HashMap<&Path, Vec<&String>> = HashMap::new();
    for f in files {
        folders.entry(Path::new(f).parent().unwrap_or(Path::new("."))).or_default().push(f);
    }
    let stat = |m: std::fs::Metadata| {
        let secs = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).and_then(|d| i64::try_from(d.as_secs()).ok());
        (m.len(), secs.and_then(lcc_catalog::dates::local))
    };
    let mut out = HashMap::with_capacity(files.len());
    for (dir, wanted) in folders {
        let mut listed: HashMap<std::ffi::OsString, std::fs::Metadata> =
            std::fs::read_dir(if dir.as_os_str().is_empty() { Path::new(".") } else { dir })
                .map(|rd| rd.flatten().filter_map(|e| e.metadata().ok().filter(|m| m.is_file()).map(|m| (e.file_name(), m))).collect())
                .unwrap_or_default();
        for f in wanted {
            // (a link isn't a file in its folder's listing: asked of its target)
            let m = Path::new(f).file_name().and_then(|n| listed.remove(n)).or_else(|| std::fs::metadata(f).ok());
            if let Some(m) = m {
                out.insert(f.clone(), stat(m));
            }
        }
    }
    out
}

/// What the background work found about one candidate (by its place in the list).
#[derive(Debug)]
pub enum Found {
    /// From the small read.
    Head {
        index: usize,
        captured: Option<String>,
        camera: String,
        body: Option<String>,
    },
    /// From a whole read: the candidate's facts, and the probe the import that follows reuses.
    Probe {
        index: usize,
        path: String,
        info: Box<ProbeInfo>,
    },
    Unreadable {
        index: usize,
        error: String,
    },
    /// Confirmed by content: the library or an earlier file of the list has these bytes.
    Duplicate {
        index: usize,
        existing: Option<u64>,
    },
}

impl Found {
    pub fn index(&self) -> usize {
        match self {
            Found::Head { index, .. } | Found::Probe { index, .. } | Found::Unreadable { index, .. } | Found::Duplicate { index, .. } => *index,
        }
    }

    /// Put the facts of this result into its candidate, as [`super::scan_files`] fills them.
    /// Duplicates are the caller's to mark: its checkboxes follow.
    pub fn fill(&self, c: &mut ImportCandidate) {
        match self {
            Found::Head { captured, camera, body, .. } => {
                if let Some(t) = captured {
                    c.captured = Some(t.clone());
                }
                if c.kind == MediaKind::Raw {
                    c.camera.clone_from(camera);
                    c.body.clone_from(body);
                }
            }
            Found::Probe { info, .. } => super::fill_from_probe(c, info),
            Found::Unreadable { error, .. } => c.error = Some(error.clone()),
            Found::Duplicate { .. } => {}
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Head {
    Waiting,
    Claimed,
    Done,
}

#[derive(Default)]
struct Facts {
    time: Option<String>,
    meta: Option<Box<lcc_catalog::Meta>>,
    /// The small read couldn't describe the file: only a whole read can.
    whole: bool,
}

#[derive(Default)]
struct State {
    heads: Vec<Head>,
    facts: Vec<Facts>,
    hashes: Vec<Option<String>>,
    marked: HashSet<usize>,
    found: Vec<Found>,
    by_hash: HashMap<String, PhotoId>,
}

struct Shared {
    files: Vec<File>,
    sources: Vec<PathBuf>,
    state: Mutex<State>,
    cancel: AtomicBool,
    hold: AtomicBool,
    heads_done: AtomicUsize,
    heads_total: usize,
    full_done: AtomicUsize,
    full_total: AtomicUsize,
    finished: AtomicBool,
    gone: AtomicBool,
}

/// How far the background work is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CheckProgress {
    pub heads_done: usize,
    pub heads_total: usize,
    pub full_done: usize,
    pub full_total: usize,
    pub finished: bool,
    /// The source went away: this many files were not checked.
    pub not_checked: Option<usize>,
}

/// The background work of an import review. Dropping it stops the work after the current file.
pub struct Checker {
    shared: Arc<Shared>,
}

impl Drop for Checker {
    fn drop(&mut self) {
        self.shared.cancel.store(true, Ordering::Relaxed);
    }
}

/// Ends the check however its thread ends, a panic included: a review never waits for a check
/// that is gone. Files it didn't get to stay unmarked (the import compares them itself).
struct Finish<'a>(&'a Shared);

impl Drop for Finish<'_> {
    fn drop(&mut self) {
        self.0.finished.store(true, Ordering::Release);
    }
}

/// A claimed small read that is given up (its thumbnail job panicked) counts as done, so the
/// check doesn't wait for it.
struct Claim<'a>(&'a Shared, usize);

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        let mut state = lock(self.0);
        if let Some(h) = state.heads.get_mut(self.1)
            && *h == Head::Claimed
        {
            *h = Head::Done;
            self.0.heads_done.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn lock(shared: &Shared) -> std::sync::MutexGuard<'_, State> {
    shared.state.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Checker {
    pub fn start(plan: CheckPlan) -> Checker {
        let CheckPlan { library, skip, waiting, probe, companions, files, sources } = plan;
        let shared = new_shared(files, sources);
        let worker = shared.clone();
        std::thread::spawn(move || {
            let _finish = Finish(&worker);
            run(&worker, &library, skip.as_deref(), &waiting, probe.as_ref(), companions);
        });
        Checker { shared }
    }

    /// What was found since the last call.
    pub fn take(&self) -> Vec<Found> {
        std::mem::take(&mut lock(&self.shared).found)
    }

    /// Still reading, or (with `taking`) holding results not yet taken.
    pub fn busy(&self, taking: bool) -> bool {
        !self.shared.finished.load(Ordering::Acquire) || taking && !lock(&self.shared).found.is_empty()
    }

    pub fn progress(&self) -> CheckProgress {
        let s = &self.shared;
        // (finished is read first: once it is set, the counts below are the last ones)
        let finished = s.finished.load(Ordering::Acquire);
        let (heads_done, full_done, full_total) =
            (s.heads_done.load(Ordering::Relaxed), s.full_done.load(Ordering::Relaxed), s.full_total.load(Ordering::Relaxed));
        let not_checked =
            s.gone.load(Ordering::Relaxed).then(|| (s.heads_total - heads_done.min(s.heads_total)).max(full_total - full_done.min(full_total)));
        CheckProgress { heads_done, heads_total: s.heads_total, full_done, full_total, finished, not_checked }
    }

    /// Pause (or resume) the background reads while a thumbnail on screen is waiting.
    pub fn hold(&self, on: bool) {
        self.shared.hold.store(on, Ordering::Relaxed);
    }

    /// Whether the small read of candidate `index` is still to come.
    pub fn facts_pending(&self, index: usize) -> bool {
        lock(&self.shared).heads.get(index).is_some_and(|h| *h != Head::Done)
    }

    /// The metadata the small read found (the import's example line names the camera).
    pub fn meta(&self, index: usize) -> Option<lcc_catalog::Meta> {
        lock(&self.shared).facts.get(index).and_then(|f| f.meta.as_deref().cloned())
    }

    /// The thumbnail loader of candidate `index`, a raw: its camera JPEG out of the one small
    /// read, which also gives the facts if they are still to come; `whole` (today's loader) when
    /// the small read doesn't hold a picture of the size asked for.
    pub fn thumb_loader(&self, index: usize, whole: PreviewLoader) -> PreviewLoader {
        let shared = self.shared.clone();
        Arc::new(move |path: &str, max_edge: usize| {
            head_for_thumb(&shared, index, path, read_head).and_then(|bytes| head_thumbnail(&bytes, max_edge)).or_else(|| whole(path, max_edge))
        })
    }
}

/// A thumbnail job's small read, which also gives the candidate's facts if they are still to come.
fn head_for_thumb(shared: &Shared, index: usize, path: &str, read: impl FnOnce(&str) -> std::io::Result<Vec<u8>>) -> Option<Vec<u8>> {
    let claimed = claim(shared, index).then(|| Claim(shared, index));
    let head = read(path);
    if claimed.is_some() {
        head_done(shared, index, path, head.as_deref().map_err(|e| e.to_string()));
    }
    head.ok()
}

/// The grid thumbnail out of a small read: only a picture of the full size asked for, so it is the
/// one the whole file would give (a smaller one means the right JPEG lies further in).
pub fn head_thumbnail(head: &[u8], max_edge: usize) -> Option<lcc_raster::Rgba8> {
    crate::files::embedded_preview_srgb(head, max_edge).filter(|i| i.width.max(i.height) >= max_edge)
}

/// The first [`HEAD_BYTES`] of the file at `path`.
pub fn read_head(path: &str) -> std::io::Result<Vec<u8>> {
    let (file, total) = lcc_readcap::open_read(Path::new(path), lcc_readcap::Follow::Links)?;
    let mut bytes = Vec::with_capacity(usize::try_from(total.min(HEAD_BYTES)).unwrap_or(0));
    file.take(HEAD_BYTES).read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn new_shared(files: Vec<File>, sources: Vec<PathBuf>) -> Arc<Shared> {
    let heads: Vec<Head> = files.iter().map(|f| if f.known || f.video { Head::Done } else { Head::Waiting }).collect();
    let heads_total = heads.iter().filter(|h| **h == Head::Waiting).count();
    let state = State {
        facts: files.iter().map(|_| Facts::default()).collect(),
        hashes: files.iter().map(|f| f.record_hash.clone()).collect(),
        heads,
        ..Default::default()
    };
    Arc::new(Shared {
        files,
        sources,
        state: Mutex::new(state),
        cancel: AtomicBool::new(false),
        hold: AtomicBool::new(false),
        heads_done: AtomicUsize::new(0),
        heads_total,
        full_done: AtomicUsize::new(0),
        full_total: AtomicUsize::new(0),
        finished: AtomicBool::new(false),
        gone: AtomicBool::new(false),
    })
}

fn claim(shared: &Shared, index: usize) -> bool {
    let mut state = lock(shared);
    match state.heads.get_mut(index) {
        Some(h) if *h == Head::Waiting => {
            *h = Head::Claimed;
            true
        }
        _ => false,
    }
}

/// Record what the small read of candidate `index` says.
fn head_done(shared: &Shared, index: usize, path: &str, head: Result<&[u8], String>) {
    let Some(file) = shared.files.get(index) else { return };
    let mut facts = Facts::default();
    let mut found = None;
    match head {
        Ok(_) if lcc_catalog::incoming::still_being_written(Path::new(path)) => {
            found = Some(Found::Unreadable { index, error: format!("{path}: {}", lcc_catalog::incoming::STILL_BEING_WRITTEN) });
        }
        Ok(bytes) if lcc_raw::probe(bytes).is_some() || lcc_codecs::sniff(bytes).is_some() => {
            let (meta, captured) = crate::files::meta_of(&lcc_meta::extract(bytes));
            let camera = if meta.camera.trim().is_empty() { meta.camera_model.trim().to_string() } else { meta.camera.trim().to_string() };
            let body = crate::profile_bodies::key_from(&meta.camera_model, &meta.camera, &meta.camera_serial, &file.name);
            facts.whole = camera.is_empty() && super::is_raw_pair_name(path);
            facts.time.clone_from(&captured);
            facts.meta = Some(Box::new(meta));
            found = Some(Found::Head { index, captured, camera, body });
        }
        Ok(_) => facts.whole = true,
        // (the whole read that follows says why, or succeeds)
        Err(e) => {
            log::debug!("import: {path}: {e}");
            facts.whole = true;
        }
    }
    let mut state = lock(shared);
    if let Some(slot) = state.facts.get_mut(index) {
        *slot = facts;
    }
    if let Some(h) = state.heads.get_mut(index) {
        *h = Head::Done;
    }
    state.found.extend(found);
    drop(state);
    shared.heads_done.fetch_add(1, Ordering::Relaxed);
}

fn stopped(shared: &Shared) -> bool {
    shared.cancel.load(Ordering::Relaxed) || shared.gone.load(Ordering::Relaxed)
}

/// Wait while a thumbnail on screen is being made.
fn yield_to_screen(shared: &Shared) {
    while shared.hold.load(Ordering::Relaxed) && !stopped(shared) {
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A read failed: whether the whole source is gone (a card taken out).
fn note_gone(shared: &Shared) {
    if !shared.sources.is_empty() && !shared.sources.iter().any(|s| s.exists()) {
        shared.gone.store(true, Ordering::Relaxed);
    }
}

/// The library's contents by size and capture time: what a candidate may be a duplicate of.
#[derive(Default)]
struct LibraryIndex {
    by_size: HashMap<u64, Vec<Option<String>>>,
    /// DNGs by capture second: one converted here keeps its original's hash, not its size.
    dng: HashMap<String, Vec<String>>,
}

impl LibraryIndex {
    fn of(library: &lcc_catalog::Catalog, skip: Option<&Path>, waiting: &std::collections::HashSet<PhotoId>) -> (Self, HashMap<String, PhotoId>) {
        let mut index = Self::default();
        let mut by_hash = HashMap::new();
        // (a photo waiting for its original doesn't hold its content, as in `super::library_hashes`)
        let held = |p: &&Arc<Photo>| {
            !p.local && p.content_hash.is_some() && !super::trashed_file_still_there(p, skip) && (p.deleted || !super::awaits_original(p, waiting))
        };
        for p in library.photos().filter(held) {
            index.add(p);
            if let Some(h) = &p.content_hash {
                super::note_content(&mut by_hash, h, p.id);
            }
        }
        (index, by_hash.into_iter().map(|(h, (_, id))| (h, id)).collect())
    }

    fn add(&mut self, p: &Photo) {
        self.by_size.entry(p.file_size).or_default().push(p.captured.clone());
        if p.format.eq_ignore_ascii_case("DNG")
            && let Some(t) = &p.captured
            && let Some(second) = to_second(t)
        {
            self.dng.entry(second.to_string()).or_default().push(t.clone());
        }
    }

    fn may_hold(&self, size: u64, time: Option<&str>) -> bool {
        self.by_size.get(&size).is_some_and(|times| times.iter().any(|t| may_be_same(time, t.as_deref())))
            || time.and_then(to_second).and_then(|s| self.dng.get(s)).is_some_and(|times| times.iter().any(|t| may_be_same(time, Some(t))))
    }
}

/// A whole read the checker has to do for candidate `.0`.
enum Whole {
    /// The probe the import uses, its content hash compared.
    Probe(usize),
    /// A JPEG the library may hold as a raw's companion ([`HeldCompanions`]).
    Held(usize),
}

/// Which files have to be read whole, once every small read is in.
fn whole_reads(shared: &Shared, index: &LibraryIndex) -> Vec<Whole> {
    let state = lock(shared);
    let time = |i: usize| state.facts.get(i).and_then(|f| f.time.as_deref());
    let mut by_size: HashMap<u64, Vec<usize>> = HashMap::new();
    for (i, f) in shared.files.iter().enumerate().filter(|(_, f)| !f.known) {
        by_size.entry(f.size).or_default().push(i);
    }
    let needs = |i: usize, f: &File| {
        state.facts.get(i).is_some_and(|x| x.whole)
            || index.may_hold(f.size, time(i))
            || by_size.get(&f.size).is_some_and(|same| same.iter().any(|&j| j != i && may_be_same(time(i), time(j))))
    };
    // (a browsed file with a hash is compared by it already)
    shared.files.iter().enumerate().filter(|(i, f)| !f.known && f.record_hash.is_none() && needs(*i, f)).map(|(i, _)| Whole::Probe(i)).collect()
}

/// The JPEGs without a raw beside them that have the name of a companion the library holds.
fn held_reads(shared: &Shared, library: &lcc_catalog::Catalog, held: &HeldCompanions) -> Vec<Whole> {
    let paths: Vec<String> = shared.files.iter().map(|f| f.path.clone()).collect();
    let beside_a_raw = super::companion_plan(Some(library), &paths, &Default::default());
    shared
        .files
        .iter()
        .enumerate()
        .filter(|(_, f)| !f.known && f.record.is_none() && super::is_jpeg_pair_name(&f.path) && !beside_a_raw.contains_key(&f.path))
        .filter(|(_, f)| held.by_name.contains_key(&f.name.to_lowercase()))
        .map(|(i, _)| Whole::Held(i))
        .collect()
}

fn run(
    shared: &Shared,
    library: &lcc_catalog::Catalog,
    skip: Option<&Path>,
    waiting: &super::Waiting,
    probe: Option<&crate::media::FileProbe>,
    companions: bool,
) {
    // the small reads, in list order (the thumbnails on screen claim theirs first)
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..HEAD_THREADS {
            scope.spawn(|| {
                loop {
                    yield_to_screen(shared);
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(file) = shared.files.get(i).filter(|_| !stopped(shared)) else { break };
                    if !claim(shared, i) {
                        continue;
                    }
                    let head = read_head(&file.path);
                    if head.is_err() {
                        note_gone(shared);
                        if stopped(shared) {
                            break;
                        }
                    }
                    head_done(shared, i, &file.path, head.as_deref().map_err(|e| e.to_string()));
                }
            });
        }
    });
    // (a thumbnail job may still be reading a head it claimed)
    while !stopped(shared) && lock(shared).heads.contains(&Head::Claimed) {
        std::thread::sleep(Duration::from_millis(5));
    }
    if !stopped(shared) {
        let (index, by_hash) = LibraryIndex::of(library, skip, waiting);
        lock(shared).by_hash = by_hash;
        let mut held = if companions { HeldCompanions::of(library) } else { HeldCompanions::default() };
        let mut todo = held_reads(shared, library, &held);
        for i in 0..shared.files.len() {
            compare(shared, i);
        }
        todo.extend(whole_reads(shared, &index));
        shared.full_total.store(todo.len(), Ordering::Relaxed);
        // companions first: they are few, and one compared file answers for the next
        for w in todo.iter().filter(|w| matches!(w, Whole::Held(_))) {
            let Whole::Held(i) = w else { continue };
            yield_to_screen(shared);
            if let Some(f) = shared.files.get(*i)
                && let Some(raw) = held.holds(Path::new(&f.path), &shared.cancel)
            {
                mark(shared, &mut lock(shared), *i, Some(raw));
            }
            shared.full_done.fetch_add(1, Ordering::Relaxed);
        }
        let probes: Vec<usize> = todo.iter().filter_map(|w| if let Whole::Probe(i) = w { Some(*i) } else { None }).collect();
        let next = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..FULL_THREADS {
                scope.spawn(|| {
                    while !stopped(shared) {
                        yield_to_screen(shared);
                        let Some(&i) = probes.get(next.fetch_add(1, Ordering::Relaxed)) else { break };
                        whole_read(shared, i, probe);
                    }
                });
            }
        });
    }
    // (the files' buffers are gone: give their pages back, as after a scan)
    crate::memory::release();
}

/// Read candidate `i` whole, as the import would, and compare its content.
fn whole_read(shared: &Shared, i: usize, probe: Option<&crate::media::FileProbe>) {
    let Some(file) = shared.files.get(i) else { return };
    let info = match probe {
        Some(probe) => probe(&file.path),
        None => Ok(super::unread_info(&file.path)),
    };
    if info.is_err() {
        note_gone(shared);
    }
    if stopped(shared) {
        return;
    }
    let mut state = lock(shared);
    match info {
        Ok(info) => {
            if let Some(h) = state.hashes.get_mut(i) {
                h.clone_from(&info.content_hash);
            }
            state.found.push(Found::Probe { index: i, path: file.path.clone(), info: Box::new(info) });
            drop(state);
            compare(shared, i);
        }
        Err(error) => state.found.push(Found::Unreadable { index: i, error }),
    }
    shared.full_done.fetch_add(1, Ordering::Relaxed);
}

/// Mark what candidate `i`'s content settles: itself against the library, and of two files with
/// the same content the one later in the list.
fn compare(shared: &Shared, i: usize) {
    let mut state = lock(shared);
    let Some(hash) = state.hashes.get(i).cloned().flatten() else { return };
    if shared.files.get(i).is_some_and(|f| f.known) {
        return;
    }
    let in_library = state.by_hash.get(&hash).copied();
    if let Some(existing) = in_library {
        mark(shared, &mut state, i, Some(existing));
    }
    let same: Vec<usize> = state.hashes.iter().enumerate().filter(|(j, h)| *j != i && h.as_ref() == Some(&hash)).map(|(j, _)| j).collect();
    for j in same {
        let (first, later) = (i.min(j), i.max(j));
        let existing = in_library.or_else(|| shared.files.get(first).and_then(|f| f.record));
        mark(shared, &mut state, later, existing);
    }
}

fn mark(shared: &Shared, state: &mut State, index: usize, existing: Option<PhotoId>) {
    if shared.files.get(index).is_some_and(|f| !f.known) && state.marked.insert(index) {
        state.found.push(Found::Duplicate { index, existing: existing.map(|p| p.0) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What may be a duplicate: the same size, unless both capture times have a fraction of a second
    /// and the fractions differ; a DNG in the library (converted: another size) by its time.
    #[test]
    fn only_two_differing_fractions_rule_a_same_sized_file_out() {
        let photo = |format: &str, size: u64, time: Option<&str>| {
            let mut p = Photo::new(PhotoId(1), lcc_catalog::Source::File { path: "/a".into() }, "a", format, 1, 1, "");
            p.file_size = size;
            p.captured = time.map(str::to_string);
            p
        };
        let t = |s: &str| format!("2026-03-01T10:00:00{s}+01:00");
        let mut index = LibraryIndex::default();
        index.add(&photo("NEF", 100, Some(&t(".5"))));
        index.add(&photo("NEF", 200, Some(&t(""))));
        index.add(&photo("NEF", 300, None));
        // edited: another hour, the camera's fraction kept
        index.add(&photo("NEF", 400, Some("2026-03-01T17:00:00.25")));
        index.add(&photo("DNG", 999, Some(&t(".75"))));
        for (size, time, may) in [
            (100, Some(t(".50")), true),
            (100, Some(t(".500")), true),
            (100, Some(t(".51")), false),
            (100, Some(t("")), true),
            (100, None, true),
            (101, Some(t(".5")), false),
            (200, Some(t(".9")), true),
            (300, Some(t(".9")), true),
            (400, Some(t(".25")), true),
            // the DNG was made from a file of another size
            (500, Some(t(".75")), true),
            (500, Some(t(".76")), false),
            (500, Some("2026-03-01T10:00:01.75".to_string()), false),
            (500, None, false),
        ] {
            assert_eq!(index.may_hold(size, time.as_deref()), may, "{size} {time:?}");
        }
    }

    /// The review opens from the file list: files whose contents can't be read at all are listed
    /// like any other, so none was opened.
    #[cfg(windows)]
    #[test]
    fn listing_reads_no_file_contents() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let dir = std::env::temp_dir().join(format!("lc-check-list-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["a.nef", "b.jpg"] {
            std::fs::write(dir.join(name), [7u8; 100]).unwrap();
        }
        // nobody else may read them while these are open
        let held: Vec<_> =
            ["a.nef", "b.jpg"].iter().map(|n| std::fs::OpenOptions::new().read(true).share_mode(0).open(dir.join(n)).unwrap()).collect();
        assert!(std::fs::read(dir.join("a.nef")).is_err(), "the lock holds");
        let mut s = crate::Session::new().with_fs();
        let paths = vec![dir.to_string_lossy().to_string()];
        let (input, paths) = ScanInput::new(&mut s, &paths);
        let (out, _plan) = list_with(input, &paths, &ScanProgress::default(), true);
        let got: Vec<_> = out.candidates.iter().map(|c| (c.name.as_str(), c.file_size, c.error.is_some(), c.captured.is_some())).collect();
        assert_eq!(got, [("a.nef", 100, false, true), ("b.jpg", 100, false, true)]);
        drop(held);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A thumbnail job that panics after claiming a small read: the check doesn't wait for it.
    #[test]
    fn a_panic_in_a_thumbnail_job_does_not_hold_up_the_check() {
        let dir = std::env::temp_dir().join(format!("lc-check-panic-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["a.nef", "b.nef"] {
            std::fs::write(dir.join(name), [7u8; 100]).unwrap();
        }
        let mut s = crate::Session::new().with_fs();
        let paths = vec![dir.to_string_lossy().to_string()];
        let (input, paths) = ScanInput::new(&mut s, &paths);
        let (_out, plan) = list_with(input, &paths, &ScanProgress::default(), true);
        let shared = new_shared(plan.files, plan.sources);
        let job =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| head_for_thumb(&shared, 0, "a.nef", |_| panic!("a job that panics (test)"))));
        assert!(job.is_err());
        let (done, ended) = std::sync::mpsc::channel();
        let worker = shared.clone();
        std::thread::spawn(move || {
            run(&worker, &plan.library, None, &Default::default(), None, false);
            done.send(()).unwrap();
        });
        ended.recv_timeout(std::time::Duration::from_secs(30)).expect("the check ends");
        let progress = Checker { shared }.progress();
        assert_eq!((progress.heads_done, progress.heads_total), (2, 2));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The source gone before the small reads: the check ends at once and finds nothing.
    #[test]
    fn a_source_that_disappears_is_not_checked() {
        let dir = std::env::temp_dir().join(format!("lc-check-gone-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["a.nef", "b.nef"] {
            std::fs::write(dir.join(name), [7u8; 100]).unwrap();
        }
        let mut s = crate::Session::new().with_fs();
        let paths = vec![dir.to_string_lossy().to_string()];
        let (input, paths) = ScanInput::new(&mut s, &paths);
        let (_out, plan) = list_with(input, &paths, &ScanProgress::default(), true);
        std::fs::remove_dir_all(&dir).unwrap();
        let checker = Checker::start(plan);
        let started = std::time::Instant::now();
        while checker.busy(false) {
            assert!(started.elapsed() < std::time::Duration::from_secs(30), "the check ends");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(checker.take().is_empty(), "no results for files that are gone");
        assert_eq!(checker.progress().not_checked, Some(2));
    }
}
