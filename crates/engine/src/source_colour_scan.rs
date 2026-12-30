//! Reading the source colour of photos already in the library (`photo.readSourceColour`, `sourceColour.pump`).
//!
//! Import reads a photo's bits per channel, colour model and ICC profile name ([`crate::source_colour`]); photos
//! imported before that have none. This job fills them in, modelled on the focus-point reader
//! ([`crate::focus_scan`]): one file at a time on one worker thread, a row in the activity stack that can be
//! cancelled, paced by the UI's per-frame pump.
//!
//! - **What is read:** the first [`PREFIX`] bytes of a file whose headers sit at its start (JPEG, PNG, WebP, PSD,
//!   HEIF, …), and all of a TIFF or raw file, whose structures are spread through it (a library of raws is read once
//!   in full, which is why the job is paced and can be stopped).
//! - **What is kept:** in the photo's own metadata ([`lcc_catalog::Meta::source_colour`]). A file that was read and
//!   says nothing holds a value with empty parts, so no side file records what was looked at; a file that can't be
//!   read (offline drive, file gone or replaced mid-read) stays unread. One that is away is left out of the automatic
//!   runs from then on ([`crate::skip_record`], issue #2236) until it is back (looked at when the library opens) or the
//!   photo changes; one that is there but couldn't be read is tried again the next time the library opens. A reader
//!   that learns more ([`lcc_meta::READER_VERSION`]) looks again at what an older one read.
//! - **Commits** go in batches of [`COMMIT_EVERY`] photos (or every [`COMMIT_AFTER`]), as the app's own bookkeeping
//!   ([`Session::apply_system`]): no undo step, no sidecar write (the source colour is never written to XMP).
//! - **Starts** by itself once per library opening when photos are left to read, and on demand with
//!   `photo.readSourceColour`.

use std::collections::HashMap;
use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use lcc_catalog::{MediaKind, Op, PhotoId, Source};
use lcc_meta::{READER_VERSION, SourceColour};
use serde_json::{Value, json};

use crate::activity::{Cancel, TaskGuard};
use crate::focus_scan::Pace;
use crate::skip_record::Work;
use crate::{Result, Session};

/// Photos committed at once.
const COMMIT_EVERY: usize = 200;
/// What has been read is committed at least this often, so values appear while a long run goes on.
const COMMIT_AFTER: Duration = Duration::from_secs(3);
/// The rest between files while the user is around (`light` pace): their own reads of the same disk go first.
const LIGHT_REST: Duration = Duration::from_millis(40);
/// How often a paused worker looks at its pace again.
const PAUSE_POLL: Duration = Duration::from_millis(50);
/// Results taken in per pump (the rest wait for the next frame).
const MAX_DRAIN: usize = 5000;
/// How much of a file with its headers at the start is read.
const PREFIX: u64 = 8 << 20;
/// The most of a TIFF or raw file read whole; a bigger one is read like the others, by its first part.
const WHOLE_CAP: u64 = 1 << 30;
/// Read first, to tell which of the two a file is.
const HEAD: u64 = 64 << 10;

/// The photos' file reading: the bytes of `path` the colour reader needs, and how many were read.
pub(crate) fn read_file(path: &str) -> std::result::Result<(SourceColour, u64), String> {
    // (a FIFO or a device in place of a photo is refused, not waited on)
    let (mut file, len) = lcc_readcap::open_read(std::path::Path::new(path), lcc_readcap::Follow::Links).map_err(|e| format!("{path}: {e}"))?;
    let mut bytes = Vec::new();
    (&mut file).take(HEAD.min(len)).read_to_end(&mut bytes).map_err(|e| format!("{path}: {e}"))?;
    let whole = bytes.starts_with(b"II*\0")
        || bytes.starts_with(b"MM\0*")
        || bytes.starts_with(b"II+\0")
        || bytes.starts_with(b"MM\0+")
        || lcc_raw::probe(&bytes).is_some();
    // a bigger one than the cap gets the same first part as the others: its header still names a raw's depth
    let want = if whole && len <= WHOLE_CAP { len } else { len.min(PREFIX) };
    let more = want.saturating_sub(bytes.len() as u64);
    (&mut file).take(more).read_to_end(&mut bytes).map_err(|e| format!("{path}: {e}"))?;
    Ok((crate::source_colour::of_bytes(&bytes), bytes.len() as u64))
}

/// What the worker says about one photo.
enum Outcome {
    /// The file was read (or is a video, which has none).
    Read { id: PhotoId, colour: SourceColour, bytes: u64 },
    /// The file couldn't be read (offline, gone, changed under the read): tried again another time. `away`: it isn't
    /// there at all (looked at on the worker), so the automatic runs leave it out until it is back.
    Unavailable { id: PhotoId, away: bool },
}

