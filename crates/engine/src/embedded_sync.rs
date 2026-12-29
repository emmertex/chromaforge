//! Metadata inside image files (issue #2258): what a JPEG original says about a photo in its own header, set
//! against the catalog per category (`photo.checkEmbeddedMetadata`) and copied into it
//! (`photo.readMetadataFromImageFiles`). Sidecars take no part: they have their own state ([`crate::sidecar`]).
//!
//! - **The file's side** is what an import would read from the file: Exif, IPTC filling what Exif leaves out and
//!   XMP over both ([`lcc_meta::extract`]), with the pick flag and a reject by the XMP packet's own rules
//!   ([`crate::sidecar::parse_sidecar`]). Only the header is read, up to the first scan, through a handle that
//!   follows no link. Nothing here writes a file.
//! - **Which side is newer** comes from the baseline the catalog keeps per photo
//!   ([`lcc_catalog::EmbeddedStamp`]), never from file dates: a check records what it saw (journaled, not an undo
//!   step), and sets a category's baseline only where both sides agree. Without a baseline a difference is
//!   `unknown`.
//! - **A read** copies the categories the file changed since the baseline into the catalog, values the file no longer
//!   states included. A category without a baseline is read only where the catalog has nothing, and one the catalog
//!   changed, or both sides did, is left, unless the call says `overwrite`. What the catalog can't take over (a label
//!   name its set does not know, coordinates that give no position on the globe, a region list that can't be read, the
//!   stars of a photo another app rejected while the reject itself is not in the catalog) is `held`: the catalog keeps
//!   its own value. Without `confirm` nothing but the check is done. The values and the new baseline are one undo step
//!   for the whole job, made when it ends, so Undo brings back both; a photo changed in between is not touched.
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
use std::sync::Arc;
use std::time::Duration;

use lcc_catalog::embedded_state::{CAPTION, COPYRIGHT, CREATOR, EMBEDDED_CATEGORIES, GPS, KEYWORDS, LABEL, PEOPLE, PICK, RATING, TITLE, people_of};
use lcc_catalog::{
    AlbumId, Catalog, CopyrightStatus, EmbeddedCategoryState, EmbeddedPrints, EmbeddedProblem, EmbeddedSnapshot, EmbeddedStamp, EmbeddedState,
    Filter, Flag, Op, Photo, PhotoId, Sort,
};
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
    /// Copy the file's metadata into the catalog.
    ToCatalog,
}

impl Mode {
    /// The kind and the label of the job's row in the activity stack.
    fn activity(self) -> (&'static str, &'static str) {
        match self {
            Mode::Check => ("embeddedCheck", "Checking metadata in image files"),
            Mode::ToCatalog => ("embeddedRead", "Reading metadata from image files"),
        }
    }

    /// The parameters a call in this mode takes.
    fn keys(self) -> &'static [&'static str] {
        match self {
            Mode::Check => &["ids", "id", "scope", "folder", "album", "background"],
            Mode::ToCatalog => &["ids", "id", "scope", "folder", "album", "background", "confirm", "overwrite"],
        }
    }
}

/// Category `c`'s bit in a mask (none for an index that is no category).
fn bit(c: usize) -> u16 {
    u32::try_from(c).ok().and_then(|shift| 1u16.checked_shl(shift)).unwrap_or(0)
}

/// Whether category `c` is in `mask`.
fn has(mask: u16, c: usize) -> bool {
    mask & bit(c) != 0
}

/// The names of the categories in `mask`, in catalog order.
fn names(mask: u16) -> Vec<&'static str> {
    EMBEDDED_CATEGORIES.iter().enumerate().filter(|(c, _)| has(mask, *c)).map(|(_, name)| *name).collect()
}

