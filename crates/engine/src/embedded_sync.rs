//! Metadata inside image files (issue #2258): what a JPEG original says about a photo in its own header, set
//! against the catalog per category (`photo.checkEmbeddedMetadata`), copied into it
//! (`photo.readMetadataFromImageFiles`), written from it (`photo.writeMetadataToImageFiles`), or whichever of the
//! two the baseline calls for (`photo.syncMetadataWithImageFiles`), or for all the photos whose change waits
//! (`library.writePendingMetadata`). Sidecars take no part: they have their own state ([`crate::sidecar`]).
//!
//! - **The file's side** is what an import would read from the file: Exif, IPTC filling what Exif leaves out and
//!   XMP over both ([`lcc_meta::extract`]), with the pick flag and a reject by the XMP packet's own rules
//!   ([`crate::sidecar::parse_sidecar`]). Only the header is read, up to the first scan, through a handle that
//!   follows no link.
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
//!   for the whole job, made when it ends, so Undo brings back both; a photo changed in between is not touched. Once
//!   the file has been written since, Undo brings back the values alone (`forget_older_stamps`).
//! - **A write** replaces the user's original, so any doubt leaves the file as it is, with the reason kept. Only
//!   the XMP packet changes, and in it only the properties of the categories written (`OWNED`): pixels, Exif, IPTC
//!   and everything another app keeps in the packet stay byte for byte, and no develop settings go in. It takes the
//!   categories the catalog changed since the baseline, and without a baseline one of which the file says nothing.
//!   What the file states and the app can't read (`FileSide::unread`) is never taken for nothing: the catalog's
//!   change of it is `held`, unless the call says `overwrite`. The new bytes are read back before they are used: a
//!   category that would not read as the catalog has it (Exif or IPTC still state a cleared value) is `held`, and
//!   one that would change along with it refuses the file. The file is replaced whole, through a verified temporary
//!   file, only while it still is byte for byte what was read (`write_original`). Links, hard links, read-only
//!   files, JPEGs with more than one picture, signed content or data after the image, and packets that would not
//!   fit are refused. The catalog's record of the file (its size and content hash) and the new baseline are
//!   bookkeeping, recorded file by file: no undo takes a written file back.
//! - **Newer wins** goes by the photo's state: written when only the catalog changed, read when only the file did,
//!   left when there is no baseline, and a conflict goes to the side the call names (neither, unless it says).
//! - **What waits to be written** is no list that is kept: a photo waits while its catalog values are not those of its
//!   baseline ([`lcc_catalog::EmbeddedStamp::pending`]), so every kind of edit counts, and taking one back ends it.
//!   While pending changes are to be written when quitting (`writeOnClose`), a JPEG that has no baseline gets the
//!   catalog's half of one from the pump, without its file being read (`stamp_some`): edits from then on wait. When
//!   the file is read, that half counts only if the file still says the same. A flush ([`Mode::Pending`]) writes what a
//!   plain write would, but nothing of a photo in conflict; what it can't write for a reason that stands does not wait
//!   any more until the catalog changes again.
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

use lcc_catalog::embedded_state::{
    CAPTION, COPYRIGHT, CREATOR, EMBEDDED_CATEGORIES, GPS, KEYWORDS, LABEL, PEOPLE, PICK, RATING, TITLE, embedded_fold, people_of,
};
use lcc_catalog::{
    AlbumId, Catalog, CopyrightStatus, EmbeddedCategoryState, EmbeddedPrints, EmbeddedProblem, EmbeddedSnapshot, EmbeddedStamp, EmbeddedState,
    Filter, Flag, Op, Photo, PhotoId, Sort,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::activity::{Cancel, TaskGuard};
use crate::cmd::{bad, bool_opt, names_photos, only_keys, str_opt};
use crate::{Result, Session};

/// Which metadata categories are compared with and written into image files, and whether pending changes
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

/// Session state of the feature that is not saved. Reset when a library opens.
#[derive(Default)]
pub struct Run {
    /// The running job.
    pub(crate) job: Option<EmbeddedJob>,
    /// The catalog's revision when every photo that can take part was last seen to have a baseline ([`stamp_some`]).
    stamped_at: Option<u64>,
    /// The photo the walk for the ones without goes on from (0: it begins with the first).
    cursor: u64,
    /// The revision that walk left the catalog at, unless something else changed the catalog since it began.
    steady: Option<u64>,
    /// What waits to be written, as last counted ([`Session::embedded_pending`]).
    waiting: Option<Waiting>,
}

/// The photos that wait to be written, for one revision of the catalog and one choice of categories.
struct Waiting {
    revision: u64,
    mask: u16,
    queued: usize,
    /// Those whose file was gone when it was last looked for, with that file.
    missing: Vec<(PhotoId, String)>,
}

/// What a job does with each photo's file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Read the file's metadata and record how it stands against the catalog; nothing else changes.
    Check,
    /// Copy the file's metadata into the catalog.
    ToCatalog,
    /// Write the catalog's metadata into the file.
    ToFile,
    /// Whichever of the two the baseline says is newer goes to the other.
    Newer,
    /// Write what waits to be written, of every photo of the catalog.
    Pending,
}

impl Mode {
    /// The kind and the label of the job's row in the activity stack.
    fn activity(self) -> (&'static str, &'static str) {
        match self {
            Mode::Check => ("embeddedCheck", "Checking metadata in image files"),
            Mode::ToCatalog => ("embeddedRead", "Reading metadata from image files"),
            Mode::ToFile | Mode::Pending => ("embeddedWrite", "Writing metadata into image files"),
            Mode::Newer => ("embeddedSync", "Synchronizing metadata with image files"),
        }
    }

    /// The parameters a call in this mode takes.
    fn keys(self) -> &'static [&'static str] {
        match self {
            Mode::Check => &["ids", "id", "scope", "folder", "album", "background"],
            Mode::ToCatalog | Mode::ToFile => &["ids", "id", "scope", "folder", "album", "background", "confirm", "overwrite"],
            Mode::Newer => &["ids", "id", "scope", "folder", "album", "background", "confirm", "conflicts"],
            Mode::Pending => &["background", "confirm"],
        }
    }

    /// Whether files may be written.
    fn writes(self) -> bool {
        matches!(self, Mode::ToFile | Mode::Newer | Mode::Pending)
    }
}