/// What a run did (the last one is kept for `sourceColour.pump` and `photo.readSourceColour {wait}`).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Summary {
    pub total: u64,
    pub done: u64,
    pub found: u64,
    pub none: u64,
    pub unavailable: u64,
    pub bytes: u64,
    pub seconds: f64,
    pub cancelled: bool,
}

impl Summary {
    fn json(&self) -> Value {
        json!({
            "total": self.total,
            "done": self.done,
            "found": self.found,
            "none": self.none,
            "unavailable": self.unavailable,
            "bytesRead": self.bytes,
            "seconds": self.seconds,
            "cancelled": self.cancelled,
        })
    }
}

struct Job {
    identity: Arc<()>,
    cancel: Arc<AtomicBool>,
    pace: Arc<AtomicU8>,
    rx: mpsc::Receiver<(Outcome, String)>,
    /// Its row in the activity stack (dropping the job removes it).
    guard: TaskGuard,
    /// The path each photo was read at: a photo moved or relinked since is left for another run.
    paths: HashMap<PhotoId, String>,
    pending: Vec<(PhotoId, SourceColour)>,
    /// Photos whose file wasn't there, still to be remembered ([`crate::skip_record`]).
    away: Vec<PhotoId>,
    committed_at: Instant,
    started: Instant,
    summary: Summary,
}

