//! Metadata inside image files (issue #2258): what a JPEG original says about a photo in its own header, set
//! against the catalog per category (`photo.checkEmbeddedMetadata`). Sidecars take no part: they have their own
//! state ([`crate::sidecar`]).
//!
//! - **The file's side** is what an import would read from the file: Exif, IPTC filling what Exif leaves out and
//!   XMP over both ([`lcc_meta::extract`]), with the pick flag and a reject by the XMP packet's own rules
//!   ([`crate::sidecar::parse_sidecar`]). Only the header is read, up to the first scan, through a handle that
//!   follows no link. Nothing here writes a file.
//! - **Which side is newer** comes from the baseline the catalog keeps per photo
//!   ([`lcc_catalog::EmbeddedStamp`]), never from file dates: a check records what it saw (journaled, not an undo
//!   step), and sets a category's baseline only where both sides agree. Without a baseline a difference is
//!   `unknown`.
//! - **Only JPEG originals of the catalog** take part ([`lcc_catalog::Photo::embedded_unsupported`]): another
//!   format, a virtual copy, a browsed photo, a preview that stands in for an original kept elsewhere and a photo
//!   without a file are `unsupported`, with the reason. A file that is gone is `missing`, one whose header or XMP
//!   packet can't be read is `unreadable`, and one whose XMP continues in an extended packet is `unsupported`.
//! - **Work is done photo by photo** by an [`EmbeddedJob`] on the session's thread, as the folder metadata job is
//!   ([`crate::cmd::folder_metadata`]): plainly, one call plans it, does every photo and ends it; with
//!   `background: true` the call only plans it, and `photo.embeddedMetadataPump` does photos for a few milliseconds
//!   at a time, with a row in the activity stack whose ✕ stops it before the next photo. One job at a time; opening
//!   another library drops it.

use std::io::Read;
use std::path::Path;
use std::time::Duration;

use lcc_catalog::embedded_state::{EMBEDDED_CATEGORIES, LABEL, people_of};
use lcc_catalog::{AlbumId, Catalog, EmbeddedProblem, EmbeddedSnapshot, EmbeddedStamp, EmbeddedState, Filter, Flag, Op, Photo, PhotoId, Sort};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::activity::{Cancel, TaskGuard};
use crate::cmd::{bad, bool_opt, names_photos, only_keys, str_opt};
use crate::{Result, Session};

/// Which metadata categories are compared with (and, later, written into) image files, and whether pending changes
/// are written when quitting. Kept with the library (`prefs.json`, `embeddedSync`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct EmbeddedPrefs {
    pub write_on_close: bool,
    pub rating: bool,
    pub label: bool,
    pub pick: bool,
    pub title: bool,
    pub caption: bool,
    pub keywords: bool,
    pub people: bool,
    pub creator: bool,
    pub copyright: bool,
    pub gps: bool,
}

impl Default for EmbeddedPrefs {
    /// Everything but the pick flag (no standard property holds it) and the position (private); nothing is written
    /// when quitting.
    fn default() -> Self {
        EmbeddedPrefs {
            write_on_close: false,
            rating: true,
            label: true,
            pick: false,
            title: true,
            caption: true,
            keywords: true,
            people: true,
            creator: true,
            copyright: true,
            gps: false,
        }
    }
}

impl EmbeddedPrefs {
    /// The enabled categories as bits, in [`EMBEDDED_CATEGORIES`] order.
    pub fn mask(&self) -> u16 {
        let on = [self.rating, self.label, self.pick, self.title, self.caption, self.keywords, self.people, self.creator, self.copyright, self.gps];
        // (the last category first, so the first ends in bit 0)
        on.iter().rev().fold(0u16, |mask, on| (mask << 1) | u16::from(*on))
    }
}

/// Session state of the feature that is not saved: the running job. Reset when a library opens.
#[derive(Default)]
pub struct Run {
    pub(crate) job: Option<EmbeddedJob>,
}

/// What a job does with each photo's file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Read the file's metadata and record how it stands against the catalog; nothing else changes.
    Check,
}

impl Mode {
    /// The kind and the label of the job's row in the activity stack.
    fn activity(self) -> (&'static str, &'static str) {
        match self {
            Mode::Check => ("embeddedCheck", "Checking metadata in image files"),
        }
    }
}

/// What an image file says about its photo.
pub(crate) struct FileSide {
    pub snapshot: EmbeddedSnapshot,
}

