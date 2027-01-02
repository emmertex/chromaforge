//! Crash-safe catalog persistence: an append-only op log plus periodic snapshots.
//!
//! Files (in a [`Store`]):
//! - `catalog.snap` — `{"format":"lcc-catalog","version":V,"seq":N,"catalog":{…}}`, the
//!   state after op `N` in catalog format `V` ([`VERSION`]); replaced atomically (temp + fsync +
//!   rename).
//! - `catalog.log` — JSON lines, one per op applied after the snapshot:
//!   `{"seq":N,"crc":C,"op":{…}}` where `C` is the CRC-32 of the op's JSON text. Natively, appends
//!   are handed to a writer thread of the log's own and are durable once [`Journal::flush`] returns
//!   (the engine waits for it before a command reports success); elsewhere they are fsynced before
//!   [`Journal::append`] returns.
//!
//! Loading = snapshot + replay of the records with `seq > snapshot seq`. Recovery rules:
//! - a **torn final record** (crash mid-append: truncated line or bad CRC at the end) is dropped
//!   and the file is cut back to the last good record, so later appends start on a clean line;
//! - a **failed append** (disk full, a dropped network share) may leave part of its batch in the
//!   file: [`Journal::append`] cuts the log back to the last whole record before returning the
//!   error (or, if that fails too, before the next append), so the retry — the same ops with the
//!   same `seq`s — starts on a clean line. Logs written by builds without that cut-back hold the
//!   fragment glued to the first retried record on one line; the loader recognises the whole,
//!   CRC-valid record at the end of such a line and skips only the fragment;
//! - records already covered by the snapshot (crash between writing the snapshot and resetting
//!   the log) are skipped;
//! - a bad record **followed by good ones** is real damage: replay stops there, the log is kept
//!   as `catalog.log.damaged-<seq>` (`catalog.log.damaged-<seq>-2`, `-3`, … when another log's
//!   copy is already there: one is never replaced), and a fresh snapshot is written so the library
//!   stays usable.
//!
//! **Background compaction** ([`Journal::snapshot_in_background`], when the store offers a
//! [`Store::background_writer`]): a worker thread writes the snapshot of a copy of the catalog at
//! op `N` while appends go on (durably, as always) to the same log. Once the snapshot is durable,
//! [`Journal::poll`] atomically replaces the log with the records appended since the snapshot
//! started (`seq > N`, kept in memory). Every crash point is covered by the rules above:
//! - before the rename of `catalog.snap`: the old snapshot + the whole log (nothing was removed);
//! - between the rename and the log rewrite: the new snapshot + the whole log, whose records
//!   `<= N` are skipped as stale;
//! - after the log rewrite: the new snapshot + exactly the records `> N`.
//!
//! At most one snapshot is in flight; a synchronous [`Journal::snapshot`] and dropping the journal
//! first wait for it, so an older snapshot can never replace a newer one.
//!
//! # Format versions
//!
//! The snapshot's `version` is the catalog format, and it covers the log beside it: the log has
//! no header of its own, and is appended to under a snapshot of this build's format. (One exception: when the
//! snapshot that brings an older JSON library to this format can't be written, the open goes on with a warning and the
//! upgrade is retried at the next open; the v4 store's format is set before the open
//! finishes or the open is refused.)
//!
//! | Version | Written by | Adds |
//! |---|---|---|
//! | (none) | early builds: a log without a snapshot | |
//! | 1 | up to v0.2.0 | |
//! | 2 | after v0.2.0 | `Op::SetBrowsed`, `Catalog.browsed`, `Photo.local_baseline` |
//! | 3 | albums by hand | `Op::SetAlbumOrder`, `Album.order` |
//! | 4 | catalog v4 | `Op::SetSha1`, `Op::SetKind`, `Op::SetXmpStamp`, `Op::SetRemote`, `Op::SetPreview`, `Photo.sha1`, `Photo.xmp`, `Catalog.remote`, `Catalog.previews`; native libraries in a folder move to the v4 store ([`crate::db`]) |
//! | 5 | upstream merge: Reload reads lens data, the keyword list, folder labels (upstream's 4–6) | `Op::SetEmbeddedLens`, `Op::SetKeyword`, `Catalog.keyword_list`, `Op::SetFolderRecord`, `Catalog.folder_records` |
//! | 6 | the Map module | `Op::SetSavedLocation`, `Catalog.saved_locations` |
//! | 7 | saved creations (Print / Book / Slideshow / Web) | `Op::SetAlbumCreation`, `Album.creation` |
//! | 8 | upstream merge: Kelvin white balance for raws whose camera has matrices (upstream's 7, #730) | `Op::SetAsShotWb`, `WhiteBalance.scale` |
//! | 9 | custom photo order (upstream PR #1155) | `Op::SetAlbumPhotoOrder`, `Album.photo_order` |
//! | 10 | video clips: VideoMeta, trim, poster | `Op::SetVideoMeta`, `Op::SetVideoTrim`, `Op::SetVideoPoster`, `Photo.video` |
//! | 11 | History cursor: Go to History Step adds no step | `Op::SetHistoryCursor`, `Photo.history_cursor` |
//! | 12 | upstream merge: preview-only recheck (upstream's 9, #662), the camera's focus point (#1480) | `Photo.preview_checked`, `Op::SetContent.preview_checked`, `Meta.focus` |
//! | 13 | a cleared GPS position stays cleared in the sidecar (upstream PR #2088) | `Meta.gps_removed` |
//! | 14 | persistent Ignore Faces (upstream PR #2416) | `RegionKind::IgnoredFace` |
//! | 15 | assisted culling scores (upstream PR #2855) | `Analysis.eyes_open` / `aesthetic` / `cull_score` |
//! | 16 | Before / After: the import state and Set Before kept with the photo | `Op::SetBefore`, `Photo.before`, `Photo.import_state` |
//! | 17 | Export status: when a photo was last exported (the grid's exported badge; Reset Export Status) | `Op::SetExported`, `Photo.exported` |
//! | 18 | vignetting calibration maps (like Capture One's LCC "Uniform Light"), stored once and referenced from the develop settings | `Op::AddVignettingMap`, `Op::SetVignettingMapState`, `Catalog.vignetting_maps`, `Optics.vignetting_calibration` (an id), `Optics.vignetting_calibration_amount` |
//! | 19 | Pixel Shift merges remember their frames | `Op::SetMergeSources`, `Photo.merge_sources` |
//! | 20 | Image Quality Scanner scores (issue #1313) | `Analysis.quality` (`QualityScan`: sharpness, noise, exposure, compression, score, verdict, the flag a scan wrote) |
//! | 21 | the Image Quality Scanner assigns star ratings (issue #1362) | `QualityScan.rating_written` |
//! | 22 | Pixel Shift merges remember how they were made (registered or plain, the hold-out verdict, why plain) | `MergeSources.registration` (`MergeRegistration`) |
//! | 23 | Custom Order in folders (issue #1583): the order set by hand for the photos of one folder of the library | `FolderRecord.photo_order` |
//! | 24 | Raw + JPEG companions: a JPEG beside its raw imports as the raw's companion, not a photo of its own (issue #1692) | `Op::SetCompanion`, `Photo.companion_jpeg` |
//! | 25 | Source colour: the file's bits per channel, colour model and ICC profile name, for the Bits Per Channel, Source Color Mode and Source Color Profile smart-album fields | `Meta.source_colour` |
//! | 26 | Assisted Culling report: subject/eye focus, per-face eyes-open/uncertain state, misfire/exposure/document reject categories, cached burst signatures, and manual overrides (issue #1996) | `Op::SetCullReport`, `Photo.cull_report` |
//! | 27 | AI aesthetic score (issue #488) | `Analysis.ai_aesthetic` |
//! | 28 | checksummed records in the v4 store: every JSON value carries a CRC32 over table, key and value, so a bit flipped on disk is caught on open and on import (issue #1903); upgrading seals the older records in the same transaction | `crate::sealed` (store layout, no new field) |
//! | 29 | a folder made in the app is listed in Folders before a photo is in it (issue #2000) | `FolderRecord.kept` |
//! | 30 | the colour noise reduction of process V14 filters the sensor's noise, measured once per raw file by its decode and kept with the photo and its virtual copies | `Op::SetSensorNoise`, `Photo.sensor_noise` |
//! | 31 | what a Nikon body records in its maker note: image number, mechanical shutter count, the serial and lens name it states, and its per-frame settings and readings | `Meta.image_number`, `Meta.mechanical_shutter_count`, `Meta.maker_serial`, `Meta.maker_lens` |
//! | 32 | a lens correction the camera applies itself (Nikon Z) starts on for photos imported with it, which the record keeps | `EmbeddedLens.on_by_default` |
//! | 33 | the journal of a streamed import (a catalog import that can stop and go on) | `Op::ImportChunk`, `Op::ImportUnchunk`, `Op::ImportStatus`, `Op::ImportDrop`, `Catalog.imports` (store tables `import_header`, `import_chunk`, `import_before`, `import_exceptions`; not in the JSON form) |
//! | 34 | embedded-metadata sync baseline per photo, and what a file was before metadata was written into it (issue #2258) | `Op::SetEmbeddedStamp`, `Op::SetRewritten`, `Photo.embedded`, `Photo.rewritten` |
//! | 35 | what a sidecar stamp records: the rule its fingerprint was made by, which properties the sidecar stated and in which file, and its time to the nanosecond | `XmpStamp.rule`, `XmpStamp.stated`, `XmpStamp.stated_in`, `SidecarStat.nanos` |
//! | 36 | the folder labels a streamed import set, so that taking it back puts the earlier ones back | `BeforeChunk.labels` |
//! | 37 | color labels of collections, and the ones a streamed import set | `Op::SetAlbumLabel`, `Album.label`, `LabelMark::Album` |
//! | 38 | the names of color labels a streamed import set, so that taking it back puts the earlier ones back | `LabelMark::Name` |
//! | 39 | the colors the user gave the label names of a Lightroom catalog, for the whole of a streamed import | `ImportBegin.labels`, `ImportHeader.labels` |
//!
//! Rules:
//! - **Bump [`VERSION`]** (and add a row above) in the change that adds an [`Op`] variant or a
//!   serialized field to the catalog, a photo, an album, a stack or develop settings that an older
//!   build would misread or silently drop. New fields must deserialize from older data
//!   (`#[serde(default)]`), so newer builds keep reading every older format.
//! - **Opening an older format upgrades it**: right after loading, [`Journal::open`] writes a
//!   snapshot in this build's format (also for a new library), before anything is appended — so a
//!   library is never a mix, and older builds refuse it from then on instead of reading part of it.
//!   The v4 store (`db`) is upgraded the same way: its `meta.version` is set to this build's
//!   format (one transaction: the records stay as the older build wrote them, which this build
//!   reads, and a store from before format 28 has them all sealed in the same write), and if that write fails the open
//!   is refused with the library unchanged.
//!   [`LoadReport::upgraded_from`] says when that happened.
//! - **A newer format is refused, untouched**: a snapshot whose `version` is above [`VERSION`],
//!   or a log record whose CRC matches (so it is exactly what was written) but whose op doesn't
//!   parse, fails [`Journal::open`] with [`CatalogError::Newer`] before any file is modified — it
//!   is never mistaken for a torn tail or damage. (A log line longer than [`MAX_CHECKED_LINE`] is not checked by the
//!   early pass that guards a v4 store's upgrade; the replay refuses it too, but by then the upgrade's backup and
//!   format mark were written.) (Builds up to v0.2.0 refuse a v2 snapshot with
//!   "unsupported format".)
//! - **An unknown layout is refused, untouched** (upstream #3962): a snapshot at a readable version
//!   with a top-level key other than `format`, `version`, `seq` and `catalog`, or a `segments`
//!   folder next to it, fails the JSON open with [`CatalogError::Newer`] the same way.