impl Drop for Job {
    fn drop(&mut self) {
        // the worker stops before its next file (and when it can't hand a result over)
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// The reader's state in the session.
pub(crate) struct ColourScan {
    /// The library opening the automatic start belongs to.
    library: Option<Arc<()>>,
    auto_checked: bool,
    job: Option<Job>,
    last: Option<Summary>,
    /// The pace the UI last gave (a job started between two pumps starts at it).
    pace: Pace,
}

impl ColourScan {
    /// The pace the last pump gave (tests).
    #[cfg(test)]
    pub(crate) fn pace(&self) -> Pace {
        self.pace
    }
}

impl Default for ColourScan {
    fn default() -> Self {
        ColourScan { library: None, auto_checked: false, job: None, last: None, pace: Pace::Normal }
    }
}

/// Follow the session's library: another one (or none) drops a running job (its results belong to the old library and
/// are read again there next time).
fn follow_library(s: &mut Session) {
    if s.colour_scan.library.as_ref().is_some_and(|l| Arc::ptr_eq(l, &s.library_identity)) {
        return;
    }
    s.colour_scan.job = None;
    s.colour_scan.auto_checked = false;
    s.colour_scan.library = Some(Arc::clone(&s.library_identity));
}

/// A photo whose source colour has still to be read: in the library, a file on disk, nothing stored by this reader
/// yet.
fn wants_reading(ph: &lcc_catalog::Photo) -> bool {
    ph.in_library() && matches!(ph.source, Source::File { .. }) && ph.meta.source_colour.as_ref().is_none_or(|c| c.version < READER_VERSION)
}

/// The photos to read: with `ids`, those of them that are in the library (read again whatever they hold); without,
/// every one not read yet, and for an automatic run (`automatic`) not those whose file was away when last tried
/// ([`crate::skip_record`], issue #2236). In path order (neighbours on disk together).
fn candidates(s: &Session, ids: Option<&[PhotoId]>, automatic: bool) -> Vec<(PhotoId, String, bool)> {
    let entry = |ph: &lcc_catalog::Photo| -> Option<(PhotoId, String, bool)> {
        let Source::File { path } = &ph.source else { return None };
        Some((ph.id, path.clone(), ph.kind == MediaKind::Video))
    };
    let mut out: Vec<_> = match ids {
        Some(ids) => ids.iter().filter_map(|id| s.catalog.photo(*id)).filter(|ph| ph.in_library()).filter_map(|ph| entry(ph)).collect(),
        None => s
            .catalog
            .photos()
            .filter(|ph| wants_reading(ph) && !(automatic && s.skips.skips(Work::SourceColour, ph)))
            .filter_map(|ph| entry(ph))
            .collect(),
    };
    out.sort_by(|a, b| a.1.cmp(&b.1));
    out.dedup_by_key(|c| c.0);
    out
}

/// Start reading `list` on a worker thread.
fn start(s: &mut Session, list: Vec<(PhotoId, String, bool)>, pace: Pace) -> std::result::Result<(), String> {
    let cancel = Arc::new(AtomicBool::new(false));
    let pace = Arc::new(AtomicU8::new(pace as u8));
    let (tx, rx) = mpsc::channel();
    let paths: HashMap<PhotoId, String> = list.iter().map(|(id, path, _)| (*id, path.clone())).collect();
    let total = list.len() as u64;
    let (worker_cancel, worker_pace) = (cancel.clone(), pace.clone());
    std::thread::Builder::new()
        .name("source-colour".into())
        .spawn(move || {
            for (id, path, video) in list {
                loop {
                    if worker_cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    if worker_pace.load(Ordering::Relaxed) != Pace::Pause as u8 {
                        break;
                    }
                    std::thread::sleep(PAUSE_POLL);
                }
                if worker_pace.load(Ordering::Relaxed) == Pace::Light as u8 {
                    std::thread::sleep(LIGHT_REST);
                }
                // a video has no source colour to read
                let outcome = if video {
                    Outcome::Read { id, colour: SourceColour::nothing_found(), bytes: 0 }
                } else {
                    match crate::guard::catch("reading a source colour", || read_file(&path)) {
                        Ok(Ok((colour, bytes))) => Outcome::Read { id, colour, bytes },
                        Ok(Err(e)) => {
                            log::debug!("source colour: {e}");
                            Outcome::Unavailable { id, away: !std::path::Path::new(&path).exists() }
                        }
                        // a reader bug in one file is that file's problem: it says nothing, and isn't asked again
                        Err(_) => Outcome::Read { id, colour: SourceColour::nothing_found(), bytes: 0 },
                    }
                };
                let name = std::path::Path::new(&path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                if tx.send((outcome, name)).is_err() {
                    return;
                }
            }
        })
        .map_err(|e| format!("could not start reading source colours: {e}"))?;
    let guard = s.activity.start("sourceColour", "Reading source colours", Cancel::Flag(cancel.clone()));
    guard.progress(0, total);
    let now = Instant::now();
    s.colour_scan.job = Some(Job {
        identity: Arc::clone(&s.library_identity),
        cancel,
        pace,
        rx,
        guard,
        paths,
        pending: Vec::new(),
        away: Vec::new(),
        committed_at: now,
        started: now,
        summary: Summary { total, ..Default::default() },
    });
    Ok(())
}

/// Store what has been read: only on a photo still in the library at the path it was read at, and not given a
/// current value meanwhile.
fn commit(s: &mut Session) {
    let Some(job) = s.colour_scan.job.as_mut() else { return };
    let pending = std::mem::take(&mut job.pending);
    let away = std::mem::take(&mut job.away);
    job.committed_at = Instant::now();
    if !Arc::ptr_eq(&job.identity, &s.library_identity) {
        return;
    }
    let same_file = |ph: &lcc_catalog::Photo, paths: &HashMap<PhotoId, String>| matches!((&ph.source, paths.get(&ph.id)), (Source::File { path }, Some(read)) if path == read);
    // the files that weren't there: left out of the automatic runs until they are back (issue #2236)
    for id in away {
        if let Some(ph) = s.catalog.photo(id)
            && ph.in_library()
            && same_file(ph, &job.paths)
        {
            s.skips.remember(Work::SourceColour, ph, true);
        }
    }
    let mut ops = Vec::new();
    for (id, colour) in pending {
        let Some(ph) = s.catalog.photo(id) else { continue };
        s.skips.forget(Work::SourceColour, id);
        let same_file = same_file(ph, &job.paths);
        if !same_file || !ph.in_library() || ph.meta.source_colour.as_ref() == Some(&colour) {
            continue;
        }
        let mut meta = ph.meta.clone();
        meta.source_colour = Some(colour);
        ops.push(Op::SetMeta { id, meta: Box::new(meta) });
    }
    if ops.is_empty() {
        return;
    }
    match s.apply_system(Op::Batch { ops }) {
        // the source colour is never written to XMP: no sidecar is rewritten for it
        Ok(()) => s.skip_auto_write = true,
        Err(e) => log::warn!("could not store source colours: {e}"),
    }
}

/// Take in what the worker has read, commit when a batch is due, and end the job when it is done or cancelled.
/// Returns whether a job is still running.
fn step(s: &mut Session, pace: Pace) -> bool {
    let Some(job) = s.colour_scan.job.as_mut() else { return false };
    job.pace.store(pace as u8, Ordering::Relaxed);
    let mut finished = job.cancel.load(Ordering::Relaxed);
    let mut last_name = None;
    for _ in 0..MAX_DRAIN {
        match job.rx.try_recv() {
            Ok((outcome, name)) => {
                job.summary.done += 1;
                last_name = Some(name);
                match outcome {
                    Outcome::Read { id, colour, bytes } => {
                        job.summary.bytes = job.summary.bytes.saturating_add(bytes);
                        if colour.bits > 0 || colour.model != lcc_meta::ColourModel::Other || !colour.profile.is_empty() {
                            job.summary.found += 1;
                        } else {
                            job.summary.none += 1;
                        }
                        job.pending.push((id, colour));
                    }
                    Outcome::Unavailable { id, away } => {
                        job.summary.unavailable += 1;
                        if away {
                            job.away.push(id);
                        }
                    }
                }
            }
            Err(mpsc::TryRecvError::Empty) => break,
            // the worker ended (all read, cancelled, or it could not go on)
            Err(mpsc::TryRecvError::Disconnected) => {
                finished = true;
                break;
            }
        }
    }
    finished |= job.summary.done >= job.summary.total;
    job.guard.progress(job.summary.done, job.summary.total);
    if let Some(name) = last_name {
        job.guard.detail(&name);
    }
    if finished || job.pending.len() >= COMMIT_EVERY || (!job.pending.is_empty() && job.committed_at.elapsed() >= COMMIT_AFTER) {
        commit(s);
    }
    if finished && let Some(job) = s.colour_scan.job.take() {
        let mut summary = job.summary.clone();
        summary.cancelled = job.cancel.load(Ordering::Relaxed) && summary.done < summary.total;
        summary.seconds = job.started.elapsed().as_secs_f64();
        log::info!(
            "source colours: read {} of {} photos ({} found, {} saying nothing, {} unavailable, {} KB) in {:.1} s",
            summary.done,
            summary.total,
            summary.found,
            summary.none,
            summary.unavailable,
            summary.bytes / 1024,
            summary.seconds
        );
        s.colour_scan.last = Some(summary);
        return false;
    }
    true
}

fn status(s: &Session) -> Value {
    let running = s.colour_scan.job.as_ref().map(|j| json!({"done": j.summary.done, "total": j.summary.total, "found": j.summary.found}));
    json!({"active": running.is_some(), "running": running, "last": s.colour_scan.last.as_ref().map(Summary::json)})
}

/// Is a job going through its photos?
pub(crate) fn busy(s: &Session) -> bool {
    s.colour_scan.job.is_some()
}

/// `sourceColour.pump {pace?}`: cheap to call every frame.
pub(crate) fn pump(s: &mut Session, p: &Value) -> Result<Value> {
    follow_library(s);
    // (rank 3: paused while an export, an import or the photo on screen needs the machine, `crate::sched`)
    let pace = Pace::parse(s.spare_pace(p));
    s.colour_scan.pace = pace;
    // (the photos whose files were away are looked at first: those that are back are read too)
    let skips_ready = s.skip_record().ready();
    s.skips.save_if_due();
    if !step(s, pace) && !s.colour_scan.auto_checked && skips_ready {
        // once per library opening: start by itself when photos are left to read
        s.colour_scan.auto_checked = true;
        let list = candidates(s, None, true);
        if !list.is_empty()
            && let Err(e) = start(s, list, pace)
        {
            log::warn!("{e}");
        }
    }
    Ok(status(s))
}

/// `photo.readSourceColour {ids?, wait?}`.
pub(crate) fn read_colours(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "photo.readSourceColour";
    follow_library(s);
    if s.colour_scan.job.is_some() {
        return Ok(json!({"queued": 0, "running": true, "status": status(s)}));
    }
    let ids: Option<Vec<PhotoId>> = match p.get("ids") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_array()
                .ok_or_else(|| crate::cmd::bad(C, "`ids` must be a list of photo ids"))?
                .iter()
                .map(|v| v.as_u64().map(PhotoId).ok_or_else(|| crate::cmd::bad(C, "`ids` must be a list of photo ids")))
                .collect::<Result<Vec<_>>>()?,
        ),
    };
    // (asked for: what was away last time is tried too)
    s.skip_record();
    let list = candidates(s, ids.as_deref(), false);
    let queued = list.len();
    if queued == 0 {
        return Ok(json!({"queued": 0, "running": false}));
    }
    let wait = p.get("wait").and_then(Value::as_bool) == Some(true);
    start(s, list, if wait { Pace::Normal } else { s.colour_scan.pace }).map_err(|e| crate::cmd::bad(C, e))?;
    // a run asked for counts as this library opening's automatic one
    s.colour_scan.auto_checked = true;
    if !wait {
        return Ok(json!({"queued": queued, "running": true}));
    }
    // a script's call: read them all now (the batches still commit as they come)
    while step(s, Pace::Normal) {
        std::thread::sleep(Duration::from_millis(5));
    }
    let last = s.colour_scan.last.as_ref().map(Summary::json).unwrap_or(Value::Null);
    Ok(json!({"queued": queued, "running": false, "last": last}))
}