/// What [`Mode::Newer`] does with a photo both sides changed (`conflicts`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Conflicts {
    /// Leave it.
    Skip,
    /// The catalog's values go into the file.
    Catalog,
    /// The file's values go into the catalog.
    File,
}

impl Conflicts {
    fn parse(command: &str, word: Option<&str>) -> Result<Conflicts> {
        match word {
            None | Some("skip") => Ok(Conflicts::Skip),
            Some("catalog") => Ok(Conflicts::Catalog),
            Some("file") => Ok(Conflicts::File),
            Some(other) => Err(bad(command, format!("unknown `conflicts` value `{other}` (skip|catalog|file)"))),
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
    /// The packet lists regions of which some, or all, can't be read: replacing the list would lose them.
    pub regions_partial: bool,
}

impl FileSide {
    /// The categories of which the file states something the snapshot can't show: they compare as empty, but there is
    /// a value in the file that only an explicit overwrite may replace.
    fn unread(&self) -> u16 {
        let label = self.snapshot.label.is_empty() && self.meta.label.as_deref().is_some_and(|name| !name.trim().is_empty());
        [(label, LABEL), (self.regions_unreadable, PEOPLE), (self.position_unreadable, GPS), (self.stars_unstated, RATING)]
            .into_iter()
            .filter(|(unread, _)| *unread)
            .fold(0u16, |mask, (_, c)| mask | bit(c))
    }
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

/// A reader that keeps the error it failed with: [`jpeg_head`] only says that it got no header.
struct Noting<R> {
    inner: R,
    failed: Option<String>,
}

impl<R: Read> Read for Noting<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let got = self.inner.read(buf);
        if let Err(e) = &got
            && e.kind() != std::io::ErrorKind::Interrupted
        {
            self.failed = Some(e.to_string());
        }
        got
    }
}

/// The header of the original at `path`, opened without following links. An error says also whether it stands until
/// something changes (a link, a file that is no JPEG), or may be gone the next time (a file that is offline, a failed
/// read).
pub(crate) fn read_head(path: &str) -> std::result::Result<Vec<u8>, (EmbeddedProblem, String, bool)> {
    let missing = || (EmbeddedProblem::Missing, "the file is missing or offline".to_string(), false);
    match lcc_catalog::safe_file::open_regular(Path::new(path), std::fs::OpenOptions::new().read(true)) {
        Ok(Some(file)) => {
            // (the header is walked a few bytes at a time)
            let mut reader = Noting { inner: std::io::BufReader::new(file), failed: None };
            let head = jpeg_head(&mut reader, HEAD_SPAN, HEAD_STEPS);
            head.ok_or_else(|| match reader.failed {
                Some(why) => (EmbeddedProblem::Unreadable, why, false),
                None => (EmbeddedProblem::Unreadable, "its JPEG header can't be read".to_string(), true),
            })
        }
        Ok(None) => Err(missing()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(missing()),
        Err(e) if e.kind() == std::io::ErrorKind::InvalidInput => {
            Err((EmbeddedProblem::Linked, "it is a link or not a regular file, and links are not followed".to_string(), true))
        }
        Err(e) => Err((EmbeddedProblem::Unreadable, e.to_string(), false)),
    }
}

/// Whether `name` is the label text the photo's file held at its baseline, or where only the catalog's half of one is
/// there (`stamp_some`), the text the catalog had then: the file still saying so is what makes that baseline real.
fn is_baseline_label(p: &Photo, name: &str) -> bool {
    let Some(stamp) = &p.embedded else { return false };
    let recorded = |prints: &[u64]| prints.get(LABEL).copied().filter(|print| *print != 0);
    let now = EmbeddedSnapshot { label: name.to_string(), ..Default::default() }.canonical().prints();
    recorded(&stamp.file).or_else(|| recorded(&stamp.catalog)).is_some_and(|base| now.get(LABEL) == Some(&base))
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
    let (sc, regions_unreadable, regions_partial, stars_unstated, packet_places) = match e.xmp.as_deref() {
        Some(x) => {
            // (what `parse_sidecar` does, with the packet at hand for the regions)
            let packet = lcc_meta::parse_xmp(x).map_err(|why| (EmbeddedProblem::Unreadable, format!("its XMP packet can't be read: {why}")))?;
            let sc = crate::sidecar::sidecar_from_xmp(&packet, crate::crs::Target::for_photo(p));
            let unreadable = sc.regions.is_none() && packet.values.contains_key("mwg-rs:Regions");
            let listed = packet
                .values
                .get("mwg-rs:Regions")
                .and_then(|regions| regions.field("mwg-rs:RegionList"))
                .map_or(0, |list| list.items().iter().filter(|item| !matches!(item, lcc_meta::XmpValue::Text(t) if t.trim().is_empty())).count());
            let partial = unreadable || listed > packet.metadata.regions.len();
            // (`lc:rating` counts beside the packet's own rating only, by `sidecar_from_xmp`'s rule)
            let stars = packet.properties.get("lc:rating").and_then(|v| v.first()).is_some_and(|r| r.trim().parse::<u8>().is_ok());
            let unstated = rejected && !(stars && sc.rating.is_some());
            (sc, unreadable, partial, unstated, packet.states(is_coordinate))
        }
        None => (crate::sidecar::SidecarData::default(), false, false, rejected, false),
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
    Ok(FileSide { snapshot, meta: m, sidecar: sc, regions_unreadable, position_unreadable, stars_unstated, regions_partial })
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

/// The largest original that is rewritten: it is held in memory whole, before and after.
const MAX_JPEG: u64 = 512 << 20;

/// The properties each category owns in an original's packet, in [`EMBEDDED_CATEGORIES`] order, by exact name: never a
/// whole namespace, and never the develop settings (`lc:settings`). Writing a category removes them and states what
/// the catalog has.
const OWNED: [&[&str]; 10] = [
    &["xmp:Rating"],
    &["xmp:Label"],
    &["lc:flag", "lc:rating"],
    &["dc:title"],
    &["dc:description"],
    &["dc:subject", "lr:hierarchicalSubject"],
    &[crate::sidecar::REGIONS],
    &["dc:creator"],
    &["dc:rights", "xmpRights:Marked"],
    &["exif:GPSLatitude", "exif:GPSLongitude"],
];

/// Why a file was not written.
#[derive(Debug)]
struct Refusal {
    /// What is kept with the photo (nothing for a failure that says nothing about the file, as a full disk).
    problem: Option<EmbeddedProblem>,
    why: String,
    /// It stays so until the file or the catalog changes: trying again is of no use.
    standing: bool,
}

impl Refusal {
    /// The file can't be written as it is.
    fn standing(problem: EmbeddedProblem, why: impl Into<String>) -> Refusal {
        Refusal { problem: Some(problem), why: why.into(), standing: true }
    }

    /// It failed this time.
    fn passing(why: impl Into<String>) -> Refusal {
        Refusal { problem: None, why: why.into(), standing: false }
    }

    fn missing() -> Refusal {
        Refusal { problem: Some(EmbeddedProblem::Missing), why: "the file is missing or offline".to_string(), standing: false }
    }

    /// Why no new bytes could be made for the file.
    fn unmergeable(e: lcc_meta::JpegXmpWriteError) -> Refusal {
        use lcc_meta::JpegXmpWriteError as E;
        let problem = match e {
            E::MultiPicture => EmbeddedProblem::MultiPicture,
            E::TrailingData => EmbeddedProblem::TrailingData,
            E::SignedContent => EmbeddedProblem::SignedContent,
            E::AmbiguousXmp => EmbeddedProblem::ExtendedXmp,
            // (nothing is dropped to make it fit)
            E::PacketTooLarge => EmbeddedProblem::TooLarge,
            E::InvalidJpeg | E::InvalidXmp => EmbeddedProblem::Unreadable,
        };
        Refusal::standing(problem, e.to_string())
    }
}

/// Whether the file has more than one name on disk: replacing it under one would part it from the others.
#[cfg(unix)]
fn linked(m: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    m.nlink() > 1
}

/// Hard links can't be told here (the count needs a call the standard library does not make).
#[cfg(not(unix))]
fn linked(_: &std::fs::Metadata) -> bool {
    false
}

/// Refuses a file that must not be replaced, by its directory entry alone.
fn replaceable(path: &Path) -> std::result::Result<(), Refusal> {
    let m = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(Refusal::missing()),
        Err(e) => return Err(Refusal::passing(e.to_string())),
    };
    if m.file_type().is_symlink() || !m.is_file() {
        return Err(Refusal::standing(EmbeddedProblem::Linked, "it is a link or not a regular file"));
    }
    if linked(&m) {
        return Err(Refusal::standing(
            EmbeddedProblem::Linked,
            "the file has another name on disk (a hard link), which a rewrite would part it from",
        ));
    }
    if m.permissions().readonly() {
        return Err(Refusal::standing(EmbeddedProblem::ReadOnly, "the file is read-only"));
    }
    Ok(())
}

/// A packet that states photo `p`'s values of the categories in `wanted` (and the stars when `stars`), where it has
/// any, and nothing else: no program name, no develop settings.
fn fresh_packet(p: &Photo, cat: &Catalog, wanted: u16, stars: bool) -> String {
    let text = |c: usize, value: &str| (has(wanted, c) && !value.trim().is_empty()).then(|| value.to_string());
    let keywords = if has(wanted, KEYWORDS) { lcc_catalog::keywords::to_file(&p.meta.keywords) } else { Default::default() };
    let meta = lcc_meta::Metadata {
        // (no stars are stated as such: Exif may state some)
        rating: (has(wanted, RATING) || stars).then(|| crate::sidecar::file_rating(p.rating)),
        label: p.label.filter(|_| has(wanted, LABEL)).map(|label| cat.label_name(label)),
        title: text(TITLE, &p.meta.title),
        caption: text(CAPTION, &p.meta.caption),
        artist: text(CREATOR, &p.meta.creator),
        copyright: text(COPYRIGHT, &p.meta.copyright),
        copyright_marked: p.meta.copyright_status.marked().filter(|_| has(wanted, COPYRIGHT)),
        keywords: keywords.flat,
        hierarchical_keywords: keywords.hierarchical,
        gps: p.meta.gps.filter(|_| has(wanted, GPS)).map(|(latitude, longitude)| lcc_meta::Gps { latitude, longitude, altitude: None }),
        ..Default::default()
    };
    let flag = match p.flag {
        Flag::Pick => Some("pick"),
        Flag::Reject => Some("reject"),
        Flag::None => None,
    };
    let lc: Vec<(&str, &str)> = flag.filter(|_| has(wanted, PICK)).map(|flag| ("flag", flag)).into_iter().collect();
    let packet = lcc_meta::write_xmp_lc(&meta, &lc);
    if has(wanted, PEOPLE) { crate::sidecar::with_regions(packet, p) } else { packet }
}

/// Which of the categories in `wanted` can't go into the file on their own, and whether the stars have to be stated
/// along with the flag.
fn couple(p: &Photo, look: &Look, wanted: u16, enabled: u16, overwrite: bool) -> (u16, bool) {
    let (mut held, mut stars) = (0u16, false);
    // a reject another app wrote stands where the stars go: writing them takes the reject back, so the two go together
    if look.file.meta.rating.is_some_and(|rating| rating < 0) {
        if has(wanted, PICK) {
            stars = has(enabled, RATING) && (has(wanted, RATING) || look.catalog.same(&look.file.snapshot, RATING));
            if !stars {
                held |= bit(PICK);
            }
        }
        if has(wanted, RATING) && !stars {
            held |= bit(RATING);
        }
    }
    if has(wanted, PEOPLE) && !overwrite {
        // regions of the file the catalog has not read would be lost with the list that is replaced
        let unnamed = |regions: &[lcc_meta::Region]| regions.iter().filter(|r| r.name.as_deref().is_none_or(|name| name.trim().is_empty())).count();
        if look.file.regions_partial || unnamed(&look.file.meta.regions) > unnamed(&crate::sidecar::written_regions(p)) {
            held |= bit(PEOPLE);
        }
    }
    (held, stars)
}

/// The new bytes of a file, checked but not written.
struct Prepared {
    /// The categories the new bytes state as the catalog has them.
    wrote: u16,
    /// The categories asked for that can't be written.
    held: u16,
    /// The new bytes and what they say (none when nothing changes).
    new: Option<(Vec<u8>, FileSide)>,
}

/// Merges photo `p`'s values of the categories in `wanted` into the JPEG `bytes` (what `look` was read from) and reads
/// the result back: a category that does not come back as the catalog has it is held, and the merge done once more
/// without it; one that changes without having been asked for refuses the file.
fn prepare(
    bytes: &[u8],
    p: &Photo,
    cat: &Catalog,
    look: &Look,
    wanted: u16,
    enabled: u16,
    overwrite: bool,
) -> std::result::Result<Prepared, Refusal> {
    let (mut wrote, mut held) = (wanted, 0u16);
    for _ in 0..2 {
        let (alone, stars) = couple(p, look, wrote, enabled, overwrite);
        held |= alone;
        wrote &= !alone;
        if wrote == 0 {
            return Ok(Prepared { wrote, held, new: None });
        }
        let mut owned: Vec<&str> = OWNED.iter().enumerate().filter(|(c, _)| has(wrote, *c)).flat_map(|(_, names)| names.iter().copied()).collect();
        if stars && !has(wrote, RATING) {
            owned.push("xmp:Rating");
        }
        if has(wrote, GPS) && p.meta.gps.is_none() {
            // (an altitude says nothing without its place)
            owned.extend(["exif:GPSAltitude", "exif:GPSAltitudeRef"]);
        }
        let fresh = fresh_packet(p, cat, wrote, stars);
        let merged = lcc_meta::merge_original_jpeg_xmp(bytes, &fresh, lcc_meta::MergeRules { owned: &owned, owned_if_present: &[] })
            .map_err(Refusal::unmergeable)?;
        // what the next check will read
        let after = jpeg_head(&mut merged.as_slice(), HEAD_SPAN, HEAD_STEPS)
            .ok_or_else(|| (EmbeddedProblem::Unreadable, "its new JPEG header would not be readable".to_string()))
            .and_then(|head| file_side(&head, p, cat))
            .map_err(|(problem, why)| Refusal::standing(problem, why))?;
        let which = |differs: &dyn Fn(usize) -> bool| (0..EMBEDDED_CATEGORIES.len()).filter(|c| differs(*c)).fold(0u16, |mask, c| mask | bit(c));
        let moved = which(&|c| !has(wrote, c) && !look.file.snapshot.same(&after.snapshot, c));
        if moved != 0 {
            let why = format!("writing it would also change what the file says of: {}", names(moved).join(", "));
            return Err(Refusal::standing(EmbeddedProblem::Held, why));
        }
        let unsaid = which(&|c| has(wrote, c) && !look.catalog.same(&after.snapshot, c));
        if unsaid == 0 {
            let new = (merged.as_slice() != bytes).then_some((merged, after));
            return Ok(Prepared { wrote, held, new });
        }
        held |= unsaid;
        wrote &= !unsaid;
    }
    if wrote == 0 {
        return Ok(Prepared { wrote, held, new: None });
    }
    Err(Refusal::standing(EmbeddedProblem::Held, "the new file would not read back as the catalog has it"))
}

// Tests: something done to the file on this thread right before it is replaced (another program's edit).
#[cfg(test)]
thread_local! {
    pub(crate) static BEFORE_REPLACE: std::cell::RefCell<Option<Box<dyn Fn(&Path)>>> = const { std::cell::RefCell::new(None) };
}

/// Writes photo `p`'s values of the categories in `wanted` into the original at `path`, or says why it was left as it
/// was. The file is read whole, must still have the header `look` was read from, and is replaced (through a temporary
/// file beside it, read back) only while it is byte for byte what the new bytes were made from.
fn write_original(
    path: &str,
    p: &Photo,
    cat: &Catalog,
    look: &Look,
    wanted: u16,
    enabled: u16,
    overwrite: bool,
    task: Option<&TaskGuard>,
) -> std::result::Result<Prepared, Refusal> {
    let original = Path::new(path);
    replaceable(original)?;
    let bytes = lcc_catalog::safe_file::read_no_follow_max(original, MAX_JPEG).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => Refusal::missing(),
        std::io::ErrorKind::InvalidData => Refusal::standing(EmbeddedProblem::TooLarge, "the file is too large to be rewritten"),
        std::io::ErrorKind::InvalidInput => Refusal::standing(EmbeddedProblem::Linked, "it is a link or not a regular file"),
        _ => Refusal::passing(e.to_string()),
    })?;
    if jpeg_head(&mut bytes.as_slice(), HEAD_SPAN, HEAD_STEPS).as_ref() != Some(&look.head) {
        return Err(Refusal::passing("the file changed while it was being read: try again"));
    }
    let ready = prepare(&bytes, p, cat, look, wanted, enabled, overwrite)?;
    let Some((new, _)) = &ready.new else { return Ok(ready) };
    #[cfg(test)]
    BEFORE_REPLACE.with(|h| {
        if let Some(meanwhile) = h.borrow().as_ref() {
            meanwhile(original);
        }
    });
    let mut unchanged = |real: &Path| -> std::io::Result<bool> {
        // (the name as the catalog has it, then the bytes it leads to)
        let now = std::fs::symlink_metadata(original)?;
        if now.file_type().is_symlink() || !now.is_file() || linked(&now) || now.permissions().readonly() {
            return Ok(false);
        }
        lcc_catalog::safe_file::same_content_as(real, &bytes)
    };
    // a stop asked for from here on waits for the next photo
    if let Some(task) = task {
        task.set_cancellable(false);
    }
    let replaced = lcc_catalog::safe_file::replace_verified_if(original, new, &mut unchanged);
    if let Some(task) = task {
        task.set_cancellable(true);
    }
    replaced.map_err(|e| Refusal::passing(e.to_string()))?;
    Ok(ready)
}

/// The ops that make the catalog describe the file photo `id` has now that `bytes` are in it (its size and content
/// hash, as [`crate::dng_update`] records them after a rewrite), for the photo and its virtual copies, appended to
/// `ops`; returns those photos. The `:dup` mark of a duplicate imported on purpose is kept, and so is the SHA-1.
fn describe_rewritten(cat: &Catalog, id: PhotoId, bytes: &[u8], ops: &mut Vec<Op>) -> Vec<PhotoId> {
    let Some(ph) = cat.photo(id) else { return Vec::new() };
    let hash = lcc_preview::hash_bytes(bytes).to_string();
    let mut family = Vec::new();
    for p in std::iter::once(id).chain(cat.copies_of(id)).filter_map(|id| cat.photo(id)) {
        if !crate::cmd::convert::shares_reload_source(p, ph) {
            continue;
        }
        let mark = p.content_hash.as_deref().map_or("", |h| h.get(crate::sync::base_hash(h).len()..).unwrap_or_default());
        ops.push(Op::SetContent {
            id: p.id,
            width: p.width,
            height: p.height,
            file_size: bytes.len() as u64,
            content_hash: Some(format!("{hash}{mark}")),
            preview_only: p.preview_only.clone(),
            preview_checked: p.preview_checked.clone(),
        });
        family.push(p.id);
    }
    family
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

/// Takes the stamps of photo `id` out of the undo and redo steps, now that its file has been written: a read puts one
/// into its step, and it describes the file as it was before the write. Brought back, it would call the file the
/// newer side after an Undo, where it is the catalog that moved. The steps keep their values.
fn forget_older_stamps(s: &mut Session, id: PhotoId) {
    for step in s.undo.iter_mut().chain(s.redo.iter_mut()) {
        drop_stamps(&mut step.op, id, 0);
    }
}

/// The stamps of photo `id` in the batch `op` (`depth` bounds nested batches; a step holds one only in a batch, with
/// the values it goes with).
fn drop_stamps(op: &mut Op, id: PhotoId, depth: u32) {
    if let Op::Batch { ops } = op
        && depth < 16
    {
        ops.retain(|op| !matches!(op, Op::SetEmbeddedStamp { id: of, .. } if *of == id));
        for op in ops {
            drop_stamps(op, id, depth.saturating_add(1));
        }
    }
}

/// A photo's file as it was just read, set against the catalog.
struct Look {
    catalog: EmbeddedSnapshot,
    /// The prints of `catalog`.
    prints: EmbeddedPrints,
    /// The file's header, as it was read ([`jpeg_head`]).
    head: Vec<u8>,
    file: FileSide,
    /// The stamp recorded for it.
    stamp: EmbeddedStamp,
    state: EmbeddedState,
    /// The enabled categories whose values differ, but for one that was settled so ([`settle`]) and has not moved since.
    differing: u16,
}

impl Look {
    /// The differing categories `take` says yes to, given how each stands.
    fn choose(&self, take: impl Fn(usize, EmbeddedCategoryState) -> bool) -> u16 {
        self.prints
            .iter()
            .enumerate()
            .filter(|(c, now)| has(self.differing, *c) && take(*c, self.stamp.category(*c, **now)))
            .fold(0u16, |mask, (c, _)| mask | bit(c))
    }
}

/// What a job does with one photo.
#[derive(Default)]
struct Decision {
    /// The categories that go from the catalog into the file.
    write: u16,
    /// The categories that go from the file into the catalog (never both).
    read: u16,
    /// The categories the catalog changed that stay out of the file, because it states a value there that the app
    /// can't read.
    held: u16,
    /// Why neither, where the photo's state says more than the categories left do.
    why: Option<&'static str>,
}

/// A photo whose file was read into the catalog: its record as it was then, and the ops that carry the values and the
/// new baseline. They are dropped at [`EmbeddedJob::finish`] when the photo is no longer that record.
struct Reading {
    id: PhotoId,
    photo: Arc<Photo>,
    ops: Vec<Op>,
}

/// Why a flush leaves a change that waited: the photo had no baseline its file still agrees with.
const OTHERWISE: &str = "the file says something else, and there is no baseline to say which side is newer: read or write the photo";

/// The undo step of a read.
const READ_LABEL: &str = "Read Metadata from Image Files";

/// A run over the image files of some photos: planned without touching the disk, advanced one photo per
/// [`EmbeddedJob::step`], ended by [`EmbeddedJob::finish`]. Dropping it ends its row in the activity stack.
pub struct EmbeddedJob {
    command: &'static str,
    mode: Mode,
    /// Do it; without it, only say what would be done.
    confirm: bool,
    /// Also replace what the other side changed, what both sides changed, and what differs with no baseline.
    overwrite: bool,
    /// What a photo both sides changed gets ([`Mode::Newer`]).
    conflicts: Conflicts,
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
    /// Photos whose file gets something from the catalog.
    to_write: usize,
    /// Photos that go on differing from their file in something.
    left: usize,
    /// Photos with something that one side can't take over from the other.
    held: usize,
    /// Photos whose file was replaced.
    written: usize,
    /// Photos of a write or a sync that needed nothing, or got nothing, on either side.
    unchanged: usize,
    /// Photos whose file could not be read or written, or that were changed while the job ran.
    failed: usize,
}

impl EmbeddedJob {
    /// Resolve the targets and open the activity row. No file is touched.
    pub fn plan(s: &mut Session, command: &'static str, mode: Mode, p: &Value) -> Result<EmbeddedJob> {
        only_keys(p, command, mode.keys())?;
        let confirm = bool_opt(p, "confirm", command)?.unwrap_or(false);
        let overwrite = bool_opt(p, "overwrite", command)?.unwrap_or(false);
        let conflicts = Conflicts::parse(command, str_opt(p, "conflicts", command)?)?;
        if cfg!(target_arch = "wasm32") {
            return Err(bad(command, "image files are read and written by the desktop app only"));
        }
        // a sidecar write still queued belongs to the catalog as it was before this
        s.settle_sidecar_writes()?;
        let mask = s.embedded.mask();
        let named: Vec<PhotoId> = if mode == Mode::Pending {
            s.catalog.photos().filter(|photo| s.catalog.embedded_pending(photo, mask)).map(|photo| photo.id).collect()
        } else {
            targets(s, command, p)?
        };
        let mut job = EmbeddedJob {
            command,
            mode,
            confirm,
            overwrite,
            conflicts,
            mask,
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
            to_write: 0,
            left: 0,
            held: 0,
            written: 0,
            unchanged: 0,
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
        let read = read_head(path).and_then(|head| match file_side(&head, &p, &s.catalog) {
            Ok(file) => Ok((head, file)),
            Err((problem, why)) => Err((problem, why, true)),
        });
        let (head, file) = match read {
            Ok(read) => read,
            Err((problem, why, standing)) => {
                // (what a link leads to is not compared, so for a check it is a file that can't be read)
                let problem = if problem == EmbeddedProblem::Linked && !self.mode.writes() { EmbeddedProblem::Unreadable } else { problem };
                // the baseline stays: the file may be back, or readable, the next time
                let mut stamp = EmbeddedStamp::failed(p.embedded.as_ref(), problem);
                if standing && self.confirm && self.mode.writes() {
                    stamp.refused = embedded_fold(&prints, self.mask);
                }
                let state = stamp.state(&prints, self.mask);
                record(s, &p, stamp);
                count(&mut self.counts, state);
                self.failed = self.failed.saturating_add(1);
                let mut row = json!({"id": id.0, "state": state.key(), "why": why});
                if self.mode.writes() {
                    row["problem"] = json!(problem.key());
                }
                self.row(row);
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
        let look = Look { catalog, prints, head, file, stamp, state, differing };
        let Decision { write, read, held, why } = self.decide(&look);
        match self.mode {
            Mode::Check => self.row(json!({"id": id.0, "state": state.key(), "changed": names(differing)})),
            Mode::ToCatalog => self.read_into_catalog(s, &p, path, &look, read),
            Mode::ToFile | Mode::Newer | Mode::Pending if (write | held) != 0 => self.write_into_file(s, &p, path, &look, write, held),
            Mode::ToFile | Mode::Newer | Mode::Pending if read != 0 => self.read_into_catalog(s, &p, path, &look, read),
            Mode::ToFile | Mode::Newer | Mode::Pending => {
                self.unchanged = self.unchanged.saturating_add(1);
                if differing != 0 {
                    self.left = self.left.saturating_add(1);
                }
                let mut row = json!({"id": id.0, "state": state.key(), "action": "none", "changed": [], "left": names(differing)});
                if let Some(why) = why {
                    row["why"] = json!(why);
                }
                let mut stamp = look.stamp.clone();
                if self.give_up(&mut stamp, &look.prints) {
                    row["problem"] = json!(EmbeddedProblem::Held.key());
                    row["why"] = json!(OTHERWISE);
                    if let Some(now) = s.catalog.photo(id).cloned() {
                        record(s, &now, stamp);
                    }
                }
                self.row(row);
            }
        }
    }

    /// Takes a photo whose file a flush has read off what waits to be written, when it still would: what is left of it
    /// differs from the file with no baseline to go by, and reading the file again would not change that. It waits
    /// again once its catalog values change.
    fn give_up(&self, stamp: &mut EmbeddedStamp, prints: &EmbeddedPrints) -> bool {
        if self.mode != Mode::Pending || !self.confirm || !stamp.pending(prints, self.mask) {
            return false;
        }
        stamp.problem = Some(EmbeddedProblem::Held);
        stamp.refused = embedded_fold(prints, self.mask);
        true
    }

    /// Which way each differing category of a photo goes, if any.
    fn decide(&self, look: &Look) -> Decision {
        use EmbeddedCategoryState as St;
        // whether this call puts category `c`, standing as `st`, into the file; a change of the catalog's alone is not put
        // over a value in `unread`
        let goes = |c: usize, st: St, unread: u16| {
            let newer = st == St::CatalogNewer && !has(unread, c);
            // nothing is lost by filling in what the file says nothing of
            let unsaid = st == St::Unknown && !has(unread, c) && look.file.snapshot.is_empty(c);
            match (self.mode, look.state) {
                (Mode::ToFile, _) => self.overwrite || newer || unsaid,
                (Mode::Pending, EmbeddedState::Conflict) => false,
                (Mode::Pending, _) => newer || unsaid,
                (Mode::Newer, EmbeddedState::Conflict) if self.conflicts == Conflicts::Catalog => newer || matches!(st, St::FileNewer | St::Conflict),
                (Mode::Newer, EmbeddedState::CatalogNewer) => newer,
                _ => false,
            }
        };
        // (the stars a reject hides are stated anew whenever the catalog's flag replaces the reject, whichever side changed
        // the flag, which itself is never unread)
        let flag_goes = look.choose(|c, st| c == PICK && goes(c, st, 0)) != 0;
        let unread = look.file.unread() & if flag_goes { !bit(RATING) } else { u16::MAX };
        let write = || {
            let write = look.choose(|c, st| goes(c, st, unread));
            let unwritable = look.choose(|c, st| st == St::CatalogNewer && has(unread, c));
            Decision { write, held: unwritable & !write, ..Default::default() }
        };
        let read = |read: u16| Decision { read, ..Default::default() };
        let neither = |why: &'static str| Decision { why: Some(why), ..Default::default() };
        match (self.mode, look.state) {
            (Mode::Check, _) => Decision::default(),
            // nothing is lost by filling in what the catalog leaves empty
            (Mode::ToCatalog, _) => {
                read(look.choose(|c, st| self.overwrite || st == St::FileNewer || (st == St::Unknown && look.catalog.is_empty(c))))
            }
            (Mode::Pending, EmbeddedState::Conflict) => neither("both sides changed: read or write the photo to say which one wins"),
            (Mode::ToFile | Mode::Pending, _) | (Mode::Newer, EmbeddedState::CatalogNewer) => write(),
            (Mode::Newer, EmbeddedState::FileNewer) => read(look.choose(|_, st| st == St::FileNewer)),
            (Mode::Newer, EmbeddedState::Conflict) => match self.conflicts {
                Conflicts::Skip => neither("both sides changed: say which one wins"),
                Conflicts::Catalog => write(),
                Conflicts::File => read(look.choose(|_, st| st != St::Unknown)),
            },
            (Mode::Newer, EmbeddedState::Unknown) => neither("there is no baseline to say which side is newer: read or write it"),
            (Mode::Newer, EmbeddedState::InSync | EmbeddedState::Unsupported | EmbeddedState::Missing | EmbeddedState::Unreadable) => {
                Decision::default()
            }
        }
    }

    /// Writes the categories in `wanted` into the file of photo `p` and records what came of it, or without `confirm`
    /// only says what would be written, by the file's header. Those in `unwritable` are held as they are.
    fn write_into_file(&mut self, s: &mut Session, p: &Photo, path: &str, look: &Look, wanted: u16, unwritable: u16) {
        let made = if wanted == 0 {
            Ok(Prepared { wrote: 0, held: 0, new: None })
        } else if self.confirm {
            write_original(path, p, &s.catalog, look, wanted, self.mask, self.overwrite, self.task.as_ref())
        } else {
            // (what follows the first scan is looked at when the file is written)
            replaceable(Path::new(path)).and_then(|()| {
                let short = [look.head.as_slice(), &[0xffu8, 0xd9][..]].concat();
                prepare(&short, p, &s.catalog, look, wanted, self.mask, self.overwrite)
            })
        };
        let ready = match made {
            Ok(ready) => ready,
            Err(refusal) => {
                self.left = self.left.saturating_add(1);
                if self.confirm {
                    self.failed = self.failed.saturating_add(1);
                    self.keep_refusal(s, p.id, look, &refusal);
                }
                let mut row = json!({
                    "id": p.id.0,
                    "state": look.state.key(),
                    "action": "none",
                    "changed": [],
                    "left": names(look.differing),
                    "why": refusal.why,
                });
                if let Some(problem) = refusal.problem {
                    row["problem"] = json!(problem.key());
                }
                self.row(row);
                return;
            }
        };
        let Prepared { wrote, held, new } = ready;
        let held = held | unwritable;
        let wrote = if new.is_some() { wrote } else { 0 };
        let left = look.differing & !wrote & !held;
        if new.is_some() {
            self.to_write = self.to_write.saturating_add(1);
            if self.confirm {
                self.written = self.written.saturating_add(1);
            }
        } else {
            self.unchanged = self.unchanged.saturating_add(1);
        }
        if (left | held) != 0 {
            self.left = self.left.saturating_add(1);
        }
        if held != 0 {
            self.held = self.held.saturating_add(1);
        }
        let mut row = json!({
            "id": p.id.0,
            "state": look.state.key(),
            "action": if new.is_some() { "write" } else { "none" },
            "changed": names(wrote),
            "left": names(left),
        });
        if held != 0 {
            row["held"] = json!(names(held));
        }
        if self.confirm {
            // the new baseline: the two sides agree on what was written
            let mut stamp = match &new {
                Some((_, after)) => EmbeddedStamp::observed(Some(&look.stamp), &look.catalog, &after.snapshot),
                None => look.stamp.clone(),
            };
            if held != 0 {
                stamp.problem = Some(EmbeddedProblem::Held);
                stamp.refused = embedded_fold(&look.prints, self.mask);
            } else if new.is_some() {
                stamp.refused = 0;
            }
            if self.give_up(&mut stamp, &look.prints) {
                row["problem"] = json!(EmbeddedProblem::Held.key());
                row["why"] = json!(OTHERWISE);
            }
            match new {
                Some((bytes, _)) => {
                    // at once, file by file: the file is replaced whatever becomes of the rest of the job
                    let mut ops = vec![Op::SetEmbeddedStamp { id: p.id, stamp: Some(stamp) }];
                    let family = describe_rewritten(&s.catalog, p.id, &bytes, &mut ops);
                    match s.apply_system(Op::Batch { ops }) {
                        Ok(()) => forget_older_stamps(s, p.id),
                        Err(e) => {
                            log::warn!("photo {}: its image file was written, but the catalog's record of it was not: {e}", p.id.0);
                            row["why"] = json!(format!("the file was written, but the catalog could not record it: {e}"));
                        }
                    }
                    for id in family {
                        s.media.forget(id);
                    }
                }
                None => {
                    if let Some(now) = s.catalog.photo(p.id).cloned() {
                        record(s, &now, stamp);
                    }
                }
            }
        }
        self.row(row);
    }

    /// Records why the file of photo `id` was not written. A standing reason takes the photo off what waits to be
    /// written until its catalog values change; a failure that says nothing about the file is only reported.
    fn keep_refusal(&self, s: &mut Session, id: PhotoId, look: &Look, refusal: &Refusal) {
        let (Some(problem), Some(now)) = (refusal.problem, s.catalog.photo(id).cloned()) else { return };
        let mut stamp = EmbeddedStamp::failed(Some(&look.stamp), problem);
        if refusal.standing {
            stamp.refused = embedded_fold(&look.prints, self.mask);
        }
        record(s, &now, stamp);
    }

    /// Copies the categories in `wanted` from the file of photo `p`: says so, and with `confirm` keeps the ops for
    /// [`EmbeddedJob::finish`].
    fn read_into_catalog(&mut self, s: &mut Session, p: &Photo, path: &str, look: &Look, wanted: u16) {
        let left = look.differing & !wanted;
        let (mut ops, q, held) = catalog_ops(p, &look.file, wanted, self.mask, &s.catalog, path);
        let read = wanted & !held;
        // (taking a value over can change nothing: the catalog may already hold it as well as it can)
        let changes = !ops.is_empty();
        if changes {
            self.to_read = self.to_read.saturating_add(1);
        } else {
            self.unchanged = self.unchanged.saturating_add(1);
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

    /// Ends the job: `{command, preview, total, done, cancelled, ids, counts, photos, truncated, pending}` (`pending` are
    /// the photos of the whole catalog that wait to be written now). All but a check add
    /// `plan`: `{read?, write?, left, differing}`, and with `confirm` commit what was read (that of a stopped job too)
    /// and add `{read?, written?, unchanged?, held, failed}`; files were written as the job went. It must therefore run
    /// inside a command.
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
            "pending": s.embedded_pending().0,
        });
        if self.mode == Mode::Check {
            return Ok(result);
        }
        let reads = matches!(self.mode, Mode::ToCatalog | Mode::Newer);
        result["plan"] = json!({"left": self.left, "differing": self.differing});
        if reads {
            result["plan"]["read"] = json!(self.to_read);
        }
        if self.mode.writes() {
            result["plan"]["write"] = json!(self.to_write);
        }
        if self.confirm {
            if reads {
                result["read"] = json!(read);
            }
            if self.mode.writes() {
                result["written"] = json!(self.written);
                result["unchanged"] = json!(self.unchanged);
            }
            result["held"] = json!(self.held);
            result["failed"] = json!(self.failed);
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

/// Most photos one call of [`stamp_some`] looks at, and most it gives a baseline.
const WALK: usize = 20_000;
const STAMPS: usize = 500;

/// Whether pending changes are to be written when quitting, by a build that can write files.
fn lazy(s: &Session) -> bool {
    s.embedded.write_on_close && !cfg!(target_arch = "wasm32")
}

/// Whether a category has no catalog print to tell a later edit by.
fn lacks_baseline(stamp: Option<&EmbeddedStamp>) -> bool {
    stamp.is_none_or(|stamp| (0..EMBEDDED_CATEGORIES.len()).any(|c| stamp.catalog.get(c).copied().unwrap_or(0) == 0))
}

/// `old` with the catalog's prints as they are now where it has none, which says nothing about the file: such a
/// category stays unknown until the file is seen to say the same.
fn with_baseline(old: Option<&EmbeddedStamp>, now: &EmbeddedPrints) -> EmbeddedStamp {
    let fresh = EmbeddedStamp::provisional(now);
    let Some(old) = old else { return fresh };
    let mut stamp = EmbeddedStamp { catalog: fresh.catalog, ..old.clone() };
    for (c, base) in stamp.catalog.iter_mut().enumerate() {
        match old.catalog.get(c) {
            Some(was) if *was != 0 => *base = *was,
            _ => {
                // (the file's half alone, as in a damaged catalog, is no agreement with what the catalog says today)
                if let Some(file) = stamp.file.get_mut(c) {
                    *file = 0;
                }
            }
        }
    }
    stamp
}

/// While pending changes are to be written when quitting: gives photos that have none a baseline of what the catalog
/// says now, a bounded number per call, so that their edits from here on wait to be written. No file is read, nothing
/// becomes pending by it, and it is no undo step. Returns whether there is more to do.
fn stamp_some(s: &mut Session) -> bool {
    if !lazy(s) || s.embedded_run.stamped_at == Some(s.catalog.revision) {
        return false;
    }
    let from = s.embedded_run.cursor;
    // (a change made behind the walk since its last part is looked at by another walk)
    let steady = from == 0 || s.embedded_run.steady == Some(s.catalog.revision);
    let mut next = None;
    let mut walked = 0usize;
    let mut ops = Vec::new();
    for p in s.catalog.photos_from(PhotoId(from)) {
        if walked >= WALK || ops.len() >= STAMPS {
            next = Some(p.id.0);
            break;
        }
        walked = walked.saturating_add(1);
        if p.embedded_unsupported().is_none() && lacks_baseline(p.embedded.as_ref()) {
            let stamp = with_baseline(p.embedded.as_ref(), &s.catalog.embedded_snapshot(p).prints());
            ops.push(Op::SetEmbeddedStamp { id: p.id, stamp: Some(stamp) });
        }
    }
    if !ops.is_empty()
        && let Err(e) = s.apply_system(Op::Batch { ops })
    {
        log::warn!("photos were not given a baseline for writing their metadata into the image files: {e}");
        // (tried again once the catalog changes, not at every pump)
        s.embedded_run.cursor = 0;
        s.embedded_run.stamped_at = Some(s.catalog.revision);
        return false;
    }
    let now = s.catalog.revision;
    s.embedded_run.cursor = next.unwrap_or(0);
    s.embedded_run.steady = steady.then_some(now);
    s.embedded_run.stamped_at = (steady && next.is_none()).then_some(now);
    s.embedded_run.stamped_at.is_none()
}

/// `photo.embeddedMetadataPump`: gives some photos a baseline while they need one (`stamp_some`), then does photos of
/// the background job for about `budgetMs`, and ends it when the last is done or its row was stopped.
pub fn pump(s: &mut Session, p: &Value) -> Result<Value> {
    let budget = Duration::from_millis(p.get("budgetMs").and_then(Value::as_u64).unwrap_or(10).min(1000));
    // (not once a read has gathered something: it takes over nothing for a photo whose record changed since)
    let stamping = s.embedded_run.job.as_ref().is_none_or(|job| job.reads.is_empty()) && stamp_some(s);
    let Some(mut job) = s.embedded_run.job.take() else {
        return Ok(if stamping { json!({"running": false, "stamping": true}) } else { json!({"running": false}) });
    };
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
    /// Work on image-file metadata started with `background: true` has not ended yet.
    pub fn embedded_job_running(&self) -> bool {
        self.embedded_run.job.is_some()
    }

    /// A frontend calls the pump (`photo.embeddedMetadataPump`) while this is true (the caller repeats it): for a job,
    /// or because the catalog changed and photos new to it may need a baseline.
    pub fn embedded_wants_pump(&self) -> bool {
        self.embedded_run.job.is_some() || (lazy(self) && self.embedded_run.stamped_at != Some(self.catalog.revision))
    }

    /// The photos whose catalog metadata waits to be written into their files, and how many of those can be tried now:
    /// all but the ones of [`Self::embedded_away`]. The photos are gone through once per state of the catalog.
    pub fn embedded_pending(&mut self) -> (usize, usize) {
        let away = self.embedded_away().len();
        let queued = self.embedded_run.waiting.as_ref().map_or(0, |waiting| waiting.queued);
        (queued, queued.saturating_sub(away))
    }

    /// The photos that wait to be written and can't be tried now: their file was gone when it was last looked for, and is
    /// known to be gone still.
    pub fn embedded_away(&mut self) -> std::collections::HashSet<PhotoId> {
        let (revision, mask) = (self.catalog.revision, self.embedded.mask());
        if self.embedded_run.waiting.as_ref().is_none_or(|w| (w.revision, w.mask) != (revision, mask)) {
            let mut waiting = Waiting { revision, mask, queued: 0, missing: Vec::new() };
            for p in self.catalog.photos().filter(|p| self.catalog.embedded_pending(p, mask)) {
                waiting.queued = waiting.queued.saturating_add(1);
                if p.embedded.as_ref().is_some_and(|stamp| stamp.problem == Some(EmbeddedProblem::Missing))
                    && let Some(path) = crate::sidecar::file_path(p)
                {
                    waiting.missing.push((p.id, path.to_string()));
                }
            }
            self.embedded_run.waiting = Some(waiting);
        }
        let missing = self.embedded_run.waiting.iter().flat_map(|waiting| &waiting.missing);
        missing.filter(|(_, path)| self.media.availability.exists(path) == Some(false)).map(|(id, _)| *id).collect()
    }

    /// Stop and drop the running job. What it already wrote is recorded; what a read had gathered is not taken over.
    pub fn embedded_stop(&mut self) {
        self.embedded_run.job = None;
    }
}
