//! Synchronize Folder: bring a folder of the library up to date with what is on disk, as
//! Lightroom Classic's Synchronize Folder does.
//!
//! A [scan](scan_with) compares the folder (and the folders inside it) with the library and finds
//! three kinds of change, touching nothing:
//!
//! - **new** files: supported files the library doesn't have, by path or by content (the import
//!   scan's duplicate rules, [`crate::import::scan_with`]);
//! - **missing** photos: library photos in the folder whose file is gone (the Missing Photos rule,
//!   [`crate::cmd::missing::checked_path`]);
//! - **metadata** updates: photos whose XMP sidecar file was saved after the photo came into the
//!   library or was last edited here (and, for a photo the library has read the sidecar of or
//!   written it for, is no longer the file the library last had), and says something the library
//!   doesn't: anything a read of it would change ([`crate::sidecar::carried`]: rating, flag,
//!   label, metadata, capture time, develop settings, quality and culling scores, a clip's trim and
//!   poster). Reading one makes the sidecar win, as Read Metadata from File does. Embedded XMP in
//!   a raw is not a sidecar and is not looked at.
//!
//! [`synchronize`] then imports the new files (in place), relinks the moved photos, moves the
//! missing photos to Recently Deleted and reads the metadata updates — each only when chosen — as
//! one undo step. It runs in halves ([`SyncJob`]) so that, in the app, every file it reads is
//! read on a worker thread (a sidecar's stat taken there too, before it is read) and only the
//! catalog changes happen on the UI thread — with what every command does after them there: the
//! library's durable save and, with XMP auto-write on, the sidecars of the photos the run
//! imported (not of those it read a sidecar onto: that would add the library's `lc:settings` to
//! another app's `crs:` settings, issue #934).
//!
//! Metadata updates are read in one of two ways ([`SyncChoice`]). `read_metadata` takes every one
//! (the sidecar wins over what the library holds; the photos whose own unsynced changes it
//! replaced are in [`SyncReport::replaced`]) but one kind: a photo in conflict whose sidecar is dated before
//! it came in or its develop settings were last edited stays one ([`SyncReport::conflicts`]). A later
//! rating or title change is not dated, so a sidecar saved before it is still read. `auto_read` is the library's automatic read
//! (`photo.autoReadMetadata`, run by [`SyncCommit::finish`]): a sidecar another app changed while
//! the photo stood still here is read, one changed in both places is a conflict, and what is left
//! alone is named, typed, in [`SyncReport::skipped`]. The command (`folder.synchronize`) asks for
//! the second when `readMetadata` is not given and `library.xmpPreferences autoRead` is on; the
//! app's Synchronize dialog asks for the first only when its box is ticked, and never for the
//! second (the dialog shows the person's own choices).
//!
//! The scan runs without the session ([`SyncInput`] + [`scan_with`]), so the app can run it on a
//! worker thread: a folder on a sleeping network share must never stall a frame.
//!
//! Limits of telling an update from a sidecar that is merely older:
//! - a sidecar the library itself wrote or read (it holds a [`lcc_catalog::XmpStamp`] of it) is an
//!   update only once another app saved it again, whatever the library has changed since (its
//!   rating, its scores…); a photo with no stamp has only the dates to go by:
//! - the library records when a photo came in and when its develop settings last changed, not
//!   when its rating, flag, label, metadata or scores did: a sidecar another app saved, followed
//!   by such a change made here, on a photo the library holds no stamp for, is listed as an
//!   update, and reading it puts the older value back. That is why the explicit read is never the
//!   default, and why the automatic read leaves a photo with no stamp alone
//!   ([`SyncSkipWhy::NoRecord`]);
//! - plug-in custom fields in a sidecar are read with it but not compared (they live in the
//!   plug-ins' own data): a sidecar whose only change is one is not listed;
//! - a field another app emptied or removed is no update: a sidecar that says nothing of a field
//!   (an absent property, which is also what an app that never knew it writes) leaves the
//!   library's value, so it does not differ;
//! - times are compared as the clock the session runs with; headless sessions (CLI, MCP) start
//!   with a fixed clock, so their own times say little;
//! - a sidecar is found as Read Metadata from File finds it, including the other naming
//!   scheme's file (`IMG_1.xmp` for `IMG_1.JPG` beside `IMG_1.CR3`) but not one it would refuse
//!   as another file's (the raw's `IMG_1.xmp` for its JPEG: [`crate::sidecar::StemClaim`]).
//!
//! The walk for new files stops at the import's limits on depth and entries (logged), or when the
//! scan is cancelled.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lcc_catalog::{Catalog, Filter, Op, Photo, PhotoId, Sort, Source};
use serde::Serialize;

use crate::import::{ImportCandidate, ImportMode, ImportOptions, ScanInput, ScanProgress};
use crate::media::ProbeInfo;
use crate::sidecar::SidecarNaming;
use crate::{EngineError, Result, Session};

/// The largest XMP sidecar read when looking for metadata updates; a bigger one is skipped.
const MAX_SIDECAR_BYTES: u64 = 16 * 1024 * 1024;

/// How far a scan is: the folders and files listed so far (the walk, which comes first and on a
/// network share can take minutes), the folder's files probed ([`ScanProgress`], whose `cancel`
/// stops the whole scan, walk included) and the library's photos checked.
#[derive(Default)]
pub struct SyncProgress {
    pub files: ScanProgress,
    pub checked: std::sync::atomic::AtomicUsize,
    pub to_check: std::sync::atomic::AtomicUsize,
    /// Folders and files (photos or not) the walk has listed.
    pub folders_listed: std::sync::atomic::AtomicUsize,
    pub files_listed: std::sync::atomic::AtomicUsize,
    /// The walk is over (or there was nothing to walk).
    pub listed: std::sync::atomic::AtomicBool,
}

impl SyncProgress {
    /// (done, of how many), both halves together.
    pub fn counts(&self) -> (usize, usize) {
        use std::sync::atomic::Ordering::Relaxed;
        let done = self.files.done.load(Relaxed).saturating_add(self.checked.load(Relaxed));
        (done, self.files.total.load(Relaxed).saturating_add(self.to_check.load(Relaxed)))
    }

    /// While a scan lists the folder (before any file can be checked): the folders and files
    /// listed so far. `None` once the listing is over.
    pub fn listing(&self) -> Option<(usize, usize)> {
        use std::sync::atomic::Ordering::{Acquire, Relaxed};
        // (Acquire pairs with the Release store of `listed`: once the listing is seen to be
        // over, so is what was stored before it, and the counts that follow are the final ones)
        (!self.listed.load(Acquire)).then(|| (self.folders_listed.load(Relaxed), self.files_listed.load(Relaxed)))
    }
}

/// What a scan of a folder needs, taken from the session so it can run on a worker thread.
pub struct SyncInput {
    folder: String,
    scan: ScanInput,
    /// The library's photos in the folder.
    ids: Vec<PhotoId>,
    /// How the library names sidecars; how each photo's is named is worked out by the scan (a
    /// pass over the library, which the session's thread does not wait for).
    naming: SidecarNaming,
    /// The library as it is now (the one the scan looks files up in): for those photos, their
    /// sidecars' names and the colour label names a sidecar may use.
    labels: Arc<Catalog>,
}