use crate::store::Store;
use crate::{Catalog, CatalogError, Op, Result};

pub const SNAPSHOT: &str = "catalog.snap";
pub const LOG: &str = "catalog.log";
pub(crate) const FORMAT: &str = "lcc-catalog";
/// The v4 store's format (`db`), also named by the stub snapshot of a v4 folder.
pub(crate) const V4_FORMAT: &str = "lcc-catalog-db";
/// The catalog format this build writes (and the newest it reads). See the module docs →
/// *Format versions*; bump it whenever an [`Op`] variant or a serialized field is added.
pub const VERSION: u32 = 39;

/// When [`Journal::wants_snapshot`] says it's time to compact the log.
#[derive(Clone, Copy, Debug)]
pub struct SnapshotPolicy {
    pub max_records: u64,
    pub max_bytes: u64,
}

impl Default for SnapshotPolicy {
    fn default() -> Self {
        SnapshotPolicy { max_records: 2000, max_bytes: 16 << 20 }
    }
}

/// What happened while loading.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LoadReport {
    /// `seq` of the snapshot that was loaded (0 = none).
    pub snapshot_seq: u64,
    /// Log records applied on top of the snapshot.
    pub replayed: usize,
    /// Records skipped because the snapshot already contained them.
    pub stale: usize,
    /// Records whose op failed to apply (should never happen; reported, not fatal), and the
    /// [`Self::unreadable`] ones.
    pub failed: usize,
    /// Records in the v4 store (`catalog.redb`) that could not be decoded: left out of the
    /// catalog and left as they are in the store. While there are any, nothing that rewrites the
    /// store from the catalog in memory runs (Optimise; the whole rewrite after another writer
    /// changed the store): it would delete them.
    pub unreadable: usize,
    /// Bytes of a torn final record that were dropped.
    pub torn_bytes: u64,
    /// Partial records left mid-log by a failed append that was retried (written by builds that
    /// didn't cut the log back after a failed write): skipped, the retried records were replayed.
    pub torn_fragments: usize,
    /// The damaged log was preserved under this name.
    pub damaged: Option<String>,
    /// No catalog files existed (a new library).
    pub created: bool,
    /// The library was in an older catalog format (`0` = before format versions: a log without a
    /// snapshot) and was rewritten in this version's format ([`VERSION`]).
    pub upgraded_from: Option<u32>,
    /// With [`Self::upgraded_from`] on disk: the verified copy of the library as it was before the
    /// upgrade (`backups/before-v<N> <time>/`), which the older version still opens.
    pub upgrade_backup: Option<std::path::PathBuf>,
    /// What [`Catalog::repair`] changed in a damaged JSON snapshot (empty for a sound one): one line per change, so a stack
    /// that lost a member and then went counts twice. The v4 store is not repaired as it opens: see [`Self::damage_found`].
    pub repaired: Vec<String>,
    /// For a v4 store: what [`Catalog::repair`] would change in the catalog as loaded (a stack with fewer than two photos,
    /// a photo in two stacks, a folder loop, History beyond the limit…), found on a copy and by kind
    /// ([`crate::RepairKind`]); empty for a sound store. Nothing is changed or written for it: user data is not
    /// rewritten on opening, so this is for whoever shows the library's state ("this library has N inconsistencies").
    /// Counters lifted past the store's ids are reported as [`crate::RepairKind::Counters`].
    pub damage_found: Vec<crate::RepairNote>,
    /// Collections and stacks of the v4 store filed under a key other than their own id: left in the store, not loaded
    /// (the record under the real key, when there is one, is the one kept), and counted in [`Self::unreadable`] too.
    pub misfiled: usize,
    /// Of [`Self::unreadable`], the records of the v4 store that failed their checksum (format 28, `crate::sealed`): damaged
    /// on disk or read from the wrong place, so what they hold can't be trusted even where it still decodes. Left out and
    /// kept in the store as the other unreadable records are.
    pub checksum_failed: usize,
}

/// Where persistence time goes (reported by `library.info` → `persistence`; printed to stderr
/// per write under `{ENV_PREFIX}_PROFILE`). Times are wall-clock milliseconds on the calling
/// thread, i.e. how long the caller (the UI thread, for the app) was blocked.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistStats {
    /// [`Journal::append`] calls that wrote something.
    pub appends: u64,
    /// Encode + write + `sync_data` of the last / slowest append.
    pub last_append_ms: f64,
    pub max_append_ms: f64,
    /// Snapshots written (compactions, plus the ones on close / repair).
    pub snapshots: u64,
    /// The last snapshot, by stage.
    pub last_snapshot: SnapshotTiming,
    /// Total time of the slowest snapshot.
    pub max_snapshot_ms: f64,
    /// Longest time a snapshot blocked the caller (for background snapshots: copying the catalog
    /// and starting the worker, plus rewriting the log when it is done).
    pub max_blocking_ms: f64,
    /// A background snapshot is being written.
    pub snapshot_running: bool,
    /// Background snapshots that failed (the log was kept whole; retried later).
    pub failed_snapshots: u64,
}

/// One snapshot (compaction), by stage.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotTiming {
    /// Serialising the catalog to JSON, streamed into the temp file (buffered writes included).
    pub serialize_ms: f64,
    /// Flushing, `sync_all` and the atomic rename of `catalog.snap`.
    pub write_sync_ms: f64,
    /// Resetting `catalog.log` (an atomic rewrite to empty, or to the records appended while a
    /// background snapshot ran; fsynced).
    pub reset_ms: f64,
    /// Start to finish (for a background snapshot: until [`Journal::poll`] saw it done).
    pub total_ms: f64,
    /// How long the caller was blocked (equal to `total_ms` unless `background`).
    pub blocking_ms: f64,
    /// Written by a worker thread.
    pub background: bool,
    /// Size of `catalog.snap`.
    pub bytes: u64,
    /// Log records the snapshot compacted.
    pub records: u64,
}

/// `{ENV_PREFIX}_PROFILE` is set: print persistence timings to stderr.
fn profiling() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| lcc_brand::env_is_set("PROFILE"))
}

fn ms_since(t: web_time::Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1e3
}

/// The v4 store, where there is one (native libraries in a folder).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) type DbSlot = Option<crate::db::CatalogDb>;
#[cfg(target_arch = "wasm32")]
pub(crate) type DbSlot = Option<()>;

/// Whether the log carries every change since the checkpoint the v4 store holds, and the store is the file this session
/// loaded or wrote (the baseline the proof starts from: a store replaced under it is not that). `false` without a v4 store.
#[cfg(not(target_arch = "wasm32"))]
fn log_proves_the_store(db: &DbSlot, log: &[u8], seq: u64, catalog: &Catalog) -> bool {
    db.as_ref().is_some_and(|db| db.is_as_left() && db.log_carries_every_change(log, seq, catalog))
}

/// The web build keeps no v4 store, so there is nothing to prove against and the close checkpoints, as it always did. (Not
/// reached today: the gate in [`Journal::close_with_unlogged`] needs `v4`, which is never set here. It is the same answer
/// as the native function gives without a store, kept so that answer is stated in one place per target.)
#[cfg(target_arch = "wasm32")]
fn log_proves_the_store(_db: &DbSlot, _log: &[u8], _seq: u64, _catalog: &Catalog) -> bool {
    false
}

pub struct Journal {
    /// The v4 store: snapshots are its checkpoints. `None` while a background checkpoint has it
    /// (see `v4`).
    pub(crate) db: DbSlot,
    /// The library uses the v4 store.
    v4: bool,
    store: Box<dyn Store>,
    /// `seq` of the last durable op.
    seq: u64,
    snapshot_seq: u64,
    log_records: u64,
    log_bytes: u64,
    pub policy: SnapshotPolicy,
    stats: PersistStats,
    /// The background snapshot in flight.
    pending: Option<Pending>,
    /// After a failed background snapshot: don't retry before the log has this many records.
    retry_at_records: u64,
    /// A failed append may have left part of its records after `log_bytes`, and cutting them off
    /// failed too: the next append cuts the log back to `log_bytes` first.
    tail_dirty: bool,
    /// Appends handed to the store's log thread ([`Store::log_progress`]) and not acknowledged yet:
    /// (log length, seq, log records) after each, oldest first.
    unacked: std::collections::VecDeque<(u64, u64, u64)>,
    /// `seq` of the last op that is durable in the log or a snapshot (acknowledged).
    durable_seq: u64,
    /// The log's length and record count right after op `durable_seq`.
    durable_at: (u64, u64),
    /// About the most bytes of records [`Journal::append`] hands to the log at a time ([`APPEND_CHUNK`]; smaller in tests).
    append_chunk: usize,
    /// Ops applied (and handed to the log) that a failed log write lost: the log ends before them,
    /// no append is taken until a snapshot holds them ([`Journal::snapshot_with_unlogged`]).
    lost: u64,
}

/// A background snapshot in flight.
struct Pending {
    /// The snapshot holds the state after this op.
    seq: u64,
    /// Log bytes / records appended since it started (all `> seq`): the log once it's done.
    tail: Vec<u8>,
    tail_records: u64,
    /// Log records it compacts.
    records: u64,
    started: web_time::Instant,
    /// Time the caller spent starting it.
    start_ms: f64,
    /// Gives the v4 store back (it travels with a background checkpoint), and the result.
    worker: std::thread::JoinHandle<(DbSlot, std::io::Result<SnapshotTiming>)>,
}

#[cfg(test)]
pub(crate) fn io_for_test(e: std::io::Error) -> CatalogError {
    io(e)
}

/// An I/O error as the catalog's own. A full drive is told by the error's kind, never by its text.
fn io(e: std::io::Error) -> CatalogError {
    if crate::is_drive_full(e.kind()) { CatalogError::StorageFull(e.to_string()) } else { CatalogError::Io(e.to_string()) }
}

/// One log line (without the newline) for op number `seq`. For an op that can be written as JSON: one that can't gives
/// an empty body (a record that reads back as "newer"), which is why the log's own writer ([`Journal::append`]) doesn't
/// use this but [`op_json`], and refuses the op.
pub fn encode_record(seq: u64, op: &Op) -> String {
    record_with_body(seq, &serde_json::to_string(op).unwrap_or_default())
}

/// The JSON of an op for the log: an error when it can't be written (never an empty body with a valid checksum).
fn op_json(op: &impl serde::Serialize) -> Result<String> {
    serde_json::to_string(op).map_err(|e| CatalogError::Invalid(format!("an edit can't be saved: {e}")))
}

/// One log line (without the newline) for record `seq` holding the op whose JSON is `body`.
fn record_with_body(seq: u64, body: &str) -> String {
    let crc = crc32fast::hash(body.as_bytes());
    format!("{{\"seq\":{seq},\"crc\":{crc},\"op\":{body}}}")
}

/// About the most op JSON one log record holds when a large batch is written as several (issue #1361).
const SPLIT_BODY: usize = 4 << 20;
/// About the most bytes of records [`Journal::append`] hands to the log at a time.
const APPEND_CHUNK: usize = 32 << 20;

/// The JSON of the records `op` is written as, each handed to `out`. Every op is one record, but a batch whose JSON
/// passes [`SPLIT_BODY`]: it is written as consecutive batches of its ops, each about that size at most, which replay
/// one after the other to what the whole batch does (issue #1361). A Lightroom import of millions of photos is one
/// batch; as one record it took several copies of gigabytes to write, was longer than a log open reads, and a crash
/// while it was written lost all of it. A single op inside the batch is never cut.
fn record_bodies(op: &Op, out: &mut dyn FnMut(&str) -> Result<()>) -> Result<()> {
    let Op::Batch { ops } = op else { return out(&op_json(op)?) };
    if ops.len() < 2 {
        return out(&op_json(op)?);
    }
    const OPEN: &str = "{\"op\":\"batch\",\"ops\":[";
    let mut body = String::new();
    for sub in ops {
        let json = op_json(sub)?;
        if !body.is_empty() && body.len().saturating_add(json.len()) > SPLIT_BODY {
            body.push_str("]}");
            out(&body)?;
            body.clear();
        }
        body.push_str(if body.is_empty() { OPEN } else { "," });
        body.push_str(&json);
    }
    body.push_str("]}");
    out(&body)
}

