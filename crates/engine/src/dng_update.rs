//! Metadata ▸ Update DNG Preview & Metadata: for each selected DNG, render a JPEG preview of the
//! current edit and rewrite the file with that preview and the photo's current XMP embedded, the
//! raw data untouched ([`lcc_raw::dngupdate`] makes the new bytes; this module sets the work up,
//! merges the XMP and replaces the file).
//!
//! Split like [`crate::render_dng`], so the desktop app can run the heavy part off the UI thread:
//! [`prepare`] (on the session: checks the params and sets each photo's preview render up),
//! [`UpdateJob::run`] (no session: reads, renders, rewrites), [`finish`] (on the session: drops
//! what the session cached of the files). `photo.updateDngPreview` runs all three in a row.
//!
//! The file is replaced atomically (a temp file next to it, synced, read back, renamed over it), and
//! only when it is still what was read, byte for byte, right before the rename: a file that changed
//! meanwhile is left alone, and one moved or deleted meanwhile is not recreated. DNGs this will not
//! touch (Adobe-written ones, unknown structures) are reported with the reason, never patched.
//! Not a DNG: reported as skipped.

use std::path::Path;

use lcc_catalog::{Op, PhotoId, Source};
use lcc_geom::Orientation;
use serde_json::{Value, json};

use crate::export::{ExportOptions, PreparedExport};
use crate::{EngineError, Result, Session};

pub const COMMAND: &str = "photo.updateDngPreview";

/// Most photos one update takes.
pub const MAX_PHOTOS: usize = 500;
/// Default and range of the preview's long edge (pixels).
pub const DEFAULT_EDGE: u32 = 1024;
pub const EDGE_RANGE: (u32, u32) = (256, 4096);
/// Default JPEG quality of the preview.
pub const DEFAULT_QUALITY: u8 = 85;
/// The biggest file read: offsets in the rewritten file are 32-bit.
const MAX_FILE: u64 = (1 << 32) - (1 << 26);

fn bad(msg: impl Into<String>) -> EngineError {
    EngineError::BadParams { cmd: COMMAND.into(), msg: msg.into() }
}

struct Item {
    id: PhotoId,
    name: String,
    path: String,
    /// The preview's render, as an uncompressed 8-bit sRGB TIFF ([`preview_jpeg`] turns it and
    /// makes the JPEG); `None` for a photo that is not a DNG on disk (`skipped`).
    export: Option<PreparedExport>,
    jpeg: ExportOptions,
    /// The photo's XMP as the app writes it (merged with the packet in the file when it runs); `None` when skipped.
    xmp: Option<crate::sidecar::SavePacket>,
    /// The capture time and position the photo has in the catalog, for the camera's Exif ([`exif_edits`]).
    wants: Wants,
    skipped: Option<String>,
}

/// What the camera's Exif should say after an update: the photo's stated capture time and its position.
#[derive(Clone, Debug, Default)]
struct Wants {
    captured: Option<String>,
    gps: Option<(f64, f64)>,
}

/// The changes the camera's Exif in `file` needs to agree with `wants` (issue #1638 entry 9): a reader that takes Exif
/// before XMP (this app's, and most others) would otherwise bring back a cleared location or an old date. Only a full
/// date can be written there (Exif can't say a year alone); a position that differs by less than about a centimetre
/// is the same one.
fn exif_edits(file: &[u8], wants: &Wants) -> lcc_raw::dngupdate::ExifEdits {
    use lcc_raw::dngupdate::{ExifEdits, GpsEdit};
    let meta = lcc_meta::extract(file);
    let date_time_original = wants
        .captured
        .as_deref()
        .and_then(lcc_meta::DateTime::parse_iso)
        .filter(|d| d.is_full())
        .map(|d| d.to_exif())
        .filter(|want| meta.capture_time.as_ref().map(|c| c.to_exif()).as_ref() != Some(want));
    let near = |a: f64, b: f64| (a - b).abs() < 1e-7;
    let gps = match (wants.gps, meta.gps.as_ref()) {
        (None, Some(_)) => GpsEdit::Remove,
        (Some((lat, lon)), Some(g)) if near(lat, g.latitude) && near(lon, g.longitude) => GpsEdit::Keep,
        (Some((latitude, longitude)), _) => GpsEdit::Set { latitude, longitude },
        (None, None) => GpsEdit::Keep,
    };
    ExifEdits { date_time_original, gps }
}