/// What changed in a folder since it came into the library.
#[derive(Clone, Debug, Default, Serialize)]
pub struct FolderChanges {
    /// The folder, as asked for.
    pub path: String,
    /// Files to import.
    pub new: Vec<ImportCandidate>,
    /// Files whose content a photo already has (in the library under another path, or a file found
    /// earlier in this scan), each with that photo when it is in the library: imported only with
    /// [`SyncChoice::import_duplicates`].
    pub duplicates: Vec<ImportCandidate>,
    /// Supported files that couldn't be read.
    pub unreadable: Vec<ImportCandidate>,
    /// Photos whose file is gone.
    pub missing: Vec<FolderPhoto>,
    /// Photos whose sidecar has news.
    pub metadata: Vec<FolderPhoto>,
    /// Those of [`FolderChanges::metadata`] changed here too, with a sidecar dated before that edit: the explicit
    /// read leaves them as conflicts rather than put the older side over the newer.
    pub older_conflicts: Vec<u64>,
    /// Photos whose file was renamed or moved within the folder (found by its content).
    pub moved: Vec<FolderMoved>,
    /// The folder itself is not there (moved or renamed whole, or on a disk that isn't
    /// connected): nothing else is reported, rather than every photo as missing.
    pub offline: bool,
    /// The probes of the new files, kept for the import that follows.
    #[serde(skip)]
    probes: HashMap<String, ProbeInfo>,
    /// The folder's photos as the scan saw them: the scan is current while they are the same
    /// records (any change to one replaces it in the catalog).
    #[serde(skip)]
    seen: Vec<Arc<Photo>>,
}

/// A photo of the folder and its file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FolderPhoto {
    pub id: u64,
    pub path: String,
}

/// A photo whose file is now somewhere else in the folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FolderMoved {
    pub id: u64,
    pub from: String,
    pub to: String,
    /// The content hash the scan read at `to`. Synchronizing relinks only while the file there
    /// still has it: a scan of a big folder is confirmed minutes later, and a file put in its
    /// place by then is not the photo. `None` when the scan had no file probe, and then there is
    /// nothing to compare. Not part of the command's reply.
    #[serde(skip)]
    pub hash: Option<String>,
}

/// What [`synchronize`] does with the changes found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SyncChoice {
    pub import_new: bool,
    /// With `import_new`, the files whose content a photo already has come in too, as photos of
    /// their own ([`crate::import::ImportDefaults::import_duplicates`]).
    pub import_duplicates: bool,
    pub relink_moved: bool,
    pub remove_missing: bool,
    /// Read every metadata update (the sidecar wins).
    pub read_metadata: bool,
    /// Without `read_metadata`: the library's automatic read of the updates ([`SyncCommit::finish`]).
    pub auto_read: bool,
}

impl Default for SyncChoice {
    /// Lightroom Classic's defaults: import the new files (leaving out those whose content the
    /// library already has), leave the rest to be looked at; and photos whose file moved follow it
    /// (nothing is lost, and undo puts them back).
    fn default() -> Self {
        SyncChoice { import_new: true, import_duplicates: false, relink_moved: true, remove_missing: false, read_metadata: false, auto_read: false }
    }
}

/// What [`synchronize`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct SyncReport {
    pub imported: usize,
    pub relinked: usize,
    /// Relinked photos whose changes no longer wait to be written into their files: the file was not recognised as the
    /// photo's own.
    #[serde(rename = "noLongerWaiting")]
    pub no_longer_waiting: usize,
    pub removed: usize,
    /// Sidecars read onto photos, by either way of reading ([`SyncChoice`]).
    pub read: usize,
    /// (path or photo, why) for what couldn't be done: a file or a sidecar that could not be read, or the whole
    /// automatic read failing (the rest of the run is kept). What was left alone on purpose is no failure: [`skipped`](Self::skipped).
    pub failed: Vec<(String, String)>,
    /// What the run could not carry over whole, typed as an import's are ([`crate::import::ImportWarning`], `path` the file
    /// and `photo` its photo, from whichever way a sidecar was read): for a new file the import's own warnings, and for a
    /// sidecar read onto a photo everything [`crate::sidecar::SidecarData::read_warnings`] names: its saved develop settings
    /// that could not be read ([`crate::import::ImportWarningCode::SettingsUnreadable`]), a camera profile or
    /// foreign settings with no equivalent here, a Copy as DNG that was not made (the rest was applied).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<crate::import::ImportWarning>,
    /// Photos whose sidecar the automatic read left alone, each with the typed reason ([`SyncSkipWhy`]): the sidecar is
    /// still there, nothing was lost, and none of it is a failure.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<SyncSkipped>,
    /// The photos left as conflicts (changed here and in their sidecar): by the explicit read, those whose sidecar is
    /// older than the change here; by the automatic read, when it ran and got as far
    /// as telling; empty if it ran and found none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflicts: Option<Vec<u64>>,
    /// The photos whose own changes since they were last in step with their sidecar (changed in the library, or in both
    /// places) the explicit read replaced with what the sidecar says.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub replaced: Vec<u64>,
}

/// A photo whose sidecar the automatic read left alone, and why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SyncSkipped {
    pub id: u64,
    pub path: String,
    pub why: SyncSkipWhy,
}

/// Why the automatic read left a sidecar alone (a closed set: callers branch on it).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SyncSkipWhy {
    /// The library has no record of reading or writing this photo's sidecar ([`lcc_catalog::XmpStatus::Unknown`]), so it
    /// can't tell which side changed. Read Metadata from File takes it (the sidecar then wins).
    NoRecord,
    /// The photo was changed here since the last sync and the file is as the library last had it
    /// ([`lcc_catalog::XmpStatus::ChangedInCatalog`]): the sidecar is the older side. Save Metadata to File writes the library's.
    ChangedHere,
    /// The photo and the sidecar are as they were at the last sync ([`lcc_catalog::XmpStatus::InSync`]): nothing to read.
    InSync,
    /// The sidecar is empty or cut off (an app is still writing it); a later look reads it.
    Incomplete,
}

impl SyncSkipWhy {
    /// Why the automatic read leaves a photo in `status` alone; `None` for the two statuses it acts on (a change on disk is
    /// read, a change on both sides is a conflict).
    pub fn of(status: lcc_catalog::XmpStatus) -> Option<SyncSkipWhy> {
        use lcc_catalog::XmpStatus::{ChangedInCatalog, ChangedOnDisk, Conflict, InSync, Unknown};
        match status {
            Unknown => Some(SyncSkipWhy::NoRecord),
            ChangedInCatalog => Some(SyncSkipWhy::ChangedHere),
            InSync => Some(SyncSkipWhy::InSync),
            ChangedOnDisk | Conflict => None,
        }
    }
}

fn invalid(msg: impl Into<String>) -> EngineError {
    EngineError::Other(msg.into())
}

impl SyncInput {
    /// The scan of folder `path`: a folder the library holds photos in, not the startup disk. A
    /// whole disk or share, or a folder that holds disks (`/Volumes`, `/mnt`…), only with `disk`
    /// (as for Remove Disk from Library: its missing photos can be a whole disk's).
    pub fn new(s: &mut Session, path: &str, disk: bool) -> Result<SyncInput> {
        let path = path.trim();
        if path.is_empty() {
            return Err(invalid("missing `path`"));
        }
        if lcc_catalog::folders::is_startup_disk(path) {
            return Err(invalid("choose a folder, not the whole startup disk"));
        }
        let f = Filter { library_folder: Some(path.to_string()), ..Default::default() };
        let ids = s.catalog.query(&f, &Sort::default());
        if ids.is_empty() {
            return Err(invalid(format!("{path}: no photo in the catalog was imported from it")));
        }
        if !disk && (lcc_catalog::folders::is_disk_root(path) || crate::cmd::library::covers_other_disks(s, path, &ids)) {
            return Err(invalid(format!("{path} is a whole disk or holds disks: pass `disk: true` to synchronize it")));
        }
        let (scan, _) = ScanInput::new(s, &[path.to_string()]);
        let labels = scan.library();
        Ok(SyncInput { folder: path.to_string(), scan, ids, naming: s.xmp.naming, labels })
    }
}