/// How many records, and so sequence numbers, [`Journal::append`] writes `op` as: one, but for a batch it cuts
/// ([`record_bodies`]).
pub fn record_count(op: &Op) -> u64 {
    if !matches!(op, Op::Batch { ops } if ops.len() > 1) {
        return 1;
    }
    let mut n = 0u64;
    match record_bodies(op, &mut |_| {
        n = n.saturating_add(1);
        Ok(())
    }) {
        Ok(()) => n,
        // (an op that can't be written: the append refuses it)
        Err(_) => 1,
    }
}

/// Parse one log line (without the newline). `None` if it's malformed, the CRC doesn't match, or
/// the op is one this version doesn't know (see [`Journal::open`]).
pub fn decode_record(line: &str) -> Option<(u64, Op)> {
    match decode_line(line) {
        Line::Record(seq, op) => Some((seq, op)),
        Line::Newer(_) | Line::Bad => None,
    }
}

/// A log line's record as `Journal::open` reads it: the record itself, or the one that retried a failed append after the torn
/// fragment on the same line (`resync`); `last` is the number of the last record read. For the readers that follow a log
/// without opening the library.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))] // read by `transfer`, which is native-only
pub(crate) fn decode_line_or_resync(line: &[u8], last: u64) -> Option<(u64, Op)> {
    std::str::from_utf8(line)
        .ok()
        .and_then(|l| decode_record(l.trim_end_matches('\r')))
        .or_else(|| resync(line, last, decode_line).map(|(_, record)| record))
}

/// One log line, decoded.
pub(crate) enum Line<T = Op> {
    Record(u64, T),
    /// The CRC matches — the line is exactly what was written — but the op doesn't parse: it
    /// was written by a newer version of the app (an op or field this version doesn't know), not damaged.
    Newer(u64),
    /// Malformed or a CRC mismatch: torn or damaged.
    Bad,
}

/// A log line's frame, `{"seq":N,"crc":C,"op":{…}}`, with the CRC checked: (N, the op's JSON).
pub(crate) fn frame(line: &str) -> Option<(u64, &str)> {
    let rest = line.strip_prefix("{\"seq\":")?;
    let (seq, rest) = rest.split_once(",\"crc\":")?;
    let (crc, rest) = rest.split_once(",\"op\":")?;
    let body = rest.strip_suffix('}')?;
    let (seq, crc) = (seq.parse::<u64>().ok()?, crc.parse::<u32>().ok()?);
    (crc32fast::hash(body.as_bytes()) == crc).then_some((seq, body))
}

pub(crate) fn decode_line(line: &str) -> Line {
    let Some((seq, body)) = frame(line) else { return Line::Bad };
    match serde_json::from_str(body) {
        Ok(op) => Line::Record(seq, op),
        Err(_) => Line::Newer(seq),
    }
}

/// Where [`Follow`] stopped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LogEnd {
    /// The log was read to its end: every line was a record that follows, one already held, or blank.
    #[default]
    Clean,
    /// A line that doesn't read, with no record after it: the end of an append the app never finished. Nothing
    /// committed is left out.
    Torn,
    /// A line that doesn't read with a record after it, or a record that skips a number. The line starts at byte `at`;
    /// `unread` lines from it on (blank ones not counted) are not followed.
    Damaged { at: usize, unread: usize },
    /// A record only a newer version understands, at the stop or anywhere after it.
    Newer(u64),
}

/// A log followed from the record after `seq`: **the one rule for which records of a log count**, for every reader of
/// one (the open, the import from a catalog, the older library's import, the copy of a library, the close's check).
/// Yields the records in order, each the next number after the last; what a reader does with one that doesn't apply is
/// the reader's. A record already held is passed over, a torn start of a failed append with its retry on the same line
/// reads as the retry, and the rest of the rule is [`LogEnd`], read once the iteration is over.
pub(crate) struct Follow<'a, T> {
    log: &'a [u8],
    decode: fn(&str) -> Line<T>,
    pos: usize,
    stopped: bool,
    /// The number of the last record yielded (`seq` as given, before the first).
    pub(crate) seq: u64,
    /// Records read, those already held included.
    pub(crate) records: usize,
    /// Records already held.
    pub(crate) stale: usize,
    /// Torn starts passed over to reach the record that retried them.
    pub(crate) torn_fragments: usize,
    /// The byte offset just past the last line read.
    pub(crate) good_end: usize,
    /// The last record read has no newline after it.
    pub(crate) needs_newline: bool,
    pub(crate) end: LogEnd,
}

impl<'a, T> Follow<'a, T> {
    pub(crate) fn new(log: &'a [u8], seq: u64, decode: fn(&str) -> Line<T>) -> Follow<'a, T> {
        Follow {
            log,
            decode,
            pos: 0,
            stopped: false,
            seq,
            records: 0,
            stale: 0,
            torn_fragments: 0,
            good_end: 0,
            needs_newline: false,
            end: LogEnd::Clean,
        }
    }

    fn read(&self, line: &[u8]) -> Line<T> {
        std::str::from_utf8(line).map_or(Line::Bad, |l| (self.decode)(l.trim_end_matches('\r')))
    }

    /// Whether a line ends with a whole record after a torn start, whatever its number.
    fn holds_a_record(&self, line: &[u8]) -> bool {
        resync(line, u64::MAX, self.decode).is_some()
    }

    /// The end at the line at `self.pos`, which doesn't follow; `skips` when it is a record past the next number. Such
    /// a record is not a torn tail: the log belongs to a later state than the one held (a store restored from an older
    /// copy over a log that routinely holds records).
    fn judge(&self, next: usize, skips: bool) -> LogEnd {
        let mut record_follows = skips;
        for l in self.log.get(next..).unwrap_or_default().split(|b| *b == b'\n') {
            match self.read(l) {
                Line::Record(..) => record_follows = true,
                // (refused before anything is modified)
                Line::Newer(seq) => return LogEnd::Newer(seq),
                // (a record retried after a torn start is a record too)
                Line::Bad => record_follows |= self.holds_a_record(l),
            }
        }
        if !record_follows {
            return LogEnd::Torn;
        }
        let unread = self.log.get(self.pos..).unwrap_or_default().split(|b| *b == b'\n').filter(|l| !blank(l)).count();
        LogEnd::Damaged { at: self.pos, unread }
    }
}

/// Whether a log line is an empty one, which says nothing.
fn blank(line: &[u8]) -> bool {
    std::str::from_utf8(line).is_ok_and(|l| l.trim().is_empty())
}

impl<T> Iterator for Follow<'_, T> {
    type Item = (u64, T);

    fn next(&mut self) -> Option<(u64, T)> {
        while !self.stopped {
            let log = self.log;
            let rest = log.get(self.pos..).filter(|r| !r.is_empty())?;
            let (len, next, has_newline) = match rest.iter().position(|b| *b == b'\n') {
                Some(i) => (i, self.pos + i + 1, true),
                None => (rest.len(), log.len(), false),
            };
            let line = rest.get(..len).unwrap_or_default();
            if blank(line) {
                (self.pos, self.good_end) = (next, next);
                continue;
            }
            let mut read = self.read(line);
            if !matches!(read, Line::Record(..))
                && let Some((at, (seq, op))) = resync(line, self.seq, self.decode)
            {
                // the torn start of a failed append, then the retried records (older builds appended them right after
                // the fragment)
                log::warn!("catalog log: skipped a partial record ({at} bytes) left by a failed write");
                self.torn_fragments += 1;
                read = Line::Record(seq, op);
            }
            let found = match read {
                Line::Record(seq, _) if seq <= self.seq => {
                    self.stale += 1;
                    None
                }
                Line::Record(seq, op) if Some(seq) == self.seq.checked_add(1) => {
                    self.seq = seq;
                    Some((seq, op))
                }
                Line::Record(seq, _) => {
                    let skips = seq > self.seq.saturating_add(1);
                    self.end = self.judge(next, skips);
                    self.stopped = true;
                    return None;
                }
                Line::Newer(seq) => {
                    self.end = LogEnd::Newer(seq);
                    self.stopped = true;
                    return None;
                }
                Line::Bad => {
                    self.end = self.judge(next, false);
                    self.stopped = true;
                    return None;
                }
            };
            self.records += 1;
            (self.pos, self.good_end, self.needs_newline) = (next, next, !has_newline);
            if found.is_some() {
                return found;
            }
        }
        None
    }
}

/// The error for a library written by a newer version of the app.
fn newer(what: String) -> CatalogError {
    CatalogError::Newer(format!("{what}; this version reads catalog format v{VERSION} and older"))
}

/// The refusal of a log that holds record `seq`, written by a newer version.
pub(crate) fn newer_record(seq: u64) -> CatalogError {
    newer(format!("{LOG} record {seq} holds a change this version doesn't know"))
}

/// Refuse a log that holds a record a newer build wrote ([`Line::Newer`]), as [`Journal::open`]
/// does while replaying it: checked before an older v4 store is marked with this format, so a
/// library a newer build has written to is refused untouched.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn refuse_newer_records(log: &[u8]) -> Result<()> {
    refuse_newer_records_in(log)
}

/// The longest log line [`refuse_newer_records_in`] holds in memory; the rest of a longer line is
/// skipped (no record this build writes comes near it, and the replay judges such a line itself).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const MAX_CHECKED_LINE: usize = 16 << 20;

/// [`refuse_newer_records`] over a stream: one line in memory at a time (at most
/// [`MAX_CHECKED_LINE`] bytes of it), so a large log isn't read whole just to be checked.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn refuse_newer_records_in(mut log: impl std::io::BufRead) -> Result<()> {
    let mut line = Vec::new();
    let mut overlong = false;
    loop {
        let chunk = log.fill_buf().map_err(|e| CatalogError::Io(format!("{LOG}: {e}")))?;
        if chunk.is_empty() {
            break;
        }
        let (part, ends) = match chunk.iter().position(|b| *b == b'\n') {
            Some(at) => (chunk.get(..at).unwrap_or_default(), true),
            None => (chunk, false),
        };
        if !overlong {
            if line.len().saturating_add(part.len()) > MAX_CHECKED_LINE {
                overlong = true;
                line.clear();
            } else {
                line.extend_from_slice(part);
            }
        }
        let used = if ends { part.len().saturating_add(1) } else { part.len() };
        log.consume(used);
        if ends {
            check_line(&line, overlong)?;
            line.clear();
            overlong = false;
        }
    }
    check_line(&line, overlong)
}

#[cfg(not(target_arch = "wasm32"))]
fn check_line(l: &[u8], overlong: bool) -> Result<()> {
    if overlong {
        return Ok(());
    }
    if let Ok(Line::Newer(seq)) = std::str::from_utf8(l).map(|l| decode_line(l.trim_end_matches('\r'))) {
        return Err(newer_record(seq));
    }
    Ok(())
}