/// The updates of one command, set up from the session ([`prepare`]).
pub struct UpdateJob {
    items: Vec<Item>,
}

/// What [`UpdateJob::run`] did with one photo.
#[derive(Clone, Debug)]
pub struct Updated {
    pub id: PhotoId,
    pub name: String,
    pub path: String,
    pub result: std::result::Result<Done, Refusal>,
}

/// A rewritten file.
#[derive(Clone, Debug)]
pub struct Done {
    pub bytes: u64,
    /// The preview's size as stored: before the file's orientation turns it.
    pub preview: (u32, u32),
    pub replaced: usize,
    /// The content hash of the file now on disk ([`lcc_preview::hash_bytes`], as import computes it).
    pub content_hash: String,
    /// What was changed in the camera's Exif: its capture date, its GPS directory.
    pub exif: lcc_raw::dngupdate::ExifWritten,
}

/// Why a file was left as it was: not a DNG (`skipped`), or refused / failed (`error`).
#[derive(Clone, Debug)]
pub enum Refusal {
    Skipped(String),
    Error(String),
}

impl Refusal {
    fn message(&self) -> &str {
        match self {
            Self::Skipped(m) | Self::Error(m) => m,
        }
    }
}

pub(crate) fn is_dng(path: &str) -> bool {
    Path::new(path).extension().is_some_and(|e| e.eq_ignore_ascii_case("dng"))
}

/// Check `p` (`ids?`, `longEdge?`, `quality?`) and set up each target photo's preview render.
pub fn prepare(s: &mut Session, p: &Value) -> Result<UpdateJob> {
    let mut ids = s.targets(p)?;
    ids.dedup();
    if ids.is_empty() {
        return Err(bad("no photo selected"));
    }
    if ids.len() > MAX_PHOTOS {
        return Err(bad(format!("{} photos selected: update at most {MAX_PHOTOS} at a time", ids.len())));
    }
    let edge = match p.get("longEdge") {
        None | Some(Value::Null) => DEFAULT_EDGE,
        Some(v) => v
            .as_u64()
            .and_then(|e| u32::try_from(e).ok())
            .filter(|e| (EDGE_RANGE.0..=EDGE_RANGE.1).contains(e))
            .ok_or_else(|| bad(format!("longEdge must be a whole number from {} to {}", EDGE_RANGE.0, EDGE_RANGE.1)))?,
    };
    let quality = match p.get("quality") {
        None | Some(Value::Null) => DEFAULT_QUALITY,
        Some(v) => {
            v.as_u64().filter(|q| (1..=100).contains(q)).map(|q| q as u8).ok_or_else(|| bad("quality must be a whole number from 1 to 100"))?
        }
    };
    // sRGB, no metadata of its own: the preview is pixels, the metadata is the XMP packet. It renders to an
    // uncompressed 8-bit TIFF so it can be turned to the file's stored orientation before its one JPEG encode.
    let jpeg = ExportOptions::from_json(&json!({"format": "jpeg", "quality": quality, "longEdge": edge, "colorSpace": "srgb", "metadata": "none"}));
    let opts = ExportOptions::from_json(
        &json!({"format": "tiff", "tiffCompression": "none", "bitDepth": 8, "longEdge": edge, "colorSpace": "srgb", "metadata": "none"}),
    );
    let mut items = Vec::with_capacity(ids.len());
    // each file is rewritten once, for the first photo that names it
    let mut seen: std::collections::HashMap<String, PhotoId> = std::collections::HashMap::new();
    for id in ids {
        let ph = s.catalog.photo(id).ok_or_else(|| bad(format!("no photo {}", id.0)))?;
        let name = ph.file_name.clone();
        let skip = |why: String| Item {
            id,
            name: name.clone(),
            path: String::new(),
            export: None,
            jpeg: jpeg.clone(),
            xmp: None,
            wants: Wants::default(),
            skipped: Some(why),
        };
        // a virtual copy's edits live only in the catalog: its file is the master's, which must not get the copy's
        // metadata and render (every other writer of files refuses copies too)
        if ph.copy_of.is_some() {
            items.push(skip("it is a virtual copy: its file is its master's (update the master instead)".into()));
            continue;
        }
        let path = match &ph.source {
            Source::File { path } if is_dng(path) => path.clone(),
            _ => {
                items.push(skip("it is not a DNG file".into()));
                continue;
            }
        };
        if let Some(first) = seen.get(&path) {
            items.push(skip(format!("it is the same file as photo {}, which is updated", first.0)));
            continue;
        }
        seen.insert(path.clone(), id);
        let xmp = Some(crate::sidecar::SavePacket::of(ph, &s.catalog));
        let wants = Wants { captured: ph.captured_stated().map(str::to_string), gps: ph.meta.gps };
        let export = crate::export::prepare_export(s, id, &opts, 1).map_err(bad)?;
        items.push(Item { id, name, path, export: Some(export), jpeg: jpeg.clone(), xmp, wants, skipped: None });
    }
    if items.iter().all(|i| i.skipped.is_some()) {
        if items.iter().all(|i| s.catalog.photo(i.id).is_some_and(|p| p.copy_of.is_some())) {
            return Err(bad("a virtual copy's file is its master's: update the master instead"));
        }
        return Err(bad("none of the selected photos is a DNG file"));
    }
    Ok(UpdateJob { items })
}