/// Find what changed in the folder (see the module docs). Reads the disk, never the session.
///
/// Both halves wait on the disk (a network share answers each file slowly), so they run at once:
/// the look for new files (which probes them on its own threads) beside the checks of the
/// library's photos, which run on several threads too. Stops early when `progress.files.cancel`
/// is set.
pub fn scan_with(input: SyncInput, progress: &SyncProgress) -> FolderChanges {
    let SyncInput { folder, scan, ids, naming, labels } = input;
    let seen: Vec<Arc<Photo>> = ids.iter().filter_map(|id| labels.photo(*id)).map(Arc::clone).collect();
    if !cfg!(target_arch = "wasm32") && !Path::new(&folder).is_dir() {
        progress.listed.store(true, std::sync::atomic::Ordering::Release);
        return FolderChanges { path: folder, seen, offline: true, ..Default::default() };
    }
    // (how each photo's sidecar is named: a pass over the library, made here and not while the
    // session waits, and not at all for a folder that is not there)
    let namings = crate::sidecar::namings_in(&labels, naming, &ids);
    let photos: Vec<(Arc<Photo>, SidecarNaming)> =
        ids.iter().zip(namings).filter_map(|(id, naming)| labels.photo(*id).map(|p| (Arc::clone(p), naming))).collect();
    // The folder is walked once, and its listing answers for the library's photos in it: on a
    // network share that is one request for a folder's names where it was several for each
    // photo. Then both halves wait on the disk at once: the new files are probed (on their own
    // threads) beside the checks of the photos, which ask the disk only what the listing can't say.
    // (how many photos there are to check is known before the walk; while the walk runs, the
    // folders and files it listed tell how far it is)
    progress.to_check.store(photos.len(), std::sync::atomic::Ordering::Relaxed);
    let mut listing = Listing::default();
    let (files, _) = crate::import::expand_noting(
        std::slice::from_ref(&folder),
        scan.skip(),
        crate::walk::Limits::default(),
        Some(&mut |dir, names, complete| {
            use std::sync::atomic::Ordering::Relaxed;
            progress.folders_listed.fetch_add(1, Relaxed);
            let files = names.iter().filter(|(_, kind)| *kind == crate::walk::EntryKind::File).count();
            progress.files_listed.fetch_add(files, Relaxed);
            listing.note(dir, names, complete);
            // ✕ stops the walk too (a cancelled scan's result is not used)
            !progress.files.cancel.load(Relaxed)
        }),
    );
    progress.listed.store(true, std::sync::atomic::Ordering::Release);
    // ✕ during the listing: its result is not used, so nothing more is asked of the disk (the files' cached probes
    // would each be checked against the file, a round trip per file on a network share)
    if progress.files.cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return FolderChanges { path: folder, seen, ..Default::default() };
    }
    let listing = &listing;
    // (no threads on the web: one after the other there)
    #[cfg(target_arch = "wasm32")]
    let (out, checks) = (crate::import::scan_files(scan, files, &progress.files), check_photos(&photos, &labels, listing, progress));
    #[cfg(not(target_arch = "wasm32"))]
    let (out, checks) = std::thread::scope(|sc| {
        let photos = &photos;
        let labels = &labels;
        let checks = sc.spawn(move || check_photos(photos, labels, listing, progress));
        let out = crate::import::scan_files(scan, files, &progress.files);
        // (a check that panicked counts as nothing found; the scan still reports the rest)
        (out, checks.join().unwrap_or_default())
    });
    log::debug!(
        "synchronize: {} folders listed; the disk was asked {} times about the library's photos",
        listing.folders.len(),
        listing.asked.load(std::sync::atomic::Ordering::Relaxed)
    );
    let mut changes = FolderChanges { path: folder, seen, ..Default::default() };
    for ((p, _), check) in photos.iter().zip(checks) {
        let Some(file) = crate::cmd::missing::checked_path(p) else { continue };
        let found = FolderPhoto { id: p.id.0, path: file.to_string() };
        match check {
            Check::Missing => changes.missing.push(found),
            Check::News => changes.metadata.push(found),
            Check::OlderConflict => {
                changes.older_conflicts.push(found.id);
                changes.metadata.push(found);
            }
            Check::Nothing => {}
        }
    }
    let moved_from = match_moved(&changes.missing, &out.candidates, &out.probes, &labels);
    let taken: std::collections::HashSet<&str> = moved_from.values().map(String::as_str).collect();
    for c in out.candidates {
        if taken.contains(c.path.as_str()) {
            continue;
        }
        match (c.duplicate.as_deref(), &c.error) {
            (Some("path"), _) => {}
            (Some(_), _) => changes.duplicates.push(c),
            // still being copied in: left for a later scan (issue #123)
            (None, Some(e)) if lcc_catalog::incoming::is_still_being_written(e) => {}
            (None, Some(_)) => changes.unreadable.push(c),
            // (a file only looked at in Local is not in the library yet: it is new)
            (None, None) => changes.new.push(ImportCandidate { existing: None, local: false, ..c }),
        }
    }
    let missing = std::mem::take(&mut changes.missing);
    for m in missing {
        match moved_from.get(&m.path) {
            Some(to) => {
                let hash = out.probes.get(to).and_then(|p| p.content_hash.clone());
                changes.moved.push(FolderMoved { id: m.id, from: m.path, to: to.clone(), hash });
            }
            None => changes.missing.push(m),
        }
    }
    changes.probes = out.probes;
    changes
}

/// Whether a photo is the same file in the same place in the library: what decides whether it
/// is missing or moved, and which files beside it are new. Its rating, keywords and edits are
/// the person's work, not the folder's state.
fn same_file(a: &Arc<Photo>, b: &Arc<Photo>) -> bool {
    Arc::ptr_eq(a, b)
        || (&a.source, a.deleted, a.local, a.copy_of, &a.content_hash, a.file_size)
            == (&b.source, b.deleted, b.local, b.copy_of, &b.content_hash, b.file_size)
}

/// Whether a photo is the same as far as reading its sidecar goes: its file, its place in the
/// library and everything a read of a sidecar can replace ([`crate::sidecar::carried`], the very list the
/// news check compares), and when its develop settings were last edited. Face and pet regions found in the background
/// meanwhile don't make a scan stale.
fn same_for_sync(a: &Arc<Photo>, b: &Arc<Photo>) -> bool {
    if Arc::ptr_eq(a, b) {
        return true;
    }
    (&a.source, a.deleted, a.local, a.copy_of, &a.content_hash, a.file_size, &a.edited)
        == (&b.source, b.deleted, b.local, b.copy_of, &b.content_hash, b.file_size, &b.edited)
        && crate::sidecar::carried(a, false) == crate::sidecar::carried(b, false)
}

/// The content a hash stands for: a Duplicate's own hash is the original's plus `:dup<id>`.
pub(crate) fn base_hash(h: &str) -> &str {
    h.split(':').next().unwrap_or(h)
}

impl FolderChanges {
    /// Of the files the scan found whose content a photo already has, the ones "Don't import files
    /// already in the library" unticked brings in: all but copies of a photo in Recently Deleted (an
    /// import would restore that photo instead of bringing the copy in here; restoring it is for
    /// Recently Deleted to do). A copy of a trashed photo whose own file is still there is not
    /// among these: the scan finds it new, a file of its own (issue #2016). Asked by each file's own content, so a
    /// trashed photo that shares its key with a live one is found too. One pass over the library.
    pub fn importable_duplicates(&self, library: &Catalog) -> Vec<&ImportCandidate> {
        let hash_of = |c: &ImportCandidate| self.probes.get(&c.path).and_then(|p| p.content_hash.as_deref());
        let wanted: std::collections::HashSet<&str> = self.duplicates.iter().filter_map(hash_of).collect();
        let mut trashed: std::collections::HashSet<String> = std::collections::HashSet::new();
        if !wanted.is_empty() {
            for p in library.photos().filter(|p| p.deleted) {
                // (the file's other form, before or after a metadata write, counts too, as in an import)
                trashed.extend(p.content_hashes().map(|h| base_hash(&h).to_string()).filter(|h| wanted.contains(h.as_str())));
            }
        }
        self.duplicates
            .iter()
            .filter(|c| !c.existing.and_then(|id| library.photo(PhotoId(id))).is_some_and(|p| p.deleted))
            .filter(|c| !hash_of(c).is_some_and(|h| trashed.contains(h)))
            .collect()
    }
}