/// A line that doesn't decode but ends with a whole record: a fragment of a failed append followed
/// by the record that retried it (the retry re-encodes the same ops with the same `seq`s). Returns
/// the fragment's length and the record, if that record continues the log (`seq <= last + 1`).
/// The record's CRC must match, so damage is never mistaken for it. The record is the line's last
/// JSON object, found in one backwards pass over its braces (outside strings), so a damaged line full
/// of record starts stays linear. Not simply the last `{"seq":` either: a smart-album rule's value can
/// be an object with a `seq` key of its own. Port of upstream PR #2153.
fn resync<T>(line: &[u8], last: u64, decode: fn(&str) -> Line<T>) -> Option<(usize, (u64, T))> {
    const START: &[u8] = b"{\"seq\":";
    let end = line.iter().rposition(|b| *b != b'\r')? + 1;
    let line = line.get(..end)?;
    if line.last() != Some(&b'}') {
        return None;
    }
    let (mut depth, mut quoted) = (0usize, false);
    for (at, byte) in line.iter().enumerate().rev() {
        // a quote counts unless an odd number of backslashes escapes it
        let escaped = || line.get(..at).is_some_and(|before| before.iter().rev().take_while(|b| **b == b'\\').count() % 2 == 1);
        if *byte == b'"' && !escaped() {
            quoted = !quoted;
        } else if !quoted {
            match byte {
                b'}' => depth += 1,
                b'{' => {
                    depth = depth.checked_sub(1)?;
                    if depth == 0 {
                        let record = line.get(at..).filter(|r| at > 0 && r.starts_with(START))?;
                        let Line::Record(seq, op) = decode(std::str::from_utf8(record).ok()?) else { return None };
                        return (seq <= last.saturating_add(1)).then_some((at, (seq, op)));
                    }
                }
                _ => {}
            }
        }
    }
    None
}

/// Write `catalog.snap` for the state after op `seq`, streaming the JSON into the store (no
/// whole-file string). The bytes are exactly
/// `{"format":"lcc-catalog","version":1,"seq":N,"catalog":<serde_json of the catalog>}\n`,
/// as before streaming. Fills in the serialise / write+sync times and the size.
fn write_snapshot(store: &mut dyn Store, seq: u64, catalog: &Catalog) -> std::io::Result<SnapshotTiming> {
    let t0 = web_time::Instant::now();
    // a NaN or infinity would be written as `null`, and the snapshot (which replaces the old one and empties the
    // log) would then not open at all: refused, nothing written ([`crate::Catalog::apply`] refuses such values, so
    // this is only met by one that got in another way)
    if let Some(field) = crate::finite::non_finite_field(catalog) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("the catalog holds a value that can't be saved (`{field}` is not a finite number); the snapshot was not written"),
        ));
    }
    let mut serialize_ms = 0.0;
    let bytes = store.write_atomic_with(SNAPSHOT, &mut |w| {
        use std::io::Write;
        let t = web_time::Instant::now();
        // serde_json emits many tiny writes: buffer them in a concrete writer (inlined), so only
        // 1 MiB chunks go through the store's `dyn Write`
        let mut b = std::io::BufWriter::with_capacity(1 << 20, w);
        write!(b, "{{\"format\":\"{FORMAT}\",\"version\":{VERSION},\"seq\":{seq},\"catalog\":")?;
        serde_json::to_writer(&mut b, catalog).map_err(std::io::Error::other)?;
        b.write_all(b"}\n")?;
        b.flush()?;
        serialize_ms = ms_since(t);
        Ok(())
    })?;
    Ok(SnapshotTiming { serialize_ms, write_sync_ms: (ms_since(t0) - serialize_ms).max(0.0), bytes, ..Default::default() })
}

/// A v4 checkpoint, timed like a snapshot.
#[cfg(not(target_arch = "wasm32"))]
fn checkpoint(db: &mut crate::db::CatalogDb, seq: u64, catalog: &Catalog) -> std::io::Result<SnapshotTiming> {
    db.checkpoint(catalog, seq)
        .map(|s| SnapshotTiming { serialize_ms: s.encode_ms, write_sync_ms: s.commit_ms, bytes: s.bytes, ..Default::default() })
        .map_err(|e| match e {
            // (the kind is what the caller asks, so it must survive the trip through `io::Error`)
            CatalogError::StorageFull(why) => std::io::Error::new(std::io::ErrorKind::StorageFull, why),
            e => std::io::Error::other(e.to_string()),
        })
}

/// How many damaged logs for one change number can stand side by side before a further one is
/// refused (a copy is never replaced to make room).
const MAX_DAMAGED_COPIES: u32 = 100;

/// Keep the damaged `log` of a library that replayed up to change `seq` as
/// `catalog.log.damaged-<seq>`, and return that name. A library restored from an older backup can
/// reach the same change number again with another damaged log: a file already there is never
/// replaced, the copy goes to `catalog.log.damaged-<seq>-2` (then `-3`, …, up to
/// [`MAX_DAMAGED_COPIES`] names, then an error). A file with these very bytes is the copy
/// already (an open whose snapshot then failed is retried at the next open): its name is
/// returned and nothing is written.
///
/// A name is claimed with [`Store::write_new`], which fails when the name is taken, so a copy
/// that appears between the read and the write (a second open of the same folder) is never
/// replaced either: that name is read again and, if it holds other bytes, skipped.
fn keep_damaged_log(store: &mut dyn Store, seq: u64, log: &[u8]) -> std::io::Result<String> {
    let read = |store: &mut dyn Store, name: &str| store.read(name).map_err(|e| std::io::Error::new(e.kind(), format!("can't read {name}: {e}")));
    for copy in 1..=MAX_DAMAGED_COPIES {
        let name = if copy == 1 { format!("{LOG}.damaged-{seq}") } else { format!("{LOG}.damaged-{seq}-{copy}") };
        match read(store, &name)? {
            Some(there) if there == log => return Ok(name),
            Some(_) => continue,
            None => {}
        }
        match store.write_new(&name, log) {
            Ok(()) => return Ok(name),
            // taken since the read above: the same log copied by another open is the copy already
            // (a name that holds nothing readable, such as a dangling link, is taken too)
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if read(store, &name)?.is_some_and(|there| there == log) {
                    return Ok(name);
                }
            }
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other(format!(
        "{MAX_DAMAGED_COPIES} damaged logs kept as {LOG}.damaged-{seq} are already there; nothing was changed: remove some of them and open the library again"
    )))
}

/// Just the identification of `catalog.snap` (read before the catalog itself).
#[derive(serde::Deserialize)]
struct SnapHeader {
    format: String,
    version: u32,
}

/// The top-level keys a `catalog.snap` of this format may have. Anything else means the library is
/// laid out in a way this version doesn't read (upstream #3962): ignoring the key would load part
/// of it and the upgrade-on-open rewrite would then save that part over the whole.
const SNAP_KEYS: [&str; 4] = ["format", "version", "seq", "catalog"];
/// A folder next to `catalog.snap` that this format never writes. Its presence means the snapshot
/// alone isn't the library.
const SEGMENTS: &str = "segments";

/// Refuse a library whose layout this version doesn't read, before anything is read into the
/// catalog or written: a top-level key in `catalog.snap` outside [`SNAP_KEYS`], or a [`SEGMENTS`]
/// folder next to it.
fn refuse_unknown_layout(store: &mut dyn Store, snap: Option<&[u8]>) -> Result<()> {
    let layout = "this library's layout isn't one this version reads";
    if let Some(bytes) = snap {
        // (values are skipped, not built: the catalog itself is parsed once, by `open_json`)
        type Keys = std::collections::BTreeMap<String, serde::de::IgnoredAny>;
        let keys: Keys = serde_json::from_slice(bytes).map_err(|e| CatalogError::Corrupt(format!("{SNAPSHOT}: {e}")))?;
        if let Some(key) = keys.keys().find(|k| !SNAP_KEYS.contains(&k.as_str())) {
            return Err(newer(format!("{SNAPSHOT} has a top-level {key:?} this version doesn't know: {layout}")));
        }
    }
    if store.has_folder(SEGMENTS).map_err(io)? {
        return Err(newer(format!("the library has a {SEGMENTS:?} folder next to {SNAPSHOT}: {layout}")));
    }
    Ok(())
}

/// The whole `catalog.snap` (after [`SnapHeader`] was checked; `format` and `version` are ignored).
#[derive(serde::Deserialize)]
struct SnapFile {
    seq: u64,
    catalog: Catalog,
}