impl UpdateJob {
    pub fn len(&self) -> usize {
        self.items.len()
    }
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Rewrite each DNG. `progress(done)` is asked before each photo; `false` stops there
    /// (cancelled). Returns the outcomes and whether it was cancelled.
    pub fn run(self, progress: &mut dyn FnMut(usize) -> bool) -> (Vec<Updated>, bool) {
        let mut out = Vec::with_capacity(self.items.len());
        for (i, item) in self.items.into_iter().enumerate() {
            if !progress(i) {
                return (out, true);
            }
            let (id, name, path) = (item.id, item.name.clone(), item.path.clone());
            let result = match item.skipped {
                Some(why) => Err(Refusal::Skipped(why)),
                None => update_one(item).map_err(Refusal::Error),
            };
            out.push(Updated { id, name, path, result });
        }
        (out, false)
    }
}

/// Merge the app's packet into the one the file has, by the rules a sidecar save follows: another writer's data in
/// it stays; a packet that cannot be read is a refusal, never a silent replacement.
fn merged_xmp(existing: Option<Vec<u8>>, fresh: &crate::sidecar::SavePacket) -> std::result::Result<String, String> {
    match existing {
        None => Ok(fresh.packets.with_gps.clone()),
        Some(bytes) => {
            let text = String::from_utf8(bytes).map_err(|_| "its embedded XMP is not text this can read".to_string())?;
            fresh.merge_into(&text).map_err(|e| format!("its embedded XMP could not be read ({e})"))
        }
    }
}

// Tests: something done to the file on this thread while its preview renders (another program's edit).
#[cfg(test)]
thread_local! {
    pub(crate) static WHILE_RENDERING: std::cell::RefCell<Option<Box<dyn Fn(&Path)>>> = const { std::cell::RefCell::new(None) };
}