/// Missing photos' files found elsewhere in the folder (old path → new path): the file was
/// renamed or moved, and the photo (with its edits) follows it rather than going missing.
///
/// By content first: each missing file's hash claims one file with that content (two missing
/// files with the same content claim two). A photo with no hash on record (taken over from a
/// Lightroom catalog) is matched by file size and dimensions, and only when exactly one missing
/// file and exactly one unclaimed file of the folder agree on them.
fn match_moved(
    missing: &[FolderPhoto],
    candidates: &[ImportCandidate],
    probes: &HashMap<String, ProbeInfo>,
    labels: &Catalog,
) -> HashMap<String, String> {
    // distinct missing files (a photo's virtual copies share its file), with what is known of them
    let mut files: Vec<(&str, Option<&Photo>)> = Vec::new();
    let mut seen_paths: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for m in missing {
        if seen_paths.insert(m.path.as_str()) {
            files.push((m.path.as_str(), labels.photo(PhotoId(m.id)).map(|p| &**p)));
        }
    }
    // by the content each file had when it went, then by its other form: before or after the app wrote metadata into it
    let mut by_hash: HashMap<String, std::collections::VecDeque<&str>> = HashMap::new();
    let mut by_earlier: HashMap<String, std::collections::VecDeque<&str>> = HashMap::new();
    for (path, p) in &files {
        let Some(p) = p else { continue };
        if let Some(h) = p.content_hash.as_deref() {
            by_hash.entry(base_hash(h).to_string()).or_default().push_back(path);
        }
        if let Some(h) = p.other_content_hash() {
            by_earlier.entry(base_hash(&h).to_string()).or_default().push_back(path);
        }
    }
    let usable = |c: &&ImportCandidate| c.error.is_none() && c.duplicate.as_deref() != Some("path") && !c.local;
    let mut moved: HashMap<String, String> = HashMap::new();
    let hash_of = |c: &ImportCandidate| probes.get(&c.path).and_then(|i| i.content_hash.as_deref()).map(|h| base_hash(h).to_string());
    for c in candidates.iter().filter(usable) {
        if let Some(from) = hash_of(c).and_then(|h| by_hash.get_mut(&h)).and_then(std::collections::VecDeque::pop_front) {
            moved.insert(from.to_string(), c.path.clone());
        }
    }
    // (a file that is found as it is now goes before one found as it was)
    let found_as_now: std::collections::HashSet<String> = moved.values().cloned().collect();
    for c in candidates.iter().filter(usable).filter(|c| !found_as_now.contains(&c.path)) {
        let Some(from) = hash_of(c).and_then(|h| by_earlier.get_mut(&h)) else { continue };
        while let Some(from) = from.pop_front() {
            if !moved.contains_key(from) {
                moved.insert(from.to_string(), c.path.clone());
                break;
            }
        }
    }
    let key = |size: u64, w: u32, h: u32| (size > 0 && w > 0 && h > 0).then_some((size, w, h));
    let mut hashless: HashMap<(u64, u32, u32), Vec<&str>> = HashMap::new();
    for (path, p) in &files {
        if let Some(p) = p.filter(|p| p.content_hash.is_none())
            && let Some(k) = key(p.file_size, p.width, p.height)
        {
            hashless.entry(k).or_default().push(path);
        }
    }
    let mut found: HashMap<(u64, u32, u32), Vec<&str>> = HashMap::new();
    let taken: std::collections::HashSet<&str> = moved.values().map(String::as_str).collect();
    for c in candidates.iter().filter(usable).filter(|c| !taken.contains(c.path.as_str())) {
        if let Some(k) = key(c.file_size, c.width, c.height) {
            found.entry(k).or_default().push(c.path.as_str());
        }
    }
    for (k, from) in hashless {
        if let ([from], Some([to])) = (from.as_slice(), found.get(&k).map(Vec::as_slice)) {
            moved.insert(from.to_string(), to.to_string());
        }
    }
    moved
}

/// What checking one photo of the folder found.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Check {
    #[default]
    Nothing,
    Missing,
    News,
    /// [`News::OlderConflict`].
    OlderConflict,
}

/// What a photo's sidecar has to say to the folder scan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum News {
    None,
    /// Something the library doesn't have.
    Read,
    /// Changed here and in the sidecar, which is dated before the last edit here: listed, and read by nothing but
    /// Read Metadata from File.
    OlderConflict,
}

/// The listings of the folders a scan walked: what is in each, by name. It answers "is this file
/// there" for the library's photos and their sidecars without asking the disk, which on a
/// network share is a round trip for every name (and a photo without a sidecar took five).
///
/// It answers only what holds on any file system. A name is there when the folder lists exactly
/// that name ([`asks_the_disk`] aside). It is not there when the folder was listed to its end,
/// every name in the folder is ASCII, the name asked about is plain ASCII ([`plain_name`]), and
/// no name in the folder is that name in another case. Anything else is not answered, and the
/// disk is asked as before: a name that differs in case only, a link, a folder that was not
/// walked or not to its end, and every name that is not listed in a folder that holds a name
/// outside ASCII. (File systems hold names outside ASCII equal in more ways than can be listed
/// here: by case, where the capital sharp s is `SS`; by how accents are written; and some pass
/// over marks altogether.)
///
/// Where the listing and a look-up would differ, the listing is the folder as the scan saw it:
/// a file it lists is there though it could not be opened by its path (a folder that may be
/// listed but not searched, a path longer than the system takes), and a share that drops after
/// the walk does not turn every photo the listing answers for into a missing one.
#[derive(Default)]
pub(crate) struct Listing {
    folders: HashMap<PathBuf, Listed>,
    /// How often the disk was asked after all (for the tests, and the log).
    pub(crate) asked: std::sync::atomic::AtomicUsize,
}

/// One folder's listing.
struct Listed {
    /// name → what it is.
    names: HashMap<String, crate::walk::EntryKind>,
    /// The names, lower-cased (only kept for a folder whose names are all ASCII): what a plain
    /// name asked about could be in another case.
    lower: std::collections::HashSet<String>,
    /// Every entry was read, and every name is ASCII: a plain name that is not listed, in any
    /// case, is not there.
    sure: bool,
    /// The `.xmp` names, lower-cased, whatever the folder holds besides (`None`: the listing was cut short, so it
    /// can't say which are there).
    xmp_lower: Option<std::collections::HashSet<String>>,
}

/// Whether the disk is asked about `name` whatever the listing holds: a name Windows takes for
/// a device (`NUL`, `aux.jpg`: there in every folder, or not openable where it is listed).
pub(crate) fn asks_the_disk(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().trim_end_matches(' ').to_ascii_lowercase();
    // (`COM` and `LPT` with any one digit, the superscript ones Windows also takes among them)
    let numbered = ["com", "lpt"].iter().any(|port| {
        let mut rest = stem.strip_prefix(port).unwrap_or_default().chars();
        matches!((rest.next(), rest.next()), (Some(d), None) if d.is_ascii_digit() || ['\u{b9}', '\u{b2}', '\u{b3}'].contains(&d))
    });
    numbered || ["con", "prn", "aux", "nul", "conin$", "conout$", "clock$"].contains(&stem.as_str())
}

/// Whether `name` can only be found under itself in some case: ASCII, and nothing in it that a
/// file system resolves another way (a short name with `~`, a stream after `:`, dots or spaces
/// at its end, which Windows drops).
pub(crate) fn plain_name(name: &str) -> bool {
    name.is_ascii() && !name.contains(['~', ':']) && !name.ends_with(['.', ' ']) && !name.is_empty()
}