impl Journal {
    /// Open (or create) the catalog in `store`: load the snapshot, replay the log, repair a torn
    /// tail. Fails only if the snapshot itself is unreadable (then nothing is modified).
    ///
    /// A store in a directory ([`Store::dir`], native) uses the v4 storage ([`crate::db`]); a v3
    /// library there is migrated first (see [`Journal::open_v4`]). Other stores (memory, the
    /// web's OPFS) keep the JSON snapshot.
    pub fn open(store: Box<dyn Store>) -> Result<(Journal, Catalog, LoadReport)> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(dir) = store.dir().map(std::path::Path::to_path_buf) {
            return Self::open_v4(store, &dir);
        }
        Self::open_json(store, true)
    }

    /// [`Journal::open`] with the JSON snapshot; `upgrade`: rewrite an older format's snapshot.
    pub(crate) fn open_json(mut store: Box<dyn Store>, upgrade: bool) -> Result<(Journal, Catalog, LoadReport)> {
        let mut report = LoadReport::default();
        let snap = store.read(SNAPSHOT).map_err(io)?;
        let log = store.read(LOG).map_err(io)?;
        report.created = snap.is_none() && log.is_none();
        let (catalog, snapshot_seq, snapshot_version) = match snap {
            Some(bytes) => {
                // the header first: a newer snapshot may not parse as this version's catalog
                let h: SnapHeader = serde_json::from_slice(&bytes).map_err(|e| CatalogError::Corrupt(format!("{SNAPSHOT}: {e}")))?;
                if h.format == V4_FORMAT {
                    // a v4 folder's stub without the v4 store reader (or the store lost)
                    return Err(CatalogError::Corrupt(format!("{SNAPSHOT}: a v4 catalog's stub, read as a v3 snapshot")));
                }
                if h.format != FORMAT {
                    return Err(CatalogError::Foreign(format!("{SNAPSHOT}: format {:?}", h.format)));
                }
                if h.version > VERSION {
                    return Err(newer(format!("{SNAPSHOT} is catalog format v{}", h.version)));
                }
                // a readable stamp, but a layout this version doesn't read: refused untouched
                refuse_unknown_layout(store.as_mut(), Some(bytes.as_slice()))?;
                let s: SnapFile = serde_json::from_slice(&bytes).map_err(|e| CatalogError::Corrupt(format!("{SNAPSHOT}: {e}")))?;
                let mut catalog = s.catalog;
                // (a snapshot is read whole or refused: it has no records the load skipped, so the full repair applies)
                report.repaired = catalog.repair();
                for r in &report.repaired {
                    log::warn!("{SNAPSHOT}: {r}");
                }
                (catalog, s.seq, Some(h.version))
            }
            None => {
                // no snapshot: a fresh one would otherwise be written beside the segments
                refuse_unknown_layout(store.as_mut(), None)?;
                (Catalog::new(), 0, None)
            }
        };
        let snapshot_version = if upgrade { snapshot_version } else { Some(VERSION) };
        Self::open_from(store, log, catalog, snapshot_seq, snapshot_version, report, None)
    }

    /// [`Journal::open_from`] for a loaded v4 store.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn open_from_db(
        store: Box<dyn Store>,
        log: Option<Vec<u8>>,
        catalog: Catalog,
        seq: u64,
        report: LoadReport,
        db: crate::db::CatalogDb,
    ) -> Result<(Journal, Catalog, LoadReport)> {
        Self::open_from(store, log, catalog, seq, Some(VERSION), report, Some(db))
    }

    /// Replay the log over the loaded state (snapshot or v4 store) and finish opening.
    fn open_from(
        store: Box<dyn Store>,
        log: Option<Vec<u8>>,
        mut catalog: Catalog,
        snapshot_seq: u64,
        snapshot_version: Option<u32>,
        mut report: LoadReport,
        db: DbSlot,
    ) -> Result<(Journal, Catalog, LoadReport)> {
        report.snapshot_seq = snapshot_seq;
        let mut j = Journal {
            v4: db.is_some(),
            db,
            store,
            seq: snapshot_seq,
            snapshot_seq,
            log_records: 0,
            log_bytes: 0,
            policy: SnapshotPolicy::default(),
            stats: PersistStats::default(),
            pending: None,
            retry_at_records: 0,
            tail_dirty: false,
            unacked: std::collections::VecDeque::new(),
            durable_seq: snapshot_seq,
            durable_at: (0, 0),
            append_chunk: APPEND_CHUNK,
            lost: 0,
        };
        let log = log.unwrap_or_default();

        let mut follow = Follow::new(&log, j.seq, decode_line);
        // records that are whole and follow on, but whose change the catalog refused
        let mut refused = 0usize;
        for (seq, op) in follow.by_ref() {
            if let Err(e) = catalog.apply(op) {
                log::error!("catalog log: record {seq} could not be applied: {e}");
                report.failed += 1;
                refused += 1;
            } else {
                report.replayed += 1;
            }
            j.seq = seq;
        }
        let damaged_at = match follow.end {
            LogEnd::Newer(seq) => return Err(newer_record(seq)),
            LogEnd::Damaged { at, .. } => Some(at),
            LogEnd::Clean | LogEnd::Torn => None,
        };
        report.stale += follow.stale;
        report.torn_fragments += follow.torn_fragments;
        j.log_records = follow.records as _;
        let (good_end, needs_newline) = (follow.good_end, follow.needs_newline);

        // (a refused change is in no snapshot: without a copy of the log, the next snapshot would lose it)
        if damaged_at.is_some() || refused > 0 {
            // a free name: a second damage at the same op must not replace the first copy (issue #2140)
            let name = keep_damaged_log(&mut *j.store, j.seq, &log).map_err(io)?;
            match damaged_at {
                Some(at) => log::warn!("catalog log damaged at byte {at}; kept as {name}; state recovered up to op {}", j.seq),
                None => log::warn!("catalog log: {refused} changes could not be applied; kept as {name}"),
            }
            report.damaged = Some(name);
            // (what replay tolerated is what the library now is: a refused change that could not be taken back whole
            // does not keep it from being saved)
            catalog.clear_suspect();
            j.snapshot(&catalog)?;
        } else {
            if good_end < log.len() {
                report.torn_bytes = (log.len() - good_end) as u64;
                log::warn!("catalog log: dropped a torn final record ({} bytes)", report.torn_bytes);
                j.store.truncate(LOG, good_end as u64).map_err(io)?;
                j.log_bytes = good_end as u64;
            } else if needs_newline {
                // Written and synced before anything is appended after the record, and checked: natively the log
                // is written by a thread of its own, whose failed write would show only later, after this byte was
                // counted as written. The next record would then be glued to this one (`…}{"seq":…`), and the
                // next open would drop both.
                j.store.append(LOG, b"\n").map_err(io)?;
                j.store.flush(LOG).map_err(io)?;
                if let Some(failed) = j.store.log_progress(LOG).and_then(|p| p.failed) {
                    let said = format!(
                        "{LOG}: its last record can't be ended with a newline ({}); nothing was changed. Check that \
                         the drive has free space and can be written to, then open the library again",
                        failed.why
                    );
                    return Err(if crate::is_drive_full(failed.kind) { CatalogError::StorageFull(said) } else { CatalogError::Io(said) });
                }
                j.log_bytes = good_end as u64 + 1;
            } else {
                j.log_bytes = good_end as u64;
            }
        }
        // Bring an older (or new, or snapshot-less) library to this version's format before
        // anything is appended: a snapshot in this format makes older builds refuse the library
        // instead of misreading ops or dropping fields they don't know.
        if j.has_db() {
            // the v4 store was marked with this version's format on loading (`Journal::open_v4`)
        } else if report.created {
            // tiny: written directly, not counted as a compaction
            let empty = format!("{{\"format\":\"{FORMAT}\",\"version\":{VERSION},\"seq\":0,\"catalog\":{}}}\n", catalog.to_snapshot());
            if let Err(e) = j.store.write_atomic(SNAPSHOT, empty.as_bytes()) {
                log::warn!("catalog: can't write the new library's snapshot: {e}");
            }
        } else if report.damaged.is_none() && snapshot_version != Some(VERSION) {
            report.upgraded_from = Some(snapshot_version.unwrap_or(0));
            match j.snapshot(&catalog) {
                Ok(()) => {
                    if let Some(v) = report.upgraded_from {
                        log::info!("catalog: upgraded from format v{v} to v{VERSION}");
                    }
                }
                // nothing lost: the old files are intact and still load; retried on next open
                Err(e) => log::warn!("catalog: can't write the format v{VERSION} snapshot: {e}"),
            }
        }
        catalog.revision = 0;
        // (a record that failed on replay is tolerated, as ever: the catalog is what the library now is)
        catalog.clear_suspect();
        // what was read back is durable (the open's own fixes are acknowledged by the next flush)
        j.mark_all_durable();
        Ok((j, catalog, report))
    }

    /// Append ops (already applied to `catalog`, the live one) durably, in order. Refused with [`CatalogError::Suspect`]
    /// while `catalog` may be half changed ([`Catalog::is_suspect`]): the ops are records of what it was, and the log would
    /// replay them over what is saved. Together with the three writers of a whole catalog ([`Journal::snapshot_with_unlogged`],
    /// [`Journal::snapshot_in_background`], [`Journal::close_with_unlogged`]) this is the one place that keeps a torn catalog
    /// from the store, whoever calls.
    pub fn append(&mut self, catalog: &Catalog, ops: &[Op]) -> Result<()> {
        if catalog.is_suspect() {
            return Err(CatalogError::Suspect);
        }
        // (the import journal's chunks and endings are written by their own checkpoint, or not at all)
        ops.iter().try_for_each(Op::check_recordable)?;
        if ops.is_empty() {
            return Ok(());
        }
        // a log write that failed since is found here, before anything is appended after it
        self.check_log()?;
        if self.lost > 0 {
            // the log ends before ops a failed write lost: appending after them would leave a hole
            return Err(CatalogError::Io(format!("{} change(s) are waiting for a snapshot (a catalog log write failed)", self.lost)));
        }
        let t0 = web_time::Instant::now();
        if self.tail_dirty {
            self.store.truncate(LOG, self.log_bytes).map_err(io)?;
            self.tail_dirty = false;
        }
        // The records are handed to the log [`APPEND_CHUNK`] bytes at a time, so a large batch never sits in memory
        // as one string (issue #1361); all of them or none stay in the log.
        let tail0 = self.pending.as_ref().map(|p| p.tail.len());
        let mut buf = String::new();
        let mut written = 0u64;
        let mut seq = self.seq;
        let mut records = 0u64;
        let mut appended = Ok(());
        for op in ops {
            appended = record_bodies(op, &mut |body| {
                // a damaged snapshot can claim the last sequence number: refuse rather than wrap
                seq = seq
                    .checked_add(1)
                    .ok_or_else(|| CatalogError::Corrupt("the catalog's op sequence is exhausted (restore it from a backup)".into()))?;
                let record = record_with_body(seq, body);
                // JSON has no NaN or infinity: serde writes them as null, which passes the CRC and then fails
                // to parse, refusing the library as "newer" on the next open. Such an op is refused here
                // instead, before the log has it (issue #2140).
                if decode_record(&record).is_none() {
                    return Err(CatalogError::Invalid("an edit holds a value that can't be saved (not a finite number)".into()));
                }
                records += 1;
                buf.push_str(&record);
                buf.push('\n');
                if buf.len() >= self.append_chunk {
                    self.hand_over(&buf)?;
                    written += buf.len() as u64;
                    buf.clear();
                }
                Ok(())
            });
            if appended.is_err() {
                break;
            }
        }
        if appended.is_ok() && !buf.is_empty() {
            appended = self.hand_over(&buf);
            written += buf.len() as u64;
        }
        if let Err(e) = appended {
            // Part of the ops may be in the file. Cut it back to the last whole record before them, so the
            // retry (same seqs) starts on a clean line instead of after a fragment that would
            // read back as damage.
            if let Err(t) = self.store.truncate(LOG, self.log_bytes) {
                log::error!("catalog: can't cut the log back after a failed append: {t}");
                self.tail_dirty = true;
            }
            if let (Some(p), Some(len)) = (self.pending.as_mut(), tail0) {
                p.tail.truncate(len);
            }
            return Err(e);
        }
        if let Some(p) = self.pending.as_mut() {
            p.tail_records += records;
        }
        self.seq = seq;
        self.log_records += records;
        self.log_bytes += written;
        if self.store.log_progress(LOG).is_some() {
            // acknowledged once the store's log thread has synced it
            self.unacked.push_back((self.log_bytes, seq, self.log_records));
        } else {
            self.mark_all_durable();
        }
        let ms = ms_since(t0);
        self.stats.appends += 1;
        self.stats.last_append_ms = ms;
        self.stats.max_append_ms = self.stats.max_append_ms.max(ms);
        if profiling() {
            eprintln!("catalog: append {} op(s), {records} record(s), {written} B: {ms:.2} ms", ops.len());
        }
        Ok(())
    }

    /// Hand `records` (whole lines) to the log, and to the background snapshot's tail when one is running.
    fn hand_over(&mut self, records: &str) -> Result<()> {
        self.store.append(LOG, records.as_bytes()).map_err(io)?;
        if let Some(p) = self.pending.as_mut() {
            p.tail.extend_from_slice(records.as_bytes());
        }
        Ok(())
    }

    /// Write a snapshot of `catalog` (which must reflect every appended op) and reset the log.
    pub fn snapshot(&mut self, catalog: &Catalog) -> Result<()> {
        self.snapshot_with_unlogged(catalog, 0)
    }

    /// [`Journal::snapshot`] of a catalog that also reflects `unlogged` ops applied after the
    /// last appended one but never written to the log (their append failed). The snapshot counts
    /// them (it holds the state after op `seq + unlogged`), so they are saved and must not be
    /// appended afterwards. Once the snapshot is durable [`Journal::seq`] includes them, even if
    /// resetting the log then fails (the error is still returned).
    pub fn snapshot_with_unlogged(&mut self, catalog: &Catalog, unlogged: u64) -> Result<()> {
        if catalog.is_suspect() {
            return Err(CatalogError::Suspect);
        }
        // never two snapshot writers; the one in flight is older, so it must land first
        if let Err(e) = self.wait() {
            log::warn!("catalog: background snapshot failed ({e}); writing one now");
        }
        #[cfg(any(test, feature = "test-support"))]
        crate::fault::io("checkpoint.begin").map_err(io)?;
        // a failed log write is folded in first: the ops it lost are counted with `unlogged`
        let _ = self.check_log();
        let t0 = web_time::Instant::now();
        let seq = self.seq.saturating_add(self.lost).saturating_add(unlogged);
        let written = if self.v4 {
            #[cfg(not(target_arch = "wasm32"))]
            {
                match self.db.as_mut() {
                    Some(db) => checkpoint(db, seq, catalog),
                    // (lost with a background worker that died: never fall back to a JSON
                    // snapshot in a v4 folder)
                    None => Err(std::io::Error::other("the catalog store is not available")),
                }
            }
            #[cfg(target_arch = "wasm32")]
            Err(std::io::Error::other("no catalog store on the web"))
        } else {
            write_snapshot(self.store.as_mut(), seq, catalog)
        };
        let mut timing = match written {
            Ok(t) => t,
            Err(e) => {
                // nothing lost (the log is whole); don't retry on every append
                self.stats.failed_snapshots += 1;
                self.retry_at_records = self.log_records + self.policy.max_records;
                return Err(io(e));
            }
        };
        // the snapshot is durable: it holds every op up to `seq`
        self.seq = seq;
        self.snapshot_seq = seq;
        self.lost = 0;
        let t2 = web_time::Instant::now();
        // A crash here leaves old records in the log; they are skipped by seq on load.
        // (A log that is empty already is left as it is: replacing it with another empty file gives it a new inode and
        // modification time, which a backup copies again.)
        #[cfg(any(test, feature = "test-support"))]
        let reset_fault = crate::fault::io("checkpoint.log-reset");
        #[cfg(not(any(test, feature = "test-support")))]
        let reset_fault = Ok(());
        if !self.log_is_empty()
            && let Err(e) = reset_fault.and_then(|()| self.store.write_atomic(LOG, b""))
        {
            // emptied, but the folder entry may not survive a power cut: the old log (records all `<= seq`) returns and
            // is skipped on load, so the reset still counts; say so
            if !crate::store::published_not_durable(&e) {
                return Err(io(e));
            }
            log::warn!("catalog: the log was emptied, but its folder could not be made durable: {e}");
        }
        timing.reset_ms = ms_since(t2);
        timing.total_ms = ms_since(t0);
        timing.blocking_ms = timing.total_ms;
        timing.records = self.log_records;
        self.record_snapshot(timing);
        self.log_records = 0;
        self.log_bytes = 0;
        self.retry_at_records = 0;
        self.tail_dirty = false;
        self.mark_all_durable();
        Ok(())
    }

    /// Whether the log holds nothing: nothing appended since it was reset (or opened empty) and the file is empty or absent.
    fn log_is_empty(&mut self) -> bool {
        self.log_bytes == 0
            && self.log_records == 0
            && !self.tail_dirty
            && self.pending.is_none()
            && self.store.read(LOG).is_ok_and(|l| l.is_none_or(|b| b.is_empty()))
    }

    /// What closing a library does with the catalog. A v4 library whose log is short, with nothing queued that the log
    /// doesn't hold, only makes the log durable ([`Journal::flush`]) and leaves the store alone: the next open replays the
    /// log to the state at close, and a store the close doesn't touch isn't copied again by a file-level backup. That is
    /// done only when it is shown that the log carries EVERY change since the last checkpoint (the store's baseline with the
    /// log's records applied is the live catalog, id counters included: [`crate::db::CatalogDb::log_carries_every_change`]),
    /// so a change made without an op (an id allocated and unused, a catalog edited without being logged) is saved too, and
    /// a failed log write is still rescued by the checkpoint, as before. The checkpoint is made when the log has grown to
    /// what compacts it mid-session ([`SnapshotPolicy`], as [`Journal::wants_snapshot`]: at 2,000 records or 16 MiB, not
    /// below), when changes are queued that the log doesn't hold (`unlogged`, or a lost log write), when the log can't be
    /// followed, and for a library that isn't a v4 store. A checkpoint of a catalog the store already holds writes nothing
    /// (`CatalogDb::matches_baseline`), so a close with no edit changes no file.
    pub fn close_with_unlogged(&mut self, catalog: &Catalog, unlogged: u64) -> Result<()> {
        if catalog.is_suspect() {
            return Err(CatalogError::Suspect);
        }
        if let Err(e) = self.wait() {
            log::warn!("catalog: background snapshot failed ({e}); writing one now");
        }
        let _ = self.check_log();
        let short = self.log_records < self.policy.max_records && self.log_bytes < self.policy.max_bytes;
        // (`unlogged == 0` matters even when the proof holds: a queued change that changes nothing leaves `seq` where it was, and
        // the engine, which keeps its queue until `seq` has moved by `unlogged`, would keep reporting the queue as unsaved;
        // `lost == 0` only saves reading the log: `flush` fails when a write was lost)
        if self.v4 && unlogged == 0 && self.lost == 0 && self.log_records > 0 && short && self.log_is_all_there_is(catalog) {
            return Ok(());
        }
        // (a log write that failed shows in `flush`; the checkpoint saves what the log lost, `check_log` folds it in)
        self.snapshot_with_unlogged(catalog, unlogged)
    }

    /// The log is durable and carries every change since the last checkpoint.
    fn log_is_all_there_is(&mut self, catalog: &Catalog) -> bool {
        if self.flush().is_err() || self.lost > 0 {
            return false;
        }
        let Some(log) = self.store.read(LOG).ok().flatten() else { return false };
        log_proves_the_store(&self.db, &log, self.seq, catalog)
    }

    /// Compact like [`Journal::snapshot`], but write the snapshot on a worker thread from a copy
    /// of `catalog` (cheap: photos are shared) when the store supports it (else synchronously).
    /// `catalog` must reflect every appended op. Appends go on meanwhile; [`Journal::poll`]
    /// finishes the compaction. No-op while a snapshot is already in flight.
    pub fn snapshot_in_background(&mut self, catalog: &Catalog) -> Result<()> {
        if catalog.is_suspect() {
            return Err(CatalogError::Suspect);
        }
        if self.pending.is_some() {
            return Ok(());
        }
        // ops a failed log write lost are saved by a snapshot written now, counting them
        if self.check_log().is_err() || self.lost > 0 {
            return self.snapshot(catalog);
        }
        let t0 = web_time::Instant::now();
        let copy = catalog.clone();
        let seq = self.seq;
        // v4: the store travels with the worker and comes back with its result
        let spawned = if self.v4 {
            #[cfg(not(target_arch = "wasm32"))]
            {
                let Some(mut db) = self.db.take() else { return self.snapshot(catalog) };
                let spawned = std::thread::Builder::new().name("catalog-checkpoint".into()).spawn(move || {
                    let r = checkpoint(&mut db, seq, &copy);
                    (Some(db), r)
                });
                // a thread that couldn't start drops its closure, and the store with it: reopen
                if spawned.is_err() {
                    self.restore_db();
                }
                spawned
            }
            #[cfg(target_arch = "wasm32")]
            return self.snapshot(catalog);
        } else {
            let Some(mut writer) = self.store.background_writer() else { return self.snapshot(catalog) };
            std::thread::Builder::new().name("catalog-snapshot".into()).spawn(move || (None, write_snapshot(writer.as_mut(), seq, &copy)))
        };
        let worker = match spawned {
            Ok(w) => w,
            Err(e) => {
                log::warn!("catalog: can't start a snapshot thread ({e}); writing it now");
                return self.snapshot(catalog);
            }
        };
        self.pending =
            Some(Pending { seq, tail: Vec::new(), tail_records: 0, records: self.log_records, started: t0, start_ms: ms_since(t0), worker });
        // One line per compaction start, always (issue #448): with the completion line in
        // [`Journal::record_snapshot`] it says when the UI's own thread did what.
        log::info!("catalog: compaction started: {} record(s), {} B in the log", self.log_records, self.log_bytes);
        Ok(())
    }

    /// Finish a background snapshot if its worker is done (cheap otherwise). Returns whether one
    /// finished. An error means the snapshot failed: nothing was lost (the log is whole), and
    /// compaction is retried once the log has grown by another [`SnapshotPolicy::max_records`].
    pub fn poll(&mut self) -> Result<bool> {
        if !self.pending.as_ref().is_some_and(|p| p.worker.is_finished()) {
            return Ok(false);
        }
        self.finish().map(|()| true)
    }

    /// Wait for the background snapshot in flight, if any, and finish it.
    pub fn wait(&mut self) -> Result<()> {
        if self.pending.is_none() {
            return Ok(());
        }
        self.finish()
    }

    /// A background snapshot is in flight (until [`Journal::poll`] or [`Journal::wait`] finish it).
    pub fn snapshot_running(&self) -> bool {
        self.pending.is_some()
    }

    /// The background worker is done (its result not yet applied by [`Journal::poll`]).
    pub fn snapshot_written(&self) -> bool {
        self.pending.as_ref().is_some_and(|p| p.worker.is_finished())
    }

    /// Join the worker; on success replace the log with the records appended meanwhile.
    fn finish(&mut self) -> Result<()> {
        let Some(p) = self.pending.take() else { return Ok(()) };
        let t0 = web_time::Instant::now();
        let (db, written) = p.worker.join().unwrap_or_else(|_| (None, Err(std::io::Error::other("snapshot thread panicked"))));
        if db.is_some() {
            self.db = db;
        } else if self.v4 {
            self.restore_db();
        }
        let mut timing = match written {
            Ok(t) => t,
            Err(e) => {
                // the log still holds every record: nothing lost, retry later
                self.stats.failed_snapshots += 1;
                self.retry_at_records = self.log_records + self.policy.max_records;
                log::error!("catalog: background snapshot failed: {e}");
                return Err(io(e));
            }
        };
        // `catalog.snap` (op `p.seq`) is durable; the log's records `<= p.seq` are now stale.
        // Keep exactly the ones appended since (a crash before this rewrite skips the stale ones).
        let t1 = web_time::Instant::now();
        self.snapshot_seq = p.seq;
        if let Err(e) = self.store.write_atomic(LOG, &p.tail) {
            if crate::store::published_not_durable(&e) {
                // trimmed log is in place but its folder entry may not survive a power cut; it holds records (a failed
                // write's) the old log lacks, which stay unacknowledged: counters describe the file as now, error
                // still reported
                self.log_records = p.tail_records;
                self.log_bytes = p.tail.len() as u64;
                self.retry_at_records = self.log_records + self.policy.max_records;
                log::error!("catalog: the trimmed log is written, but its folder could not be made durable: {e}");
                return Err(io(e));
            }
            // the log stays whole (stale records are skipped on load); compact again later
            self.retry_at_records = self.log_records + self.policy.max_records;
            log::error!("catalog: can't trim the log after a snapshot: {e}");
            return Err(io(e));
        }
        timing.reset_ms = ms_since(t1);
        timing.total_ms = ms_since(p.started);
        timing.blocking_ms = p.start_ms + ms_since(t0);
        timing.background = true;
        timing.records = p.records;
        self.record_snapshot(timing);
        self.log_records = p.tail_records;
        self.log_bytes = p.tail.len() as u64;
        self.retry_at_records = 0;
        self.tail_dirty = false;
        // the snapshot holds the ops up to `p.seq` and the log was rewritten (synced) with every
        // one handed over since: all acknowledged, also any a failed log write had dropped
        self.mark_all_durable();
        Ok(())
    }

    fn record_snapshot(&mut self, t: SnapshotTiming) {
        self.stats.snapshots += 1;
        self.stats.last_snapshot = t;
        self.stats.max_snapshot_ms = self.stats.max_snapshot_ms.max(t.total_ms);
        self.stats.max_blocking_ms = self.stats.max_blocking_ms.max(t.blocking_ms);
        // One line per compaction, always (not only under `{PREFIX}_PROFILE`): the timings say
        // whether a catalog this size can really be persisted without holding the UI up, which
        // issue #448's measurements could only infer from the log file's size changes.
        log::info!(
            "catalog: {}snapshot of {} record(s), {} B: serialize {:.1} ms, write+sync {:.1} ms, log reset {:.1} ms, total {:.1} ms, blocking {:.1} ms",
            if t.background { "background " } else { "" },
            t.records,
            t.bytes,
            t.serialize_ms,
            t.write_sync_ms,
            t.reset_ms,
            t.total_ms,
            t.blocking_ms
        );
        if profiling() {
            eprintln!(
                "catalog: {}snapshot of {} records, {} B: serialize {:.1} ms, write+sync {:.1} ms, log reset {:.1} ms, total {:.1} ms, blocking {:.1} ms",
                if t.background { "background " } else { "" },
                t.records,
                t.bytes,
                t.serialize_ms,
                t.write_sync_ms,
                t.reset_ms,
                t.total_ms,
                t.blocking_ms
            );
        }
    }

    /// Where persistence time went so far.
    pub fn stats(&self) -> PersistStats {
        PersistStats { snapshot_running: self.pending.is_some(), ..self.stats }
    }

    /// Take in what the store's log thread made durable since ([`Store::log_progress`]). When a
    /// log write failed: a background snapshot in flight is finished (it rewrites the log with
    /// every op since it started, so nothing is lost); otherwise the log is cut back to its last
    /// acknowledged record, the ops after it count as lost ([`Journal::lost`]) and the error is
    /// returned. Cheap when nothing failed.
    pub fn check_log(&mut self) -> Result<()> {
        let Some(p) = self.store.log_progress(LOG) else {
            if self.lost == 0 {
                self.mark_all_durable();
            }
            return Ok(());
        };
        while let Some(&(len, seq, records)) = self.unacked.front() {
            if len > p.durable_len {
                break;
            }
            self.durable_seq = seq;
            self.durable_at = (len, records);
            self.unacked.pop_front();
        }
        let Some(failed) = p.failed else { return Ok(()) };
        let why = failed.why;
        if self.pending.is_some() && self.wait().is_ok() {
            log::warn!("catalog: a log write failed ({why}); the snapshot just written holds every change");
            return Ok(());
        }
        let lost = self.seq.saturating_sub(self.durable_seq);
        let (len, records) = self.durable_at;
        self.lost = self.lost.saturating_add(lost);
        self.seq = self.durable_seq;
        self.log_bytes = len;
        self.log_records = records;
        self.unacked.clear();
        if let Err(t) = self.store.truncate(LOG, len) {
            log::error!("catalog: can't cut the log back after a failed write: {t}");
            self.tail_dirty = true;
        }
        if self.lost == 0 {
            // nothing was lost (a sync of records already acknowledged, or of no record at all)
            log::warn!("catalog: a log write failed ({why}); no change was lost");
            return Ok(());
        }
        log::error!("catalog: {lost} change(s) were not written to the log: {why}");
        let said = format!("{} change(s) could not be written to the catalog log: {why}", self.lost);
        Err(if crate::is_drive_full(failed.kind) { CatalogError::StorageFull(said) } else { CatalogError::Io(said) })
    }

    /// Everything appended is durable (written synchronously, read back, or rewritten).
    fn mark_all_durable(&mut self) {
        self.durable_seq = self.seq;
        self.durable_at = (self.log_bytes, self.log_records);
        self.unacked.clear();
    }

    /// Wait until every appended op is durable (natively the store writes the log on a thread of
    /// its own): before a command is reported done to someone outside, before the files are read
    /// or copied from outside, and at shutdown. An error means a write failed and ops were lost
    /// from the log ([`Journal::lost`]): a snapshot saves them.
    pub fn flush(&mut self) -> Result<()> {
        let flushed = self.store.flush(LOG).map_err(io);
        self.check_log()?;
        flushed?;
        if self.lost > 0 {
            return Err(CatalogError::Io(format!("{} change(s) are not in the catalog log yet", self.lost)));
        }
        Ok(())
    }

    /// `seq` of the last op that is durable (acknowledged by the store).
    pub fn durable_seq(&self) -> u64 {
        self.durable_seq
    }

    /// Ops a failed log write lost (saved by the next snapshot, which counts them).
    pub fn lost(&self) -> u64 {
        self.lost
    }

    /// `n` ops are applied to the catalog that neither the log nor a checkpoint has (an import's chunk whose checkpoint did not
    /// land): they count as lost, so the next snapshot, which writes the whole catalog, counts and saves them
    /// ([`Journal::wants_snapshot`] is true until then, but for while a snapshot is already being written), and an append
    /// is refused until it has ([`Journal::append`]).
    pub fn note_unsaved(&mut self, n: u64) {
        self.lost = self.lost.saturating_add(n);
    }

    /// The log is long enough to be worth compacting.
    pub fn wants_snapshot(&self) -> bool {
        self.pending.is_none()
            && (self.lost > 0 || self.log_records >= self.retry_at_records)
            && (self.lost > 0 || self.log_records >= self.policy.max_records || self.log_bytes >= self.policy.max_bytes)
    }

    pub fn seq(&self) -> u64 {
        self.seq
    }
    pub fn snapshot_seq(&self) -> u64 {
        self.snapshot_seq
    }
    pub fn log_records(&self) -> u64 {
        self.log_records
    }
    pub fn log_bytes(&self) -> u64 {
        self.log_bytes
    }
    pub fn describe(&self) -> String {
        self.store.describe()
    }

    /// The library uses the v4 store.
    pub fn has_db(&self) -> bool {
        self.v4
    }

    /// Reopen the v4 store after a background checkpoint lost it (its thread died): the next
    /// checkpoint then works from what the file holds.
    fn restore_db(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(dir) = self.store.dir().map(std::path::Path::to_path_buf) {
            match crate::db::CatalogDb::open(&dir.join(crate::db::DB_FILE)).and_then(|mut db| db.load().map(|_| db)) {
                Ok(db) => self.db = Some(db),
                Err(e) => log::error!("catalog: can't reopen the store: {e}"),
            }
        }
    }

    /// The v4 store, for lazy reads ([`crate::db::CatalogDb::read_photo`], paging, indexes).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn db(&self) -> Option<&crate::db::CatalogDb> {
        self.db.as_ref()
    }

    /// Hand the store back (for a migration that continues in another format); the journal is
    /// left on an empty in-memory store.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn take_store(&mut self) -> Box<dyn Store> {
        std::mem::replace(&mut self.store, Box::new(crate::store::MemStore::new()))
    }
}