/// One photo: read, check, render, build, replace.
fn update_one(item: Item) -> std::result::Result<Done, String> {
    let path = Path::new(&item.path);
    let before = std::fs::metadata(path).map_err(|e| format!("{}: {e}", item.path))?;
    let file = crate::bounded_read::read_bounded(path, MAX_FILE).map_err(|e| format!("{}: {e}", item.path))?;
    // refuse before rendering anything
    lcc_raw::dngupdate::check(&file).map_err(|e| e.to_string())?;
    let existing = lcc_raw::dngupdate::embedded_xmp(&file).map_err(|e| e.to_string())?;
    let xmp = merged_xmp(existing, item.xmp.as_ref().ok_or("no packet was prepared")?)?;
    let export = item.export.ok_or("no preview was prepared")?;
    // a preview without one of the photo's spots is not written into the file, which may be the only copy
    let left_out = lcc_pipeline::spot_memory::skipped_here();
    let upright = export.run()?;
    if lcc_pipeline::spot_memory::skipped_here() != left_out {
        return Err("a healing or fill spot is too large for this computer's memory, so the preview would be missing it; nothing was written. Make the spot smaller, or split it".into());
    }
    #[cfg(test)]
    WHILE_RENDERING.with(|h| h.borrow().as_ref().map(|h| h(path)));
    let upright = lcc_codecs::decode(&upright.contents()?, lcc_codecs::DecodeOptions::default())
        .map_err(|e| format!("the preview could not be read back: {e}"))?
        .to_srgb8();
    let exif = exif_edits(&file, &item.wants);
    let (mut made, mut exif_written) =
        lcc_raw::dngupdate::update_with_exif(&file, &preview_jpeg(&upright, Orientation::Normal, &item.jpeg)?, xmp.as_bytes(), &exif)
            .map_err(|e| e.to_string())?;
    // A reader turns a DNG's preview by the file's orientation (IFD0's, or the XMP's `tiff:Orientation`), as it does
    // the raw: the preview is stored turned back by it, so it shows upright. The orientation is read from the
    // rewritten file, so the new XMP counts, exactly as the app's own preview reader reads it.
    let turn = file_orientation(&made.bytes);
    if turn != Orientation::Normal {
        (made, exif_written) = lcc_raw::dngupdate::update_with_exif(&file, &preview_jpeg(&upright, turn, &item.jpeg)?, xmp.as_bytes(), &exif)
            .map_err(|e| e.to_string())?;
    }
    // the merge readers look at a bounded packet: past it a merged DNG would silently stop being one
    let merge = lcc_raw::linear_source::linear_source(&file);
    if merge.is_some() && lcc_raw::linear_source::linear_source(&made.bytes) != merge {
        return Err(format!(
            "it is a merge, and with this much metadata its merge record could no longer be read (the limit for the embedded XMP is {} MiB): shorten the caption or keywords, or remove some masks",
            lcc_raw::merge_provenance::MAX_PACKET_BYTES >> 20
        ));
    }
    // The original is replaced only by a file that reads back as written (a raw may have no other copy), and only
    // while it is still the file that was read, checked right before the rename: its length and time first, then
    // every byte. A same-size edit within a volume's timestamp granularity, or by a tool that keeps the time
    // (`exiftool -P`), is left alone too, and a file moved or deleted meanwhile is never recreated.
    let mut unchanged = |p: &Path| -> std::io::Result<bool> {
        let now = std::fs::metadata(p)?;
        if now.len() != before.len() || now.modified().ok() != before.modified().ok() {
            return Ok(false);
        }
        lcc_catalog::safe_file::same_content_as(p, &file)
    };
    lcc_catalog::safe_file::replace_verified_if(path, &made.bytes, &mut unchanged).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => "the file was moved or deleted while its preview was being made; nothing was written".to_string(),
        _ => format!("{}: {e}", item.path),
    })?;
    Ok(Done {
        bytes: made.bytes.len() as u64,
        preview: made.preview_size,
        replaced: made.replaced_previews,
        content_hash: lcc_preview::hash_bytes(&made.bytes).to_string(),
        exif: exif_written,
    })
}

/// The orientation a reader applies to `dng`'s previews: the one the app's own embedded-preview reader uses
/// ([`crate::files::embedded_preview_srgb`] for a preview JPEG with no orientation of its own).
fn file_orientation(dng: &[u8]) -> Orientation {
    crate::files::preview_orientation(dng, 1)
}

/// The preview JPEG: the upright render turned back by `turn` (the file's orientation), so that a reader that
/// applies `turn` shows it upright.
fn preview_jpeg(upright: &lcc_raster::Rgba8, turn: Orientation, jpeg: &ExportOptions) -> std::result::Result<Vec<u8>, String> {
    if turn == Orientation::Normal {
        return crate::export::encode_image(upright, jpeg);
    }
    crate::export::encode_image(&upright.oriented(turn.inverse()), jpeg)
}