/// The states a photo can be in, in the order they are counted and reported.
pub(crate) const STATES: [EmbeddedState; 8] = [
    EmbeddedState::InSync,
    EmbeddedState::CatalogNewer,
    EmbeddedState::FileNewer,
    EmbeddedState::Conflict,
    EmbeddedState::Unknown,
    EmbeddedState::Unsupported,
    EmbeddedState::Missing,
    EmbeddedState::Unreadable,
];

/// One more photo in `state`.
pub(crate) fn count(counts: &mut [usize; 8], state: EmbeddedState) {
    for (n, s) in counts.iter_mut().zip(STATES) {
        if s == state {
            *n = n.saturating_add(1);
        }
    }
}

/// `{inSync, catalogNewer, fileNewer, conflict, unknown, unsupported, missing, unreadable}`.
pub(crate) fn counts_json(counts: &[usize; 8]) -> Value {
    Value::Object(STATES.iter().zip(counts).map(|(s, n)| (s.key().to_string(), json!(n))).collect())
}

/// Most photos a result lists one by one (`photos`); the counts and `ids` cover them all.
pub(crate) const MAX_ROWS: usize = 500;

/// Most bytes of a JPEG's header that are read, and most markers walked in it.
const HEAD_SPAN: u64 = 16 << 20;
const HEAD_STEPS: usize = 4096;

/// SOI and every whole marker segment before the first scan (or EOI), read from the start of `reader`: bytes that
/// [`lcc_meta::extract`] and [`lcc_meta::embedded`] read like the file itself. `None` for anything else, or past
/// `span` bytes / `steps` markers.
pub(crate) fn jpeg_head(reader: &mut impl Read, span: u64, steps: usize) -> Option<Vec<u8>> {
    let mut r = reader.take(span);
    let mut out = vec![0u8; 2];
    r.read_exact(&mut out).ok()?;
    if out != [0xff, 0xd8] {
        return None;
    }
    for _ in 0..steps {
        let mut m = [0u8; 2];
        r.read_exact(&mut m).ok()?;
        let [ff, mut marker] = m;
        if ff != 0xff {
            return None;
        }
        // (fill bytes before a marker are not kept: the readers skip them)
        while marker == 0xff {
            let mut b = [0u8];
            r.read_exact(&mut b).ok()?;
            [marker] = b;
        }
        match marker {
            0xd9 | 0xda => return Some(out),
            0x00 | 0xd8 => return None,
            0x01 | 0xd0..=0xd7 => continue,
            _ => {}
        }
        let mut len = [0u8; 2];
        r.read_exact(&mut len).ok()?;
        let n = usize::from(u16::from_be_bytes(len)).checked_sub(2)?;
        out.extend_from_slice(&[0xff, marker]);
        out.extend_from_slice(&len);
        let at = out.len();
        out.resize(at.checked_add(n)?, 0);
        r.read_exact(out.get_mut(at..)?).ok()?;
    }
    None
}

