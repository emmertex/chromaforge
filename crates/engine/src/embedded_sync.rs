//! Metadata inside image files (issue #2258): what a JPEG original says about a photo in its own header, set
//! against the catalog per category (`photo.checkEmbeddedMetadata`), copied into it
//! (`photo.readMetadataFromImageFiles`), written from it (`photo.writeMetadataToImageFiles`), or whichever of the
//! two the baseline calls for (`photo.syncMetadataWithImageFiles`), or for all the photos whose change waits
//! (`library.writePendingMetadata`). Sidecars take no part: they have their own state ([`crate::sidecar`]).
//!
//! - **The file's side** is what an import would read from the file: Exif, IPTC filling what Exif leaves out and
//!   XMP over both ([`lcc_meta::extract`]), with the pick flag and a reject by the XMP packet's own rules
//!   ([`crate::sidecar::parse_sidecar`]). It is read from the header, up to the first scan, through a handle that
//!   follows no link. The whole file is read for a write, for the preview of one, and on a check of a photo whose
//!   write was refused, to see whether it still is.
//! - **Which side is newer** comes from the baseline the catalog keeps per photo
//!   ([`lcc_catalog::EmbeddedStamp`]), never from file dates: a check records what it saw (journaled, not an undo
//!   step), and sets a category's baseline only where both sides agree. Without a baseline a difference is
//!   `unknown`.
//! - **A read** copies the categories the file changed since the baseline into the catalog, values the file no longer
//!   states included. A category without a baseline is read only where the catalog has nothing, and one the catalog
//!   changed, or both sides did, is left, unless the call says `overwrite`. What the catalog can't take over (a label
//!   name its set does not know, coordinates that give no position on the globe, a region list that can't be read or
//!   one read in part that would remove a name, the
//!   stars of a photo another app rejected while the reject itself is not in the catalog) is `held`: the catalog keeps
//!   its own value. Without `confirm` nothing but the check is done. The values and the new baseline are one undo step
//!   for the whole job, made when it ends, so Undo brings back both; a photo changed in between is not touched. Once
//!   the file has been written since, Undo brings back the values alone (`forget_older_stamps`).
//! - **A write** replaces the user's original, so any doubt leaves the file as it is, with the reason kept. Only
//!   the XMP packet changes, and in it only the properties of the categories written (`OWNED`): pixels, Exif, IPTC
//!   and everything another app keeps in the packet stay byte for byte, and no develop settings go in. It takes the
//!   categories the catalog changed since the baseline, and without a baseline one of which the file says nothing.
//!   What the file states and the app can't read (`FileSide::unread`) is never taken for nothing: the catalog's
//!   change of it is `held`, unless the call says `overwrite` (giving a conflict to the catalog does not). The new
//!   bytes are read back before they are used: a category that would not read as the catalog has it (Exif or IPTC
//!   still state a cleared value) is `held`, and one that would change along with it refuses the file. The file is
//!   replaced whole, through a verified temporary file, only while it still is byte for byte what was read
//!   (`write_original`), and keeps its owner and group. Links, hard links, files that are read-only or that the user
//!   may not write, files whose owner or group would change, JPEGs with more than one picture, signed content or data
//!   after the image, and packets that would not fit are refused. The catalog's record of the file (its size and
//!   content hash) and the new baseline are bookkeeping, recorded file by file: no undo takes a written file back. What
//!   the file was before the first write is kept beside them ([`lcc_catalog::Photo::rewritten`]): it names the picture,
//!   which is the same, so previews and analyses stay, and it is what an import finds on the card again.
//! - **Newer wins** goes by the photo's state: written when only the catalog changed, read when only the file did,
//!   left when there is no baseline, and a conflict goes to the side the call names (neither, unless it says).
//! - **What waits to be written** is no list that is kept: a photo waits while its catalog values are not those of its
//!   baseline ([`lcc_catalog::EmbeddedStamp::pending`]), so every kind of edit counts, and taking one back ends it.
//!   While pending changes are to be written when quitting (`writeOnClose`), and always where no quit could write them
//!   (Android, [`Host::writes_when_quitting`]), a JPEG that has no baseline gets the catalog's half of one from the pump,
//!   without its file being read (`stamp_some`): edits from then on wait. An import
//!   gives its photos theirs from what it read of the file, before it adds anything of its own (`baseline_of_new`), so
//!   a sidecar's values, a metadata preset and import keywords wait too. What another app's catalog says of a photo that
//!   is new or was only browsed, and another device of a new one, does not: such a photo gets its baseline afterwards.
//!   When the file is read, that half counts only if the file still says the same. A flush ([`Mode::Pending`]) writes what
//!   a plain write would, but nothing of a photo in conflict; what it can't write for a reason that stands does not wait
//!   any more until the catalog changes again.
//! - **Only JPEG originals of the catalog** take part ([`lcc_catalog::Photo::embedded_unsupported`]): another
//!   format, a virtual copy, a browsed photo, a preview that stands in for an original kept elsewhere and a photo
//!   without a file are `unsupported`, with the reason. A file that is gone is `missing`, one whose header or XMP
//!   packet can't be read is `unreadable`, and one whose XMP continues in an extended packet is `unsupported`.
//! - **Work is done photo by photo** by an [`EmbeddedJob`]. What a photo's file needs of the catalog is taken on the
//!   session's thread (`Work`), the file is read, compared and replaced without the catalog (`Work::run`), and what
//!   came of it (`Found`) is recorded on the session's thread again, if the photo still is the record it was taken
//!   from; otherwise its file is looked at anew. A file that was replaced is recorded as long as it is the photo's: its
//!   new baseline says what was written, and an edit made meanwhile is newer than that.
//! - **Plainly**, one call plans the job, does every photo and ends it. With `background: true` the call only plans it:
//!   a thread of the job's own (`Worker`) does the work on the files, so a drive that is slow or never answers holds
//!   up nobody else, and `photo.embeddedMetadataPump` hands it one photo at a time and records what came back, for a few
//!   milliseconds a call. One job at a time.
//! - **A job ends without waiting for its thread**: when its row in the activity stack is stopped, when the app quits
//!   without writing, and when its library is closed or another is opened. The photo in hand is then given up
//!   (`Permit::withdraw`): its file is not replaced any more, unless that has begun, and what comes of it is dropped.
//!   A file that was replaced all the same agrees with the catalog, which the next check finds. A stopped job waits a
//!   moment (`LAST_WORD`, between pumps) for the word on a file that is being replaced as it is stopped. Such a replace
//!   can outlive its job, and even its library: the next one waits for it (`Gate`), so no two are ever made at once.
//!   Work that was given up while the new file is being written beside the original stops at the next piece of it and
//!   takes that file away; an app that quits gives it a moment for that (`Session::embedded_files_done`).
//! - **The app's own file operations go first**: before files are renamed, moved, moved back by an undo or sent to the
//!   trash, the photo in hand is given up in the same way, and looked at again afterwards; a file already being replaced
//!   is waited for, and the operation is refused when that takes too long (`Session::settle_embedded_write`). A folder
//!   takes everything in it along, so before one is moved the new file beside an original has to be gone as well
//!   (`Session::settle_embedded_folders`). While
//!   files go to the trash on a worker, no write is begun. Whatever moves a file behind the app's back is noticed right
//!   before the new one takes its place: the name has to lead to the very file that was compared.

use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use lcc_catalog::embedded_state::{
    CAPTION, COPYRIGHT, CREATOR, EMBEDDED_CATEGORIES, GPS, KEYWORDS, LABEL, PEOPLE, PICK, RATING, TITLE, embedded_fold, people_of,
};
use lcc_catalog::{
    AlbumId, Catalog, CopyrightStatus, EmbeddedCategoryState, EmbeddedPrints, EmbeddedProblem, EmbeddedSnapshot, EmbeddedStamp, EmbeddedState,
    Filter, Flag, LabelNames, Op, Photo, PhotoId, Sort,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::activity::{Cancel, TaskGuard};
use crate::cmd::{bad, bool_opt, names_photos, only_keys, str_opt};
use crate::{Result, Session};

pub mod reasons;

/// Where the app runs, as far as the files of its photos go ([`Session::host`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Host {
    Desktop,
    Web,
    Android,
}

impl Default for Host {
    /// What this build is for.
    fn default() -> Self {
        if cfg!(target_arch = "wasm32") {
            Host::Web
        } else if cfg!(target_os = "android") {
            Host::Android
        } else {
            Host::Desktop
        }
    }
}

impl Host {
    /// Whether image files can be read and written; an error says why not.
    pub fn has_files(self) -> std::result::Result<(), &'static str> {
        match self {
            Host::Desktop | Host::Android => Ok(()),
            Host::Web => Err("needs the desktop app"),
        }
    }

    /// Whether what waits can be written when the app quits (`writeOnClose`); an error says why not.
    pub fn writes_when_quitting(self) -> std::result::Result<(), &'static str> {
        match self {
            Host::Desktop => Ok(()),
            Host::Web => self.has_files(),
            Host::Android => Err("Android can end the app without asking: use Write Pending Metadata Now"),
        }
    }
}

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
    /// Whose turn it is to replace a file. It stays when the library changes: a file of the last one may still be being
    /// replaced.
    gate: Arc<Gate>,
    /// What is left of jobs that ended while a file of theirs was being replaced: the word on that file, which is
    /// recorded when it comes ([`EmbeddedJob::park`]).
    late: Vec<EmbeddedJob>,
    /// Where the record of the last file replaced stands ([`Session::live_seq`]), until it is known to be on disk: no
    /// other file is replaced before ([`EmbeddedJob::await_record`]).
    unconfirmed: Option<u64>,
}

impl Run {
    /// The app moved files: the photos of the running job whose turn is still to come are read where `to` says they are
    /// now (`None`: where they were). So are the files it has written, which it does not write again.
    pub(crate) fn follow(&mut self, to: impl Fn(PhotoId, &str) -> Option<String>) {
        let Some(job) = &mut self.job else { return };
        for (id, path) in job.items.iter_mut().skip(job.next) {
            if let Some(now) = to(*id, path) {
                if job.taken.remove(path.as_str()) {
                    job.taken.insert(now.clone());
                }
                *path = now;
            }
        }
    }