impl Drop for Journal {
    /// Wait for a background snapshot (never leave a writer behind that could replace a newer
    /// snapshot of a journal reopened on the same files). The log is left whole: the snapshot's
    /// records in it are skipped as stale on the next load.
    fn drop(&mut self) {
        if let Some(p) = self.pending.take()
            && let Ok((_, Err(e))) = p.worker.join()
        {
            log::error!("catalog: background snapshot failed: {e}");
        }
    }
}

#[cfg(test)]
mod tests_resync {
    use super::*;

    /// A torn first line may end at any byte and a failed append's retried records may follow its
    /// own start `{"seq":` more than once: `resync` finds the CRC-valid record after a fragment of
    /// many record starts. UTF-8 is validated once for a valid line, and for a line that isn't
    /// wholly valid only up to the budget instead of the suffix length per candidate (CWE-407).
    #[test]
    fn resync_finds_the_retried_record_after_a_fragment_of_many_starts() {
        let op = Op::Batch { ops: vec![] };
        let record = encode_record(5, &op);
        let mut line = Vec::from(b"\xf2" as &[u8]); // an invalid byte, so the whole line is not UTF-8
        for i in 0..1024 {
            line.extend_from_slice(format!("{{\"seq\":{},\"crc\":{{", i).as_bytes());
        }
        let fragment = line.len();
        line.extend_from_slice(record.as_bytes());
        assert_eq!(resync(&line, 4, decode_line).map(|(at, (seq, _))| (at, seq)), Some((fragment, 5)));
        // a retry is still recognised past `last`: the fragment logs nothing valid, but the CRC
        // matches, so the double `Some` is only reached with `last >= 4`
        assert_eq!(resync(&line, 100, decode_line).map(|(at, (seq, _))| (at, seq)), Some((fragment, 5)));
    }