/// Forget what the session cached of the rewritten files (their embedded preview and size
/// changed) → `{updated: [{id, path, bytes, preview: [w, h], replacedPreviews}], skipped: [{id, reason}],
/// failed: [{id, error}], cancelled}`. A single photo that failed is an error.
pub fn finish(s: &mut Session, done: Vec<Updated>, cancelled: bool) -> Result<Value> {
    let single = done.len() == 1 && !cancelled;
    let (mut updated, mut skipped, mut failed) = (Vec::new(), Vec::new(), Vec::new());
    let mut facts = Vec::new();
    for u in done {
        match u.result {
            Ok(d) => {
                for id in describe_rewritten(s, u.id, &u.path, &d, &mut facts) {
                    s.media.forget(id);
                }
                updated.push(
                    json!({"id": u.id.0, "path": u.path, "bytes": d.bytes, "preview": [d.preview.0, d.preview.1], "replacedPreviews": d.replaced,
                        "exifDate": d.exif.date, "exifGps": d.exif.gps}),
                );
            }
            Err(r @ Refusal::Error(_)) if single => return Err(bad(format!("{}: {}", u.name, r.message()))),
            Err(Refusal::Skipped(why)) => skipped.push(json!({"id": u.id.0, "name": u.name, "reason": why})),
            Err(Refusal::Error(e)) => failed.push(json!({"id": u.id.0, "name": u.name, "error": e})),
        }
    }
    // the file was rewritten, which no undo takes back: the catalog's record of it follows, as bookkeeping
    if !facts.is_empty() {
        s.apply_system(Op::Batch { ops: facts })?;
    }
    Ok(json!({"updated": updated, "skipped": skipped, "failed": failed, "cancelled": cancelled}))
}

/// The ops that make the catalog describe the file `d` rewrote at `path` (its size and content hash, as Reload records
/// them; Find Missing, duplicate detection and Same Content match on them), for photo `id` and every photo sharing that
/// file ([`crate::cmd::convert::shares_reload_source`]: its virtual copies), appended to `ops`; returns those photos.
/// A content hash's `:dup` mark (a duplicate imported on purpose) is kept. The SHA-1 is left as it is, as Reload
/// leaves it: one not yet known is filled from the new file by the background back-fill.
fn describe_rewritten(s: &Session, id: PhotoId, path: &str, d: &Done, ops: &mut Vec<Op>) -> Vec<PhotoId> {
    let Some(ph) = s.catalog.photo(id).filter(|p| matches!(&p.source, Source::File { path: at } if at == path)) else { return Vec::new() };
    let family: Vec<&lcc_catalog::Photo> = s.catalog.photos().filter(|p| crate::cmd::convert::shares_reload_source(p, ph)).map(|p| &**p).collect();
    for p in &family {
        let mark = p.content_hash.as_deref().map_or("", |h| h.get(crate::sync::base_hash(h).len()..).unwrap_or_default());
        ops.push(Op::SetContent {
            id: p.id,
            width: p.width,
            height: p.height,
            file_size: d.bytes,
            content_hash: Some(format!("{}{mark}", d.content_hash)),
            preview_only: p.preview_only.clone(),
            preview_checked: p.preview_checked.clone(),
        });
    }
    family.iter().map(|p| p.id).collect()
}

/// `photo.updateDngPreview` all in one go (a batch shows in the activity stack and can be cancelled
/// between photos); the desktop app runs [`UpdateJob::run`] on a worker instead.
pub fn run_command(s: &mut Session, p: &Value) -> Result<Value> {
    let job = prepare(s, p)?;
    let n = job.len();
    let task = Some(s.activity.start("dngUpdate", "Updating DNG previews", crate::activity::Cancel::Yes));
    let (done, cancelled) = job.run(&mut |i| {
        let Some(t) = &task else { return true };
        t.progress(i as u64, n as u64);
        !t.is_cancelled()
    });
    drop(task);
    finish(s, done, cancelled)
}