    /// The library was closed or another opened: its job is dropped, without waiting for the file in hand.
    pub(crate) fn library_changed(&mut self) {
        *self = Run { gate: Arc::clone(&self.gate), ..Run::default() };
    }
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
            Mode::Check => &["ids", "id", "scope", "folder", "album", "background", "groups"],
            Mode::ToCatalog | Mode::ToFile => &["ids", "id", "scope", "folder", "album", "background", "groups", "confirm", "overwrite"],
            Mode::Newer => &["ids", "id", "scope", "folder", "album", "background", "groups", "confirm", "conflicts"],
            Mode::Pending => &["background", "groups", "confirm"],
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
    /// The packet's region list states more than the app keeps ([`lcc_meta::XmpData::regions_hold_more`]): replacing
    /// it would lose that.
    pub regions_extra: bool,
    /// The header stops at a byte that is no marker, as an import reads it too: what is behind it is not seen, so the
    /// file does not say that a value is gone, or what it is now.
    pub header_short: bool,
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

/// [`jpeg_header`] without the word on whether it stopped early.
pub(crate) fn jpeg_head(reader: &mut impl Read, span: u64, steps: usize) -> Option<Vec<u8>> {
    jpeg_header(reader, span, steps).map(|(head, _)| head)
}

/// SOI and every whole marker segment before the first scan (or EOI), read from the start of `reader`: bytes that
/// [`lcc_meta::extract`] and [`lcc_meta::embedded`] read like the file itself, whose walker also passes a repeated SOI
/// and stops, keeping what it has, at a byte that is no marker (the second value says so). `None` for anything else,
/// where nothing at all comes before such a byte, or past `span` bytes / `steps` markers.
pub(crate) fn jpeg_header(reader: &mut impl Read, span: u64, steps: usize) -> Option<(Vec<u8>, bool)> {
    let short = |out: Vec<u8>| (out.len() > 2).then_some((out, true));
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
            return short(out);
        }
        // (fill bytes before a marker are not kept: the readers skip them)
        while marker == 0xff {
            let mut b = [0u8];
            r.read_exact(&mut b).ok()?;
            [marker] = b;
        }
        match marker {
            0xd9 | 0xda => return Some((out, false)),
            0x00 => return short(out),
            0x01 | 0xd0..=0xd8 => continue,
            _ => {}
        }
        let mut len = [0u8; 2];
        r.read_exact(&mut len).ok()?;
        let Some(n) = usize::from(u16::from_be_bytes(len)).checked_sub(2) else { return short(out) };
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
pub(crate) fn read_head(path: &str) -> std::result::Result<(Vec<u8>, bool), (EmbeddedProblem, String, bool)> {
    let missing = || (EmbeddedProblem::Missing, reasons::MISSING.to_string(), false);
    match lcc_catalog::safe_file::open_regular(Path::new(path), std::fs::OpenOptions::new().read(true)) {
        Ok(Some(file)) => {
            // (the header is walked a few bytes at a time)
            let mut reader = Noting { inner: std::io::BufReader::new(file), failed: None };
            let head = jpeg_header(&mut reader, HEAD_SPAN, HEAD_STEPS);
            head.ok_or_else(|| match reader.failed {
                Some(why) => (EmbeddedProblem::Unreadable, why, false),
                None => (EmbeddedProblem::Unreadable, reasons::NO_HEADER.to_string(), true),
            })
        }
        Ok(None) => Err(missing()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(missing()),
        Err(e) if e.kind() == std::io::ErrorKind::InvalidInput => Err((EmbeddedProblem::Linked, reasons::LINK_NOT_FOLLOWED.to_string(), true)),
        Err(e) => Err((EmbeddedProblem::Unreadable, e.to_string(), false)),
    }
}

/// The label set's name for the colour whose own name `file` is labelled with, if it is one: a colour's own name and the
/// set's name for it say the same ([`EmbeddedStamp::observed_named`]).
fn colour_named(labels: &LabelNames, file: &EmbeddedSnapshot) -> Option<String> {
    labels.label(&file.label).map(|colour| labels.name(colour))
}

/// What a file a photo is pointed at is to the photo. Changes that wait to be written are written on their own only into a
/// file that is the photo's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FileIs {
    /// The file the photo has: it has the content the catalog has of it. Where a folder is pointed elsewhere, also a file
    /// of the photo's length that is not read whole ([`file_at`]).
    Photos,
    /// The photo's file in its other form, before or after a metadata write ([`Photo::other_content_hash`]); its content
    /// hash.
    OtherForm(String),
    /// Not recognised: another file, or nothing to tell by.
    Unrecognised,
}

/// [`FileIs`] by the content hash of the file (`None`: it was not read, or could not be).
pub(crate) fn file_by_hash(p: &Photo, hash: Option<&str>) -> FileIs {
    let Some(hash) = hash.map(crate::sync::base_hash) else { return FileIs::Unrecognised };
    let is = |known: Option<&str>| known.is_some_and(|known| crate::sync::base_hash(known) == hash);
    if is(p.content_hash.as_deref()) {
        FileIs::Photos
    } else if is(p.other_content_hash().as_deref()) {
        FileIs::OtherForm(hash.to_string())
    } else {
        FileIs::Unrecognised
    }
}

/// The content hash of the file at `path`, of `len` bytes, for [`file_by_hash`]: not read where the length says it is
/// neither form of the photo's file (a metadata write changes it by [`lcc_meta::MAX_LENGTH_CHANGE`] at most), or where
/// the catalog has no content to compare with.
pub(crate) fn hash_to_judge(p: &Photo, path: &str, len: u64) -> Option<String> {
    let other_form = p.other_content_hash().is_some() && len.abs_diff(p.file_size) <= lcc_meta::MAX_LENGTH_CHANGE;
    let near = p.file_size == 0 || len == p.file_size || other_form;
    (p.content_hash.is_some() && near).then(|| crate::cmd::missing::file_hash(path)).flatten()
}

/// [`FileIs`] for the file at `path`, reading no more of it than it takes, as for a whole folder pointed elsewhere and
/// after Undo or Redo. A file of the length the catalog has, which the app never wrote into, is taken for the photo's
/// without being read; one the app did write into, if its header says what the record has of the file. `None`: there is
/// no file.
pub(crate) fn file_at(cat: &Catalog, p: &Photo, path: &str) -> Option<FileIs> {
    let len = std::fs::metadata(path).ok().filter(std::fs::Metadata::is_file)?.len();
    if len == p.file_size && p.content_hash.is_some() && (p.rewritten.is_none() || header_agrees(cat, p, path)) {
        return Some(FileIs::Photos);
    }
    Some(file_by_hash(p, hash_to_judge(p, path, len).as_deref()))
}

/// Whether the header of the file at `path` says what photo `p`'s record has of its file.
fn header_agrees(cat: &Catalog, p: &Photo, path: &str) -> bool {
    let Some(stamp) = p.embedded.as_ref().filter(|stamp| stamp.file.iter().any(|print| *print != 0)) else { return true };
    read_file_side(cat, p, path).is_some_and(|file| stamp.file_says(&file.prints()))
}

/// What the header of the file at `path` says, read as photo `p`'s.
fn read_file_side(cat: &Catalog, p: &Photo, path: &str) -> Option<EmbeddedSnapshot> {
    let (head, _) = read_head(path).ok()?;
    file_side(&head, p, &cat.label_names()).ok().map(|file| file.snapshot)
}

/// The op that brings photo `p`'s record of how its metadata stood to its file's along when the photo is pointed at its
/// file in the other form, at `path` ([`EmbeddedStamp::repointed`]). Only the header is read, and only where the record has
/// a half of the file's to check. `None` for a photo without a record.
pub(crate) fn repoint_op(cat: &Catalog, p: &Photo, path: &str) -> Option<Op> {
    let old = p.embedded.as_ref()?;
    let file = old.file.iter().any(|print| *print != 0).then(|| read_file_side(cat, p, path)).flatten();
    let named = file.as_ref().and_then(|file| colour_named(&cat.label_names(), file));
    let stamp = old.repointed(&cat.embedded_snapshot(p), file.as_ref(), named.as_deref());
    Some(Op::SetEmbeddedStamp { id: p.id, stamp: Some(stamp) })
}

/// The op that puts photo `p`'s record, as it is, into a step that points it at the file it has already: taking the step
/// back brings it back, whatever was written or found meanwhile. `None` for a photo without a record.
pub(crate) fn keep_record_op(p: &Photo) -> Option<Op> {
    p.embedded.as_ref().map(|stamp| Op::SetEmbeddedStamp { id: p.id, stamp: Some(stamp.clone()) })
}

/// The op that detaches photo `p`'s record when the photo is pointed at a file not recognised as its own
/// ([`EmbeddedStamp::detached`]): also for a photo that has no record yet but would be given one. `None` for a photo
/// without a record whose file can never take part.
pub(crate) fn detach_op(p: &Photo) -> Option<Op> {
    let may_take_part = p.format == "JPEG" && p.copy_of.is_none() && p.preview_only.is_none() && matches!(p.source, lcc_catalog::Source::File { .. });
    (p.embedded.is_some() || may_take_part).then(|| Op::SetEmbeddedStamp { id: p.id, stamp: Some(EmbeddedStamp::detached()) })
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
pub(crate) fn file_side(bytes: &[u8], p: &Photo, labels: &LabelNames) -> std::result::Result<FileSide, (EmbeddedProblem, String)> {
    let e = lcc_meta::embedded(bytes);
    if e.xmp_extended.is_some() || e.xmp.as_deref().is_some_and(|x| x.contains("HasExtendedXMP")) {
        return Err((EmbeddedProblem::ExtendedXmp, reasons::EXTENDED_XMP.to_string()));
    }
    // effective values: Exif, IPTC filling what it leaves out, XMP over both
    let m = lcc_meta::extract(bytes);
    let rejected = m.rating.is_some_and(|r| r < 0);
    let (sc, regions_unreadable, regions_partial, regions_extra, stars_unstated, packet_places) = match e.xmp.as_deref() {
        Some(x) => {
            // (what `parse_sidecar` does, with the packet at hand for the regions)
            let packet = lcc_meta::parse_xmp(x).map_err(|why| (EmbeddedProblem::Unreadable, format!("{} {why}", reasons::PACKET_UNREADABLE)))?;
            // what is not there was not removed (a packet of blanks and the padding's NULs says nothing at all)
            let blank = x.trim_matches(|c: char| c.is_whitespace() || c == '\0').is_empty();
            if !blank && (!crate::sidecar::packet_is_whole(x) || packet.properties_truncated) {
                return Err((EmbeddedProblem::Unreadable, reasons::PACKET_CUT_OFF.to_string()));
            }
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
            (sc, unreadable, partial, packet.regions_hold_more(), unstated, packet.states(is_coordinate))
        }
        None => (crate::sidecar::SidecarData::default(), false, false, false, rejected, false),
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
    let label =
        m.label.as_deref().map(str::trim).filter(|name| labels.label(name).is_some() || is_baseline_label(p, name)).unwrap_or_default().to_string();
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
    let header_short = false;
    Ok(FileSide {
        snapshot,
        meta: m,
        sidecar: sc,
        regions_unreadable,
        position_unreadable,
        stars_unstated,
        regions_partial,
        regions_extra,
        header_short,
    })
}

/// Whether somebody named in `before` is not named as often in `after`.
fn loses_a_name(before: &[lcc_meta::Region], after: &[lcc_meta::Region]) -> bool {
    let mut left = people_of(after);
    people_of(before).iter().any(|name| match left.iter().position(|other| other == name) {
        Some(at) => {
            left.swap_remove(at);
            false
        }
        None => true,
    })
}

/// The ops that give photo `p` the file's values of the categories in `read`, the photo as they leave it, and the
/// categories the catalog can't take over, whose values stay as they are. Only what differs gets an op. `enabled` are
/// the categories that are compared at all, `path` is the photo's file, and `overwrite` takes a region list that can
/// only partly be read even where that removes a name.
pub(crate) fn catalog_ops(
    p: &Photo,
    file: &FileSide,
    read: u16,
    enabled: u16,
    labels: &LabelNames,
    path: &str,
    overwrite: bool,
) -> (Vec<Op>, Photo, u16) {
    let mut q = p.clone();
    // a header that stops early is no source of truth: nothing is cleared by it, and what it does state is taken only
    // when told to overwrite
    let mut held = (0..EMBEDDED_CATEGORIES.len())
        .filter(|c| file.header_short && has(read, *c) && (!overwrite || file.snapshot.is_empty(*c)))
        .fold(0u16, |mask, c| mask | bit(c));
    let read = read & !held;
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
            Some(name) => match labels.label(name) {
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
            // an entry that can't be read does not say that its person is gone
            if file.regions_partial && !overwrite && loses_a_name(&p.meta.regions, &q.meta.regions) {
                q.meta.regions = p.meta.regions.clone();
                held |= bit(PEOPLE);
            }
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
        Refusal { problem: Some(EmbeddedProblem::Missing), why: reasons::MISSING.to_string(), standing: false }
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

/// Refuses a file that must not be replaced: a link, one with other names on disk, and one the user may not write (the
/// replace itself asks for no more than a folder that can be written). The file is not read, and not changed.
fn replaceable(path: &Path) -> std::result::Result<(), Refusal> {
    let m = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(Refusal::missing()),
        Err(e) => return Err(Refusal::passing(e.to_string())),
    };
    if m.file_type().is_symlink() || !m.is_file() {
        return Err(Refusal::standing(EmbeddedProblem::Linked, reasons::LINK));
    }
    if lcc_catalog::safe_file::link_count(path).map_err(|e| Refusal::passing(e.to_string()))? > 1 {
        return Err(Refusal::standing(EmbeddedProblem::Linked, reasons::HARD_LINK));
    }
    if m.permissions().readonly() {
        return Err(Refusal::standing(EmbeddedProblem::ReadOnly, reasons::READ_ONLY));
    }
    // (opened and closed again: nothing is cut off or written, and its times stay)
    match lcc_catalog::safe_file::open_existing(path, std::fs::OpenOptions::new().write(true)) {
        Ok(_) => Ok(()),
        Err(e) => Err(match e.kind() {
            std::io::ErrorKind::NotFound => Refusal::missing(),
            std::io::ErrorKind::PermissionDenied => Refusal::standing(EmbeddedProblem::ReadOnly, reasons::NOT_PERMITTED),
            std::io::ErrorKind::ReadOnlyFilesystem => Refusal::standing(EmbeddedProblem::ReadOnly, reasons::READ_ONLY_VOLUME),
            std::io::ErrorKind::InvalidInput => Refusal::standing(EmbeddedProblem::Linked, reasons::LINK),
            _ => Refusal::passing(e.to_string()),
        }),
    }
}

/// Refuses, for a look that replaces nothing, the file whose owner or group a write would change, which only the replace
/// finds out otherwise.
fn owner_kept(work: &Work) -> std::result::Result<(), Refusal> {
    // (the leave to write beside the original: asking can take an empty file there for a moment)
    let Some(_staged) = work.permit.stage() else { return Err(Refusal::passing("the work was stopped")) };
    match lcc_catalog::safe_file::would_keep_owner(Path::new(&work.path)) {
        Ok(true) => Ok(()),
        Ok(false) => Err(Refusal::standing(EmbeddedProblem::ReadOnly, reasons::OTHER_OWNER)),
        Err(e) => Err(Refusal::passing(e.to_string())),
    }
}

/// A packet that states photo `p`'s values of the categories in `wanted` (and the stars when `stars`), where it has
/// any, and nothing else: no program name, no develop settings.
fn fresh_packet(p: &Photo, labels: &LabelNames, wanted: u16, stars: bool) -> String {
    let text = |c: usize, value: &str| (has(wanted, c) && !value.trim().is_empty()).then(|| value.to_string());
    let keywords = if has(wanted, KEYWORDS) { lcc_catalog::keywords::to_file(&p.meta.keywords) } else { Default::default() };
    let meta = lcc_meta::Metadata {
        // (no stars are stated as such: Exif may state some)
        rating: (has(wanted, RATING) || stars).then(|| crate::sidecar::file_rating(p.rating)),
        label: p.label.filter(|_| has(wanted, LABEL)).map(|label| labels.name(label)),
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
    // what the file's list has and the catalog's does not would be lost with the list that is replaced
    let file = &look.file;
    if has(wanted, PEOPLE)
        && !overwrite
        && (file.regions_partial || file.regions_extra || crate::sidecar::drops_unnamed_boxes(&file.sidecar, file.meta.orientation, p))
    {
        held |= bit(PEOPLE);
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

/// What goes from a file's packet along with its coordinates when `new` is written over `stated`: a cleared position
/// takes every property that says where ([`lcc_meta::GPS_XMP_PROPERTIES`]), and one moved to another place
/// ([`crate::sidecar::another_place`], as a sidecar save decides it) the old place's altitude.
fn gps_left_behind(new: Option<(f64, f64)>, stated: Option<lcc_meta::Gps>) -> impl Iterator<Item = &'static str> {
    let tags: [&[&str]; 2] = match new {
        None => [lcc_meta::GPS_XMP_PROPERTIES, crate::sidecar::ALTITUDE_TAGS],
        Some(new) if stated.is_some_and(|old| crate::sidecar::another_place(new, (old.latitude, old.longitude))) => {
            [crate::sidecar::ALTITUDE_TAGS, &[]]
        }
        Some(_) => [&[], &[]],
    };
    tags.into_iter().flatten().copied()
}

/// Merges photo `p`'s values of the categories in `wanted` into the JPEG `bytes` (what `look` was read from) and reads
/// the result back: a category that does not come back as the catalog has it is held, and the merge done once more
/// without it; one that changes without having been asked for refuses the file.
fn prepare(
    bytes: &[u8],
    p: &Photo,
    labels: &LabelNames,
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
        if has(wrote, GPS) {
            owned.extend(gps_left_behind(p.meta.gps, look.file.meta.gps));
        }
        let fresh = fresh_packet(p, labels, wrote, stars);
        let merged = lcc_meta::merge_original_jpeg_xmp(bytes, &fresh, lcc_meta::MergeRules { owned: &owned, owned_if_present: &[] })
            .map_err(Refusal::unmergeable)?;
        // what the next check will read
        let after = jpeg_head(&mut merged.as_slice(), HEAD_SPAN, HEAD_STEPS)
            .ok_or_else(|| (EmbeddedProblem::Unreadable, reasons::NEW_HEADER.to_string()))
            .and_then(|head| file_side(&head, p, labels))
            .map_err(|(problem, why)| Refusal::standing(problem, why))?;
        let which = |differs: &dyn Fn(usize) -> bool| (0..EMBEDDED_CATEGORIES.len()).filter(|c| differs(*c)).fold(0u16, |mask, c| mask | bit(c));
        let moved = which(&|c| !has(wrote, c) && !look.file.snapshot.same(&after.snapshot, c));
        if moved != 0 {
            let why = format!("{} {}", reasons::ALSO_CHANGES, names(moved).join(", "));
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
    Err(Refusal::standing(EmbeddedProblem::Held, reasons::NOT_READ_BACK))
}

// Tests: something done to the file right before it is replaced, by the thread that replaces it (another program's edit).
#[cfg(test)]
thread_local! {
    pub(crate) static BEFORE_REPLACE: std::cell::RefCell<Option<Box<dyn Fn(&Path)>>> = const { std::cell::RefCell::new(None) };
    /// The same, between the look at the file and the read of the bytes that are written.
    pub(crate) static BEFORE_REREAD: std::cell::RefCell<Option<Box<dyn Fn(&Path)>>> = const { std::cell::RefCell::new(None) };
}

/// Most time a call that waits for its files, or that moves files, gives a replace that was begun to end ([`Gate`]).
pub(crate) const PATIENCE: Duration = Duration::from_millis(if cfg!(test) { 200 } else { 5000 });

/// What goes on beside the originals.
#[derive(Default)]
struct Busy {
    /// A file is being replaced.
    replacing: bool,
    /// New files that are beside their originals, or about to be: work that was given up can still have one.
    staged: usize,
}

/// Whose turn it is to replace an image file: one at a time, whichever job or library it is for. Whoever waits for a
/// turn is on a [`Worker`]'s thread.
#[derive(Default)]
struct Gate {
    busy: Mutex<Busy>,
    changed: Condvar,
    /// Tests: the [`Stage`] at which work on a file waits (0: none), and how much of it waits there now.
    held: AtomicU8,
    waiting: AtomicUsize,
    /// Tests: how often work had to wait for its turn to replace a file.
    #[cfg(test)]
    queued: AtomicUsize,
}

impl Gate {
    fn lock(&self) -> MutexGuard<'_, Busy> {
        self.busy.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits while `held` says so, at most `patience`; whether it no longer does.
    fn wait_while(&self, patience: Duration, held: fn(&Busy) -> bool) -> bool {
        let began = web_time::Instant::now();
        let mut busy = self.lock();
        while held(&busy) {
            let left = patience.saturating_sub(began.elapsed());
            if left.is_zero() {
                return false;
            }
            busy = self.changed.wait_timeout(busy, left).unwrap_or_else(PoisonError::into_inner).0;
        }
        true
    }

    /// Waits until no file is being replaced, at most `patience`; whether none is.
    fn free_within(&self, patience: Duration) -> bool {
        self.wait_while(patience, |busy| busy.replacing)
    }

    /// Waits until no new file is beside its original either, at most `patience`; whether none is.
    fn clear_within(&self, patience: Duration) -> bool {
        self.wait_while(patience, |busy| busy.replacing || busy.staged != 0)
    }

    /// Tests: waits while work is held at `stage` ([`Session::hold_embedded_work`]).
    fn pass(&self, stage: Stage) {
        if self.held.load(Ordering::Relaxed) != stage as u8 {
            return;
        }
        self.waiting.fetch_add(1, Ordering::Relaxed);
        while self.held.load(Ordering::Relaxed) == stage as u8 {
            std::thread::sleep(Duration::from_millis(1));
        }
        self.waiting.fetch_sub(1, Ordering::Relaxed);
    }
}

/// For tests: where the work on a file can be held, as a drive that stopped answering would.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// Before the file is read.
    Read = 1,
    /// Before it is replaced, and after it was compared with what was read: that can still be called off.
    Write = 2,
    /// While it is being replaced.
    Replace = 3,
    /// While the new file is written beside it, after each piece of it.
    Copy = 4,
}

/// Leave to replace one photo's file, taken back when nobody waits for it any more, or files are about to move. (Both
/// flags change under the gate's lock only.)
struct Permit {
    gate: Arc<Gate>,
    withdrawn: AtomicBool,
    begun: AtomicBool,
}

/// What [`Permit::turn`] says.
enum Turn {
    /// Now, until [`Staged`] is dropped.
    Now,
    /// Another file was being replaced, which can have taken any time: look at this one again, and ask again.
    Again,
    /// Not any more.
    Never,
}

impl Permit {
    fn new(gate: &Arc<Gate>) -> Permit {
        Permit { gate: Arc::clone(gate), withdrawn: AtomicBool::new(false), begun: AtomicBool::new(false) }
    }

    /// Asks to write a new file beside the original, which counts until what is returned is dropped. `None` when the leave
    /// was taken back: whoever did that need not wait for a file that was not begun.
    fn stage(&self) -> Option<Staged<'_>> {
        let mut busy = self.gate.lock();
        if self.is_withdrawn() {
            return None;
        }
        busy.staged = busy.staged.saturating_add(1);
        Some(Staged(self))
    }

    /// Asks to replace the file now.
    fn turn(&self) -> Turn {
        let mut busy = self.gate.lock();
        let mut waited = false;
        loop {
            if self.withdrawn.load(Ordering::Relaxed) {
                return Turn::Never;
            }
            if !busy.replacing {
                break;
            }
            #[cfg(test)]
            if !waited {
                self.gate.queued.fetch_add(1, Ordering::Relaxed);
            }
            waited = true;
            busy = self.gate.changed.wait(busy).unwrap_or_else(PoisonError::into_inner);
        }
        if waited {
            return Turn::Again;
        }
        busy.replacing = true;
        self.begun.store(true, Ordering::Relaxed);
        Turn::Now
    }

    /// Takes the leave back. `false` when the file is already being replaced, or has been.
    fn withdraw(&self) -> bool {
        let _busy = self.gate.lock();
        if self.begun.load(Ordering::Relaxed) {
            return false;
        }
        self.withdrawn.store(true, Ordering::Relaxed);
        self.gate.changed.notify_all();
        true
    }

    fn is_withdrawn(&self) -> bool {
        self.withdrawn.load(Ordering::Relaxed)
    }
}

/// The new file is written until the permit is withdrawn.
impl lcc_catalog::safe_file::WriteProgress for Permit {
    fn wrote(&self, _: usize) {
        self.gate.pass(Stage::Copy);
    }

    fn read_back(&self, _: usize) {}

    fn flushing(&self, flush: &mut dyn FnMut() -> std::io::Result<()>) -> std::io::Result<()> {
        flush()
    }

    fn stopped(&self) -> bool {
        self.is_withdrawn()
    }
}

/// A new file beside its original. Dropped when it is gone or has taken the original's place, however that went, which
/// also ends the turn the permit was given, if it was.
struct Staged<'a>(&'a Permit);

impl Drop for Staged<'_> {
    fn drop(&mut self) {
        let mut busy = self.0.gate.lock();
        busy.staged = busy.staged.saturating_sub(1);
        if self.0.begun.load(Ordering::Relaxed) {
            busy.replacing = false;
        }
        self.0.gate.changed.notify_all();
    }
}

/// What a write made of a file, or without `confirm` would make of it.
#[derive(Default)]
struct Made {
    /// The categories the new file states as the catalog has them.
    wrote: u16,
    /// The categories asked for that can't be written.
    held: u16,
    /// What the new file says (none when nothing changes).
    after: Option<Box<EmbeddedSnapshot>>,
    /// The file now on disk, when it was replaced.
    file: Option<NewFile>,
}

/// A file that took the place of an original.
struct NewFile {
    size: u64,
    /// Its content hash.
    hash: String,
    /// The content hash of the file it was made from: the same picture.
    was: String,
    /// The SHA-1 the photo is to be known by, when the file was replaced before it was hashed ([`first_sha1`]).
    sha1: Option<String>,
}

/// The SHA-1 of photo `p`'s original, whose `bytes` (with the content hash `hash`) were replaced, when the catalog has
/// none yet: other devices and servers know the photo by it, and nobody could work it out afterwards. `None` for bytes
/// that are not the file the catalog describes.
fn first_sha1(p: &Photo, bytes: &[u8], hash: &str) -> Option<String> {
    let described = p.content_hash.as_deref().is_none_or(|h| crate::sync::base_hash(h) == hash);
    (described && crate::cmd::convert::takes_sha1(p)).then(|| lcc_hash::sha1_bytes(bytes).to_hex())
}

/// The whole of the original at `original`, while its header is still the one `look` was made from.
fn read_whole(original: &Path, look: &Look) -> std::result::Result<Vec<u8>, Refusal> {
    let bytes = lcc_catalog::safe_file::read_no_follow_max(original, MAX_JPEG).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => Refusal::missing(),
        std::io::ErrorKind::InvalidData => Refusal::standing(EmbeddedProblem::TooLarge, reasons::TOO_LARGE),
        std::io::ErrorKind::InvalidInput => Refusal::standing(EmbeddedProblem::Linked, reasons::LINK),
        _ => Refusal::passing(e.to_string()),
    })?;
    if jpeg_head(&mut bytes.as_slice(), HEAD_SPAN, HEAD_STEPS).as_ref() != Some(&look.head) {
        return Err(Refusal::passing(reasons::FILE_CHANGED));
    }
    Ok(bytes)
}

/// Writes the photo's values of the categories in `wanted` into its original, or says why it was left as it was. The file
/// is read whole, must still have the header `look` was read from, and is replaced (through a temporary file beside it,
/// read back) only while it is byte for byte what the new bytes were made from, and only while the work's permit stands.
fn write_original(work: &Work, look: &Look, wanted: u16) -> std::result::Result<Made, Refusal> {
    let original = Path::new(&work.path);
    replaceable(original)?;
    #[cfg(test)]
    BEFORE_REREAD.with(|h| {
        if let Some(meanwhile) = h.borrow().as_ref() {
            meanwhile(original);
        }
    });
    let bytes = read_whole(original, look)?;
    let Prepared { wrote, held, new } = prepare(&bytes, &work.photo, &work.labels, look, wanted, work.how.mask, work.how.overwrite)?;
    let Some((new, after)) = new else { return Ok(Made { wrote, held, ..Default::default() }) };
    #[cfg(test)]
    BEFORE_REPLACE.with(|h| {
        if let Some(meanwhile) = h.borrow().as_ref() {
            meanwhile(original);
        }
    });
    let mut unchanged = |real: &Path| -> std::io::Result<bool> {
        loop {
            // (the name as the catalog has it, then the bytes it leads to)
            if replaceable(original).is_err() {
                return Ok(false);
            }
            let Some(compared) = lcc_catalog::safe_file::open_same_content(real, &bytes, &*work.permit)? else { return Ok(false) };
            work.permit.gate.pass(Stage::Write);
            match work.permit.turn() {
                // (it was read through one handle, which a file that is moved or deleted meanwhile does not end)
                Turn::Now if !lcc_catalog::safe_file::is_at(&compared, real)? => return Ok(false),
                Turn::Now => break,
                Turn::Again => {}
                Turn::Never => return Err(std::io::Error::other("the work was stopped")),
            }
        }
        work.permit.gate.pass(Stage::Replace);
        Ok(true)
    };
    // (nobody hears of the error)
    let Some(staged) = work.permit.stage() else { return Err(Refusal::passing("the work was stopped")) };
    let replaced = lcc_catalog::safe_file::replace_verified_same_owner_if(original, &new, &*work.permit, &mut unchanged);
    drop(staged);
    match replaced {
        Ok(true) => {
            let hash = |of: &[u8]| lcc_preview::hash_bytes(of).to_string();
            let was = hash(&bytes);
            let sha1 = first_sha1(&work.photo, &bytes, &was);
            let file = Some(NewFile { size: new.len() as u64, hash: hash(&new), was, sha1 });
            Ok(Made { wrote, held, after: Some(Box::new(after.snapshot)), file })
        }
        Ok(false) => Err(Refusal::standing(EmbeddedProblem::ReadOnly, reasons::OTHER_OWNER)),
        Err(e) => Err(Refusal::passing(e.to_string())),
    }
}

/// The ops that make the catalog describe the `file` photo `id` has now that it was rewritten (its size and content
/// hash, as [`crate::dng_update`] records them after a rewrite), for the photo and its virtual copies, appended to
/// `ops`; returns those photos. The `:dup` mark of a duplicate imported on purpose is kept, and so is the SHA-1. A photo
/// without a content hash gets none: its original is still to be read for the first time.
///
/// What the file was before goes along ([`lcc_catalog::Rewritten`]), from the first write on: the picture is the same, so
/// what was made from it stays the photo's (smart preview, thumbnails, embeddings), and an import knows a copy of the
/// original for this photo. Not when the replaced file was not the one the catalog describes: what the catalog has was
/// then made from another file, which could be another picture.
fn describe_rewritten(cat: &Catalog, id: PhotoId, twins: &[PhotoId], file: &NewFile, ops: &mut Vec<Op>) -> Vec<PhotoId> {
    let Some(ph) = cat.photo(id) else { return Vec::new() };
    let mut family = Vec::new();
    // the photo, and the other records that still name its file, each with its virtual copies
    let path = crate::sidecar::file_path(ph);
    let records = std::iter::once(ph).chain(twins.iter().filter_map(|twin| cat.photo(*twin)).filter(|twin| crate::sidecar::file_path(twin) == path));
    let members = records.flat_map(|record| {
        std::iter::once(record.id)
            .chain(cat.copies_of(record.id))
            .filter_map(|id| cat.photo(id))
            .filter(move |p| crate::cmd::convert::shares_reload_source(p, record))
    });
    for p in members {
        // (the file replaced is the one the record describes, in either of its forms)
        if p.content_hash.is_none() || p.content_hashes().any(|h| crate::sync::base_hash(&h) == file.was) {
            // (already one the app wrote: the original is the one before that)
            let earlier = p.rewritten.as_deref().filter(|r| (r.to == file.was || r.from == file.was) && !r.from.is_empty());
            let from = earlier.map_or(&file.was, |r| &r.from).clone();
            let rewritten = lcc_catalog::Rewritten { from, to: file.hash.clone() };
            ops.push(Op::SetRewritten { id: p.id, rewritten: Some(Box::new(rewritten)) });
        }
        ops.push(Op::SetContent {
            id: p.id,
            width: p.width,
            height: p.height,
            file_size: file.size,
            content_hash: p.content_hash.as_deref().map(|h| {
                let mark = h.get(crate::sync::base_hash(h).len()..).unwrap_or_default();
                format!("{}{mark}", file.hash)
            }),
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
        // (what All Photos shows: a deleted or browsed photo is only named by the other ways)
        "all" => Ok(s.catalog.photos().filter(|photo| photo.in_library()).map(|photo| photo.id).collect()),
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
        // (a step that points the photo at another file holds that file's record, which was not written: taking the
        // step brings it back, and it is checked against the file then, `Session::recheck_repointed`)
        if !relinked(&step.op).contains(&id) {
            drop_stamps(&mut step.op, id, 0);
        }
    }
}

/// The photos the step `op` points at a file.
fn relinked(op: &Op) -> std::collections::BTreeSet<PhotoId> {
    let mut ids = std::collections::BTreeSet::new();
    let mut pending = vec![op];
    while let Some(op) = pending.pop() {
        match op {
            Op::Relink { id, .. } => {
                ids.insert(*id);
            }
            Op::Batch { ops } => pending.extend(ops),
            _ => {}
        }
    }
    ids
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
    /// The categories the catalog changed, or was to win, that stay out of the file, because it states a value there
    /// that the app can't read.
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

/// The undo step of a read.
const READ_LABEL: &str = "Read Metadata from Image Files";

/// What a call asks for, the same for each of its photos.
#[derive(Clone, Copy)]
struct How {
    mode: Mode,
    /// Do it; without it, only say what would be done.
    confirm: bool,
    /// Also replace what the other side changed, what both sides changed, and what differs with no baseline.
    overwrite: bool,
    /// What a photo both sides changed gets ([`Mode::Newer`]).
    conflicts: Conflicts,
    /// The enabled categories when the job was planned.
    mask: u16,
}

impl How {
    /// Whether files are replaced.
    fn replaces(&self) -> bool {
        self.confirm && self.mode.writes()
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
        // whether a conflict is given to the catalog
        let wins = self.mode == Mode::Newer && look.state == EmbeddedState::Conflict && self.conflicts == Conflicts::Catalog;
        // whether this call puts category `c`, standing as `st`, into the file; nothing but `overwrite` puts one over a
        // value in `unread`
        let goes = |c: usize, st: St, unread: u16| {
            let newer = st == St::CatalogNewer && !has(unread, c);
            // nothing is lost by filling in what the file says nothing of
            let unsaid = st == St::Unknown && !has(unread, c) && look.file.snapshot.is_empty(c);
            match (self.mode, look.state) {
                (Mode::ToFile, _) => self.overwrite || newer || unsaid,
                (Mode::Pending, EmbeddedState::Conflict) => false,
                (Mode::Pending, _) => newer || unsaid,
                (Mode::Newer, EmbeddedState::Conflict) if wins => newer || (matches!(st, St::FileNewer | St::Conflict) && !has(unread, c)),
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
            let unwritable = look.choose(|c, st| has(unread, c) && (st == St::CatalogNewer || (wins && matches!(st, St::FileNewer | St::Conflict))));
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
            (Mode::Pending, EmbeddedState::Conflict) => neither(reasons::CONFLICT_WAITS),
            (Mode::ToFile | Mode::Pending, _) | (Mode::Newer, EmbeddedState::CatalogNewer) => write(),
            (Mode::Newer, EmbeddedState::FileNewer) => read(look.choose(|_, st| st == St::FileNewer)),
            (Mode::Newer, EmbeddedState::Conflict) => match self.conflicts {
                Conflicts::Skip => neither(reasons::CONFLICT),
                Conflicts::Catalog => write(),
                Conflicts::File => read(look.choose(|_, st| st != St::Unknown)),
            },
            (Mode::Newer, EmbeddedState::Unknown) => neither(reasons::NO_BASELINE),
            (Mode::Newer, EmbeddedState::InSync | EmbeddedState::Unsupported | EmbeddedState::Missing | EmbeddedState::Unreadable) => {
                Decision::default()
            }
        }
    }
}

/// Whether `path` is the file of photo `p`, and one that takes part.
fn is_of(p: &Photo, path: &str) -> bool {
    p.embedded_unsupported().is_none() && crate::sidecar::file_path(p) == Some(path)
}

/// One photo's file to look at, and to replace where the job says so, with all that takes of the catalog: it is done on
/// whichever thread, and the catalog can move on meanwhile.
struct Work {
    id: PhotoId,
    /// The photo's record as it was taken.
    photo: Arc<Photo>,
    path: String,
    /// The catalog's values of the photo.
    catalog: EmbeddedSnapshot,
    labels: LabelNames,
    how: How,
    permit: Arc<Permit>,
    /// The job has written this file already, for another record of it: it is not written again.
    written_already: bool,
}

/// What came of a [`Work`].
struct Found {
    work: Work,
    came: Came,
}

enum Came {
    /// The file's side could not be read: why, and whether that stands until something changes.
    Unread {
        problem: EmbeddedProblem,
        why: String,
        standing: bool,
    },
    Seen(Box<Seen>),
    /// An internal error, which is logged.
    Broken,
}

/// A file that was read, and what was done with it.
struct Seen {
    look: Look,
    went: Went,
}

/// Which way a photo went.
enum Went {
    /// Neither, and why where the photo's state does not say it.
    Neither(Option<&'static str>),
    /// Into the file (without `confirm`: what would come of that). The categories in `unwritable` were not tried.
    ToFile { made: std::result::Result<Made, Refusal>, unwritable: u16 },
    /// Into the catalog, once the job ends: the categories in `wanted`, by `ops`, which leave the photo as `after`; those
    /// in `held` can't be taken over.
    ToCatalog { wanted: u16, ops: Vec<Op>, after: Box<Photo>, held: u16 },
}

impl Work {
    /// Does it: all of a photo that touches the disk. An internal error costs this photo alone.
    fn run(self) -> Found {
        let came = crate::guard::catch("the work on an image file", || self.look()).unwrap_or(Came::Broken);
        Found { work: self, came }
    }

    fn look(&self) -> Came {
        self.permit.gate.pass(Stage::Read);
        let (p, how) = (&*self.photo, self.how);
        let read = read_head(&self.path).and_then(|(head, header_short)| match file_side(&head, p, &self.labels) {
            Ok(file) => Ok((head, FileSide { header_short, ..file })),
            Err((problem, why)) => Err((problem, why, true)),
        });
        let (head, file) = match read {
            Ok(read) => read,
            Err((problem, why, standing)) => return Came::Unread { problem, why, standing },
        };
        let catalog = self.catalog.clone();
        let prints = catalog.prints();
        let named = colour_named(&self.labels, &file.snapshot);
        let stamp = EmbeddedStamp::observed_named(p.embedded.as_ref(), &catalog, &file.snapshot, named.as_deref());
        let state = stamp.state(&prints, how.mask);
        let differing = prints
            .iter()
            .enumerate()
            .filter(|(c, now)| has(how.mask, *c) && !catalog.same(&file.snapshot, *c) && stamp.category(*c, **now) != EmbeddedCategoryState::Same)
            .fold(0u16, |mask, (c, _)| mask | bit(c));
        let mut look = Look { catalog, prints, head, file, stamp, state, differing };
        let Decision { write, read, held, why } = how.decide(&look);
        let went = match how.mode {
            Mode::Check => Went::Neither(None),
            Mode::ToCatalog => self.read(&look, read),
            Mode::ToFile | Mode::Newer | Mode::Pending if (write | held) != 0 => Went::ToFile { made: self.write(&look, write), unwritable: held },
            Mode::ToFile | Mode::Newer | Mode::Pending if read != 0 => self.read(&look, read),
            Mode::ToFile | Mode::Newer | Mode::Pending => Went::Neither(why),
        };
        // a write that was refused for this very catalog state is looked at again, unless this job has just tried it:
        // the looks above clear the problem, and only the record of the refusal is left
        let tried = how.confirm && matches!(went, Went::ToFile { .. });
        if let Some(old) = p.embedded.as_ref().filter(|old| !tried && old.refused != 0 && old.refused == embedded_fold(&look.prints, how.mask)) {
            match self.refusal_stands(&look, old.problem) {
                Ok(()) => look.stamp.refused = 0,
                Err(problem) => {
                    look.stamp.problem = problem;
                    look.state = look.stamp.state(&look.prints, how.mask);
                }
            }
        }
        Came::Seen(Box::new(Seen { look, went }))
    }

    /// Whether the file now takes what a flush would write (`Ok`), or else the problem that keeps the photo off the
    /// queue (`before`, where looking says nothing new). It looks as a write does, and changes nothing.
    fn refusal_stands(&self, look: &Look, before: Option<EmbeddedProblem>) -> std::result::Result<(), Option<EmbeddedProblem>> {
        // (the file was just read: that it was gone or could not be read is over, and no reason to give any more)
        let before = match before {
            None | Some(EmbeddedProblem::Missing | EmbeddedProblem::Unreadable) => Some(EmbeddedProblem::Held),
            other => other,
        };
        let wanted = How { mode: Mode::Pending, confirm: true, overwrite: false, ..self.how }.decide(look).write;
        // a change of the catalog's that a flush would leave behind, as one without a baseline the file still agrees
        // with, is held as before
        let left = look
            .prints
            .iter()
            .enumerate()
            .any(|(c, now)| has(self.how.mask, c) && !has(wanted, c) && look.stamp.catalog.get(c).is_some_and(|base| *base != 0 && base != now));
        if left {
            return Err(before);
        }
        if wanted == 0 {
            return Ok(());
        }
        let original = Path::new(&self.path);
        let prepared = replaceable(original)
            .and_then(|()| read_whole(original, look))
            .and_then(|bytes| prepare(&bytes, &self.photo, &self.labels, look, wanted, self.how.mask, false));
        let prepared = prepared.and_then(|prepared| {
            if prepared.new.is_some() {
                owner_kept(self)?;
            }
            Ok(prepared)
        });
        match prepared {
            Ok(prepared) if prepared.held == 0 => Ok(()),
            Ok(_) => Err(Some(EmbeddedProblem::Held)),
            Err(refusal) => Err(refusal.problem.or(before)),
        }
    }

    /// Writes the categories in `wanted` into the file, or without `confirm` says what that would make of it.
    fn write(&self, look: &Look, wanted: u16) -> std::result::Result<Made, Refusal> {
        if wanted == 0 {
            return Ok(Made::default());
        }
        if self.written_already {
            return Err(Refusal::passing(reasons::SAME_FILE));
        }
        if self.how.confirm {
            return write_original(self, look, wanted);
        }
        // (the whole file, as a write reads it: what follows the first scan can refuse it)
        let original = Path::new(&self.path);
        replaceable(original)?;
        let bytes = read_whole(original, look)?;
        let Prepared { wrote, held, new } = prepare(&bytes, &self.photo, &self.labels, look, wanted, self.how.mask, self.how.overwrite)?;
        if new.is_some() {
            owner_kept(self)?;
        }
        Ok(Made { wrote, held, after: new.map(|(_, after)| Box::new(after.snapshot)), file: None })
    }

    /// The ops that copy the categories in `wanted` from the file (its orientation can be needed for that).
    fn read(&self, look: &Look, wanted: u16) -> Went {
        let (ops, after, held) = catalog_ops(&self.photo, &look.file, wanted, self.how.mask, &self.labels, &self.path, self.how.overwrite);
        Went::ToCatalog { wanted, ops, after: Box::new(after), held }
    }
}

/// The thread a background job's files are worked on by, one after the other. It ends once its job is gone and the file
/// in hand is done with, which nobody waits for.
struct Worker {
    to: mpsc::Sender<Work>,
    from: mpsc::Receiver<Found>,
}

impl Worker {
    /// `None` (and a log line) when no thread can be started: the files are then worked on by whoever pumps the job.
    fn start() -> Option<Worker> {
        let (to, work) = mpsc::channel::<Work>();
        let (done, from) = mpsc::channel();
        let all = move || {
            while let Ok(work) = work.recv() {
                if done.send(work.run()).is_err() {
                    return;
                }
            }
        };
        match std::thread::Builder::new().name("lc-image-metadata".into()).spawn(all) {
            Ok(_) => Some(Worker { to, from }),
            Err(e) => {
                log::warn!("could not start a thread for the metadata in image files: {e}");
                None
            }
        }
    }
}

/// The photo whose file a [`Worker`] has. Dropping it gives the file up.
struct InHand {
    id: PhotoId,
    permit: Arc<Permit>,
    /// The job was stopped while the file was being replaced: until when it waits for the word on it.
    until: Option<web_time::Instant>,
}

impl Drop for InHand {
    fn drop(&mut self) {
        self.permit.withdraw();
    }
}

/// How long a stopped job waits for what came of a file that was being replaced.
const LAST_WORD: Duration = Duration::from_secs(1);

/// How long a job sleeps between two looks at whether a replaced file's record has reached the disk.
const LOG_LOOK: Duration = Duration::from_millis(1);

/// How often a file is looked at anew because its photo was changed meanwhile, before the photo is left.
const TRIES: u32 = 3;

/// How far [`EmbeddedJob::step`] came.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    /// There is more to do.
    Did,
    /// The worker still has the file, or none may be written just now.
    Waits,
    /// All photos are done, or the row was stopped.
    Over,
}

/// A run over the image files of some photos: planned without touching the disk, advanced at most one photo per
/// `step`, ended by [`EmbeddedJob::finish`]. Dropping it ends its row in the activity stack and gives up
/// the file in hand.
pub struct EmbeddedJob {
    command: &'static str,
    how: How,
    /// Works on the files of a background job (none: the call itself does).
    worker: Option<Worker>,
    hand: Option<InHand>,
    /// How often the next photo's file was looked at in vain.
    tries: u32,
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
    /// The photos in each state, in [`STATES`] order.
    states: [Vec<PhotoId>; 8],
    /// What a read gathered, committed when the job ends.
    reads: Vec<Reading>,
    /// Photos that differ from their file.
    differing: usize,
    /// Photos that get something from their file.
    to_read: usize,
    /// Photos whose file gets something from the catalog.
    to_write: usize,
    /// Photos that go on differing from their file in something.
    left: Vec<PhotoId>,
    /// Photos with something that one side can't take over from the other.
    held: Vec<PhotoId>,
    /// Photos whose file was replaced.
    written: usize,
    /// Photos of a write or a sync that needed nothing, or got nothing, on either side.
    unchanged: usize,
    /// Photos whose file could not be read or written, or that were changed while the job ran.
    failed: Vec<PhotoId>,
    /// The result also names the photos behind its numbers (`groups`).
    groups: bool,
    /// The catalog did not save the record of a file that was replaced: no other one is replaced.
    unrecorded: bool,
    /// The photo of the last file this job replaced, while its record is on its way to the disk.
    unconfirmed: Option<PhotoId>,
    /// The files that are written (or, unconfirmed, would be): two records of one file do not write it twice.
    taken: std::collections::HashSet<String>,
    /// The other records of a photo's file (one relinked to another's file), which change with it.
    twins: std::collections::HashMap<PhotoId, Vec<PhotoId>>,
}

impl EmbeddedJob {
    /// Resolve the targets and open the activity row. No file is touched.
    pub fn plan(s: &mut Session, command: &'static str, mode: Mode, p: &Value) -> Result<EmbeddedJob> {
        only_keys(p, command, mode.keys())?;
        let confirm = bool_opt(p, "confirm", command)?.unwrap_or(false);
        let overwrite = bool_opt(p, "overwrite", command)?.unwrap_or(false);
        let groups = bool_opt(p, "groups", command)?.unwrap_or(false);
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
        let mut job = EmbeddedJob::empty(command, How { mode, confirm, overwrite, conflicts, mask });
        job.groups = groups;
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
                    job.stands(id, EmbeddedState::Unsupported);
                    job.row(json!({"id": id.0, "state": EmbeddedState::Unsupported.key(), "why": why.unwrap_or("notAFile")}));
                }
            }
        }
        if mode.writes() {
            job.find_twins(&s.catalog);
        }
        if !job.items.is_empty() {
            let (kind, label) = mode.activity();
            let task = s.activity.start(kind, label, Cancel::Yes);
            task.progress(0, job.items.len() as u64);
            job.task = Some(task);
        }
        Ok(job)
    }

    /// A job that has nothing to do yet.
    fn empty(command: &'static str, how: How) -> EmbeddedJob {
        EmbeddedJob {
            command,
            how,
            worker: None,
            hand: None,
            tries: 0,
            items: Vec::new(),
            ids: Vec::new(),
            next: 0,
            task: None,
            cancelled: false,
            rows: Vec::new(),
            truncated: false,
            states: Default::default(),
            reads: Vec::new(),
            differing: 0,
            to_read: 0,
            to_write: 0,
            left: Vec::new(),
            held: Vec::new(),
            written: 0,
            unchanged: 0,
            failed: Vec::new(),
            groups: false,
            unrecorded: false,
            unconfirmed: None,
            taken: Default::default(),
            twins: Default::default(),
        }
    }

    /// Notes the other records of the files to be written.
    fn find_twins(&mut self, cat: &Catalog) {
        let mut by_path: std::collections::HashMap<&str, Vec<PhotoId>> = self.items.iter().map(|(_, path)| (path.as_str(), Vec::new())).collect();
        for p in cat.photos().filter(|p| p.copy_of.is_none()) {
            if let Some(ids) = crate::sidecar::file_path(p).and_then(|path| by_path.get_mut(path)) {
                ids.push(p.id);
            }
        }
        for (id, path) in &self.items {
            let others: Vec<PhotoId> = by_path.get(path.as_str()).into_iter().flatten().copied().filter(|other| other != id).collect();
            if !others.is_empty() {
                self.twins.insert(*id, others);
            }
        }
    }

    /// The job ends while a file is in hand. One that has not begun to be replaced is called off; for one that has, this
    /// is what is left of the job, to take in the word on it when it comes. The job's row in the activity stack ends.
    fn park(&mut self) -> Option<EmbeddedJob> {
        let hand = self.hand.take()?;
        if hand.permit.withdraw() {
            return None;
        }
        // (the other records of the file are recorded with the photo's)
        let twins = std::mem::take(&mut self.twins);
        Some(EmbeddedJob { hand: Some(hand), worker: self.worker.take(), twins, ..EmbeddedJob::empty(self.command, self.how) })
    }

    /// Takes in what the worker says of the file in hand, within `wait`; `None` while it has not said anything.
    fn hear(&mut self, s: &mut Session, wait: Duration) -> Option<Step> {
        match self.word(wait) {
            Ok(found) => {
                // (dropped after the file is taken in: that takes the permit back, which would read as work given up)
                let hand = self.hand.take();
                let done = self.take_in(s, found);
                drop(hand);
                Some(if done { self.next_photo() } else { Step::Did })
            }
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => {
                if let Some(hand) = self.hand.take() {
                    self.broken(hand.id);
                }
                if self.next.saturating_add(1) < self.items.len() {
                    self.worker = Worker::start();
                }
                Some(self.next_photo())
            }
        }
    }

    /// Whether the file in hand is being replaced for one of the photos `of` says yes to, or has been.
    fn replaces_for(&self, of: &impl Fn(PhotoId) -> bool) -> bool {
        self.hand.as_ref().is_some_and(|hand| {
            !hand.permit.is_withdrawn() && (of(hand.id) || self.twins.get(&hand.id).is_some_and(|twins| twins.iter().any(|id| of(*id))))
        })
    }

    /// Photo `id` is in `state`.
    fn stands(&mut self, id: PhotoId, state: EmbeddedState) {
        for (photos, s) in self.states.iter_mut().zip(STATES) {
            if s == state {
                photos.push(id);
            }
        }
    }

    /// The photos the call named (those that are there), the unsupported ones included.
    pub fn total(&self) -> usize {
        self.ids.len()
    }

    /// The photos done so far: the unsupported ones (done when the job was planned) and the files read.
    pub fn done(&self) -> usize {
        self.ids.len().saturating_sub(self.items.len()).saturating_add(self.next)
    }

    /// One photo: its file is worked on here, or handed to the worker, which is given `wait` to be done with it. The row
    /// is asked before each photo whether it was stopped.
    fn step(&mut self, s: &mut Session, wait: Duration) -> Step {
        self.cancelled |= self.task.as_ref().is_some_and(|t| t.is_cancelled());
        if self.cancelled {
            return self.wind_up(s, wait);
        }
        if self.hand.is_none() {
            if let Some(step) = self.await_record(s, wait) {
                return step;
            }
            let Some((id, path)) = self.items.get(self.next).cloned() else { return Step::Over };
            // (a file the catalog can't record is not replaced)
            if self.unrecorded && self.how.replaces() {
                self.failed.push(id);
                self.row(json!({"id": id.0, "error": reasons::CATALOG_UNSAVED}));
                return self.next_photo();
            }
            // (files are going to the trash, on a worker: this could be one of them)
            if self.how.replaces() && crate::disk_delete::running(s) {
                return Step::Waits;
            }
            if let (Some(task), Some(name)) = (&self.task, Path::new(&path).file_name()) {
                task.detail(&name.to_string_lossy());
            }
            // a photo deleted, moved, relinked or turned into something else since is not read under another file's name
            let Some(photo) = s.catalog.photo(id).filter(|p| is_of(p, &path)).cloned() else {
                self.lost(id);
                return self.next_photo();
            };
            let permit = Arc::new(Permit::new(&s.embedded_run.gate));
            let catalog = s.catalog.embedded_snapshot(&photo);
            let written_already = self.taken.contains(&path);
            let work =
                Work { id, photo, path, catalog, labels: s.catalog.label_names(), how: self.how, permit: Arc::clone(&permit), written_already };
            let Some(worker) = &self.worker else {
                let found = work.run();
                return if self.take_in(s, found) { self.next_photo() } else { Step::Did };
            };
            self.hand = Some(InHand { id, permit, until: None });
            // (a worker that is gone is noticed below)
            let _ = worker.to.send(work);
        }
        self.hear(s, wait).unwrap_or(Step::Waits)
    }

    /// What the worker says of the file it has, within `wait`.
    fn word(&self, wait: Duration) -> std::result::Result<Found, RecvTimeoutError> {
        self.worker.as_ref().map_or(Err(RecvTimeoutError::Disconnected), |worker| worker.from.recv_timeout(wait))
    }

    /// The photo in hand is done with.
    fn next_photo(&mut self) -> Step {
        self.tries = 0;
        self.next = self.next.saturating_add(1);
        if let Some(task) = &self.task {
            task.progress(self.next as u64, self.items.len() as u64);
        }
        // (the last file's record is waited for too, so that its row can say when it was not saved)
        if self.next < self.items.len() || self.unconfirmed.is_some() { Step::Did } else { Step::Over }
    }

    /// A file is replaced only once the record of the one replaced before it is on disk, be that of this job or of an
    /// earlier one. The step to return while the record is on its way; `None` when there is nothing to wait for (any
    /// more), also when it could not be saved, after which nothing more is replaced.
    fn await_record(&mut self, s: &mut Session, wait: Duration) -> Option<Step> {
        if !self.how.replaces() || self.unrecorded {
            self.unconfirmed = None;
            return None;
        }
        // (a stopped job's file that was still being replaced: what came of it, and its record, come first; without a
        // library there is no record to save)
        if s.library.is_some() && !s.take_late_words(wait) {
            return Some(Step::Waits);
        }
        // (a catalog already known not to be saved records nothing: not even the first file is replaced)
        if s.catalog_save_failing() {
            self.unrecorded = true;
        }
        let mark = s.embedded_run.unconfirmed?;
        let began = web_time::Instant::now();
        loop {
            let saved = match s.saved_up_to(mark) {
                // (without a thread for the files nothing comes back later: the command waits here)
                Ok(false) if self.worker.is_none() => s.flush_catalog().map(|()| true),
                saved => saved,
            };
            match saved {
                Ok(true) => {
                    s.embedded_run.unconfirmed = None;
                    break;
                }
                Ok(false) if began.elapsed() < wait => std::thread::sleep(LOG_LOOK),
                Ok(false) => return Some(Step::Waits),
                Err(e) => {
                    self.unrecorded = true;
                    if let Some(id) = self.unconfirmed {
                        log::warn!("photo {}: its image file was written, but the catalog's record of it was not saved: {e}", id.0);
                        if let Some(row) = self.rows.iter_mut().find(|row| row.get("id").and_then(Value::as_u64) == Some(id.0)) {
                            row["why"] = json!(format!("{} {e}", reasons::NOT_RECORDED));
                        }
                    }
                    break;
                }
            }
        }
        self.unconfirmed = None;
        None
    }

    /// The job was stopped: the photo in hand is given up, unless its file is being replaced, or was. What came of that is
    /// recorded like the files before it, if the drive says so soon, and when it says so otherwise.
    fn wind_up(&mut self, s: &mut Session, wait: Duration) -> Step {
        let Some(hand) = &mut self.hand else { return Step::Over };
        if hand.permit.withdraw() {
            self.hand = None;
            return Step::Over;
        }
        let until = *hand.until.get_or_insert_with(|| web_time::Instant::now() + LAST_WORD);
        if self.hear(s, wait).is_none() {
            if web_time::Instant::now() < until {
                return Step::Waits;
            }
            if let Some(rest) = self.park() {
                s.embedded_run.late.push(rest);
            }
        }
        Step::Over
    }

    /// Photo `id` is not the photo of its file any more.
    fn lost(&mut self, id: PhotoId) {
        self.failed.push(id);
        self.row(json!({"id": id.0, "error": reasons::PHOTO_GONE}));
    }

    /// The work on the file of photo `id` ended in an internal error.
    fn broken(&mut self, id: PhotoId) {
        self.failed.push(id);
        self.row(json!({"id": id.0, "error": reasons::INTERNAL}));
    }

    /// Records what came of a photo's file, and what the job does with it. `false` when the photo is another record by now,
    /// or files were moved meanwhile, and its file has to be looked at again.
    fn take_in(&mut self, s: &mut Session, found: Found) -> bool {
        let Found { work, came } = found;
        let id = work.id;
        // a file that was replaced is recorded by what it was given: an edit made since is newer than that
        let replaced = matches!(&came, Came::Seen(seen) if matches!(&seen.went, Went::ToFile { made: Ok(made), .. } if made.file.is_some()));
        // (given up for a file operation, not for good; each of those is a command, so this comes to an end)
        if work.permit.is_withdrawn() && !replaced {
            return false;
        }
        // (a file that was replaced is recorded also for a photo put into Recently Deleted meanwhile: restoring it must
        // bring back the photo of the written file)
        let its = |p: &Photo| if replaced { crate::sidecar::file_path(p) == Some(work.path.as_str()) } else { is_of(p, &work.path) };
        let Some(now) = s.catalog.photo(id).filter(|p| its(p)).cloned() else {
            // (a file that was replaced agrees with the values it was given, which the next check finds)
            self.lost(id);
            return true;
        };
        let same = Arc::ptr_eq(&now, &work.photo);
        if !same && !replaced {
            self.tries = self.tries.saturating_add(1);
            if self.tries < TRIES {
                return false;
            }
            self.failed.push(id);
            self.row(json!({"id": id.0, "error": reasons::PHOTO_CHANGED}));
            return true;
        }
        let Seen { look, went } = match came {
            Came::Seen(seen) => *seen,
            Came::Broken => {
                self.broken(id);
                return true;
            }
            Came::Unread { problem, why, standing } => {
                self.unread(s, &work, problem, &why, standing);
                return true;
            }
        };
        if same {
            record(s, &now, look.stamp.clone());
        }
        self.stands(id, look.state);
        if look.differing != 0 {
            self.differing = self.differing.saturating_add(1);
        }
        match went {
            Went::ToFile { made, unwritable } => {
                if made.as_ref().is_ok_and(|made| made.after.is_some()) {
                    self.taken.insert(work.path.clone());
                }
                self.written_into_file(s, id, &look, made, unwritable)
            }
            Went::ToCatalog { wanted, ops, after, held } => self.read_into_catalog(s, id, &look, wanted, ops, &after, held),
            Went::Neither(_) if self.how.mode == Mode::Check => {
                self.row(json!({"id": id.0, "state": look.state.key(), "changed": names(look.differing)}));
            }
            Went::Neither(why) => {
                self.unchanged = self.unchanged.saturating_add(1);
                if look.differing != 0 {
                    self.left.push(id);
                }
                let mut row = json!({"id": id.0, "state": look.state.key(), "action": "none", "changed": [], "left": names(look.differing)});
                if let Some(why) = why {
                    row["why"] = json!(why);
                }
                let mut stamp = look.stamp.clone();
                if self.how.give_up(&mut stamp, &look.prints) {
                    row["problem"] = json!(EmbeddedProblem::Held.key());
                    row["why"] = json!(reasons::OTHERWISE);
                    if let Some(now) = s.catalog.photo(id).cloned() {
                        record(s, &now, stamp);
                    }
                }
                self.row(row);
            }
        }
        true
    }

    /// Records that a photo's file could not be read, and why.
    fn unread(&mut self, s: &mut Session, work: &Work, problem: EmbeddedProblem, why: &str, standing: bool) {
        let How { mode, confirm, mask, .. } = self.how;
        let prints = work.catalog.prints();
        // (what a link leads to is not compared, so for a check it is a file that can't be read)
        let problem = if problem == EmbeddedProblem::Linked && !mode.writes() { EmbeddedProblem::Unreadable } else { problem };
        // the baseline stays: the file may be back, or readable, the next time
        let mut stamp = EmbeddedStamp::failed(work.photo.embedded.as_ref(), problem);
        if confirm && mode.writes() {
            // (a failure that passes ends an earlier refusal too: the change waits again)
            stamp.set_refused(if standing { embedded_fold(&prints, mask) } else { 0 });
        }
        let state = stamp.state(&prints, mask);
        record(s, &work.photo, stamp);
        self.stands(work.id, state);
        self.failed.push(work.id);
        let mut row = json!({"id": work.id.0, "state": state.key(), "why": why});
        if mode.writes() {
            row["problem"] = json!(problem.key());
        }
        self.row(row);
    }

    /// Records what came of writing into the file of photo `id`, or without `confirm` only says what would. The categories
    /// in `unwritable` are held as they are.
    fn written_into_file(&mut self, s: &mut Session, id: PhotoId, look: &Look, made: std::result::Result<Made, Refusal>, unwritable: u16) {
        let How { confirm, mask, .. } = self.how;
        let Made { wrote, held, after, file } = match made {
            Ok(made) => made,
            Err(refusal) => {
                self.left.push(id);
                if confirm {
                    self.failed.push(id);
                    self.keep_refusal(s, id, look, &refusal);
                }
                let mut row = json!({
                    "id": id.0,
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
        let held = held | unwritable;
        let wrote = if after.is_some() { wrote } else { 0 };
        let left = look.differing & !wrote & !held;
        if after.is_some() {
            self.to_write = self.to_write.saturating_add(1);
            if confirm {
                self.written = self.written.saturating_add(1);
            }
        } else {
            self.unchanged = self.unchanged.saturating_add(1);
        }
        if (left | held) != 0 {
            self.left.push(id);
        }
        if held != 0 {
            self.held.push(id);
        }
        let mut row = json!({
            "id": id.0,
            "state": look.state.key(),
            "action": if after.is_some() { "write" } else { "none" },
            "changed": names(wrote),
            "left": names(left),
        });
        if held != 0 {
            row["held"] = json!(names(held));
        }
        if confirm {
            // the new baseline: the two sides agree on what was written
            let mut stamp = match &after {
                Some(after) => EmbeddedStamp::observed(Some(&look.stamp), &look.catalog, after),
                None => look.stamp.clone(),
            };
            // (a file the app has replaced because it was asked to is the photo's)
            if file.is_some() {
                stamp.attach();
            }
            if held != 0 {
                stamp.problem = Some(EmbeddedProblem::Held);
                stamp.set_refused(embedded_fold(&look.prints, mask));
            } else {
                // (the write went through, or found nothing to do: nothing stands against it)
                stamp.problem = None;
                stamp.set_refused(0);
            }
            if self.how.give_up(&mut stamp, &look.prints) {
                row["problem"] = json!(EmbeddedProblem::Held.key());
                row["why"] = json!(reasons::OTHERWISE);
            }
            match file {
                Some(file) => {
                    // at once, file by file: the file is replaced whatever becomes of the rest of the job
                    let mut ops = vec![Op::SetEmbeddedStamp { id, stamp: Some(stamp) }];
                    let sha1 = file.sha1.clone().filter(|_| s.catalog.photo(id).is_some_and(|p| crate::cmd::convert::takes_sha1(p)));
                    let named = sha1.is_some();
                    ops.extend(sha1.map(|sha1| Op::SetSha1 { id, sha1: Some(sha1) }));
                    let twins = self.twins.get(&id).map_or(&[][..], Vec::as_slice);
                    let family = describe_rewritten(&s.catalog, id, twins, &file, &mut ops);
                    let record = Op::Batch { ops };
                    // (saved below, before the command ends: kept here for the report of what it changed)
                    s.saved_early.push(record.clone());
                    let applied = s.apply_system(record);
                    if applied.is_ok() {
                        forget_older_stamps(s, id);
                        if named {
                            crate::cmd::convert::queue_link_check(s, &[id]);
                        }
                    }
                    // saved before the next file is touched, so that a command or an app that is cut off keeps it
                    let saved = applied.and_then(|()| s.save_file_record());
                    // (a command that waits for the log has it on disk now; else it is asked after before the next file)
                    if saved.is_err() || !s.wait_for_catalog_log {
                        s.embedded_run.unconfirmed = s.live_seq();
                        self.unconfirmed = saved.is_ok().then_some(id);
                    }
                    if let Err(e) = saved {
                        log::warn!("photo {}: its image file was written, but the catalog's record of it was not saved: {e}", id.0);
                        row["why"] = json!(format!("{} {e}", reasons::NOT_RECORDED));
                        self.unrecorded = true;
                    }
                    for id in family {
                        s.media.forget(id);
                    }
                }
                None => {
                    if let Some(now) = s.catalog.photo(id).cloned() {
                        record(s, &now, stamp);
                    }
                }
            }
        }
        self.row(row);
    }

    /// Records why the file of photo `id` was not written. A standing reason takes the photo off what waits to be
    /// written until its catalog values change; a failure that passes is recorded as no such reason, and ends one from
    /// an earlier try, so the change waits.
    fn keep_refusal(&self, s: &mut Session, id: PhotoId, look: &Look, refusal: &Refusal) {
        let Some(now) = s.catalog.photo(id).cloned() else { return };
        let mut stamp = match refusal.problem {
            Some(problem) => EmbeddedStamp::failed(Some(&look.stamp), problem),
            None => match &now.embedded {
                Some(stamp) => stamp.clone(),
                None => return,
            },
        };
        // (a failure that passes ends an earlier refusal too: the write was tried again, so the change waits again)
        stamp.set_refused(if refusal.standing { embedded_fold(&look.prints, self.how.mask) } else { 0 });
        record(s, &now, stamp);
    }

    /// Says what a read takes over from the file of photo `id`, and with `confirm` keeps its `ops` for
    /// [`EmbeddedJob::finish`]: those of the categories in `wanted` but for the `held` ones, which leave it as `after`.
    #[allow(clippy::too_many_arguments)]
    fn read_into_catalog(&mut self, s: &mut Session, id: PhotoId, look: &Look, wanted: u16, mut ops: Vec<Op>, after: &Photo, held: u16) {
        let left = look.differing & !wanted;
        let read = wanted & !held;
        // (taking a value over can change nothing: the catalog may already hold it as well as it can)
        let changes = !ops.is_empty();
        if changes {
            self.to_read = self.to_read.saturating_add(1);
        } else {
            self.unchanged = self.unchanged.saturating_add(1);
        }
        if (left | held) != 0 {
            self.left.push(id);
        }
        if held != 0 {
            self.held.push(id);
        }
        let changed = if changes { names(read) } else { Vec::new() };
        let mut row = json!({
            "id": id.0,
            "state": look.state.key(),
            "action": if changes { "read" } else { "none" },
            "changed": changed,
            "left": names(left),
        });
        if held != 0 {
            row["held"] = json!(names(held));
        }
        self.row(row);
        if !self.how.confirm || read == 0 {
            return;
        }
        // the record with the stamp of this look, which Undo brings back
        let Some(photo) = s.catalog.photo(id).cloned() else { return };
        let now = s.catalog.embedded_snapshot(after);
        let mut stamp = EmbeddedStamp::observed(Some(&look.stamp), &now, &look.file.snapshot);
        settle(&mut stamp, read, &now.prints(), &look.file.snapshot.prints());
        if changes {
            // (values taken from the file because they were asked for: it is the photo's)
            stamp.attach();
            ops.push(Op::SetEmbeddedStamp { id, stamp: Some(stamp) });
            self.reads.push(Reading { id, photo, ops });
        } else {
            // no value to undo: bookkeeping, as a check's, and what stands against a write goes on standing
            stamp.problem = look.stamp.problem;
            record(s, &photo, stamp);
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
            self.failed.push(r.id);
            // (its row said it would be read; past the rows that are listed there is none)
            if let Some(row) = self.rows.iter_mut().find(|row| row.get("id").and_then(Value::as_u64) == Some(r.id.0)) {
                *row = json!({"id": r.id.0, "error": reasons::PHOTO_CHANGED});
            }
        }
        if !ops.is_empty() {
            // (a catalog edit like any other: automatic sidecar writes follow it)
            s.commit(READ_LABEL, Op::Batch { ops })?;
        }
        Ok(read)
    }

    /// The photos behind the numbers of the result: those in each state, those left as they are, held back and failed, and
    /// those of the whole catalog that wait to be written.
    fn groups_json(&self, s: &Session) -> Value {
        let ids = |photos: &[PhotoId]| json!(photos.iter().map(|id| id.0).collect::<Vec<u64>>());
        let mask = s.embedded.mask();
        let pending: Vec<PhotoId> = s.catalog.photos().filter(|photo| s.catalog.embedded_pending(photo, mask)).map(|photo| photo.id).collect();
        let states = STATES.iter().map(|state| state.key()).zip(&self.states);
        let others = [("left", &self.left), ("held", &self.held), ("failed", &self.failed), ("pending", &pending)];
        Value::Object(states.chain(others).map(|(key, photos)| (key.to_string(), ids(photos))).collect())
    }

    /// Ends the job: `{command, preview, total, done, cancelled, ids, counts, photos, truncated, pending}` (`pending` are
    /// the photos of the whole catalog that wait to be written now). All but a check add
    /// `plan`: `{read?, write?, left, differing}`, and with `confirm` commit what was read (that of a stopped job too)
    /// and add `{read?, written?, unchanged?, held, failed}`; files were written as the job went. It must therefore run
    /// inside a command.
    /// With `groups` the ids behind the numbers are added ([`EmbeddedJob::groups_json`]).
    pub fn finish(mut self, s: &mut Session) -> Result<Value> {
        // (one that was stopped can still have a file in hand, which is given up here)
        if self.hand.is_some() {
            self.cancelled = true;
            self.wind_up(s, Duration::ZERO);
            if let Some(rest) = self.park() {
                s.embedded_run.late.push(rest);
            }
        }
        let read = self.commit_reads(s)?;
        let (total, done) = (self.total(), self.done());
        let ids: Vec<u64> = self.ids.iter().map(|id| id.0).collect();
        let mut result = json!({
            "command": self.command,
            "preview": self.how.mode != Mode::Check && !self.how.confirm,
            "total": total,
            "done": done,
            "cancelled": self.cancelled,
            "ids": ids,
            "counts": counts_json(&self.states.each_ref().map(Vec::len)),
            "photos": self.rows,
            "truncated": self.truncated,
            "pending": s.embedded_pending().0,
        });
        if self.groups {
            result["groups"] = self.groups_json(s);
        }
        if self.how.mode == Mode::Check {
            return Ok(result);
        }
        let reads = matches!(self.how.mode, Mode::ToCatalog | Mode::Newer);
        result["plan"] = json!({"left": self.left.len(), "differing": self.differing});
        if reads {
            result["plan"]["read"] = json!(self.to_read);
        }
        if self.how.mode.writes() {
            result["plan"]["write"] = json!(self.to_write);
        }
        if self.how.confirm {
            if reads {
                result["read"] = json!(read);
            }
            if self.how.mode.writes() {
                result["written"] = json!(self.written);
                result["unchanged"] = json!(self.unchanged);
            }
            result["held"] = json!(self.held.len());
            result["failed"] = json!(self.failed.len());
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
    s.take_late_words(Duration::ZERO);
    if s.embedded_run.job.is_some() {
        return Err(bad(command, "metadata in image files is already being worked on: let it finish, or stop it in the activity stack"));
    }
    let mut job = EmbeddedJob::plan(s, command, mode, p)?;
    // (a job with no file to read ends at once: there is nothing to pump)
    if background && !job.items.is_empty() {
        let total = job.total();
        job.worker = Worker::start();
        s.embedded_run.job = Some(job);
        return Ok(json!({"started": true, "total": total}));
    }
    if job.how.replaces() && !job.items.is_empty() {
        if crate::disk_delete::running(s) {
            return Err(bad(command, crate::disk_delete::STILL_RUNNING));
        }
        // a file of a job that was stopped can still be being replaced: this call does not start another beside it
        if !(s.embedded_run.gate.free_within(PATIENCE) && s.take_late_words(PATIENCE)) {
            return Err(bad(command, "an image file is still being written by work that was stopped: try again when its drive answers"));
        }
    }
    while job.step(s, Duration::ZERO) != Step::Over {}
    job.finish(s)
}

/// Most photos one call of [`stamp_some`] looks at, and most it gives a baseline.
const WALK: usize = 20_000;
const STAMPS: usize = 500;

#[cfg(test)]
thread_local! {
    /// Tests: [`WALK`] and [`STAMPS`] for the calls of this thread.
    pub(crate) static STAMP_LIMITS: std::cell::Cell<Option<(usize, usize)>> = const { std::cell::Cell::new(None) };
}

fn stamp_limits() -> (usize, usize) {
    #[cfg(test)]
    if let Some(limits) = STAMP_LIMITS.with(std::cell::Cell::get) {
        return limits;
    }
    (WALK, STAMPS)
}

/// Whether edits to photos that were never checked are kept track of, so that they wait to be written: while pending
/// changes are to be written when quitting, and always where there are files but no quit that could write them, as the
/// option is not offered there and Write Pending Metadata Now has to find them all the same.
fn lazy(s: &Session) -> bool {
    s.host.has_files().is_ok() && (s.embedded.write_on_close || s.host.writes_when_quitting().is_err())
}

/// Whether a category has no catalog print to tell a later edit by.
fn lacks_baseline(stamp: Option<&EmbeddedStamp>) -> bool {
    // (a detached record is given none: its photo's changes are not to wait)
    stamp.is_none_or(|stamp| !stamp.is_detached() && (0..EMBEDDED_CATEGORIES.len()).any(|c| stamp.catalog.get(c).copied().unwrap_or(0) == 0))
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

/// Whether photo `p`, which an import adds or takes out of a browsed folder, will wait for its changes to be written.
fn will_wait(s: &Session, p: &Photo) -> bool {
    let takes_part = match p.embedded_unsupported() {
        None => true,
        Some("browsed") => p.format == "JPEG" && p.preview_only.is_none() && matches!(p.source, lcc_catalog::Source::File { .. }),
        Some(_) => false,
    };
    lazy(s) && takes_part
}

/// While edits to unchecked photos are kept track of ([`lazy`]): the baseline of a photo an import is about to add, so
/// that what the import itself gives it (an XMP sidecar's values, a metadata preset, keywords) waits like an edit. `p`
/// holds what the probe read of its file and nothing else yet, `xmp` is the file's own packet, where the import reads that, and
/// `orientation` what the file states. Only the catalog's half of a baseline, as [`stamp_some`] gives: it counts once the
/// file is seen to say the same.
pub(crate) fn baseline_of_new(
    s: &Session,
    p: &Photo,
    xmp: Option<&str>,
    orientation: Option<lcc_geom::Orientation>,
    now: &str,
) -> Option<EmbeddedStamp> {
    if !will_wait(s, p) {
        return None;
    }
    let mut read = p.clone();
    // (read as the import reads it when there is no sidecar beside the file; a packet it can't read gives nothing there)
    if let Some(sc) = xmp.and_then(|x| crate::sidecar::parse_sidecar(x, crate::crs::Target::for_photo(p)).ok()) {
        let sc = crate::sidecar::SidecarData { orientation: orientation.or(sc.orientation), develop: None, ..sc.resolve_label(&s.catalog) };
        crate::sidecar::merge_into(&mut read, &sc, now);
    }
    Some(EmbeddedStamp::provisional(&s.catalog.embedded_snapshot(&read).prints()))
}

/// [`baseline_of_new`] for the browsed photo `p` that an import takes into the library, as it is before the import adds
/// anything to it. `None` when it needs none, or has one from when it was browsed.
pub(crate) fn baseline_of_joining(s: &Session, p: &Photo) -> Option<EmbeddedStamp> {
    (will_wait(s, p) && lacks_baseline(p.embedded.as_ref())).then(|| with_baseline(p.embedded.as_ref(), &s.catalog.embedded_snapshot(p).prints()))
}

/// While edits to unchecked photos are kept track of ([`lazy`]): gives photos that have none a baseline of what the catalog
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
    let (most_walked, most_stamped) = stamp_limits();
    for p in s.catalog.photos_from(PhotoId(from)) {
        if walked >= most_walked || ops.len() >= most_stamped {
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

/// `photo.embeddedMetadataPump`: gives some photos a baseline while they need one (`stamp_some`), then works on the
/// background job for about `budgetMs`, and ends it when the last photo is done or its row was stopped. It waits for the
/// job's thread for what is left of that time: with none it only takes in what is there, at most one photo.
pub fn pump(s: &mut Session, p: &Value) -> Result<Value> {
    let budget = Duration::from_millis(p.get("budgetMs").and_then(Value::as_u64).unwrap_or(10).min(1000));
    s.take_late_words(Duration::ZERO);
    // (not once a read has gathered something: it takes over nothing for a photo whose record changed since)
    let stamping = s.embedded_run.job.as_ref().is_none_or(|job| job.reads.is_empty()) && stamp_some(s);
    let Some(mut job) = s.embedded_run.job.take() else {
        return Ok(match (stamping, s.embedded_run.late.is_empty()) {
            (true, _) => json!({"running": false, "stamping": true}),
            // (a file of a stopped job is still being replaced: the caller asks again, in its own time)
            (false, false) => json!({"running": false, "waiting": true}),
            (false, true) => json!({"running": false}),
        });
    };
    let began = web_time::Instant::now();
    // (the job is out of the session while it works, so a panic below drops it and its row)
    let more = loop {
        match job.step(s, budget.saturating_sub(began.elapsed())) {
            Step::Over => break false,
            Step::Waits => break true,
            Step::Did if began.elapsed() >= budget => break true,
            Step::Did => {}
        }
    };
    if more {
        let status = json!({"running": true, "done": job.done(), "total": job.total()});
        s.embedded_run.job = Some(job);
        return Ok(status);
    }
    Ok(json!({"running": false, "result": job.finish(s)?}))
}

/// Why files are not moved.
fn still_writing() -> crate::EngineError {
    crate::EngineError::Other("metadata is still being written into an image file: try again when its drive answers".into())
}

impl Session {
    /// Work on image-file metadata started with `background: true` has not ended yet.
    pub fn embedded_job_running(&self) -> bool {
        self.embedded_run.job.is_some()
    }

    /// A frontend calls the pump (`photo.embeddedMetadataPump`) while this is true (the caller repeats it): for a job,
    /// or because the catalog changed and photos new to it may need a baseline.
    pub fn embedded_wants_pump(&self) -> bool {
        self.embedded_run.job.is_some()
            || !self.embedded_run.late.is_empty()
            || (lazy(self) && self.embedded_run.stamped_at != Some(self.catalog.revision))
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

    /// Stop and drop the running job, without waiting for the file in hand: it is not replaced any more, unless that has
    /// begun. What was already written is recorded, and so is the file that was being replaced once the word on it comes
    /// (the pump, and closing the library, take it in); what a read had gathered is not taken over.
    pub fn embedded_stop(&mut self) {
        if let Some(mut job) = self.embedded_run.job.take()
            && let Some(rest) = job.park()
        {
            self.embedded_run.late.push(rest);
        }
    }

    /// After an undo or redo, `applied`, that pointed photos at other files: what each one's file is to it is judged again
    /// ([`file_at`]), as the step may hold a record from before the file was written, or none, while the photo has one of
    /// the other file. A file that is not there leaves the record as the step left it.
    pub(crate) fn recheck_repointed(&mut self, applied: &Op) {
        for id in relinked(applied) {
            let Some(photo) = self.catalog.photo(id).cloned() else { continue };
            let Some(path) = crate::sidecar::file_path(&photo) else { continue };
            let op = match file_at(&self.catalog, &photo, path) {
                None | Some(FileIs::Photos) => None,
                Some(FileIs::OtherForm(_)) => repoint_op(&self.catalog, &photo, path),
                Some(FileIs::Unrecognised) => detach_op(&photo),
            };
            let Some(op) = op else { continue };
            if matches!(&op, Op::SetEmbeddedStamp { stamp, .. } if *stamp == photo.embedded) {
                continue;
            }
            if let Err(e) = self.apply_system(op) {
                log::warn!("photo {}: the record of its image file's metadata was not checked again: {e}", id.0);
            }
        }
    }

    /// Of the photos `ids`, those whose changes wait to be written into their files.
    pub(crate) fn waiting_among(&self, ids: impl IntoIterator<Item = PhotoId>) -> Vec<PhotoId> {
        let mask = self.embedded.mask();
        ids.into_iter().filter(|id| self.catalog.photo(*id).is_some_and(|p| self.catalog.embedded_pending(p, mask))).collect()
    }

    /// How many of `waited` ([`Session::waiting_among`]) wait no longer.
    pub(crate) fn no_longer_waiting(&self, waited: &[PhotoId]) -> usize {
        waited.len().saturating_sub(self.waiting_among(waited.iter().copied()).len())
    }

    /// Saves the record of a file that was just replaced, as a command does what it changed when it ends: with
    /// [`Session::wait_for_catalog_log`] it is durable on return, else it is handed to the log's thread
    /// ([`EmbeddedJob::await_record`] then waits for that before the next file).
    fn save_file_record(&mut self) -> Result<()> {
        self.persist()?;
        if self.wait_for_catalog_log { self.flush_catalog() } else { Ok(()) }
    }

    /// Takes in what stopped jobs' drives said of the files they were replacing, waiting at most `patience`; `false` when a
    /// word is still out.
    pub(crate) fn take_late_words(&mut self, patience: Duration) -> bool {
        let began = web_time::Instant::now();
        for mut job in std::mem::take(&mut self.embedded_run.late) {
            if job.hear(self, patience.saturating_sub(began.elapsed())).is_none() {
                self.embedded_run.late.push(job);
            }
        }
        self.embedded_run.late.is_empty()
    }

    /// Records what came of the files whose replace has begun, waiting at most `patience` for the drive's word: the one the
    /// job has in hand, and those of jobs that are over. `false` when a word is still out. A file that has not begun is
    /// called off (the job looks at it again). For before the records of these photos change or go.
    pub(crate) fn record_replaced_files(&mut self, patience: Duration) -> bool {
        // (a catalog an internal error left half changed takes nothing in)
        if self.catalog.is_suspect() {
            return true;
        }
        let began = web_time::Instant::now();
        let mut heard = true;
        if let Some(mut job) = self.embedded_run.job.take() {
            if job.hand.as_ref().is_some_and(|hand| !hand.permit.withdraw()) {
                heard = job.hear(self, patience).is_some();
            }
            self.embedded_run.job = Some(job);
        }
        self.take_late_words(patience.saturating_sub(began.elapsed())) && heard
    }

    /// Before the photos `of` says yes to are taken out of the library or pointed at other files: what came of a file of
    /// theirs whose replace has begun is recorded, while their records are as it found them. One that has not begun is
    /// called off. An error, with nothing to be done to them, when the drive does not answer.
    pub(crate) fn record_embedded_write_of(&mut self, of: impl Fn(PhotoId) -> bool) -> Result<()> {
        let holds = |s: &Session| s.embedded_run.job.iter().chain(&s.embedded_run.late).any(|job| job.replaces_for(&of));
        if !holds(self) {
            return Ok(());
        }
        self.record_replaced_files(PATIENCE);
        if holds(self) { Err(still_writing()) } else { Ok(()) }
    }

    /// [`Session::record_embedded_write_of`] for the photos an undo or redo step `op` takes away or points at a file.
    pub(crate) fn record_embedded_write_before(&mut self, op: &Op) -> Result<()> {
        let mut ids = relinked(op);
        let mut pending = vec![op];
        while let Some(op) = pending.pop() {
            match op {
                Op::RemovePhoto { id } => {
                    ids.insert(*id);
                }
                Op::Batch { ops } => pending.extend(ops),
                _ => {}
            }
        }
        if ids.is_empty() { Ok(()) } else { self.record_embedded_write_of(|id| ids.contains(&id)) }
    }

    /// Before files are moved, renamed or deleted: the file the background job has in hand is not replaced any more, so
    /// that the new one can't land at an old name, and its photo is looked at again afterwards. A replace that has begun,
    /// be it of a job or library that is gone, is waited for and recorded, while its record is still where the file is; an
    /// error, with nothing to be moved, when it does not end.
    pub(crate) fn settle_embedded_write(&mut self) -> Result<()> {
        self.call_off_embedded_write(|_| true);
        let done = self.embedded_run.gate.free_within(PATIENCE) && self.record_replaced_files(PATIENCE);
        if done { Ok(()) } else { Err(still_writing()) }
    }

    /// The same before a whole folder is renamed or moved: a new file that is being written beside an original would go
    /// along with the folder, and could not be taken away afterwards. The work that was given up is waited for until its
    /// file is gone.
    pub fn settle_embedded_folders(&mut self) -> Result<()> {
        self.call_off_embedded_write(|_| true);
        let done = self.embedded_run.gate.clear_within(PATIENCE) && self.record_replaced_files(PATIENCE);
        if done { Ok(()) } else { Err(still_writing()) }
    }

    /// The app is about to end: stops the job, and gives work that was given up until `timeout` to take the new file away
    /// it was writing beside an original. `false` when one may be left there, as on a drive that does not answer.
    pub fn embedded_files_done(&mut self, timeout: Duration) -> bool {
        self.embedded_stop();
        let began = web_time::Instant::now();
        let clear = self.embedded_run.gate.clear_within(timeout);
        if !self.take_late_words(timeout.saturating_sub(began.elapsed())) {
            log::warn!("an image file was still being replaced: what came of it is not recorded, and the next check says how it stands");
        }
        clear
    }

    /// The file the background job has in hand is not replaced any more, if it is one of a photo `of` says yes to and that
    /// has not begun.
    pub(crate) fn call_off_embedded_write(&self, of: impl Fn(PhotoId) -> bool) {
        if let Some(hand) = self.embedded_run.job.as_ref().and_then(|job| job.hand.as_ref()).filter(|hand| of(hand.id)) {
            hand.permit.withdraw();
        }
    }

    /// For tests: work on image files waits at `stage` from now on, as if the drive did not answer (`None`: it goes on).
    #[doc(hidden)]
    pub fn hold_embedded_work(&self, stage: Option<Stage>) {
        self.embedded_run.gate.held.store(stage.map_or(0, |stage| stage as u8), Ordering::Relaxed);
    }

    /// For tests: how often work on a file had to wait for another to be replaced.
    #[cfg(test)]
    pub(crate) fn embedded_turns_queued(&self) -> usize {
        self.embedded_run.gate.queued.load(Ordering::Relaxed)
    }

    /// For tests: the files whose work waits there now.
    #[doc(hidden)]
    pub fn embedded_work_held(&self) -> usize {
        self.embedded_run.gate.waiting.load(Ordering::Relaxed)
    }
}

/// What no call of the app reaches; the rest is in `tests_embedded_sync.rs`.
#[cfg(test)]
mod tests {
    use super::*;

    fn photo() -> Photo {
        let source = lcc_catalog::Source::File { path: "photo.jpg".into() };
        Photo::new(PhotoId(1), source, "photo.jpg", "JPEG", 8, 8, "2026-12-06T00:00:00Z")
    }

    /// The last net before a file is replaced: a new file that says something else in a category that was not written is
    /// refused. No file was found that gets there, so the look at the old one is made to differ.
    #[test]
    fn a_write_that_would_change_what_was_not_asked_for_is_refused() {
        let img = lcc_raster::Rgba8::from_fn(8, 8, |x, y| [x as u8, y as u8, 0, 255]);
        let xmp = lcc_meta::write_xmp(&lcc_meta::Metadata { title: Some("Before".into()), ..Default::default() }, None);
        let meta = lcc_codecs::EncodeMeta { xmp: Some(&xmp), ..Default::default() };
        let bytes = lcc_codecs::encode_jpeg(&lcc_codecs::EncodeImage::rgba8(&img), 90, Default::default(), &meta).unwrap();
        let mut p = photo();
        p.meta.title = "After".into();
        let labels = LabelNames::default();
        let head = jpeg_head(&mut bytes.as_slice(), HEAD_SPAN, HEAD_STEPS).unwrap();
        let catalog = EmbeddedSnapshot::of(&p, None);
        let write = |caption: &str| {
            let mut file = file_side(&head, &p, &labels).unwrap();
            file.snapshot.caption = caption.into();
            let look = Look {
                prints: catalog.prints(),
                catalog: catalog.clone(),
                head: head.clone(),
                file,
                stamp: EmbeddedStamp::default(),
                state: EmbeddedState::Unknown,
                differing: bit(TITLE),
            };
            prepare(&bytes, &p, &labels, &look, bit(TITLE), lcc_catalog::embedded_state::EMBEDDED_ALL, false)
        };
        assert!(write("").is_ok_and(|made| made.new.is_some()), "the title alone goes in");
        let refused = write("a caption the write would take away").err().unwrap();
        assert_eq!((refused.problem, refused.standing), (Some(EmbeddedProblem::Held), true), "{}", refused.why);
        assert_eq!(refused.why, format!("{} caption", reasons::ALSO_CHANGES));
    }

    /// A property the packet's writer puts in for a category is one the category owns: any other would be merged into
    /// the original and never be taken out again.
    #[test]
    fn what_a_category_puts_into_a_packet_is_what_it_owns() {
        let mut p = photo();
        p.rating = 3;
        p.flag = Flag::Pick;
        p.label = Some(lcc_catalog::ColorLabel::Red);
        p.meta.title = "Title".into();
        p.meta.caption = "Caption".into();
        p.meta.creator = "Ada".into();
        p.meta.copyright = "(c) Ada".into();
        p.meta.copyright_status = lcc_catalog::CopyrightStatus::Copyrighted;
        p.meta.keywords = vec!["Animals|Dog".into()];
        p.meta.gps = Some((51.5, -0.125));
        let rect = lcc_meta::Rect { x0: 0.1, y0: 0.1, x1: 0.4, y1: 0.5 };
        p.meta.regions = vec![lcc_meta::Region { rect, kind: lcc_meta::RegionKind::Face, name: Some("Ada".into()), description: None }];
        let stated = |wanted: u16, stars: bool| -> Vec<String> {
            let packet = fresh_packet(&p, &LabelNames::default(), wanted, stars);
            lcc_meta::parse_xmp(&packet).unwrap().values.into_keys().collect()
        };
        assert_eq!(stated(0, false), Vec::<String>::new(), "nothing comes with every packet");
        assert_eq!(stated(0, true), ["xmp:Rating"]);
        for (c, owned) in OWNED.iter().enumerate() {
            let names = stated(bit(c), false);
            assert!(!names.is_empty(), "{}: the fixture states nothing", EMBEDDED_CATEGORIES[c]);
            assert!(names.iter().all(|name| owned.contains(&name.as_str())), "{}: {names:?}", EMBEDDED_CATEGORIES[c]);
        }
    }

    /// Whoever took a permit back does not wait for a new file, so none may be begun.
    #[test]
    fn a_permit_taken_back_gives_no_leave_to_make_a_new_file() {
        let gate = Arc::new(Gate::default());
        let kept = Permit::new(&gate);
        let staged = kept.stage();
        assert!(staged.is_some() && !gate.clear_within(Duration::ZERO));
        drop(staged);
        let taken = Permit::new(&gate);
        assert!(taken.withdraw());
        let refused = taken.stage();
        assert!(refused.is_none() && gate.clear_within(Duration::ZERO));
    }
}