    /// The retried record is taken only where it continues the log: its number is at most the last one read plus one.
    /// Record 5: after 4 it is the next record, after 5 or 9 a retry of one already read; after 3 it skips record 4
    /// (not a continuation), after 0 it skips four.
    #[test]
    fn resync_takes_the_retried_record_up_to_the_next_number_and_no_further() {
        let record = encode_record(5, &Op::Batch { ops: vec![] });
        let mut line = b"{\"seq\":4,\"crc\":99,\"op\":{\"op\":\"bat".to_vec();
        let fragment = line.len();
        line.extend_from_slice(record.as_bytes());
        for (last, takes) in [(0, false), (3, false), (4, true), (5, true), (9, true)] {
            assert_eq!(resync(&line, last, decode_line).map(|(at, (seq, _))| (at, seq)), takes.then_some((fragment, 5)), "last = {last}");
        }
        assert!(resync(&line, u64::MAX, decode_line).is_some(), "the largest number never wraps past the record");
    }
}

#[cfg(test)]
mod tests_log {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use super::*;
    use crate::store::MemStore;
    use crate::{Photo, PhotoId, Source};

    /// A store over memory whose appends and snapshot writes can be made to fail.
    #[derive(Clone)]
    struct Flaky {
        files: MemStore,
        /// Appends handed to the store so far.
        appends: Arc<AtomicUsize>,
        /// From this append (counting from 0) on, appends fail (`usize::MAX`: never).
        fail_from: Arc<AtomicUsize>,
        fail_snapshot: Arc<AtomicBool>,
    }

    impl Flaky {
        fn new() -> Flaky {
            Flaky {
                files: MemStore::new(),
                appends: Arc::default(),
                fail_from: Arc::new(AtomicUsize::new(usize::MAX)),
                fail_snapshot: Arc::default(),
            }
        }
        fn log(&self) -> Vec<u8> {
            self.files.get(LOG).unwrap_or_default()
        }
    }

    impl Store for Flaky {
        fn read(&mut self, name: &str) -> std::io::Result<Option<Vec<u8>>> {
            self.files.read(name)
        }
        fn write_atomic(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
            if name == SNAPSHOT && self.fail_snapshot.load(Ordering::SeqCst) {
                return Err(std::io::Error::other("snapshot write failed"));
            }
            self.files.write_atomic(name, data)
        }
        fn append(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
            let n = self.appends.fetch_add(1, Ordering::SeqCst);
            if n >= self.fail_from.load(Ordering::SeqCst) {
                return Err(std::io::Error::other("disk full"));
            }
            self.files.append(name, data)
        }
        fn truncate(&mut self, name: &str, len: u64) -> std::io::Result<()> {
            self.files.truncate(name, len)
        }
        fn describe(&self) -> String {
            "flaky".into()
        }
    }

    fn add(c: &mut Catalog, j: &mut Journal) -> PhotoId {
        let id = c.alloc_photo_id();
        let p = Photo::new(id, Source::File { path: format!("/p/{}.jpg", id.0) }, "p.jpg", "JPEG", 4, 3, "2026-01-01");
        let op = Op::AddPhoto { photo: Box::new(p) };
        c.apply(op.clone()).unwrap();
        j.append(c, &[op]).unwrap();
        id
    }

    fn ratings(c: &mut Catalog, id: PhotoId, n: u8) -> Vec<Op> {
        let ops: Vec<Op> = (1..=n).map(|r| Op::SetRating { id, rating: r % 6 }).collect();
        for op in &ops {
            c.apply(op.clone()).unwrap();
        }
        ops
    }

    fn open(f: &Flaky) -> (Journal, Catalog, LoadReport) {
        Journal::open(Box::new(f.clone())).unwrap()
    }

    /// A batch larger than one hand-over to the log (32 MiB; small here) is counted whole: `log_bytes` is what the file
    /// holds, so a cut-back to it (after a failure, or a dirty tail) never cuts a record that was acknowledged.
    #[test]
    fn a_batch_handed_to_the_log_in_several_chunks_is_counted_whole() {
        let f = Flaky::new();
        let (mut j, mut c, _) = open(&f);
        j.append_chunk = 150;
        let id = add(&mut c, &mut j);
        let before = f.appends.load(Ordering::SeqCst);
        let ops = ratings(&mut c, id, 9);
        j.append(&c, &ops).unwrap();
        assert!(f.appends.load(Ordering::SeqCst) - before >= 3, "the batch was meant to go in several chunks");
        assert_eq!(j.log_bytes(), f.log().len() as u64, "the journal's count of the log is the log");
        assert_eq!((j.log_records(), j.seq()), (10, 10));
        drop(j);
        let (_, back, r) = open(&f);
        assert_eq!((r.replayed, r.torn_bytes, r.damaged), (10, 0, None));
        assert_eq!(back.photo(id).unwrap().rating, c.photo(id).unwrap().rating);
    }