impl Listing {
    /// Take the listing of `folder` from the walk ([`crate::walk::files_in_noting`]).
    pub(crate) fn note(&mut self, folder: &Path, entries: Vec<(std::ffi::OsString, crate::walk::EntryKind)>, complete: bool) {
        let mut sure = complete;
        let mut names = HashMap::with_capacity(entries.len());
        let mut lower = std::collections::HashSet::new();
        let mut xmp_lower = std::collections::HashSet::new();
        for (name, kind) in entries {
            match name.into_string() {
                Ok(name) => {
                    sure &= name.is_ascii();
                    lower.insert(name.to_ascii_lowercase());
                    if crate::sidecar_owner::is_xmp(&name) {
                        xmp_lower.insert(name.to_lowercase());
                    }
                    names.insert(name, kind);
                }
                // (a name that is no text is not one a photo's path can be compared with)
                Err(_) => sure = false,
            }
        }
        if !sure {
            lower.clear();
        }
        let xmp_lower = complete.then_some(xmp_lower);
        self.folders.insert(folder.to_path_buf(), Listed { names, lower, sure, xmp_lower });
    }

    /// What the listing of `path`'s folder says of it: its kind when it is listed under exactly
    /// this name, `Some(None)` when it is surely not there, `None` when the listing can't say.
    fn kind(&self, path: &Path) -> Option<Option<crate::walk::EntryKind>> {
        let name = path.file_name()?.to_str()?;
        // (the path ends in that name: no `/.` or separator after it, which the disk would resolve)
        if !path.to_str()?.ends_with(name) {
            return None;
        }
        if asks_the_disk(name) {
            return None;
        }
        let folder = self.folders.get(path.parent()?)?;
        if let Some(kind) = folder.names.get(name) {
            return Some(Some(*kind));
        }
        (folder.sure && plain_name(name) && !folder.lower.contains(&name.to_ascii_lowercase())).then_some(None)
    }

    /// The one of `candidates` (sidecar names) that is spelled in another letter case in the folder of `original`,
    /// matched against this listing: the finder's own, kept for a moment ([`crate::sidecar::find_in_another_case`]),
    /// can be older than the scan, and is asked only for a folder that was not listed whole.
    pub(crate) fn in_another_case(&self, original: &Path, candidates: Vec<PathBuf>) -> Option<PathBuf> {
        let folder = original.parent().and_then(|p| self.folders.get(p));
        let Some((folder, xmp)) = folder.and_then(|f| Some((f, f.xmp_lower.as_ref()?))) else {
            return crate::sidecar::find_in_another_case(original, candidates.into_iter(), false);
        };
        // (most photos have no such name, which the set says without a pass over the folder's)
        let lower = |c: &PathBuf| c.file_name().and_then(|n| n.to_str()).map(str::to_lowercase);
        if xmp.is_empty() || !candidates.iter().filter_map(lower).any(|n| xmp.contains(&n)) {
            return None;
        }
        let (dir, name) = (original.parent()?, original.file_name()?.to_str()?);
        let mut names: Vec<&str> = folder.names.keys().map(String::as_str).collect();
        names.sort_unstable();
        crate::sidecar::match_in_another_case(dir, name, candidates.into_iter(), &names).filter(|p| p.is_file())
    }

    pub(crate) fn exists(&self, path: &Path) -> Option<bool> {
        match self.kind(path)? {
            Some(crate::walk::EntryKind::Other) => None,
            Some(_) => Some(true),
            None => Some(false),
        }
    }

    /// `Path::is_file`, where the listing can say.
    pub(crate) fn is_file(&self, path: &Path) -> Option<bool> {
        match self.kind(path)? {
            Some(crate::walk::EntryKind::Other) => None,
            Some(kind) => Some(kind == crate::walk::EntryKind::File),
            None => Some(false),
        }
    }

    /// The listing's answer, or the disk's where it has none.
    fn or_ask(&self, answer: Option<bool>, ask: impl FnOnce() -> bool) -> bool {
        answer.unwrap_or_else(|| {
            self.asked.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            ask()
        })
    }
}

fn check_photo(p: &Photo, naming: SidecarNaming, labels: &Catalog, listing: &Listing) -> Check {
    let Some(file) = crate::cmd::missing::checked_path(p) else { return Check::Nothing };
    let file = Path::new(file);
    if !listing.or_ask(listing.exists(file), || file.exists()) {
        Check::Missing
    } else if p.copy_of.is_some() {
        Check::Nothing
    } else {
        match sidecar_news(labels, p, naming, listing) {
            News::None => Check::Nothing,
            News::Read => Check::News,
            News::OlderConflict => Check::OlderConflict,
        }
    }
}