/// The header of the original at `path`, opened without following links.
pub(crate) fn read_head(path: &str) -> std::result::Result<Vec<u8>, (EmbeddedProblem, String)> {
    let missing = || (EmbeddedProblem::Missing, "the file is missing or offline".to_string());
    match lcc_catalog::safe_file::open_regular(Path::new(path), std::fs::OpenOptions::new().read(true)) {
        Ok(Some(file)) => {
            // (the header is walked a few bytes at a time)
            let mut reader = std::io::BufReader::new(file);
            jpeg_head(&mut reader, HEAD_SPAN, HEAD_STEPS).ok_or_else(|| (EmbeddedProblem::Unreadable, "its JPEG header can't be read".to_string()))
        }
        Ok(None) => Err(missing()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(missing()),
        Err(e) => Err((EmbeddedProblem::Unreadable, e.to_string())),
    }
}

/// Whether `name` is the label text the photo's file held at its baseline.
fn is_baseline_label(p: &Photo, name: &str) -> bool {
    let print = EmbeddedSnapshot { label: name.to_string(), ..Default::default() }.canonical().prints();
    p.embedded.as_ref().and_then(|stamp| stamp.file.get(LABEL)).is_some_and(|base| print.get(LABEL) == Some(base))
}

/// The file's side from `bytes` (a header or the whole file), as an import would read it.
pub(crate) fn file_side(bytes: &[u8], p: &Photo, cat: &Catalog) -> std::result::Result<FileSide, (EmbeddedProblem, String)> {
    let e = lcc_meta::embedded(bytes);
    if e.xmp_extended.is_some() || e.xmp.as_deref().is_some_and(|x| x.contains("HasExtendedXMP")) {
        return Err((EmbeddedProblem::ExtendedXmp, "its XMP continues in an extended packet, which is not supported".to_string()));
    }
    // effective values: Exif, IPTC filling what it leaves out, XMP over both
    let m = lcc_meta::extract(bytes);
    let sc = match e.xmp.as_deref() {
        Some(x) => crate::sidecar::parse_sidecar(x, crate::crs::Target::for_photo(p))
            .map_err(|why| (EmbeddedProblem::Unreadable, format!("its XMP packet can't be read: {why}")))?,
        None => crate::sidecar::SidecarData::default(),
    };
    // the stars and a reject as an import reads them; the packet's own rules (`lc:flag`, `lc:rating`) win where it states them
    let exif = match m.rating {
        Some(r) if r < 0 => (0u8, Flag::Reject),
        Some(r) => (u8::try_from(r.clamp(0, 5)).unwrap_or(0), Flag::None),
        None => (0, Flag::None),
    };
    // a name the catalog's label set does not know reads as no label: never a mismatch, never removed. The text the
    // photo's baseline recorded stays a label when the set renames it since: the file did not change, the catalog did
    let label = m
        .label
        .as_deref()
        .map(str::trim)
        .filter(|name| cat.label_from_name(name).is_some() || is_baseline_label(p, name))
        .unwrap_or_default()
        .to_string();
    let text = |v: &Option<String>| v.clone().unwrap_or_default();
    let snapshot = EmbeddedSnapshot {
        rating: sc.rating.unwrap_or(exif.0),
        pick: sc.flag.unwrap_or(exif.1),
        label,
        title: text(&m.title),
        caption: text(&m.caption),
        keywords: lcc_catalog::keywords::from_file(&m.keywords, &m.hierarchical_keywords),
        people: people_of(&m.regions),
        creator: text(&m.artist),
        copyright: text(&m.copyright),
        copyright_marked: m.copyright_marked,
        gps: m.gps.map(|g| (g.latitude, g.longitude)),
    }
    .canonical();
    Ok(FileSide { snapshot })
}

/// The photos a call names: `ids` / `id`, else a library `folder` (with the folders inside it), else an `album`,
/// else a `scope` (`selection`, the default; `view`; `all`). Ids of photos that are not there are kept: the caller
/// skips them.
pub(crate) fn targets(s: &mut Session, command: &str, p: &Value) -> Result<Vec<PhotoId>> {
    if names_photos(p) {
        return s.targets(p);
    }
    if let Some(folder) = str_opt(p, "folder", command)? {
        // as given, like every folder command
        if folder.trim().is_empty() || lcc_catalog::query::folder_key(folder).is_empty() {
            return Err(bad(command, "`folder` must be a folder from library.folders"));
        }
        return Ok(s.catalog.query(&Filter { library_folder: Some(folder.to_string()), ..Default::default() }, &Sort::default()));
    }
    match p.get("album") {
        None | Some(Value::Null) => {}
        Some(v) => {
            let album = v.as_u64().ok_or_else(|| bad(command, format!("`album` must be an album id (a whole number), got {v}")))?;
            return Ok(s.catalog.query(&Filter { album: Some(AlbumId(album)), ..Default::default() }, &Sort::default()));
        }
    }
    match str_opt(p, "scope", command)?.unwrap_or("selection") {
        "selection" => Ok(s.selected()),
        "view" => Ok(s.visible_cloned()),
        "all" => Ok(s.catalog.photos().map(|photo| photo.id).collect()),
        other => Err(bad(command, format!("unknown scope `{other}` (selection|view|all)"))),
    }
}

/// Records `stamp` as photo `p`'s, when it differs from the one it has: journaled, not an undo step. A stamp that
/// can't be recorded is logged; the photo then reads as it did before.
fn record(s: &mut Session, p: &Photo, stamp: EmbeddedStamp) {
    if p.embedded.as_ref() == Some(&stamp) {
        return;
    }
    if let Err(e) = s.apply_system(Op::SetEmbeddedStamp { id: p.id, stamp: Some(stamp) }) {
        log::warn!("photo {}: what its image file's metadata said was not recorded: {e}", p.id.0);
    }
}

/// A run over the image files of some photos: planned without touching the disk, advanced one photo per
/// [`EmbeddedJob::step`], ended by [`EmbeddedJob::finish`]. Dropping it ends its row in the activity stack.
pub struct EmbeddedJob {
    command: &'static str,
    /// The enabled categories when the job was planned.
    mask: u16,
    /// The photos whose file is read, each with the file it had when the job was planned.
    items: Vec<(PhotoId, String)>,
    /// Every photo the call named that is there, the unsupported ones included.
    ids: Vec<PhotoId>,
    next: usize,
    /// The row in the activity stack (none when no file is read).
    task: Option<TaskGuard>,
    cancelled: bool,
    /// What came of each photo, the first [`MAX_ROWS`] of them.
    rows: Vec<Value>,
    truncated: bool,
    /// Photos per state, in [`STATES`] order.
    counts: [usize; 8],
}

impl EmbeddedJob {
    /// Resolve the targets and open the activity row. No file is touched.
    pub fn plan(s: &mut Session, command: &'static str, mode: Mode, p: &Value) -> Result<EmbeddedJob> {
        only_keys(p, command, &["ids", "id", "scope", "folder", "album", "background"])?;
        if cfg!(target_arch = "wasm32") {
            return Err(bad(command, "image files are read and written by the desktop app only"));
        }
        // a sidecar write still queued belongs to the catalog as it was before this
        s.settle_sidecar_writes()?;
        let named = targets(s, command, p)?;
        let mut job = EmbeddedJob {
            command,
            mask: s.embedded.mask(),
            items: Vec::new(),
            ids: Vec::new(),
            next: 0,
            task: None,
            cancelled: false,
            rows: Vec::new(),
            truncated: false,
            counts: [0; 8],
        };
        let mut seen = std::collections::HashSet::new();
        for id in named {
            if !seen.insert(id) {
                continue;
            }
            let Some(photo) = s.catalog.photo(id) else { continue };
            job.ids.push(id);
            match (photo.embedded_unsupported(), crate::sidecar::file_path(photo)) {
                (None, Some(path)) => job.items.push((id, path.to_string())),
                (why, _) => {
                    count(&mut job.counts, EmbeddedState::Unsupported);
                    job.row(json!({"id": id.0, "state": EmbeddedState::Unsupported.key(), "why": why.unwrap_or("notAFile")}));
                }
            }
        }
        if !job.items.is_empty() {
            let (kind, label) = mode.activity();
            let task = s.activity.start(kind, label, Cancel::Yes);
            task.progress(0, job.items.len() as u64);
            job.task = Some(task);
        }
        Ok(job)
    }

    /// The photos the call named (those that are there), the unsupported ones included.
    pub fn total(&self) -> usize {
        self.ids.len()
    }

    /// The photos done so far: the unsupported ones (done when the job was planned) and the files read.
    pub fn done(&self) -> usize {
        self.ids.len().saturating_sub(self.items.len()).saturating_add(self.next)
    }

    /// One photo. `false` once all are done or the row was stopped (checked before each photo, so the one in hand
    /// always finishes).
    pub fn step(&mut self, s: &mut Session) -> bool {
        if self.cancelled {
            return false;
        }
        if self.task.as_ref().is_some_and(|t| t.is_cancelled()) {
            self.cancelled = true;
            return false;
        }
        let Some((id, path)) = self.items.get(self.next).cloned() else { return false };
        if let (Some(task), Some(name)) = (&self.task, Path::new(&path).file_name()) {
            task.detail(&name.to_string_lossy());
        }
        self.one(s, id, &path);
        self.next = self.next.saturating_add(1);
        if let Some(task) = &self.task {
            task.progress(self.next as u64, self.items.len() as u64);
        }
        self.next < self.items.len()
    }

    /// Reads the file of photo `id` and records how it stands.
    fn one(&mut self, s: &mut Session, id: PhotoId, path: &str) {
        // a photo deleted, moved, relinked or turned into something else between two pumps is not read under another file's name
        let planned = s.catalog.photo(id).filter(|p| p.embedded_unsupported().is_none() && crate::sidecar::file_path(p) == Some(path)).cloned();
        let Some(p) = planned else {
            self.row(json!({"id": id.0, "error": "the photo was moved or changed since this was planned"}));
            return;
        };
        let catalog = s.catalog.embedded_snapshot(&p);
        let prints = catalog.prints();
        let file = match read_head(path).and_then(|head| file_side(&head, &p, &s.catalog)) {
            Ok(file) => file,
            Err((problem, why)) => {
                // the baseline stays: the file may be back, or readable, the next time
                let stamp = EmbeddedStamp::failed(p.embedded.as_ref(), problem);
                let state = stamp.state(&prints, self.mask);
                record(s, &p, stamp);
                count(&mut self.counts, state);
                self.row(json!({"id": id.0, "state": state.key(), "why": why}));
                return;
            }
        };
        let stamp = EmbeddedStamp::observed(p.embedded.as_ref(), &catalog, &file.snapshot);
        let state = stamp.state(&prints, self.mask);
        record(s, &p, stamp);
        count(&mut self.counts, state);
        let mask = self.mask;
        let changed: Vec<&str> = EMBEDDED_CATEGORIES
            .iter()
            .enumerate()
            .filter(|(c, _)| {
                mask.checked_shr(u32::try_from(*c).unwrap_or(u32::MAX)).is_some_and(|bits| bits & 1 == 1) && !catalog.same(&file.snapshot, *c)
            })
            .map(|(_, name)| *name)
            .collect();
        self.row(json!({"id": id.0, "state": state.key(), "changed": changed}));
    }

    /// Keeps `row` for the result, up to [`MAX_ROWS`] of them.
    fn row(&mut self, row: Value) {
        if self.rows.len() < MAX_ROWS {
            self.rows.push(row);
        } else {
            self.truncated = true;
        }
    }

    /// Ends the job: `{command, preview, total, done, cancelled, ids, counts, photos, truncated}`.
    pub fn finish(self, _s: &mut Session) -> Result<Value> {
        let (total, done) = (self.total(), self.done());
        let ids: Vec<u64> = self.ids.iter().map(|id| id.0).collect();
        Ok(json!({
            "command": self.command,
            "preview": false,
            "total": total,
            "done": done,
            "cancelled": self.cancelled,
            "ids": ids,
            "counts": counts_json(&self.counts),
            "photos": self.rows,
            "truncated": self.truncated,
        }))
    }
}

/// Plan, then run to the end, or park the job for `photo.embeddedMetadataPump` with `background: true`.
pub fn run(s: &mut Session, command: &'static str, mode: Mode, p: &Value) -> Result<Value> {
    let background = bool_opt(p, "background", command)?.unwrap_or(false);
    // a waiting job whose row was stopped has nobody left to end it when no frontend pumps: end it here
    if let Some(stopped) = s.embedded_run.job.take_if(|j| j.task.as_ref().is_some_and(|t| t.is_cancelled())) {
        stopped.finish(s)?;
    }
    if s.embedded_run.job.is_some() {
        return Err(bad(command, "metadata in image files is already being worked on: let it finish, or stop it in the activity stack"));
    }
    let mut job = EmbeddedJob::plan(s, command, mode, p)?;
    // (a job with no file to read ends at once: there is nothing to pump)
    if background && !job.items.is_empty() {
        let total = job.total();
        s.embedded_run.job = Some(job);
        return Ok(json!({"started": true, "total": total}));
    }
    while job.step(s) {}
    job.finish(s)
}

/// `photo.embeddedMetadataPump`: does photos of the background job for about `budgetMs`, and ends it when the last
/// is done or its row was stopped.
pub fn pump(s: &mut Session, p: &Value) -> Result<Value> {
    let budget = Duration::from_millis(p.get("budgetMs").and_then(Value::as_u64).unwrap_or(10).min(1000));
    let Some(mut job) = s.embedded_run.job.take() else { return Ok(json!({"running": false})) };
    let began = web_time::Instant::now();
    // (the job is out of the session while it works, so a panic below drops it and its row)
    let more = loop {
        if !job.step(s) {
            break false;
        }
        if began.elapsed() >= budget {
            break true;
        }
    };
    if more {
        let status = json!({"running": true, "done": job.done(), "total": job.total()});
        s.embedded_run.job = Some(job);
        return Ok(status);
    }
    Ok(json!({"running": false, "result": job.finish(s)?}))
}

impl Session {
    /// A check of image-file metadata started with `background: true` has not ended yet.
    pub fn embedded_job_running(&self) -> bool {
        self.embedded_run.job.is_some()
    }

    /// A frontend calls the pump (`photo.embeddedMetadataPump`) while this is true (the caller repeats it).
    pub fn embedded_wants_pump(&self) -> bool {
        self.embedded_run.job.is_some()
    }
}