    /// A hand-over that fails after an earlier chunk of the batch was written: none of the batch stays in the log (the
    /// file is cut back to the last whole record before it, nothing is counted), and the retry, with the same numbers,
    /// reads back cleanly.
    #[test]
    fn a_failure_after_the_first_chunk_leaves_none_of_the_batch() {
        let f = Flaky::new();
        let (mut j, mut c, _) = open(&f);
        j.append_chunk = 150;
        let id = add(&mut c, &mut j);
        let (len, seq, records) = (f.log().len(), j.seq(), j.log_records());
        let ops = ratings(&mut c, id, 9);
        // the next batch's first chunk goes through, its second fails
        f.fail_from.store(f.appends.load(Ordering::SeqCst) + 1, Ordering::SeqCst);
        assert!(matches!(j.append(&c, &ops), Err(CatalogError::Io(_))));
        assert_eq!(f.log().len(), len, "part of the failed batch was left in the log");
        assert_eq!((j.log_bytes(), j.seq(), j.log_records()), (len as u64, seq, records));
        // the same ops again (same numbers) once the disk has room
        f.fail_from.store(usize::MAX, Ordering::SeqCst);
        j.append(&c, &ops).unwrap();
        drop(j);
        let (_, back, r) = open(&f);
        assert_eq!((r.replayed, r.torn_bytes, r.torn_fragments, r.damaged), (10, 0, 0, None));
        assert_eq!(back.photo(id).unwrap().rating, c.photo(id).unwrap().rating);
    }

    /// `wants_snapshot` at, below and above each limit: the limits are inclusive (a log of exactly `max_records` records or
    /// `max_bytes` bytes is due), as the close-time rule is.
    #[test]
    fn a_log_is_due_for_compaction_at_its_limits_and_not_below() {
        let f = Flaky::new();
        let (mut j, mut c, _) = open(&f);
        j.policy = SnapshotPolicy { max_records: 10, max_bytes: u64::MAX };
        let id = add(&mut c, &mut j);
        for k in 1..=12u64 {
            assert_eq!(j.log_records(), k);
            assert_eq!(j.wants_snapshot(), k >= 10, "{k} records, limit 10");
            let ops = ratings(&mut c, id, 1);
            j.append(&c, &ops).unwrap();
        }
        // bytes
        let f = Flaky::new();
        let (mut j, mut c, _) = open(&f);
        add(&mut c, &mut j);
        let bytes = j.log_bytes();
        for (limit, due) in [(bytes + 1, false), (bytes, true), (bytes - 1, true)] {
            j.policy = SnapshotPolicy { max_records: u64::MAX, max_bytes: limit };
            assert_eq!(j.wants_snapshot(), due, "{bytes} bytes, limit {limit}");
        }
        let _ = id;
    }

    /// After a compaction that failed, the next attempt waits for another `max_records` records: at that many (not one
    /// fewer) it is due again.
    #[test]
    fn a_failed_compaction_is_retried_after_another_max_records_records() {
        let f = Flaky::new();
        let (mut j, mut c, _) = open(&f);
        j.policy = SnapshotPolicy { max_records: 10, max_bytes: u64::MAX };
        let id = add(&mut c, &mut j);
        for _ in 0..11 {
            let ops = ratings(&mut c, id, 1);
            j.append(&c, &ops).unwrap();
        }
        assert_eq!(j.log_records(), 12);
        assert!(j.wants_snapshot());
        f.fail_snapshot.store(true, Ordering::SeqCst);
        j.snapshot(&c).expect_err("the snapshot write fails");
        // retry at 12 + 10 = 22 records
        while j.log_records() < 22 {
            assert!(!j.wants_snapshot(), "{} records: too early to retry", j.log_records());
            let ops = ratings(&mut c, id, 1);
            j.append(&c, &ops).unwrap();
        }
        assert!(j.wants_snapshot(), "22 records: due again");
    }

    /// Two log records with the same number but different bodies (what a second writer on a share that could not lock
    /// leaves): the first is taken, the second is skipped as already in the snapshot and counted in `stale`, which is its
    /// only trace. Pinned as it is today.
    #[test]
    fn a_second_record_with_a_number_already_taken_is_skipped_and_counted() {
        let m = MemStore::new();
        drop(Journal::open(Box::new(m.clone())).unwrap());
        let photo = |id: u64, name: &str| Op::AddPhoto {
            photo: Box::new(Photo::new(PhotoId(id), Source::File { path: format!("/p/{name}") }, name, "JPEG", 4, 3, "2026-01-01")),
        };
        let first = photo(1, "first.jpg");
        let second_writer = photo(2, "second.jpg");
        let rating = Op::SetRating { id: PhotoId(1), rating: 3 };
        let log = [encode_record(1, &first), encode_record(1, &second_writer), encode_record(2, &rating)].join("\n") + "\n";
        m.set(LOG, log.into_bytes());
        let (_, loaded, r) = Journal::open(Box::new(m)).unwrap();
        assert_eq!((r.replayed, r.stale, r.failed, r.damaged.clone()), (2, 1, 0, None), "{r:?}");
        assert!(loaded.photo(PhotoId(2)).is_none(), "the second record's photo is not in the catalog");
        assert_eq!(loaded.photo(PhotoId(1)).map(|p| p.rating), Some(3));
    }

    /// A line that is a torn fragment followed by a record that skips a number is not a continuation: it reads as a bad
    /// line, and with nothing after it is dropped as a torn tail (a plain record that skips a number is kept as damage
    /// instead). Pinned as it is today.
    #[test]
    fn a_fragment_glued_to_a_record_past_the_next_number_is_a_torn_tail() {
        let m = MemStore::new();
        drop(Journal::open(Box::new(m.clone())).unwrap());
        let photo =
            Op::AddPhoto { photo: Box::new(Photo::new(PhotoId(1), Source::File { path: "/p/a.jpg".into() }, "a.jpg", "JPEG", 4, 3, "2026-01-01")) };
        let skipping = encode_record(3, &Op::SetRating { id: PhotoId(1), rating: 2 });
        let log = format!("{}\n{{\"seq\":2,\"crc\":1,\"op\":{{\"op\":\"set{skipping}\n", encode_record(1, &photo));
        m.set(LOG, log.clone().into_bytes());
        let (_, loaded, r) = Journal::open(Box::new(m)).unwrap();
        assert_eq!((r.replayed, r.torn_fragments, r.damaged.clone()), (1, 0, None), "{r:?}");
        assert!(r.torn_bytes > 0);
        assert_eq!(loaded.photo(PhotoId(1)).map(|p| p.rating), Some(0));
    }

    /// An op that can't be written as JSON is refused with its own message, never written as an empty body with a valid
    /// checksum (which reads back as "a newer version's record").
    #[test]
    fn an_op_that_cannot_be_serialised_is_an_error_not_an_empty_record() {
        struct Broken;
        impl serde::Serialize for Broken {
            fn serialize<S: serde::Serializer>(&self, _: S) -> std::result::Result<S::Ok, S::Error> {
                Err(serde::ser::Error::custom("no way to write this"))
            }
        }
        match op_json(&Broken) {
            Err(CatalogError::Invalid(m)) => assert!(m.contains("can't be saved") && m.contains("no way to write this"), "{m}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(op_json(&Op::Batch { ops: vec![] }).unwrap(), serde_json::to_string(&Op::Batch { ops: vec![] }).unwrap());
    }
}

#[cfg(test)]
mod tests_not_durable {
    use super::*;
    use crate::safe_file::fail_dir_syncs;
    use crate::store::FsStore;
    use crate::{Photo, Source};

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("lcc-journal-{tag}-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// A log reset whose folder can't be synced still counts: the snapshot holds every record and the old log a power
    /// cut could restore is skipped on load; counters then describe an empty log.
    #[test]
    fn a_log_reset_whose_folder_cannot_be_synced_still_resets_the_journal() {
        let dir = temp_dir("reset");
        let (mut journal, catalog, _) = Journal::open(Box::new(FsStore::open(&dir).unwrap())).unwrap();
        let mut catalog = catalog;
        let id = catalog.alloc_photo_id();
        let op = Op::AddPhoto { photo: Box::new(Photo::new(id, Source::File { path: "/p/a.jpg".into() }, "a.jpg", "JPEG", 4, 3, "2026-01-01")) };
        catalog.apply(op.clone()).unwrap();
        journal.append(&catalog, &[op]).unwrap();
        journal.flush().unwrap();
        assert!(!journal.log_is_empty());
        {
            let _fault = fail_dir_syncs();
            journal.snapshot(&catalog).expect("the snapshot and the reset took effect");
        }
        assert!(journal.log_is_empty(), "the log was emptied");
        assert_eq!(std::fs::read(dir.join(LOG)).unwrap(), b"");
        // the folder reloads to the same catalog
        drop(journal);
        let (_, reloaded, report) = Journal::open(Box::new(FsStore::open(&dir).unwrap())).unwrap();
        assert_eq!(reloaded.photos().count(), 1, "the photo the log held is in the snapshot");
        // nothing is replayed or skipped as stale: the log that was reset is empty (the old one did not come back)
        assert_eq!((report.replayed, report.stale, report.damaged.clone()), (0, 0, None), "{report:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A background compaction whose trimmed log was put in place but whose folder could not be synced: the log file now
    /// is the records appended meanwhile, so the journal counts exactly those (a later cut-back to `log_bytes` then lands
    /// on a record boundary of the file as it is), and still reports the error.
    #[test]
    fn a_background_compaction_whose_trimmed_log_cannot_be_synced_counts_the_trimmed_log() {
        let dir = temp_dir("trim");
        let (mut j, mut c, _) = Journal::open(Box::new(FsStore::open(&dir).unwrap())).unwrap();
        let add = |c: &mut Catalog, j: &mut Journal, i: u64| {
            let id = c.alloc_photo_id();
            let p = Photo::new(id, Source::File { path: format!("/p/{i}.jpg") }, "p.jpg", "JPEG", 4, 3, "2026-01-01");
            let op = Op::AddPhoto { photo: Box::new(p) };
            c.apply(op.clone()).unwrap();
            j.append(c, &[op]).unwrap();
        };
        for i in 0..5 {
            add(&mut c, &mut j, i);
        }
        j.snapshot_in_background(&c).unwrap();
        for i in 5..8 {
            add(&mut c, &mut j, i);
        }
        let waited = {
            let _fault = fail_dir_syncs();
            j.wait()
        };
        assert!(waited.is_err(), "the unsynced folder is reported");
        j.flush().unwrap();
        let on_disk = std::fs::read(dir.join(LOG)).unwrap();
        assert_eq!(on_disk.iter().filter(|b| **b == b'\n').count(), 3, "the log is the records appended while the snapshot ran");
        assert_eq!((j.log_records(), j.log_bytes()), (3, on_disk.len() as u64), "the counters describe the file as it is");
        // the journal goes on from there, and the library reopens whole
        add(&mut c, &mut j, 8);
        j.flush().unwrap();
        drop(j);
        let (_, back, r) = Journal::open(Box::new(FsStore::open(&dir).unwrap())).unwrap();
        assert_eq!((back.photos().count(), r.damaged.clone(), r.torn_bytes), (c.photos().count(), None, 0), "{r:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