/// What an image file says about its photo.
pub(crate) struct FileSide {
    /// The values that are compared.
    pub snapshot: EmbeddedSnapshot,
    /// The same as the file spells them: Exif, IPTC and XMP together, as an import reads them.
    pub meta: lcc_meta::Metadata,
    /// The XMP packet alone, by the rules a sidecar is read by (nothing stated when the file has none).
    pub sidecar: crate::sidecar::SidecarData,
    /// The packet lists regions of which none can be read: that says nothing about who is in the photo.
    pub regions_unreadable: bool,
    /// The file states coordinates, in Exif or the packet, that give no position (off the globe, no valid hemisphere,
    /// one without the other): the readers leave them out, but the file does not say there is no position.
    pub position_unreadable: bool,
    /// The rating is a reject (-1) with no word of the stars (the app's own rejects keep them in `lc:rating`): the
    /// snapshot has none, as an import reads it, but the file does not say there are none.
    pub stars_unstated: bool,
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

/// Whether the flattened XMP property `key` is one of the two coordinates of the photo's own position.
fn is_coordinate(key: &str) -> bool {
    matches!(key.split('/').next(), Some("exif:GPSLatitude" | "exif:GPSLongitude"))
}

/// The file's side from `bytes` (a header or the whole file), as an import would read it.
pub(crate) fn file_side(bytes: &[u8], p: &Photo, cat: &Catalog) -> std::result::Result<FileSide, (EmbeddedProblem, String)> {
    let e = lcc_meta::embedded(bytes);
    if e.xmp_extended.is_some() || e.xmp.as_deref().is_some_and(|x| x.contains("HasExtendedXMP")) {
        return Err((EmbeddedProblem::ExtendedXmp, "its XMP continues in an extended packet, which is not supported".to_string()));
    }
    // effective values: Exif, IPTC filling what it leaves out, XMP over both
    let m = lcc_meta::extract(bytes);
    let rejected = m.rating.is_some_and(|r| r < 0);
    let (sc, regions_unreadable, stars_unstated, packet_places) = match e.xmp.as_deref() {
        Some(x) => {
            // (what `parse_sidecar` does, with the packet at hand for the regions)
            let packet = lcc_meta::parse_xmp(x).map_err(|why| (EmbeddedProblem::Unreadable, format!("its XMP packet can't be read: {why}")))?;
            let sc = crate::sidecar::sidecar_from_xmp(&packet, crate::crs::Target::for_photo(p));
            let unreadable = sc.regions.is_none() && packet.values.contains_key("mwg-rs:Regions");
            // (`lc:rating` counts beside the packet's own rating only, by `sidecar_from_xmp`'s rule)
            let stars = packet.properties.get("lc:rating").and_then(|v| v.first()).is_some_and(|r| r.trim().parse::<u8>().is_ok());
            let unstated = rejected && !(stars && sc.rating.is_some());
            (sc, unreadable, unstated, packet.states(is_coordinate))
        }
        None => (crate::sidecar::SidecarData::default(), false, rejected, false),
    };
    let position_unreadable = m.gps.is_none() && (packet_places || e.exif.as_deref().is_some_and(lcc_meta::exif_has_gps_coordinates));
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
    Ok(FileSide { snapshot, meta: m, sidecar: sc, regions_unreadable, position_unreadable, stars_unstated })
}

/// The ops that give photo `p` the file's values of the categories in `read`, the photo as they leave it, and the
/// categories the catalog can't take over, whose values stay as they are. Only what differs gets an op. `enabled` are
/// the categories that are compared at all, `path` is the photo's file.
pub(crate) fn catalog_ops(p: &Photo, file: &FileSide, read: u16, enabled: u16, cat: &Catalog, path: &str) -> (Vec<Op>, Photo, u16) {
    let mut q = p.clone();
    let mut held = 0u16;
    // (a text of blanks alone is compared as none, and stored as none)
    let text = |v: &Option<String>| v.as_deref().filter(|t| !t.trim().is_empty()).unwrap_or_default().to_string();
    if has(read, PICK) {
        q.flag = file.snapshot.pick;
    }
    if has(read, RATING) {
        // a reject another app wrote over the stars takes them only where the catalog shows the reject instead
        if file.stars_unstated && !(has(enabled, PICK) && q.flag == Flag::Reject) {
            held |= bit(RATING);
        } else {
            q.rating = file.snapshot.rating;
        }
    }
    if has(read, LABEL) {
        // (the text as written: the snapshot reads a name the label set does not know as no label)
        match file.meta.label.as_deref().map(str::trim).filter(|name| !name.is_empty()) {
            None => q.label = None,
            Some(name) => match cat.label_from_name(name) {
                Some(label) => q.label = Some(label),
                None => held |= bit(LABEL),
            },
        }
    }
    if has(read, TITLE) {
        q.meta.title = text(&file.meta.title);
    }
    if has(read, CAPTION) {
        q.meta.caption = text(&file.meta.caption);
    }
    if has(read, KEYWORDS) {
        q.meta.keywords = lcc_catalog::keywords::from_file(&file.meta.keywords, &file.meta.hierarchical_keywords);
    }
    if has(read, PEOPLE) {
        if file.regions_unreadable {
            held |= bit(PEOPLE);
        } else if file.sidecar.regions.is_some() {
            // put on the upright photo, with the app's own detections and ignored faces kept, as a sidecar's are
            let regions = crate::sidecar::SidecarData {
                regions: file.sidecar.regions.clone(),
                regions_drawn_on: file.sidecar.regions_drawn_on,
                orientation: file.sidecar.orientation,
                regions_turn: file.sidecar.regions_turn,
                ..Default::default()
            }
            .with_file_orientation(path);
            // (regions alone: no develop settings change, so the time of the edit is not used)
            crate::sidecar::merge_into(&mut q, &regions, "");
        } else {
            // the file names nobody: boxes without a name, and faces ignored here, are the catalog's own
            q.meta.regions.retain(|r| r.kind == lcc_meta::RegionKind::IgnoredFace || r.name.as_deref().is_none_or(|name| name.trim().is_empty()));
        }
    }
    if has(read, CREATOR) {
        q.meta.creator = text(&file.meta.artist);
    }
    if has(read, COPYRIGHT) {
        q.meta.copyright = text(&file.meta.copyright);
        q.meta.copyright_status = CopyrightStatus::from_marked(file.meta.copyright_marked);
    }
    if has(read, GPS) {
        // (the catalog refuses a whole batch for one number that is not finite)
        match file.meta.gps.map(|g| (g.latitude, g.longitude)) {
            None if !file.position_unreadable => q.meta.gps = None,
            Some((lat, lon)) if lcc_meta::Gps::within_globe(lat, lon) => q.meta.gps = Some((lat, lon)),
            _ => held |= bit(GPS),
        }
    }
    let id = p.id;
    let mut ops = Vec::new();
    if q.rating != p.rating {
        ops.push(Op::SetRating { id, rating: q.rating });
    }
    if q.flag != p.flag {
        ops.push(Op::SetFlag { id, flag: q.flag });
    }
    if q.label != p.label {
        ops.push(Op::SetLabel { id, label: q.label });
    }
    if q.meta != p.meta {
        ops.push(Op::SetMeta { id, meta: Box::new(q.meta.clone()) });
    }
    (ops, q, held)
}

/// Makes what the two sides say now the baseline of the categories in `read`: they were just copied from one to the
/// other. Where the two spell a value alike that is what [`EmbeddedStamp::observed`] did already; it differs where the
/// catalog keeps something the file does not state (a face ignored here, its own name for a label's colour).
fn settle(stamp: &mut EmbeddedStamp, read: u16, catalog: &EmbeddedPrints, file: &EmbeddedPrints) {
    for (c, (catalog, file)) in catalog.iter().zip(file).enumerate().filter(|(c, _)| has(read, *c)) {
        if let (Some(base), Some(seen)) = (stamp.catalog.get_mut(c), stamp.file.get_mut(c)) {
            (*base, *seen) = (*catalog, *file);
        }
    }
    if stamp.file.as_slice() == file.as_slice() {
        // (stored empty when it says the same as `file`)
        stamp.seen = Vec::new();
    }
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

/// A photo's file as it was just read, set against the catalog.
struct Look {
    catalog: EmbeddedSnapshot,
    /// The prints of `catalog`.
    prints: EmbeddedPrints,
    file: FileSide,
    /// The stamp recorded for it.
    stamp: EmbeddedStamp,
    state: EmbeddedState,
    /// The enabled categories whose values differ, but for one that was settled so ([`settle`]) and has not moved since.
    differing: u16,
}

/// A photo whose file was read into the catalog: its record as it was then, and the ops that carry the values and the
/// new baseline. They are dropped at [`EmbeddedJob::finish`] when the photo is no longer that record.
struct Reading {
    id: PhotoId,
    photo: Arc<Photo>,
    ops: Vec<Op>,
}

/// The undo step of a read.
const READ_LABEL: &str = "Read Metadata from Image Files";

/// A run over the image files of some photos: planned without touching the disk, advanced one photo per
/// [`EmbeddedJob::step`], ended by [`EmbeddedJob::finish`]. Dropping it ends its row in the activity stack.
pub struct EmbeddedJob {
    command: &'static str,
    mode: Mode,
    /// Do it; without it, only say what would be done.
    confirm: bool,
    /// Also replace what the catalog changed, what both sides changed, and what differs with no baseline.
    overwrite: bool,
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
    /// What a read gathered, committed when the job ends.
    reads: Vec<Reading>,
    /// Photos that differ from their file.
    differing: usize,
    /// Photos that get something from their file.
    to_read: usize,
    /// Photos that keep something their file says otherwise.
    left: usize,
    /// Photos of whose file the catalog can't take something over.
    held: usize,
    /// Photos whose file could not be read, or that were changed while the job ran.
    failed: usize,
}

impl EmbeddedJob {
    /// Resolve the targets and open the activity row. No file is touched.
    pub fn plan(s: &mut Session, command: &'static str, mode: Mode, p: &Value) -> Result<EmbeddedJob> {
        only_keys(p, command, mode.keys())?;
        let confirm = bool_opt(p, "confirm", command)?.unwrap_or(false);
        let overwrite = bool_opt(p, "overwrite", command)?.unwrap_or(false);
        if cfg!(target_arch = "wasm32") {
            return Err(bad(command, "image files are read and written by the desktop app only"));
        }
        // a sidecar write still queued belongs to the catalog as it was before this
        s.settle_sidecar_writes()?;
        let named = targets(s, command, p)?;
        let mut job = EmbeddedJob {
            command,
            mode,
            confirm,
            overwrite,
            mask: s.embedded.mask(),
            items: Vec::new(),
            ids: Vec::new(),
            next: 0,
            task: None,
            cancelled: false,
            rows: Vec::new(),
            truncated: false,
            counts: [0; 8],
            reads: Vec::new(),
            differing: 0,
            to_read: 0,
            left: 0,
            held: 0,
            failed: 0,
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

    /// Reads the file of photo `id`, records how it stands, and does what the job is for.
    fn one(&mut self, s: &mut Session, id: PhotoId, path: &str) {
        // a photo deleted, moved, relinked or turned into something else between two pumps is not read under another file's name
        let planned = s.catalog.photo(id).filter(|p| p.embedded_unsupported().is_none() && crate::sidecar::file_path(p) == Some(path)).cloned();
        let Some(p) = planned else {
            self.failed = self.failed.saturating_add(1);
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
                self.failed = self.failed.saturating_add(1);
                self.row(json!({"id": id.0, "state": state.key(), "why": why}));
                return;
            }
        };
        let stamp = EmbeddedStamp::observed(p.embedded.as_ref(), &catalog, &file.snapshot);
        let state = stamp.state(&prints, self.mask);
        record(s, &p, stamp.clone());
        count(&mut self.counts, state);
        let differing = prints
            .iter()
            .enumerate()
            .filter(|(c, now)| has(self.mask, *c) && !catalog.same(&file.snapshot, *c) && stamp.category(*c, **now) != EmbeddedCategoryState::Same)
            .fold(0u16, |mask, (c, _)| mask | bit(c));
        if differing != 0 {
            self.differing = self.differing.saturating_add(1);
        }
        match self.mode {
            Mode::Check => self.row(json!({"id": id.0, "state": state.key(), "changed": names(differing)})),
            Mode::ToCatalog => self.read_into_catalog(s, &p, path, &Look { catalog, prints, file, stamp, state, differing }),
        }
    }

    /// Decides which of the differing categories the catalog takes from the file of photo `p`, says so, and with
    /// `confirm` keeps the ops for [`EmbeddedJob::finish`].
    fn read_into_catalog(&mut self, s: &mut Session, p: &Photo, path: &str, look: &Look) {
        let mut wanted = 0u16;
        for (c, now) in look.prints.iter().enumerate().filter(|(c, _)| has(look.differing, *c)) {
            let take = self.overwrite
                || match look.stamp.category(c, *now) {
                    EmbeddedCategoryState::FileNewer => true,
                    // nothing is lost by filling in what the catalog leaves empty
                    EmbeddedCategoryState::Unknown => look.catalog.is_empty(c),
                    EmbeddedCategoryState::Same | EmbeddedCategoryState::CatalogNewer | EmbeddedCategoryState::Conflict => false,
                };
            if take {
                wanted |= bit(c);
            }
        }
        let left = look.differing & !wanted;
        let (mut ops, q, held) = catalog_ops(p, &look.file, wanted, self.mask, &s.catalog, path);
        let read = wanted & !held;
        // (taking a value over can change nothing: the catalog may already hold it as well as it can)
        let changes = !ops.is_empty();
        if changes {
            self.to_read = self.to_read.saturating_add(1);
        }
        if (left | held) != 0 {
            self.left = self.left.saturating_add(1);
        }
        if held != 0 {
            self.held = self.held.saturating_add(1);
        }
        let changed = if changes { names(read) } else { Vec::new() };
        let mut row = json!({
            "id": p.id.0,
            "state": look.state.key(),
            "action": if changes { "read" } else { "none" },
            "changed": changed,
            "left": names(left),
        });
        if held != 0 {
            row["held"] = json!(names(held));
        }
        self.row(row);
        if !self.confirm || read == 0 {
            return;
        }
        // the record with the stamp of this look, which Undo brings back
        let Some(photo) = s.catalog.photo(p.id).cloned() else { return };
        let now = s.catalog.embedded_snapshot(&q);
        let mut after = EmbeddedStamp::observed(Some(&look.stamp), &now, &look.file.snapshot);
        settle(&mut after, read, &now.prints(), &look.file.snapshot.prints());
        if changes {
            ops.push(Op::SetEmbeddedStamp { id: p.id, stamp: Some(after) });
            self.reads.push(Reading { id: p.id, photo, ops });
        } else {
            // no value to undo: bookkeeping, as a check's
            record(s, &photo, after);
        }
    }

    /// Keeps `row` for the result, up to [`MAX_ROWS`] of them.
    fn row(&mut self, row: Value) {
        if self.rows.len() < MAX_ROWS {
            self.rows.push(row);
        } else {
            self.truncated = true;
        }
    }

    /// Commits what a read gathered as one undo step, except for a photo that was changed in any way since its file was
    /// read. Returns how many photos got the file's values.
    fn commit_reads(&mut self, s: &mut Session) -> Result<usize> {
        let mut ops = Vec::new();
        let mut read = 0usize;
        for r in std::mem::take(&mut self.reads) {
            if s.catalog.photo(r.id).is_some_and(|now| Arc::ptr_eq(now, &r.photo)) {
                ops.extend(r.ops);
                read = read.saturating_add(1);
                continue;
            }
            self.failed = self.failed.saturating_add(1);
            // (its row said it would be read; past the rows that are listed there is none)
            if let Some(row) = self.rows.iter_mut().find(|row| row.get("id").and_then(Value::as_u64) == Some(r.id.0)) {
                *row = json!({"id": r.id.0, "error": "the photo changed while its file was being read: read it again"});
            }
        }
        if !ops.is_empty() {
            // (a catalog edit like any other: automatic sidecar writes follow it)
            s.commit(READ_LABEL, Op::Batch { ops })?;
        }
        Ok(read)
    }

    /// Ends the job: `{command, preview, total, done, cancelled, ids, counts, photos, truncated}`. A read adds `plan`:
    /// `{read, left, differing}`, and with `confirm` commits what it gathered (that of a stopped job too) and adds
    /// `{read, held, failed}`. It must therefore run inside a command.
    pub fn finish(mut self, s: &mut Session) -> Result<Value> {
        let read = self.commit_reads(s)?;
        let (total, done) = (self.total(), self.done());
        let ids: Vec<u64> = self.ids.iter().map(|id| id.0).collect();
        let mut result = json!({
            "command": self.command,
            "preview": self.mode != Mode::Check && !self.confirm,
            "total": total,
            "done": done,
            "cancelled": self.cancelled,
            "ids": ids,
            "counts": counts_json(&self.counts),
            "photos": self.rows,
            "truncated": self.truncated,
        });
        if self.mode == Mode::ToCatalog {
            result["plan"] = json!({"read": self.to_read, "left": self.left, "differing": self.differing});
            if self.confirm {
                result["read"] = json!(read);
                result["held"] = json!(self.held);
                result["failed"] = json!(self.failed);
            }
        }
        Ok(result)
    }
}

/// Plan, then run to the end, or park the job for `photo.embeddedMetadataPump` with `background: true`.
pub fn run(s: &mut Session, command: &'static str, mode: Mode, p: &Value) -> Result<Value> {
    let background = bool_opt(p, "background", command)?.unwrap_or(false);
    // a waiting job whose row was stopped has nobody left to end it when no frontend pumps: end it here (a stopped read
    // commits what it had read)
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
    /// A check or a read of image-file metadata started with `background: true` has not ended yet.
    pub fn embedded_job_running(&self) -> bool {
        self.embedded_run.job.is_some()
    }

    /// A frontend calls the pump (`photo.embeddedMetadataPump`) while this is true (the caller repeats it).
    pub fn embedded_wants_pump(&self) -> bool {
        self.embedded_run.job.is_some()
    }
}