/// [`check_photo`] for each photo, in order, on several threads (each file is a wait on the
/// disk, not work for the CPU). Photos not reached before a cancel count as nothing found.
fn check_photos(photos: &[(Arc<Photo>, SidecarNaming)], labels: &Catalog, listing: &Listing, progress: &SyncProgress) -> Vec<Check> {
    use std::sync::atomic::Ordering::Relaxed;
    progress.to_check.store(photos.len(), Relaxed);
    let cancel = &progress.files.cancel;
    let check = |p: &Photo, naming: SidecarNaming| {
        let c = check_photo(p, naming, labels, listing);
        progress.checked.fetch_add(1, Relaxed);
        c
    };
    if cfg!(target_arch = "wasm32") {
        return vec![Check::Nothing; photos.len()];
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let n = crate::import::workers(photos.len());
        if n > 1 {
            let next = std::sync::atomic::AtomicUsize::new(0);
            let found = std::sync::Mutex::new(vec![Check::Nothing; photos.len()]);
            std::thread::scope(|sc| {
                for _ in 0..n {
                    sc.spawn(|| {
                        while !cancel.load(Relaxed) {
                            let i = next.fetch_add(1, Relaxed);
                            let Some((p, naming)) = photos.get(i) else { break };
                            let c = check(p, *naming);
                            if let Some(slot) = found.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get_mut(i) {
                                *slot = c;
                            }
                        }
                    });
                }
            });
            return found.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
    photos.iter().map(|(p, naming)| if cancel.load(Relaxed) { Check::Nothing } else { check(p, *naming) }).collect()
}

pub fn scan(s: &mut Session, path: &str, disk: bool) -> Result<FolderChanges> {
    let input = SyncInput::new(s, path, disk)?;
    let changes = scan_with(input, &SyncProgress::default());
    if changes.offline {
        return Err(not_there(&changes.path));
    }
    Ok(changes)
}

fn not_there(path: &str) -> EngineError {
    invalid(format!("{path} is not there (moved, renamed, or on a disk that isn't connected)"))
}

impl Session {
    /// The last scan ([`Session::folder_changes`]) if it is of folder `path` and still current:
    /// the folder holds the same photos (virtual copies aside), each the same file in the same
    /// place ([`same_file`]). What the person was shown is what gets done. Used once.
    ///
    /// Work on the folder's photos since (ratings, labels, keywords, edits) leaves the scan
    /// current: none of it changes which files are new, missing or moved, and a scan of a big
    /// folder on a slow disk takes minutes in which the person is told to go on working. The one
    /// thing such work does matter to is a sidecar the scan found news in: reading it would go
    /// over that work, so for those photos nothing may have changed ([`same_for_sync`]).
    /// (Changes elsewhere in the library don't matter.)
    pub fn take_folder_changes(&mut self, path: &str) -> Option<FolderChanges> {
        let c = self.folder_changes.take()?;
        if lcc_catalog::query::folder_key(&c.path) != lcc_catalog::query::folder_key(path) {
            return None;
        }
        let f = Filter { library_folder: Some(path.to_string()), ..Default::default() };
        // (virtual copies made or deleted meanwhile are not files: the folder holds what it held,
        // except for copies of photos the scan relinks or removes, which are acted on by id and
        // would be left behind)
        let acted: std::collections::HashSet<u64> = c.moved.iter().map(|m| m.id).chain(c.missing.iter().map(|m| m.id)).collect();
        let counts = |p: &Photo| p.copy_of.is_none_or(|o| acted.contains(&o.0));
        let mut now: Vec<PhotoId> =
            self.catalog.query(&f, &Sort::default()).into_iter().filter(|id| self.catalog.photo(*id).is_some_and(|p| counts(p))).collect();
        let mut then: Vec<PhotoId> = c.seen.iter().filter(|p| counts(p)).map(|p| p.id).collect();
        now.sort();
        then.sort();
        let read: std::collections::HashSet<u64> = c.metadata.iter().map(|m| m.id).collect();
        let same = |p: &Arc<Photo>, q: &Arc<Photo>| if read.contains(&p.id.0) { same_for_sync(p, q) } else { same_file(p, q) };
        let unchanged = now == then && c.seen.iter().filter(|p| p.copy_of.is_none()).all(|p| self.catalog.photo(p.id).is_some_and(|q| same(p, q)));
        unchanged.then_some(c)
    }
}

/// [`News::Read`] when `p`'s XMP sidecar file was saved after the library last had its say about the photo
/// (imported, or edited here), is not the file the library last read or wrote (when it holds a stamp of that), and says
/// something the library doesn't (what reading it would change: [`crate::sidecar::read_changes`]).
fn sidecar_news(labels: &Catalog, p: &Photo, naming: SidecarNaming, listing: &Listing) -> News {
    let Source::File { path } = &p.source else { return News::None };
    // (the finder the read uses, [`crate::sidecar::find_sidecar`]: each name looked up in the listing before the disk,
    // only one that is this photo's own (the stem sidecar of the raw beside a JPEG is the raw's), and one spelled in
    // another letter case found where the volume keeps the two apart)
    // (a name the listing holds is read for its date next, and one that can't be read is passed
    // over for the next name, as a name that is no file was)
    let readable = |c: &Path| listing.or_ask(listing.is_file(c), || c.is_file()) && std::fs::metadata(c).is_ok_and(|m| m.is_file());
    let found = crate::sidecar::find_sidecar_with(path, naming, readable, |names| {
        listing.in_another_case(Path::new(path), std::iter::from_fn(|| names.next()).collect())
    });
    let Some((file, meta)) = found.and_then(|f| std::fs::metadata(&f).ok().filter(std::fs::Metadata::is_file).map(|m| (f, m))) else {
        return News::None;
    };
    if meta.len() > MAX_SIDECAR_BYTES {
        return News::None;
    }
    // the file the library last read or wrote (no other app has saved it since) is its own: whatever it differs from the
    // library by is the library's newer work (a rating changed here, scores found again), not news. Said by the stamp,
    // since the library records when a photo's rating or scores changed nowhere
    if p.xmp.is_some_and(|x| !x.disagrees && x.file.is_some_and(|f| f.same_file(crate::sidecar::stat_of(&meta)))) {
        return News::None;
    }
    let saved = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs());
    let Some(saved) = saved.and_then(|s| i64::try_from(s).ok()) else { return News::None };
    let seen = [Some(p.imported.as_str()), p.edited.as_deref()].into_iter().flatten().filter_map(lcc_catalog::dates::instant).max();
    // (saved before the photo's last edit here, and yet not the file the library was in step with: with the catalog
    // changed too, that is a conflict, listed by its status alone)
    if seen.is_some_and(|t| saved <= t) {
        let conflict = p.xmp_status(Some(crate::sidecar::stat_of(&meta))) == lcc_catalog::XmpStatus::Conflict;
        return if conflict { News::OlderConflict } else { News::None };
    }
    let Ok(text) = std::fs::read_to_string(&file) else { return News::None };
    let Ok(sc) = crate::sidecar::parse_sidecar(&text, crate::crs::Target::for_photo(p)) else { return News::None };
    // (no word about an unreadable settings block here: this only asks whether the file changed, on every check of the
    // folder; the read that applies it says it)
    let mut sc = sc.for_photo(p, path).read_from(&file).resolve_label(labels);
    if crate::sidecar::packet_is_whole(&text) {
        sc = sc.cleared_since(p.xmp);
    }
    if crate::sidecar::read_changes(p, &sc, labels) { News::Read } else { News::None }
}

/// Act on `changes` as `choice` says, as one undo step ("Synchronize Folder"). A missing photo
/// whose file is back by now is left alone. Once the import is in, a part that fails is
/// reported in `failed` and the rest is still done (and still one step).
pub fn synchronize(s: &mut Session, changes: FolderChanges, choice: SyncChoice) -> Result<SyncReport> {
    let (work, mut commit) = SyncJob::start(s, changes, choice)?;
    let mut steps = Vec::new();
    work.run(&SyncProgress::default(), |step| {
        steps.push(step);
        true
    });
    for step in steps {
        commit.apply(s, step);
    }
    Ok(commit.finish(s))
}

/// Synchronizing in halves, so no file is touched on the UI thread: [`SyncJob::start`] takes what
/// it needs from the session (no file-system call); the [`SyncWork`] does every file read (the
/// import's probes, whether files are still where the scan found them, the sidecars) and hands
/// over [`SyncStep`]s — on a worker thread in the app; [`SyncCommit::apply`] puts each into the
/// catalog and [`SyncCommit::finish`] makes them one undo step.
pub struct SyncJob;

/// The file-system half of a synchronize (see [`SyncJob`]).
pub struct SyncWork {
    /// The import of the new files, and the files.
    import: Option<(crate::import::ImportJob, Vec<String>)>,
    moved: Vec<FolderMoved>,
    missing: Vec<FolderPhoto>,
    /// (photo, its file, how its sidecar is named, the photo as the scan readied it)
    sidecars: Vec<(PhotoId, String, SidecarNaming, Arc<Photo>)>,
}

/// The catalog half of a synchronize (see [`SyncJob`]).
pub struct SyncCommit {
    opts: ImportOptions,
    now: String,
    /// The library the run was readied for: steps never land in another one (File › Open
    /// Library while the work runs), whose photo ids name other photos.
    library: Arc<()>,
    /// The run's own undo steps so far, and the history's length and the session's commit count
    /// after the last of them: they are merged only while nothing else came in between (an Undo
    /// or an edit made meanwhile stays its own step, and the run's parts stay theirs). The count
    /// sees an edit that left the length as it was (the history was full and dropped its oldest).
    own: usize,
    after_last: Option<(usize, u64)>,
    interleaved: bool,
    /// Keeps the history from dropping the run's first steps before [`SyncCommit::finish`] folds
    /// them (a big folder makes more steps than it holds). Let go once the steps can't be folded
    /// (another library, an edit in between) and at the end.
    hold: Option<Arc<()>>,
    /// The photos the automatic read is to look at ([`SyncChoice::auto_read`]): run by [`SyncCommit::finish`], so it is
    /// the same for every host. `None`: it was not asked for.
    auto_read: Option<Vec<u64>>,
    report: SyncReport,
}

/// A piece of work done, for [`SyncCommit::apply`].
pub enum SyncStep {
    /// A batch of new files, readied for the catalog.
    Import(crate::import::Prepared),
    /// Moved photos whose file is still at its new place (photo, new path, the file's content hash when the scan read it).
    Relink(Vec<(PhotoId, String, Option<String>)>),
    /// Missing photos whose file is still gone.
    Remove(Vec<PhotoId>),
    /// Sidecars read (photo, its file, what the sidecar says or why it couldn't be read).
    Sidecars(Vec<(PhotoId, String, std::result::Result<SidecarFile, String>)>),
}

/// A sidecar read on the worker thread: what it says, and the file as it was when it was read.
pub struct SidecarFile {
    pub data: crate::sidecar::SidecarData,
    /// Its size and time, taken before the file was read, so that what is stamped "in step" never outruns what was read
    /// (a file another app saves meanwhile shows as changed at the next sync). `None`: not a file.
    pub stat: Option<lcc_catalog::SidecarStat>,
}

impl SyncJob {
    /// Ready a synchronize of `changes` as `choice` says. Reads no file.
    pub fn start(s: &mut Session, changes: FolderChanges, choice: SyncChoice) -> Result<(SyncWork, SyncCommit)> {
        if changes.offline {
            return Err(not_there(&changes.path));
        }
        if choice.import_new {
            // (the person adds the folder's new files: its "N new" badge is answered)
            crate::folder_watch::answered(s, &changes.path);
        }
        let importing: Vec<String> = if choice.import_duplicates {
            changes.importable_duplicates(&s.catalog).into_iter().map(|c| c.path.clone()).collect()
        } else {
            Vec::new()
        };
        let FolderChanges { new, missing, mut metadata, moved, probes, older_conflicts, .. } = changes;
        // (the explicit read takes the sidecar over the library's changes, but not one older than them)
        let mut left_as_conflicts = Vec::new();
        if choice.read_metadata {
            metadata.retain(|m| {
                let keep = !older_conflicts.contains(&m.id);
                if !keep {
                    left_as_conflicts.push(m.id);
                }
                keep
            });
        }
        // (the explicit read takes every update, so the automatic one has nothing left to do)
        let auto_read = (choice.auto_read && !choice.read_metadata).then(|| metadata.iter().map(|m| m.id).collect::<Vec<u64>>());
        let opts = ImportOptions { mode: ImportMode::Add, import_duplicates: choice.import_duplicates, ..Default::default() };
        // (the new files first: of two copies of one new picture, the first found keeps the content's key)
        let files: Vec<String> = new.into_iter().map(|c| c.path).chain(importing).collect();
        let import = if choice.import_new && !files.is_empty() {
            s.import_probes = probes;
            let job = crate::import::ImportJob::new(s, opts.clone())?;
            Some((job, files))
        } else {
            None
        };
        let now = import.as_ref().map_or_else(|| (s.clock)(), |(j, _)| j.now().to_string());
        let sidecars = if choice.read_metadata {
            let namings = s.sidecar_namings(&metadata.iter().map(|m| PhotoId(m.id)).collect::<Vec<_>>());
            metadata
                .into_iter()
                .zip(namings)
                .filter_map(|(m, naming)| {
                    let p = s.catalog.photo(PhotoId(m.id))?;
                    Some((p.id, m.path, naming, Arc::clone(p)))
                })
                .collect()
        } else {
            Vec::new()
        };
        let work = SyncWork {
            import,
            moved: if choice.relink_moved { moved } else { Vec::new() },
            missing: if choice.remove_missing { missing } else { Vec::new() },
            sidecars,
        };
        let commit = SyncCommit {
            opts,
            now,
            library: Arc::clone(&s.library_identity),
            own: 0,
            after_last: None,
            interleaved: false,
            hold: Some(s.hold_undo()),
            auto_read,
            report: SyncReport { conflicts: (!left_as_conflicts.is_empty()).then_some(left_as_conflicts), ..SyncReport::default() },
        };
        Ok((work, commit))
    }
}

impl SyncWork {
    /// Do the work, handing each step to `send` (`false`: nobody takes them any more — stop).
    /// Stops before the next piece once `progress.files.cancel` is set; what was handed over
    /// stays handed over.
    pub fn run(self, progress: &SyncProgress, mut send: impl FnMut(SyncStep) -> bool) {
        use std::sync::atomic::Ordering::Relaxed;
        let cancel = &progress.files.cancel;
        let SyncWork { import, moved, missing, sidecars } = self;
        let pieces = import.as_ref().map_or(0, |(_, f)| f.len()) + moved.len() + missing.len() + sidecars.len();
        progress.to_check.store(pieces, Relaxed);
        progress.checked.store(0, Relaxed);
        let step = |n: usize| {
            progress.checked.fetch_add(n, Relaxed);
        };
        if let Some((mut job, files)) = import {
            let mut taken = true;
            // batch by batch, in order, while the reads of every volume run at once
            job.prepare_stream(files, cancel, |prepared| {
                // (a batch Cancel cut short left files undone: it is not counted, so the count
                // says whether everything was done; its files that were ready are still sent. A
                // Cancel after its last file was prepared cut nothing: the batch says so itself)
                if !prepared.cut_short {
                    step(prepared.scanned);
                }
                // (the files are added in place: a batch nobody takes leaves nothing behind on disk)
                taken = send(SyncStep::Import(prepared));
                taken
            });
            if !taken {
                return;
            }
        }
        if cancel.load(Relaxed) {
            return;
        }
        // still where the scan found it (the same content, when the scan read it), and still gone
        // from where the photo says
        let mut relink: Vec<(PhotoId, String, Option<String>)> = Vec::with_capacity(moved.len());
        for m in moved {
            // each file is read again when the scan hashed it: this can take a while on a share
            if cancel.load(Relaxed) {
                return;
            }
            let still_the_file = Path::new(&m.to).is_file()
                && !Path::new(&m.from).exists()
                && m.hash.as_deref().is_none_or(|h| crate::cmd::missing::file_hash(&m.to).is_some_and(|now| base_hash(&now) == base_hash(h)));
            if still_the_file {
                relink.push((PhotoId(m.id), m.to, m.hash));
            }
            step(1);
        }
        if !relink.is_empty() && !send(SyncStep::Relink(relink)) {
            return;
        }
        if cancel.load(Relaxed) {
            return;
        }
        let gone: Vec<PhotoId> = missing.iter().filter(|m| !Path::new(&m.path).exists()).map(|m| PhotoId(m.id)).collect();
        step(missing.len());
        if !gone.is_empty() && !send(SyncStep::Remove(gone)) {
            return;
        }
        let mut read = Vec::with_capacity(sidecars.len());
        for (id, path, naming, photo) in sidecars {
            if cancel.load(Relaxed) {
                break;
            }
            read.push((id, path.clone(), read_sidecar(&path, naming, &photo)));
            step(1);
        }
        if !read.is_empty() {
            send(SyncStep::Sidecars(read));
        }
    }
}

/// Read and parse photo file `path`'s XMP sidecar file, as the photo `photo` takes it ([`crate::sidecar::SidecarData::for_photo`]),
/// with its stat from before it was read.
fn read_sidecar(path: &str, naming: SidecarNaming, photo: &Photo) -> std::result::Result<SidecarFile, String> {
    let file = crate::sidecar::find_sidecar(path, naming).ok_or_else(|| "no XMP sidecar".to_string())?;
    let meta = std::fs::metadata(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let stat = Some(crate::sidecar::stat_of(&meta));
    if meta.len() > MAX_SIDECAR_BYTES {
        return Err(format!("{}: too large for an XMP sidecar", file.display()));
    }
    // (bounded and a regular file only: the file may have changed since the look above)
    let text = crate::sidecar::read_sidecar_text(&file, MAX_SIDECAR_BYTES).map_err(|e| format!("{}: {e}", file.display()))?;
    // one another app is still writing, or one left cut off, would be applied as far as it goes
    if !crate::sidecar::packet_is_whole(&text) {
        return Err(format!("{}: empty or cut off (its closing tag is missing); nothing was read from it", file.display()));
    }
    crate::sidecar::parse_sidecar(&text, crate::crs::Target::for_photo(photo))
        .map(|sc| SidecarFile { data: sc.for_photo(photo, path).read_from(&file).cleared_since(photo.xmp), stat })
        .map_err(|e| format!("{}: {e}", file.display()))
}

impl SyncCommit {
    /// Put a step into the catalog (no file is touched). A part that fails is reported in the
    /// end, and the rest is still done.
    pub fn apply(&mut self, s: &mut Session, step: SyncStep) {
        self.within(s, |c, s| c.apply_step(s, step));
    }

    /// Run `run` as a piece of this synchronize: its commits are steps of the run, which [`SyncCommit::finish`] folds into
    /// one. `None` (and nothing run) when another catalog was opened meanwhile.
    fn within<R>(&mut self, s: &mut Session, run: impl FnOnce(&mut Self, &mut Session) -> R) -> Option<R> {
        if !Arc::ptr_eq(&self.library, &s.library_identity) {
            self.hold = None;
            self.report.failed.push((String::new(), "another catalog was opened: the rest of the synchronize was dropped".into()));
            return None;
        }
        let commits = s.commits();
        if self.after_last.is_none() {
            // not stepped yet: an edit that ended the hold this run shared with one that had stepped
            // (that one can't fold around it) is not an edit between this run's own steps
            if self.hold.is_some() {
                self.hold = Some(s.hold_undo());
            }
        } else if self.after_last != Some((s.undo.len(), commits)) {
            self.interleaved = true;
            self.hold = None;
            // (a step that commits nothing, a failed batch, would leave the history uncut)
            s.trim_undo();
        }
        let out = s.run_step(|s| run(self, s));
        if s.commits() != commits {
            self.own += usize::try_from(s.commits().wrapping_sub(commits)).unwrap_or(0);
            self.after_last = Some((s.undo.len(), s.commits()));
        }
        Some(out)
    }

    /// The library's automatic read (`photo.autoReadMetadata`, [`crate::cmd::xmp::auto_read_sidecars`]) of `ids`, the photos a
    /// scan found news in, as one more step of this run (one undo step in all): a sidecar another app changed while the
    /// photo stood still here is read (counted in `read`), one changed in both places is left as a conflict, and the
    /// rest is named, typed, in `skipped`, with the reason the library's record of the last sync gives; a sidecar that
    /// could not be read is in `failed`, what was carried over only in part in `warnings`. A read that fails as a whole
    /// is reported too and leaves the rest of the run as it was. `None`: it failed before it could tell conflicts.
    fn read_changed(&mut self, s: &mut Session, ids: Vec<u64>) -> Option<Vec<u64>> {
        // (one the earlier steps removed has nothing to read)
        let ids: Vec<PhotoId> = ids.into_iter().map(PhotoId).filter(|id| s.catalog.photo(*id).is_some_and(|p| p.in_library())).collect();
        if ids.is_empty() {
            return Some(Vec::new());
        }
        let file_of = |s: &Session, id: PhotoId| s.catalog.photo(id).and_then(|p| crate::sidecar::file_path(p)).unwrap_or_default().to_string();
        let a = match crate::cmd::xmp::auto_read_sidecars(s, ids) {
            Ok(a) => a,
            Err(e) => {
                self.report.failed.push((String::new(), format!("the sidecars other apps changed were not read: {e}")));
                return None;
            }
        };
        self.report.read = self.report.read.saturating_add(a.done.read.len());
        for (id, why) in a.done.failed {
            self.report.failed.push((file_of(s, id), why));
        }
        self.report.warnings.extend(a.done.warnings);
        for (id, why) in a.skipped {
            self.report.skipped.push(SyncSkipped { id: id.0, path: file_of(s, id), why });
        }
        Some(a.conflicts.into_iter().map(|id| id.0).collect())
    }

    fn apply_step(&mut self, s: &mut Session, step: SyncStep) {
        let report = &mut self.report;
        match step {
            SyncStep::Import(prepared) => match crate::import::commit_prepared(s, &self.opts, &self.now, prepared) {
                Ok(r) => {
                    report.imported += r.imported.len();
                    report.failed.extend(r.failed);
                    report.warnings.extend(r.warnings);
                }
                Err(e) => report.failed.push((String::new(), e.to_string())),
            },
            SyncStep::Relink(moved) => {
                if let Err(e) = s.record_embedded_write_of(|id| moved.iter().any(|(other, ..)| *other == id)) {
                    report.failed.push((String::new(), e.to_string()));
                    return;
                }
                let there = moved.iter().filter(|(id, ..)| s.catalog.photo(*id).is_some());
                let n = there.clone().count();
                let waited = s.waiting_among(there.clone().map(|(id, ..)| *id));
                let ops: Vec<Op> = there
                    .flat_map(|(id, to, hash)| {
                        let is = s
                            .catalog
                            .photo(*id)
                            .map_or(crate::embedded_sync::FileIs::Unrecognised, |p| crate::embedded_sync::file_by_hash(p, hash.as_deref()));
                        std::iter::once(crate::cmd::missing::relink_op(*id, to)).chain(crate::cmd::missing::repoint_ops(&s.catalog, *id, to, &is))
                    })
                    .collect();
                if n > 0 {
                    match s.commit("Relink Moved Photos", Op::Batch { ops }) {
                        Ok(()) => {
                            report.relinked += n;
                            report.no_longer_waiting = report.no_longer_waiting.saturating_add(s.no_longer_waiting(&waited));
                        }
                        Err(e) => report.failed.push((String::new(), e.to_string())),
                    }
                }
            }
            SyncStep::Remove(gone) => {
                let ids: Vec<PhotoId> = gone.into_iter().filter(|id| s.catalog.photo(*id).is_some_and(|p| p.in_library())).collect();
                let mut ops: Vec<Op> = ids.iter().map(|id| Op::SetDeleted { id: *id, deleted: true }).collect();
                let n = ops.len();
                if n > 0 {
                    // Like `photo.delete`, take them out of their stacks.
                    ops.extend(s.catalog.remove_from_stacks_ops(&ids));
                    match s.commit("Remove Missing Photos", Op::Batch { ops }) {
                        Ok(()) => report.removed += n,
                        Err(e) => report.failed.push((String::new(), e.to_string())),
                    }
                }
            }
            SyncStep::Sidecars(read) => {
                use crate::sidecar::ReadItem;
                let mut items = Vec::new();
                let mut warnings = Vec::new();
                let mut replaced = Vec::new();
                for (id, path, file) in read {
                    let SidecarFile { data, stat } = match file {
                        Ok(f) => f,
                        Err(e) => {
                            report.failed.push((path, e));
                            continue;
                        }
                    };
                    // whether the photo had changes of its own since it was last in step with its sidecar (as the sidecar was
                    // when it was read): the sidecar wins over them
                    let own_changes = s
                        .catalog
                        .photo(id)
                        .is_some_and(|p| matches!(p.xmp_status(stat), lcc_catalog::XmpStatus::ChangedInCatalog | lcc_catalog::XmpStatus::Conflict));
                    let w = data.read_warnings(id, &path, || format!("sync {path}"));
                    let fields = data.plugin_fields.clone();
                    let stated = data.stated();
                    match s.sidecar_applied(id, data) {
                        Ok(a) => {
                            warnings.extend(w);
                            if own_changes && a.differs {
                                replaced.push(id.0);
                            }
                            items.push(ReadItem { id, op: a.op, fields, stat, stated });
                        }
                        Err(e) => report.failed.push((path, e.to_string())),
                    }
                }
                let n = items.len();
                // (in step with the file as it was read, and not rewritten by the auto-write: see the shared tail)
                match s.commit_sidecar_reads("Read Metadata from File", items) {
                    Ok(_) => {
                        report.read += n;
                        report.warnings.extend(warnings);
                        report.replaced.extend(replaced);
                    }
                    Err(e) => report.failed.push((String::new(), e.to_string())),
                }
            }
        }
    }

    /// What was done, as one undo step ("Synchronize Folder").
    pub fn finish(mut self, s: &mut Session) -> SyncReport {
        if let Some(ids) = self.auto_read.take() {
            // (the last step of the run, after the import: the same for the command and the app's own run)
            if let Some(Some(conflicts)) = self.within(s, |c, s| c.read_changed(s, ids)) {
                self.report.conflicts = Some(conflicts);
            }
        }
        // a report line once, however many steps came after a library switch
        self.report.failed.dedup();
        self.hold = None;
        let ours = Arc::ptr_eq(&self.library, &s.library_identity) && !self.interleaved && self.after_last == Some((s.undo.len(), s.commits()));
        let steps = if ours { self.own.min(s.undo.len()) } else { 0 };
        s.merge_undo(steps, "Synchronize Folder");
        s.trim_undo();
        if let Some(last) = s.undo.last_mut().filter(|_| steps == 1) {
            last.label = "Synchronize Folder".into();
        }
        self.report
    }
}

#[cfg(test)]
#[path = "sync/tests_listing.rs"]
mod tests_listing;

#[cfg(test)]
#[path = "sync/tests_browsed.rs"]
mod tests_browsed;
