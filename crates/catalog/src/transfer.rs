//! Export as Catalog / Import from Another Catalog.
//!
//! **Export** writes a subset of the library (photos with their settings, History, Versions,
//! metadata, remote links, the keyword list, the records of their folders and, optionally, their previews index entries and original files) as a
//! new catalog folder, with the albums, smart albums and stacks that concern them.
//!
//! **Import** reads another catalog without modifying it ([`load_readonly`]), matches its photos
//! to this library's by file (path and virtual-copy name), and plans the change ([`plan_import`]:
//! what is new, what differs and how). [`ImportPlan::ops`] turns the plan and a
//! [`ConflictRule`] into one undoable op the caller applies and logs like any other.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Serialize;

use crate::db::{CatalogDb, DB_FILE};
use crate::journal::{LOG, SNAPSHOT};
use crate::library;
use crate::query::folder_within;
use crate::store::{MemStore, Store};
use crate::{Album, AlbumId, Catalog, CatalogError, Creation, Filter, Journal, Op, Photo, PhotoId, Result, RuleSet, Source, Stack};

fn ioe(e: std::io::Error) -> CatalogError {
    CatalogError::Io(e.to_string())
}

// ---- export

/// What to export.
#[derive(Clone, Debug, Default)]
pub struct ExportOptions {
    /// The photos (their virtual copies are not added implicitly).
    pub photos: Vec<PhotoId>,
    /// Copy the original files into `Originals/` in the new catalog folder and point the
    /// exported photos at the copies.
    pub include_originals: bool,
    /// Keep the previews index entries (the preview files themselves live in the cache).
    pub include_previews: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportReport {
    /// The new catalog's entry point.
    pub entry: PathBuf,
    pub photos: usize,
    pub albums: usize,
    pub stacks: usize,
    pub originals_copied: usize,
    /// Companion JPEGs of raws ([`Photo::companion_jpeg`]) copied beside their raw's copy in `Originals/`.
    pub companions_copied: usize,
    /// Originals that couldn't be copied (missing, unreadable): path and reason. Their photos are
    /// exported pointing at the original location (a raw that couldn't be copied keeps its companion JPEG link to the
    /// source library's file too). A raw's companion JPEG that couldn't be copied is listed here too:
    /// its raw's copy is exported without the link (a link to the source library's JPEG would let a rename or move in
    /// the new catalog act on that library's file).
    pub originals_failed: Vec<(String, String)>,
}

/// The subset of `cat` that `opts` selects, as a standalone catalog (same ids).
pub fn subset(cat: &Catalog, opts: &ExportOptions) -> Catalog {
    let mut out = Catalog::new();
    let keep: std::collections::BTreeSet<PhotoId> = opts.photos.iter().copied().filter(|id| cat.photo(*id).is_some()).collect();
    for id in &keep {
        if let Some(p) = cat.photo(*id) {
            let mut p = (**p).clone();
            // a virtual copy whose master stays behind becomes a photo of its own
            if p.copy_of.is_some_and(|m| !keep.contains(&m)) {
                p.copy_of = None;
            }
            // the embedded-metadata baseline is about this library's files: the exported catalog starts without one
            p.embedded = None;
            out.photos.insert(*id, Arc::new(p));
        }
    }
    // albums: manual ones that hold an exported photo (with only those), every smart album, and
    // the album folders above them
    let mut albums: BTreeMap<AlbumId, Album> = BTreeMap::new();
    for a in cat.albums() {
        if a.folder {
            continue;
        }
        if a.is_smart() {
            albums.insert(a.id, a.clone());
            continue;
        }
        let photos: Vec<PhotoId> = a.photos.iter().copied().filter(|p| keep.contains(p)).collect();
        if !photos.is_empty() {
            let mut a = a.clone();
            a.cover = a.cover.filter(|c| keep.contains(c));
            a.photo_order.retain(|p| keep.contains(p));
            a.photos = photos;
            albums.insert(a.id, a);
        }
    }
    let mut parents: Vec<AlbumId> = albums.values().filter_map(|a| a.parent).collect();
    let mut guard = 0;
    while let Some(pid) = parents.pop() {
        guard += 1;
        if guard > 100_000 || albums.contains_key(&pid) {
            continue;
        }
        if let Some(f) = cat.album(pid) {
            if let Some(gp) = f.parent {
                parents.push(gp);
            }
            albums.insert(pid, f.clone());
        }
    }
    out.albums = albums;
    for s in cat.stacks() {
        let photos: Vec<PhotoId> = s.photos.iter().copied().filter(|p| keep.contains(p)).collect();
        if photos.len() >= 2 {
            out.stacks.insert(s.id, Stack { id: s.id, photos, collapsed: s.collapsed });
        }
    }
    out.remote = cat.remote.iter().filter(|r| keep.contains(&r.photo_id)).cloned().collect();
    if opts.include_previews {
        out.previews = cat.previews.iter().filter(|(id, _)| keep.contains(id)).map(|(k, v)| (*k, v.clone())).collect();
    }
    out.label_names = cat.label_names.clone();
    // the keyword list is the library's vocabulary: all of it goes along, like the label names
    out.keyword_list = cat.keyword_list.clone();
    // what the library keeps about the folders the exported photos are in (and those above them)
    let files: Vec<&str> = out
        .photos
        .values()
        .filter_map(|p| match &p.source {
            Source::File { path } => Some(path.as_str()),
            _ => None,
        })
        .collect();
    out.folder_records =
        cat.folder_records.iter().filter(|(k, _)| files.iter().any(|f| folder_within(f, k))).map(|(k, r)| (k.clone(), r.clone())).collect();
    // a folder's custom order lists only what was exported, as a collection's does: the import counts every other id as
    // left out
    for r in out.folder_records.values_mut() {
        r.photo_order.retain(|p| keep.contains(p));
    }
    out.saved_locations = cat.saved_locations.clone();
    // the flat-field maps the exported photos use (History and Versions included); a reference photo left behind
    // is no link in the new catalog (its ids are only this catalog's)
    for p in out.photos.values() {
        for id in p.vignetting_map_ids() {
            if let Some(r) = cat.vignetting_maps.get(id) {
                let mut r = (**r).clone();
                r.photo = r.photo.filter(|pid| keep.contains(pid));
                out.vignetting_maps.insert(id.clone(), Arc::new(r));
            }
        }
    }
    out.next_photo = cat.next_photo;
    out.next_album = cat.next_album;
    out.next_stack = cat.next_stack;
    out
}

/// A file name that is unique in `dir` (`a.jpg`, `a-2.jpg`, …). `None` when every numbered name is taken
/// ([`crate::safe_file::NUMBERED_NAME_TRIES`]): the caller reports it, never writing over a taken name (FX-235).
fn unique_in(dir: &Path, name: &str) -> Option<PathBuf> {
    unique_in_below(dir, name, crate::safe_file::NUMBERED_NAME_TRIES)
}

/// [`unique_in`] trying the numbers below `below` only.
fn unique_in_below(dir: &Path, name: &str, below: u32) -> Option<PathBuf> {
    let first = dir.join(name);
    if !first.exists() {
        return Some(first);
    }
    let (stem, ext) = crate::safe_file::split_extension(name);
    crate::safe_file::first_free_numbered_below(stem, ext, 2, below, |n| !dir.join(n).exists()).map(|n| dir.join(n))
}

/// Give the staged copy `tmp` what the original has besides its bytes: its modification time, its extended attributes
/// (Finder tags) and its permissions. The time goes first: a read-only mode would refuse it. A copy that can't have one
/// of them is still a whole copy, so each failure is logged and the export goes on.
fn keep_attributes(tmp: &Path, src: &Path) {
    let timed = std::fs::metadata(src)
        .and_then(|m| m.modified())
        .and_then(|at| std::fs::File::options().write(true).open(tmp).and_then(|f| f.set_modified(at)));
    if let Err(e) = timed {
        log::warn!("export: the copy of {} keeps today's date ({e})", src.display());
    }
    if let Err(e) = crate::safe_file::keep_mode(tmp, src) {
        log::warn!("export: {e}");
    }
}

/// One file as it is in `dir` under a name no other file has: copied to a hidden temporary name, flushed, read back
/// against the source ([`crate::upgrade_backup::copy_verified`], the one copy-and-verify of the catalog crate), and only
/// then given its name (never over a file that is there, never half-written under it).
/// `name` is the wanted name (a taken one gets a number); `exact` takes that name or fails with `AlreadyExists`.
fn copy_durable(src: &Path, dir: &Path, name: &str, exact: bool) -> std::io::Result<PathBuf> {
    static STAGED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    // (the staging name is the process's own, not the original's: a name at the file-name limit stages as well as any)
    let tmp = dir.join(format!(".{}-{}.partial", std::process::id(), STAGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    let _ = std::fs::remove_file(&tmp);
    let copied = (|| {
        crate::upgrade_backup::copy_verified(src, &tmp, None, &crate::upgrade_backup::CopyControl::NONE)?;
        keep_attributes(&tmp, src);
        // (a name another file took meanwhile is tried again: the next free one)
        for _ in 0..16 {
            let dest = if exact {
                dir.join(name)
            } else {
                unique_in(dir, name).ok_or_else(|| std::io::Error::other("no free file name in the Originals folder"))?
            };
            match crate::safe_file::publish_new(&tmp, &dest) {
                Ok(()) => return Ok(dest),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && !exact => continue,
                Err(e) => return Err(e),
            }
        }
        Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "no free file name in the Originals folder"))
    })();
    match std::fs::remove_file(&tmp) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => log::warn!("export: can't remove the staging file {}: {e}", tmp.display()),
        _ => {}
    }
    copied
}

/// The originals of `sub`'s photos copied into `dir/Originals` (the new catalog's folder), the photos pointed at the
/// copies: each file once ([`copy_durable`]), a raw's companion JPEG beside it; what can't be copied is in `report`.
fn copy_originals(sub: &mut Catalog, dir: &Path, report: &mut ExportReport) -> Result<()> {
    let originals = dir.join("Originals");
    std::fs::create_dir_all(&originals).map_err(ioe)?;
    // one copy per file (virtual copies share it)
    let mut copied: HashMap<String, String> = HashMap::new();
    // a raw's companion JPEG goes beside the raw's copy: its old path -> its new one (`None`: it couldn't be copied)
    let mut companions: HashMap<String, Option<String>> = HashMap::new();
    let ids: Vec<PhotoId> = sub.photos.keys().copied().collect();
    for id in ids {
        let Some(p) = sub.photos.get_mut(&id) else { continue };
        let Source::File { path } = &p.source else { continue };
        let path = path.clone();
        let new = match copied.get(&path) {
            Some(n) => n.clone(),
            None => {
                let file = Path::new(&path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "original".into());
                match copy_durable(Path::new(&path), &originals, &file, false) {
                    Ok(dest) => {
                        report.originals_copied += 1;
                        let n = dest.to_string_lossy().into_owned();
                        copied.insert(path.clone(), n.clone());
                        n
                    }
                    Err(e) => {
                        report.originals_failed.push((path.clone(), e.to_string()));
                        continue;
                    }
                }
            }
        };
        let p = Arc::make_mut(p);
        // the companion JPEG travels with the raw (it is renamed and moved with it): beside the copy, same name, or
        // not linked at all; never left pointing at the source library's file (when the raw's own copy failed, the
        // loop above skipped this photo: raw and companion both stay as they were, named by the source library)
        if let Some(old) = p.companion_jpeg.take() {
            let linked = companions
                .entry(old.clone())
                .or_insert_with(|| {
                    let ext = Path::new(&old).extension().map_or_else(|| "jpg".to_string(), |e| e.to_string_lossy().into_owned());
                    let stem = Path::new(&new).file_stem().map_or_else(|| "original".to_string(), |s| s.to_string_lossy().into_owned());
                    match copy_durable(Path::new(&old), &originals, &format!("{stem}.{ext}"), true) {
                        Ok(dest) => {
                            report.companions_copied += 1;
                            Some(dest.to_string_lossy().into_owned())
                        }
                        Err(e) => {
                            report.originals_failed.push((old.clone(), format!("companion JPEG, left unlinked: {e}")));
                            None
                        }
                    }
                })
                .clone();
            p.companion_jpeg = linked;
        }
        // the stamp describes the sidecar of the file that was copied; none was copied, so nothing is known of one
        p.xmp = None;
        p.source = Source::File { path: new };
    }
    // (the copies' names are reported durable only once the folder is: a device error here is the export's)
    crate::safe_file::try_sync_dir(&originals).map_err(|e| {
        CatalogError::Io(format!(
            "{}: the copied originals could not be made durable ({e}). The new catalog was left unfinished: check that the disk is still connected and has room, then export again",
            originals.display()
        ))
    })?;
    Ok(())
}

/// Export `opts` of `cat` as a new catalog `parent/name`.
pub fn export_catalog(cat: &Catalog, opts: &ExportOptions, parent: &Path, name: &str) -> Result<ExportReport> {
    let mut sub = subset(cat, opts);
    let entry = library::create(parent, name)?;
    let dir = entry.parent().map(Path::to_path_buf).ok_or_else(|| CatalogError::Invalid("catalog without a folder".into()))?;
    let mut report = ExportReport { entry: entry.clone(), ..Default::default() };
    if opts.include_originals {
        copy_originals(&mut sub, &dir, &mut report)?;
    }
    report.photos = sub.photos.len();
    report.albums = sub.albums.values().filter(|a| !a.folder).count();
    report.stacks = sub.stacks.len();
    let (mut j, _, _) = library::open(&entry)?;
    j.snapshot(&sub)?;
    drop(j);
    Ok(report)
}

// ---- import

/// Read the catalog at `path` (entry point or folder) without changing anything there: the v4
/// store read-only, the log replayed in memory; a v3 library read from copies of its files.
pub fn load_readonly(path: &Path) -> Result<Catalog> {
    load_readonly_with_report(path).map(|(cat, _)| cat)
}

/// What reading the other catalog left out or could not apply: what its photos and collections can't say about it.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadReport {
    /// For a legacy-format library (converted as it is read): what that left out or put right
    /// ([`crate::legacy::LegacyReport`]). `None` for any other catalog.
    pub legacy: Option<crate::legacy::LegacyReport>,
    /// Records of a native store that could not be read, so the photos, collections and stacks they held are not in
    /// the catalog the plan compares (things, one per record; the store is not changed).
    pub unreadable_records: usize,
    /// Of [`Self::unreadable_records`], the ones that failed their checksum: damaged on disk. Importing from a damaged
    /// catalog is a way to salvage it, so the rest is still read; these are left out rather than brought across wrong.
    pub damaged_records: usize,
    /// Records of the store's log, after the store, whose op did not apply (events, one per record).
    pub log_records_failed: usize,
}

impl ReadReport {
    /// Whether reading left anything out.
    pub fn any_loss(&self) -> bool {
        self.unreadable_records > 0 || self.log_records_failed > 0 || self.legacy.as_ref().is_some_and(crate::legacy::LegacyReport::any_loss)
    }

    /// What could not be read and is not in what the import compares, as one number of things (photos, collections,
    /// stacks, keyword-list entries, folder records, other entries, masks, records after a damaged one, and edit fields
    /// that came in unread, one per field, so a photo with several unreadable adds several): for a line that says "N
    /// left out". A legacy library's put-right lines
    /// ([`crate::legacy::LegacyReport::repaired`]) are events, not things, and are not in it.
    pub fn left_out(&self) -> usize {
        let legacy = self.legacy.as_ref().map_or(0, |l| {
            [
                l.photos_unreadable,
                l.albums_unreadable,
                l.stacks_unreadable,
                l.keywords_unreadable,
                l.folders_unreadable,
                l.other_unreadable,
                l.masks_left_out,
                l.edits_unreadable,
                l.records_after_damage,
            ]
            .iter()
            .fold(0usize, |sum, n| sum.saturating_add(*n))
        });
        self.unreadable_records.saturating_add(legacy)
    }

    /// Changes of the other catalog's log that did not apply (events: one per record or op), for a line that says "N
    /// changes could not be applied".
    pub fn events_failed(&self) -> usize {
        self.log_records_failed.saturating_add(self.legacy.as_ref().map_or(0, |l| l.skipped_records.saturating_add(l.skipped_batch_ops)))
    }
}

/// The most bytes read of one file of the other catalog: what the store reads of one of its own (`FsStore`'s cap).
const MAX_OTHER_READ: u64 = 8 << 30;

/// A file of the other catalog, read as the store reads one (never through a link, a FIFO or a device, and no more
/// than [`MAX_OTHER_READ`] bytes): `None` only when there is no such file; any other failure is an error, since a
/// catalog read without it is not the catalog.
fn read_other(path: &Path) -> Result<Option<Vec<u8>>> {
    read_other_max(path, MAX_OTHER_READ)
}

fn read_other_max(path: &Path, max: u64) -> Result<Option<Vec<u8>>> {
    use std::io::Read;
    let Some(mut file) = crate::safe_file::open_regular(path, std::fs::OpenOptions::new().read(true))
        .map_err(|e| CatalogError::Io(format!("{}: {e}", path.display())))?
    else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    (&mut file).take(max.saturating_add(1)).read_to_end(&mut bytes).map_err(|e| CatalogError::Io(format!("{}: {e}", path.display())))?;
    if bytes.len() as u64 > max {
        return Err(CatalogError::Io(format!(
            "{}: more than the {max} bytes of a catalog file that this app reads. It is damaged or not part of a catalog: import from a copy of the catalog that opens",
            path.display()
        )));
    }
    Ok(Some(bytes))
}

/// [`load_readonly`], and what reading it left out ([`ReadReport`]). Give the report to the plan
/// ([`ImportPlan::with_read_report`]) so whoever shows the plan can say what did not come across.
pub fn load_readonly_with_report(path: &Path) -> Result<(Catalog, ReadReport)> {
    let dir = library::resolve(path)?;
    // (a library whose restore did not finish holds files of two catalogs: nothing is read from it)
    crate::restore_apply::guard(&dir)?;
    // not one a program has open: its files change under the reader. Held until the read is done
    let _held = crate::lock::hold_for_reading(&dir).map_err(|e| CatalogError::Io(e.to_string()))?;
    // a library in the catalog format of this app's earlier name (crate::legacy), converted as it is read
    if crate::legacy::is_legacy(&dir) {
        let (cat, report) = crate::legacy::load(&dir)?;
        if report.any_loss() {
            log::warn!("older library {}: {report:?}", dir.display());
        } else {
            log::info!("older library {}: {report:?}", dir.display());
        }
        return Ok((cat, ReadReport { legacy: Some(report), ..Default::default() }));
    }
    let db_path = dir.join(DB_FILE);
    // (a store that can't even be looked at is an error, not "no store": the files below would be read as a v3 library;
    // a link to a store that isn't there counts as one, so it is refused when opened, not read as an empty v3 library)
    let has_store = match std::fs::symlink_metadata(&db_path) {
        Ok(_) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(CatalogError::Io(format!("{}: {e}", db_path.display()))),
    };
    if has_store {
        let mut db = CatalogDb::open(&db_path)?;
        let (mut cat, seq, unreadable) = db.load()?;
        let damaged = db.damaged();
        drop(db);
        // (the copy read here is only imported from, nothing is written back to the store, and what a damaged store holds
        // inconsistently (a photo in two stacks, a folder loop) would fail the import's batch: it is put right in memory,
        // without trimming any photo's History. A record that wasn't read can't be imported, so a stack or folder that named
        // one is only as complete as what can be brought across.)
        for r in cat.repair_structure() {
            log::warn!("{}: {r}", dir.display());
        }
        let mut report = ReadReport { unreadable_records: unreadable, damaged_records: damaged, ..Default::default() };
        // the log as `Journal::open` follows it ([`crate::journal::Follow`]): what comes after damage is left out, and
        // counted; a torn end is not
        // (no log is an empty one; a log that can't be read is not: its records are edits the plan would silently lack)
        let log = read_other(&dir.join(LOG))?.unwrap_or_default();
        let mut follow = crate::journal::Follow::new(&log, seq, crate::journal::decode_line);
        for (_, op) in follow.by_ref() {
            if cat.apply(op).is_err() {
                report.log_records_failed += 1;
            }
        }
        match follow.end {
            // (a change a newer build wrote refuses the whole import, as opening that library does)
            crate::journal::LogEnd::Newer(seq) => return Err(crate::journal::newer_record(seq)),
            crate::journal::LogEnd::Damaged { unread, .. } => report.log_records_failed += unread,
            crate::journal::LogEnd::Clean | crate::journal::LogEnd::Torn => {}
        }
        if report.any_loss() {
            log::warn!("{}: {report:?}", dir.display());
        }
        cat.revision = 0;
        return Ok((cat, report));
    }
    // (newest changes with nothing before them would read as an empty library with nothing left out)
    library::refuse_log_without_its_start(&dir)?;
    let m = MemStore::new();
    for f in [SNAPSHOT, LOG] {
        if let Some(b) = read_other(&dir.join(f))? {
            m.set(f, b);
        }
    }
    let (_, cat, loaded) = Journal::open_json(Box::new(m) as Box<dyn Store>, false)?;
    Ok((cat, ReadReport { log_records_failed: loaded.failed, ..Default::default() }))
}

/// What to do with a photo both catalogs have, when they differ.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ConflictRule {
    /// Keep this library's version.
    #[default]
    Keep,
    /// Take the other catalog's develop settings, History and Versions.
    ReplaceSettings,
    /// Take its settings and its metadata (rating, flag, label, descriptive metadata).
    ReplaceSettingsAndMetadata,
    /// Take its metadata only.
    ReplaceMetadata,
}

/// One photo both catalogs have, and how they differ.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Changed {
    /// Its id in the other catalog and in this library.
    pub source: PhotoId,
    pub target: PhotoId,
    pub file_name: String,
    pub settings_differ: bool,
    pub metadata_differ: bool,
}

/// The change preview.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportPlan {
    /// Photos only the other catalog has (its ids).
    pub new_photos: Vec<PhotoId>,
    /// Photos both have that differ.
    pub changed: Vec<Changed>,
    /// Photos both have, identical.
    pub unchanged: usize,
    /// Albums it has that this library doesn't (by name and folder path), and albums both have
    /// that it would add photos to.
    pub new_albums: Vec<String>,
    pub extended_albums: Vec<String>,
    /// What the new collections held that names nothing in the other catalog (so nothing here either) and is left out.
    pub dropped: ImportDropped,
    /// What reading the other catalog left out ([`load_readonly_with_report`]; set by [`ImportPlan::with_read_report`]).
    pub read: ReadReport,
}

/// What the import leaves out of the new collections and photos it brings, because it names a photo or a collection
/// that is in no catalog (damage in the other catalog already): never kept as the other catalog's number, which would
/// name a stranger here. Each count is of references, not of collections (but for [`Self::stacks`], of stacks).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportDropped {
    /// Entries of a collection's list of photos (and covers) that name no photo, in new collections and in the ones both
    /// catalogs have.
    pub album_photos: usize,
    /// Photos of the other catalog's regular collection whose place here is a smart collection or a folder, which hold
    /// no photos of their own: they come in with the rest of the import, not into that collection.
    pub membership: usize,
    /// Custom Order entries that name no photo of the collection.
    pub order_photos: usize,
    /// Photos named by a smart collection's list of photos.
    pub filter_photos: usize,
    /// Collections named by a smart collection (its Album rules or its collection filter).
    pub album_refs: usize,
    /// Photos placed in a saved layout.
    pub layout_photos: usize,
    /// Saved layouts that could not be read, so the collection comes without one.
    pub layouts: usize,
    /// Frames of a merged photo whose own photo is in no catalog.
    pub merge_frames: usize,
    /// Stacks of the other catalog with a photo this library already has and one it doesn't: the new photos come in
    /// ungrouped (a stack is only brought when every member is new). Counted in stacks.
    pub stacks: usize,
}

impl ImportDropped {
    /// Whether anything was left out.
    pub fn any(&self) -> bool {
        *self != ImportDropped::default()
    }

    /// Everything left out, each field counted as it says (references, and stacks for [`Self::stacks`]), for a line that
    /// says "N left out".
    pub fn total(&self) -> usize {
        [
            self.album_photos,
            self.membership,
            self.order_photos,
            self.filter_photos,
            self.album_refs,
            self.layout_photos,
            self.layouts,
            self.merge_frames,
            self.stacks,
        ]
        .iter()
        .fold(0usize, |sum, n| sum.saturating_add(*n))
    }
}

/// How photos are matched: the file, and the virtual copy's name (a photo that isn't one may carry a Copy Name too).
fn match_key(p: &Photo) -> Option<(String, Option<String>)> {
    match &p.source {
        Source::File { path } => Some((crate::query::folder_key(path), p.virtual_copy_name().map(str::to_string))),
        Source::Demo { .. } => None,
    }
}

fn metadata_differs(a: &Photo, b: &Photo) -> bool {
    a.rating != b.rating || a.flag != b.flag || a.label != b.label || a.meta != b.meta
}

fn settings_differ(a: &Photo, b: &Photo) -> bool {
    a.develop != b.develop || a.history != b.history || a.history_cursor != b.history_cursor || a.versions != b.versions
}

/// An album's place: its folder names from the top, and its own name.
fn album_path(cat: &Catalog, a: &Album) -> Vec<String> {
    let mut path = vec![a.name.clone()];
    let mut at = a.parent;
    let mut guard = 0;
    while let Some(id) = at {
        guard += 1;
        let Some(f) = cat.album(id) else { break };
        if guard > 1000 {
            break;
        }
        path.push(f.name.clone());
        at = f.parent;
    }
    path.reverse();
    path
}

/// Compare `other` with `cat`: the preview of an import.
pub fn plan_import(cat: &Catalog, other: &Catalog) -> ImportPlan {
    let here: HashMap<(String, Option<String>), PhotoId> = cat.photos().filter_map(|p| match_key(p).map(|k| (k, p.id))).collect();
    let mut plan = ImportPlan::default();
    for p in other.photos() {
        match match_key(p).and_then(|k| here.get(&k)).and_then(|id| cat.photo(*id)) {
            None => plan.new_photos.push(p.id),
            Some(t) => {
                let (s, m) = (settings_differ(t, p), metadata_differs(t, p));
                if s || m {
                    plan.changed.push(Changed { source: p.id, target: t.id, file_name: p.file_name.clone(), settings_differ: s, metadata_differ: m });
                } else {
                    plan.unchanged += 1;
                }
            }
        }
    }
    let here_albums: HashMap<Vec<String>, &Album> = cat.albums().map(|a| (album_path(cat, a), a)).collect();
    // what a new collection or photo would leave out is counted by the code that brings it, with the ids the other
    // catalog has standing for the ones they will become (an id that exists there is one that will be mapped)
    let (photo_of, album_of) = (|p: PhotoId| other.photo(p).map(|_| p), |a: AlbumId| other.album(a).map(|_| a));
    // (the kind it will have here: the collection of that name and place when this library has one, as `ops` decides)
    let is_smart = |a: AlbumId| match other.album(a) {
        Some(theirs) => here_albums.get(&album_path(other, theirs)).map_or_else(|| theirs.is_smart(), |h| h.is_smart()),
        None => false,
    };
    let lookup = Lookup { photo: &photo_of, album: &album_of, is_smart: &is_smart };
    for a in other.albums().filter(|a| !a.folder) {
        let path = album_path(other, a);
        let name = path.join(" / ");
        match here_albums.get(&path) {
            None => {
                plan.new_albums.push(name);
                remap_album(a.clone(), &lookup, &mut plan.dropped);
            }
            Some(h) if !h.folder && !h.is_smart() && !a.is_smart() => {
                plan.dropped.album_photos += a.photos.iter().filter(|p| photo_of(**p).is_none()).count();
                if !a.photos.is_empty() {
                    plan.extended_albums.push(name);
                }
            }
            // a regular collection whose place here holds no photos of its own (a smart collection, a folder)
            Some(_) if !a.is_smart() => plan.dropped.membership += a.photos.iter().filter(|p| photo_of(**p).is_some()).count(),
            Some(_) => {}
        }
    }
    for p in plan.new_photos.iter().filter_map(|id| other.photo(*id)) {
        if let Some(m) = &p.merge_sources {
            plan.dropped.merge_frames += m.frames.iter().filter(|f| f.photo.is_some_and(|ph| photo_of(ph).is_none())).count();
        }
    }
    let new_photos: HashSet<PhotoId> = plan.new_photos.iter().copied().collect();
    plan.dropped.stacks += other.stacks().filter(|s| split_stack(&s.photos, &new_photos)).count();
    plan
}

/// Whether a stack of the other catalog is only partly new: some of its photos are new here and some are photos this
/// library has already. Such a stack is not brought (its new photos arrive ungrouped), so the import counts it.
fn split_stack(members: &[PhotoId], new_photos: &HashSet<PhotoId>) -> bool {
    let new = members.iter().filter(|p| new_photos.contains(p)).count();
    new > 0 && new < members.len()
}

/// Where an id of the other catalog goes in this library: `None` for one that names nothing there (nothing to carry over).
struct Lookup<'a> {
    photo: &'a dyn Fn(PhotoId) -> Option<PhotoId>,
    album: &'a dyn Fn(AlbumId) -> Option<AlbumId>,
    /// Whether the other catalog's collection is a smart one (a filter's collection field can't test one).
    is_smart: &'a dyn Fn(AlbumId) -> bool,
}

/// `a`, a collection of the other catalog, as a new collection here: everything that names a photo or a collection
/// names this library's, and what can't be named is left out and counted in `dropped`. Its `id` and `parent` are the
/// caller's to set.
///
/// - its photos and cover, as the photos they are here; its Custom Order, of the members only, each once;
/// - a smart collection's list of photos and its Album rules and collection filter (a list left empty by this shows
///   nothing, as it did, rather than everything; an Album rule that names no collection gets a null value, which the
///   rule editor shows as "choose a collection"; what such a rule then matches is the rule engine's to say);
/// - the photos of a saved layout (an empty slot where the photo is in no catalog; a layout that can't be read goes).
fn remap_album(mut a: Album, to: &Lookup<'_>, dropped: &mut ImportDropped) -> Album {
    let listed = a.photos.len() + usize::from(a.cover.is_some());
    a.photos = a.photos.iter().filter_map(|p| (to.photo)(*p)).collect();
    a.cover = a.cover.and_then(|c| (to.photo)(c));
    dropped.album_photos += listed.saturating_sub(a.photos.len() + usize::from(a.cover.is_some()));
    a.quick = false;
    let members: HashSet<PhotoId> = a.photos.iter().copied().collect();
    let mut seen: HashSet<PhotoId> = HashSet::with_capacity(a.photo_order.len());
    let before = a.photo_order.len();
    a.photo_order = a.photo_order.iter().filter_map(|p| (to.photo)(*p)).filter(|p| members.contains(p) && seen.insert(*p)).collect();
    dropped.order_photos += before.saturating_sub(a.photo_order.len());
    if let Some(f) = a.smart.as_mut() {
        remap_filter(f, to, dropped);
    }
    if let Some(c) = a.creation.take() {
        a.creation = remap_creation(c, to, dropped);
    }
    a
}

fn remap_filter(f: &mut Filter, to: &Lookup<'_>, dropped: &mut ImportDropped) {
    if !f.only.is_empty() {
        let before = f.only.len();
        f.only = f.only.iter().filter_map(|p| (to.photo)(*p)).collect();
        dropped.filter_photos += before - f.only.len();
        // (an empty list means "no constraint": a list whose photos are all gone must say "nothing" instead)
        f.only_none |= f.only.is_empty();
    }
    if let Some(a) = f.album {
        match (to.album)(a).filter(|_| !(to.is_smart)(a)) {
            Some(n) => f.album = Some(n),
            None => {
                f.album = None;
                f.only_none = true;
                dropped.album_refs += 1;
            }
        }
    }
    if let Some(rs) = f.rule_set.as_mut() {
        remap_rules(rs, to, dropped);
    }
}

fn remap_rules(rs: &mut RuleSet, to: &Lookup<'_>, dropped: &mut ImportDropped) {
    for rule in &mut rs.rules {
        match rule {
            crate::Rule::Group { group } => remap_rules(group, to, dropped),
            crate::Rule::Field { field, value, .. } if field == "album" => {
                // (a value that isn't a whole number names no collection to begin with: it stays as it is)
                if let Some(id) = crate::rules::album_rule_id(value) {
                    *value = match (to.album)(id) {
                        Some(n) => serde_json::json!(n.0),
                        None => {
                            dropped.album_refs += 1;
                            serde_json::Value::Null
                        }
                    };
                }
            }
            crate::Rule::Field { .. } => {}
        }
    }
}

/// A saved layout with this library's photos in its cells. The document is the layout crate's JSON, opaque to the
/// catalog but for `cells[]` with `"type":"photo"` and the photo's id as text in `photo`, in `pages[]` and, for a
/// Custom Package's saved print, in `settings.layout.pages[]`; a document that is not that JSON can't be mapped and
/// is left out. A document with nothing to map is kept as it is, byte for byte.
fn remap_creation(c: Creation, to: &Lookup<'_>, dropped: &mut ImportDropped) -> Option<Creation> {
    let Ok(mut doc) = serde_json::from_str::<serde_json::Value>(&c.document) else {
        dropped.layouts += 1;
        return None;
    };
    let (mut changed, in_pages) = remap_cells(doc.get_mut("pages"), to);
    let (in_settings, lost_in_settings) = remap_cells(doc.pointer_mut("/settings/layout/pages"), to);
    changed |= in_settings;
    // (an earlier version's saved print holds the same cells twice: a photo is counted once)
    dropped.layout_photos += in_pages.max(lost_in_settings);
    if !changed {
        return Some(c);
    }
    match serde_json::to_string_pretty(&doc) {
        Ok(document) => Some(Creation { document, ..c }),
        Err(_) => {
            dropped.layouts += 1;
            None
        }
    }
}

/// Maps the photo cells of `pages`: whether any changed, and how many lost their photo.
fn remap_cells(pages: Option<&mut serde_json::Value>, to: &Lookup<'_>) -> (bool, usize) {
    let (mut changed, mut lost) = (false, 0);
    let Some(pages) = pages.and_then(serde_json::Value::as_array_mut) else { return (false, 0) };
    for cell in pages.iter_mut().filter_map(|p| p.get_mut("cells")).filter_map(serde_json::Value::as_array_mut).flatten() {
        let Some(cell) = cell.as_object_mut().filter(|c| c.get("type").and_then(serde_json::Value::as_str) == Some("photo")) else { continue };
        let Some(id) = cell.get("photo").and_then(serde_json::Value::as_str).and_then(|s| s.parse::<u64>().ok()) else { continue };
        match (to.photo)(PhotoId(id)) {
            Some(n) if n.0 == id => {}
            Some(n) => {
                cell.insert("photo".into(), serde_json::Value::String(n.0.to_string()));
                changed = true;
            }
            None => {
                cell.remove("photo");
                lost += 1;
                changed = true;
            }
        }
    }
    (changed, lost)
}

impl ImportPlan {
    /// The plan carrying what reading the other catalog left out ([`load_readonly_with_report`]).
    pub fn with_read_report(mut self, report: ReadReport) -> ImportPlan {
        self.read = report;
        self
    }

    /// The op that carries out the import into `cat` (ids allocated from it), as one undo step.
    pub fn ops(&self, cat: &mut Catalog, other: &Catalog, rule: ConflictRule) -> Op {
        self.ops_counted(cat, other, rule).0
    }

    /// [`ImportPlan::ops`], and what it left out (what [`ImportPlan::dropped`] said it would).
    pub(crate) fn ops_counted(&self, cat: &mut Catalog, other: &Catalog, rule: ConflictRule) -> (Op, ImportDropped) {
        let mut ops = Vec::new();
        let mut dropped = ImportDropped::default();
        // ids of the other catalog → this library's
        let mut map: HashMap<PhotoId, PhotoId> = self.changed.iter().map(|c| (c.source, c.target)).collect();
        let here: HashMap<(String, Option<String>), PhotoId> = cat.photos().filter_map(|p| match_key(p).map(|k| (k, p.id))).collect();
        for p in other.photos() {
            if let Some(t) = match_key(p).and_then(|k| here.get(&k)) {
                map.entry(p.id).or_insert(*t);
            }
        }
        for src in &self.new_photos {
            map.insert(*src, cat.alloc_photo_id());
        }
        // the flat-field maps the incoming photos use (added after the new photos, below): the link to the
        // reference photo becomes this library's id for that photo, or none when it doesn't come along
        let incoming = self.new_photos.iter().chain(self.changed.iter().map(|c| &c.source));
        let mut vignetting_calibration_ops = Vec::new();
        let mut wanted: BTreeMap<lcc_develop::VignettingMapId, ()> = BTreeMap::new();
        for p in incoming.filter_map(|id| other.photo(*id)) {
            for id in p.vignetting_map_ids() {
                wanted.insert(id.clone(), ());
            }
        }
        for id in wanted.into_keys() {
            if let Some(r) = other.vignetting_map(&id).filter(|_| cat.vignetting_map(&id).is_none()) {
                let mut r = (**r).clone();
                r.photo = r.photo.and_then(|p| map.get(&p).copied());
                vignetting_calibration_ops.push(Op::AddVignettingMap { id, record: Box::new(r) });
            }
        }
        // masters before their virtual copies
        let mut new: Vec<&Arc<Photo>> = self.new_photos.iter().filter_map(|id| other.photo(*id)).collect();
        new.sort_by_key(|p| p.copy_of.is_some());
        for p in new {
            let Some(id) = map.get(&p.id).copied() else { continue };
            let mut q = (**p).clone();
            q.id = id;
            q.copy_of = p.copy_of.and_then(|m| map.get(&m).copied());
            // the frames of a merge: this library's photos for them, none for a frame that is in no catalog
            if let Some(m) = q.merge_sources.as_mut() {
                for f in &mut m.frames {
                    f.photo = f.photo.and_then(|ph| map.get(&ph).copied());
                }
            }
            // the other catalog's embedded-metadata baseline is not this library's
            q.embedded = None;
            ops.push(Op::AddPhoto { photo: Box::new(q) });
            for r in other.remote_of(p.id) {
                if cat.photo_of_remote(&r.service, &r.account_id, &r.remote_id).is_none() {
                    let mut r = r.clone();
                    r.photo_id = id;
                    ops.push(Catalog::link_remote_op(r));
                }
            }
        }
        // (after the photos they may link to, before the settings that use them)
        ops.extend(vignetting_calibration_ops);
        for c in &self.changed {
            let Some(p) = other.photo(c.source) else { continue };
            let settings = matches!(rule, ConflictRule::ReplaceSettings | ConflictRule::ReplaceSettingsAndMetadata) && c.settings_differ;
            let metadata = matches!(rule, ConflictRule::ReplaceMetadata | ConflictRule::ReplaceSettingsAndMetadata) && c.metadata_differ;
            if settings {
                ops.push(Op::SetDevelop { id: c.target, settings: p.develop.clone(), label: "Import from Catalog".into(), edited: p.edited.clone() });
                ops.push(Op::SetHistory { id: c.target, history: p.history.clone() });
                ops.push(Op::SetHistoryCursor { id: c.target, cursor: p.history_cursor });
                ops.push(Op::SetVersions { id: c.target, versions: p.versions.clone() });
            }
            if metadata {
                ops.push(Op::SetRating { id: c.target, rating: p.rating });
                ops.push(Op::SetFlag { id: c.target, flag: p.flag });
                ops.push(Op::SetLabel { id: c.target, label: p.label });
                ops.push(Op::SetMeta { id: c.target, meta: Box::new(p.meta.clone()) });
            }
        }
        // albums: new ones (with their folders), and photos added to the ones both have. First every collection is
        // given its place (this library's id for it, found or new), so that what one names another by (a smart
        // collection's rules, a filter) can be written under the ids here whatever order they come in.
        enum Place {
            /// The collection both catalogs have.
            Found(AlbumId),
            /// A new one: its id and its folder.
            New(AlbumId, Option<AlbumId>),
        }
        let mut here_albums: HashMap<Vec<String>, AlbumId> = cat.albums().map(|a| (album_path(cat, a), a.id)).collect();
        let mut others: Vec<&Album> = other.albums().collect();
        others.sort_by_cached_key(|a| album_path(other, a).len());
        let mut placed: Vec<(&Album, Place)> = Vec::with_capacity(others.len());
        let mut album_map: HashMap<AlbumId, AlbumId> = HashMap::with_capacity(others.len());
        for a in others {
            let path = album_path(other, a);
            match here_albums.get(&path).and_then(|id| cat.album(*id)) {
                Some(h) => {
                    album_map.insert(a.id, h.id);
                    placed.push((a, Place::Found(h.id)));
                }
                None => {
                    let parent_path = path.get(..path.len().saturating_sub(1)).unwrap_or(&[]).to_vec();
                    let parent = if parent_path.is_empty() { None } else { here_albums.get(&parent_path).copied() };
                    let id = cat.alloc_album_id();
                    here_albums.insert(path, id);
                    album_map.insert(a.id, id);
                    placed.push((a, Place::New(id, parent)));
                }
            }
        }
        let photo_of = |p: PhotoId| map.get(&p).copied();
        let album_of = |a: AlbumId| album_map.get(&a).copied();
        // (a collection filter may not name a smart collection, as this library will have it: the one found here by path
        // when there is one, the other catalog's kind for one that is new)
        let is_smart = |a: AlbumId| match album_map.get(&a).and_then(|n| cat.album(*n)) {
            Some(here) => here.is_smart(),
            None => other.album(a).is_some_and(Album::is_smart),
        };
        let lookup = Lookup { photo: &photo_of, album: &album_of, is_smart: &is_smart };
        // what each collection both catalogs have holds once the sources before this one are in it: several collections of
        // the other catalog can share one path (nothing makes names unique), and each adds to the same one here
        let mut holds: HashMap<AlbumId, Vec<PhotoId>> = HashMap::new();
        let mut ordered: HashSet<AlbumId> = HashSet::new();
        let mut labelled: HashSet<AlbumId> = HashSet::new();
        for (a, place) in placed {
            match place {
                Place::Found(h) => {
                    let Some(h) = cat.album(h) else { continue };
                    // its colour label comes along when this one has none
                    if h.label.is_none() && !h.quick && a.label.is_some() && labelled.insert(h.id) {
                        ops.push(Op::SetAlbumLabel { id: h.id, label: a.label });
                    }
                    if !h.folder && !h.is_smart() && !a.is_smart() {
                        let so_far = holds.get(&h.id).unwrap_or(&h.photos);
                        let have: HashSet<PhotoId> = so_far.iter().copied().collect();
                        let mut all = so_far.clone();
                        all.extend(a.photos.iter().filter_map(|p| map.get(p).copied()).filter(|p| !have.contains(p)));
                        dropped.album_photos += a.photos.iter().filter(|p| !map.contains_key(p)).count();
                        // its Custom Order comes along when this one has none of its own (issue #2106): the
                        // other's order of the photos it now holds, the rest after them as they were added
                        let order: Vec<PhotoId> = if h.photo_order.is_empty() && !ordered.contains(&h.id) {
                            let members: HashSet<PhotoId> = all.iter().copied().collect();
                            let mut seen = HashSet::with_capacity(a.photo_order.len());
                            a.photo_order.iter().filter_map(|p| map.get(p).copied()).filter(|p| members.contains(p) && seen.insert(*p)).collect()
                        } else {
                            Vec::new()
                        };
                        if all.len() != so_far.len() {
                            holds.insert(h.id, all.clone());
                            ops.push(Op::SetAlbumPhotos { id: h.id, photos: all });
                        }
                        if !order.is_empty() {
                            ordered.insert(h.id);
                            ops.push(Op::SetAlbumPhotoOrder { id: h.id, order });
                        }
                    } else if !a.is_smart() {
                        dropped.membership += a.photos.iter().filter(|p| map.contains_key(p)).count();
                    }
                }
                Place::New(id, parent) => {
                    let mut n = remap_album(a.clone(), &lookup, &mut dropped);
                    n.id = id;
                    n.parent = parent;
                    ops.push(Op::AddAlbum { album: n });
                }
            }
        }
        // keywords and folder records this library doesn't have yet (what it says already wins)
        for l in other.keyword_list.values() {
            if cat.keyword_info(&l.path).is_none() {
                ops.push(Op::SetKeyword { path: l.path.clone(), info: Some(l.info.clone()) });
            }
        }
        for (folder, r) in &other.folder_records {
            if cat.folder_record(folder).is_none() {
                let mut r = r.clone();
                // the folder's Custom Order names the other catalog's photos: this library's ids for
                // them (the photos it doesn't take are left out of the order)
                r.photo_order = r.photo_order.iter().filter_map(|p| map.get(p).copied()).collect();
                ops.push(Op::SetFolderRecord { folder: folder.clone(), record: Some(r) });
            }
        }
        // stacks made only of new photos
        let new_photos: HashSet<PhotoId> = self.new_photos.iter().copied().collect();
        for s in other.stacks() {
            let ids: Vec<PhotoId> = s.photos.iter().filter_map(|p| map.get(p).copied()).collect();
            let all_new = s.photos.iter().all(|p| new_photos.contains(p));
            if all_new && ids.len() >= 2 {
                ops.push(Op::AddStack { stack: Stack { id: cat.alloc_stack_id(), photos: ids, collapsed: s.collapsed } });
            } else if split_stack(&s.photos, &new_photos) {
                dropped.stacks += 1;
            }
        }
        for p in self.new_photos.iter().filter_map(|id| other.photo(*id)) {
            if let Some(m) = &p.merge_sources {
                dropped.merge_frames += m.frames.iter().filter(|f| f.photo.is_some_and(|ph| !map.contains_key(&ph))).count();
            }
        }
        (Op::Batch { ops }, dropped)
    }
}

#[cfg(test)]
mod name_tests {
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lcc-transfer-names-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A copied original takes the first free numbered name, and is never given a taken one: when every numbered name
    /// is taken the copy fails (a line in the report) instead of replacing the file there (FX-235).
    #[test]
    fn a_copied_original_takes_a_free_name_and_never_a_taken_one() {
        let d = dir("unique");
        assert_eq!(unique_in(&d, "a.jpg"), Some(d.join("a.jpg")), "free: its own name");
        std::fs::write(d.join("a.jpg"), b"1").unwrap();
        assert_eq!(unique_in(&d, "a.jpg"), Some(d.join("a-2.jpg")));
        std::fs::write(d.join("a-2.jpg"), b"2").unwrap();
        std::fs::write(d.join("a-4.jpg"), b"4").unwrap();
        assert_eq!(unique_in(&d, "a.jpg"), Some(d.join("a-3.jpg")), "the first free number");
        // a name with no extension, and a hidden file's (no extension: the number goes after the whole name)
        std::fs::write(d.join("raw"), b"1").unwrap();
        assert_eq!(unique_in(&d, "raw"), Some(d.join("raw-2")));
        std::fs::write(d.join(".hid"), b"1").unwrap();
        assert_eq!(unique_in(&d, ".hid"), Some(d.join(".hid-2")));
        // every number below the bound taken (a-2 … a-4 here, with the bound at 5): none, not `a.jpg` again
        std::fs::write(d.join("a-3.jpg"), b"3").unwrap();
        assert_eq!(unique_in_below(&d, "a.jpg", 6).as_deref(), Some(d.join("a-5.jpg").as_path()), "below the bound: a number is left");
        assert_eq!(unique_in_below(&d, "a.jpg", 5), None, "at the bound: every number tried is taken");
        assert_eq!(unique_in_below(&d, "a.jpg", 2), None, "no number to try");
        let _ = std::fs::remove_dir_all(&d);
    }
}

#[cfg(test)]
mod k3_tests {
    use super::*;
    use crate::tests_v4::{Scratch, fill};

    fn photo(c: &mut Catalog, path: &str) -> PhotoId {
        let id = c.alloc_photo_id();
        let name = Path::new(path).file_name().unwrap().to_string_lossy().into_owned();
        c.apply(Op::AddPhoto { photo: Box::new(Photo::new(id, Source::File { path: path.into() }, &name, "JPEG", 60, 40, "2026-05-01T10:00:00")) })
            .unwrap();
        id
    }

    fn album(c: &mut Catalog, name: &str, photos: &[PhotoId]) -> AlbumId {
        let id = c.alloc_album_id();
        c.apply(Op::AddAlbum { album: Album::new(id, name) }).unwrap();
        c.apply(Op::SetAlbumPhotos { id, photos: photos.to_vec() }).unwrap();
        id
    }

    /// A custom order lists only what was exported: an id left behind is counted as left out by the import.
    #[test]
    fn an_exported_part_of_a_custom_order_holds_only_the_exported_photos() {
        let mut here = Catalog::new();
        let ids: Vec<PhotoId> = ["a", "b", "c"].iter().map(|n| photo(&mut here, &format!("/shoot/{n}.jpg"))).collect();
        let trip = album(&mut here, "Trip", &ids);
        let order = vec![ids[2], ids[1], ids[0]];
        here.apply(Op::SetAlbumPhotoOrder { id: trip, order: order.clone() }).unwrap();
        let op = here.folder_photo_order_op("/shoot", order);
        here.apply(op).unwrap();
        let sub = subset(&here, &ExportOptions { photos: vec![ids[0], ids[2]], ..Default::default() });
        assert_eq!(sub.album(trip).unwrap().photo_order, [ids[2], ids[0]]);
        assert_eq!(sub.folder_record("/shoot").unwrap().photo_order, [ids[2], ids[0]]);
        let mut empty = Catalog::new();
        let (_, dropped) = plan_import(&empty, &sub).ops_counted(&mut empty, &sub, ConflictRule::Keep);
        assert!(!dropped.any(), "nothing is left out: {dropped:?}");
    }

    /// An exported original is the file it was: its time and permissions, not only its bytes.
    #[test]
    fn an_exported_original_keeps_its_time_and_permissions() {
        let s = Scratch::new("export-attributes");
        let src = s.path().join("a.jpg");
        std::fs::write(&src, b"jpeg bytes").unwrap();
        let at = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        std::fs::File::options().write(true).open(&src).unwrap().set_modified(at).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o440)).unwrap();
        }
        let mut here = Catalog::new();
        let id = photo(&mut here, &src.to_string_lossy());
        let rep =
            export_catalog(&here, &ExportOptions { photos: vec![id], include_originals: true, include_previews: false }, s.path(), "Trip").unwrap();
        assert_eq!(rep.originals_copied, 1, "{:?}", rep.originals_failed);
        let copy = std::fs::metadata(s.path().join("Trip").join("Originals").join("a.jpg")).unwrap();
        assert_eq!(copy.modified().unwrap(), at);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(copy.permissions().mode() & 0o777, 0o440);
        }
    }

    // ---- #150: collections of one path

    #[test]
    fn collections_of_the_other_catalog_with_one_path_all_add_to_the_one_here() {
        let mut here = Catalog::new();
        let x = photo(&mut here, "/here/x.jpg");
        let trip = album(&mut here, "Trip", &[x]);
        let mut other = Catalog::new();
        let ids: Vec<PhotoId> = ["a", "b", "c", "d"].iter().map(|n| photo(&mut other, &format!("/other/{n}.jpg"))).collect();
        album(&mut other, "Trip", &ids[..2]);
        album(&mut other, "Trip", &ids[2..]);
        let plan = plan_import(&here, &other);
        let (op, dropped) = plan.ops_counted(&mut here, &other, ConflictRule::Keep);
        assert!(!dropped.any(), "nothing is left out: {dropped:?}");
        here.apply(op).unwrap();
        let held: Vec<String> = here.album(trip).unwrap().photos.iter().map(|p| here.photo(*p).unwrap().file_name.clone()).collect();
        assert_eq!(held, ["x.jpg", "a.jpg", "b.jpg", "c.jpg", "d.jpg"], "the second collection did not overwrite the first");
    }

    #[test]
    fn a_collection_both_have_takes_the_other_s_label_only_when_it_has_none() {
        for mine in [None, Some(crate::ColorLabel::Blue)] {
            let mut here = Catalog::new();
            let x = photo(&mut here, "/here/x.jpg");
            let trip = album(&mut here, "Trip", &[x]);
            here.apply(Op::SetAlbumLabel { id: trip, label: mine }).unwrap();
            let mut other = Catalog::new();
            let y = photo(&mut other, "/other/y.jpg");
            for (name, label) in [("Trip", crate::ColorLabel::Red), ("Trip", crate::ColorLabel::Green), ("New", crate::ColorLabel::Yellow)] {
                let id = album(&mut other, name, &[y]);
                other.apply(Op::SetAlbumLabel { id, label: Some(label) }).unwrap();
            }
            let plan = plan_import(&here, &other);
            let (op, _) = plan.ops_counted(&mut here, &other, ConflictRule::Keep);
            here.apply(op).unwrap();
            assert_eq!(here.album(trip).unwrap().label, mine.or(Some(crate::ColorLabel::Red)));
            let new = here.albums().find(|a| a.name == "New").unwrap();
            assert_eq!(new.label, Some(crate::ColorLabel::Yellow), "a new one brings its own");
        }
    }

    /// #179: the Custom Order of the first of several collections that share a path is the one that is kept; the
    /// second's does not replace it (it is of its own photos only).
    #[test]
    fn the_custom_order_of_the_first_of_several_collections_of_one_path_is_the_one_kept() {
        let mut here = Catalog::new();
        let x = photo(&mut here, "/here/x.jpg");
        let trip = album(&mut here, "Trip", &[x]);
        let mut other = Catalog::new();
        let ids: Vec<PhotoId> = ["a", "b", "c", "d"].iter().map(|n| photo(&mut other, &format!("/other/{n}.jpg"))).collect();
        for (members, order) in [(&ids[..2], [ids[1], ids[0]]), (&ids[2..], [ids[3], ids[2]])] {
            let id = album(&mut other, "Trip", members);
            other.apply(Op::SetAlbumPhotoOrder { id, order: order.to_vec() }).unwrap();
        }
        let plan = plan_import(&here, &other);
        let (op, dropped) = plan.ops_counted(&mut here, &other, ConflictRule::Keep);
        assert!(!dropped.any(), "{dropped:?}");
        here.apply(op).unwrap();
        let names = |ids: &[PhotoId]| ids.iter().map(|p| here.photo(*p).unwrap().file_name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&here.album(trip).unwrap().photo_order), ["b.jpg", "a.jpg"], "the first collection's order, not the second's");
    }

    // ---- #152: a stack that is only partly new is counted

    #[test]
    fn a_stack_with_a_photo_this_library_has_and_a_new_one_is_counted_not_silently_dropped() {
        let mut here = Catalog::new();
        let shared = photo(&mut here, "/shoot/shared.jpg");
        let _ = shared;
        let mut other = Catalog::new();
        let (s, n1, n2, n3) = (
            photo(&mut other, "/shoot/shared.jpg"),
            photo(&mut other, "/shoot/n1.jpg"),
            photo(&mut other, "/shoot/n2.jpg"),
            photo(&mut other, "/shoot/n3.jpg"),
        );
        for (members, id) in [(vec![s, n1], 1), (vec![n2, n3], 2)] {
            other.apply(Op::AddStack { stack: Stack { id: crate::StackId(id), photos: members, collapsed: false } }).unwrap();
        }
        let plan = plan_import(&here, &other);
        assert_eq!(plan.dropped.stacks, 1, "the mixed stack; the all-new one is brought");
        let (op, counted) = plan.ops_counted(&mut here, &other, ConflictRule::Keep);
        assert_eq!(counted, plan.dropped, "the plan says what the ops leave out");
        assert!(plan.dropped.any() && plan.dropped.total() == 1);
        here.apply(op).unwrap();
        assert_eq!(here.stacks().count(), 1, "only the all-new stack came");
    }

    #[test]
    fn a_stack_wholly_here_or_wholly_new_is_not_counted() {
        let mut here = Catalog::new();
        let (a, b) = (photo(&mut here, "/shoot/a.jpg"), photo(&mut here, "/shoot/b.jpg"));
        let _ = (a, b);
        let mut other = Catalog::new();
        let (a, b) = (photo(&mut other, "/shoot/a.jpg"), photo(&mut other, "/shoot/b.jpg"));
        other.apply(Op::AddStack { stack: Stack { id: crate::StackId(1), photos: vec![a, b], collapsed: false } }).unwrap();
        assert_eq!(plan_import(&here, &other).dropped.stacks, 0, "both here already: nothing arrives ungrouped");
    }

    // ---- #010 / #106 / #149: an unreadable log is an error, not an empty one

    fn v4_library(s: &Scratch) -> PathBuf {
        let dir = s.path().join("other");
        std::fs::create_dir_all(&dir).unwrap();
        let (mut j, mut c, _) = Journal::open(Box::new(crate::FsStore::open(&dir).unwrap())).unwrap();
        fill(&mut j, &mut c, 3);
        drop(j);
        dir
    }

    #[test]
    fn a_log_that_cannot_be_read_is_an_error_not_an_empty_log() {
        let s = Scratch::new("k3-read-v4");
        let dir = v4_library(&s);
        let (cat, report) = load_readonly_with_report(&dir).unwrap();
        assert_eq!(cat.len(), 3);
        assert!(!report.any_loss());
        // no log at all is an empty log
        let log = dir.join(LOG);
        let kept = std::fs::read(&log).unwrap();
        std::fs::remove_file(&log).unwrap();
        assert!(load_readonly_with_report(&dir).is_ok(), "a store without a log is read");
        // a log that is there but can't be read: not "no log"
        std::fs::create_dir(&log).unwrap();
        let e = load_readonly_with_report(&dir).unwrap_err();
        assert!(matches!(e, CatalogError::Io(_)), "{e:?}");
        assert!(e.to_string().contains(LOG), "{e}");
        std::fs::remove_dir(&log).unwrap();
        std::fs::write(&log, kept).unwrap();
        assert!(load_readonly_with_report(&dir).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn a_log_without_read_permission_is_an_error() {
        use std::os::unix::fs::PermissionsExt;
        let s = Scratch::new("k3-read-perm");
        let dir = v4_library(&s);
        let log = dir.join(LOG);
        std::fs::set_permissions(&log, std::fs::Permissions::from_mode(0o000)).unwrap();
        let readable_anyway = std::fs::File::open(&log).is_ok(); // running as root
        let r = load_readonly_with_report(&dir);
        std::fs::set_permissions(&log, std::fs::Permissions::from_mode(0o644)).unwrap();
        if readable_anyway {
            lcc_testkit::skip!(System, "the file mode doesn't bind this user (root)");
            return;
        }
        assert!(matches!(r, Err(CatalogError::Io(_))), "{r:?}");
    }

    /// The store's own name is a link to nothing: that is a store that can't be opened, not "no store" (which would
    /// read the v3 files, none, as an empty library).
    #[cfg(unix)]
    #[test]
    fn a_dangling_link_for_the_store_is_an_error_not_an_empty_catalog() {
        let s = Scratch::new("k3-dangling-store");
        let dir = v4_library(&s);
        let db = dir.join(DB_FILE);
        std::fs::remove_file(&db).unwrap();
        // (no v3 files either: what the link would otherwise be read as is an empty library)
        for v3 in [LOG, SNAPSHOT] {
            let _ = std::fs::remove_file(dir.join(v3));
        }
        std::os::unix::fs::symlink(s.path().join("nowhere"), &db).unwrap();
        let r = load_readonly_with_report(&dir);
        assert!(r.is_err(), "an empty catalog came back: {:?}", r.map(|(c, _)| c.len()));
    }

    // ---- #009: what is read of the other catalog is bounded

    #[test]
    fn a_file_of_the_other_catalog_is_read_up_to_the_cap_and_refused_past_it() {
        let s = Scratch::new("k3-read-cap");
        let f = s.path().join("catalog.log");
        assert_eq!(read_other_max(&f, 16).unwrap(), None, "no file: none");
        for (len, ok) in [(0usize, true), (15, true), (16, true), (17, false), (1000, false)] {
            std::fs::write(&f, vec![b'x'; len]).unwrap();
            let r = read_other_max(&f, 16);
            if ok {
                assert_eq!(r.unwrap().map(|b| b.len()), Some(len), "{len} bytes are within a cap of 16");
            } else {
                let e = r.unwrap_err();
                assert!(matches!(e, CatalogError::Io(_)) && e.to_string().contains("more than the 16 bytes"), "{len} bytes: {e}");
            }
        }
    }

    #[test]
    fn a_v3_snapshot_that_cannot_be_read_is_an_error_not_an_empty_catalog() {
        let s = Scratch::new("k3-read-v3");
        let dir = s.path().join("v3");
        std::fs::create_dir_all(&dir).unwrap();
        let snap = format!(
            "{{\"format\":\"lcc-catalog\",\"version\":{},\"seq\":0,\"catalog\":{}}}\n",
            crate::journal::VERSION,
            Catalog::new().to_snapshot()
        );
        std::fs::write(dir.join(SNAPSHOT), &snap).unwrap();
        assert_eq!(load_readonly_with_report(&dir).unwrap().0.len(), 0, "a readable one is read");
        std::fs::remove_file(dir.join(SNAPSHOT)).unwrap();
        std::fs::create_dir(dir.join(SNAPSHOT)).unwrap();
        assert!(load_readonly_with_report(&dir).is_err(), "an unreadable snapshot is never an empty catalog");
    }

    // ---- #151 / #107 / #021: export with originals

    fn raw_with_companion(s: &Scratch, companion: bool) -> (Catalog, PhotoId, PathBuf, PathBuf) {
        let files = s.path().join("files");
        std::fs::create_dir_all(&files).unwrap();
        let (raw, jpg) = (files.join("a.nef"), files.join("a.jpg"));
        std::fs::write(&raw, vec![7u8; 3 << 20]).unwrap();
        if companion {
            std::fs::write(&jpg, b"the companion").unwrap();
        }
        let mut c = Catalog::new();
        let id = photo(&mut c, &raw.to_string_lossy());
        let mut p = (**c.photo(id).unwrap()).clone();
        p.companion_jpeg = Some(jpg.to_string_lossy().into_owned());
        p.xmp = Some(p.xmp_stamp_now(Some(crate::xmp_state::SidecarStat { mtime: 5, size: 6, nanos: 0 })));
        c.photos.insert(id, Arc::new(p));
        (c, id, raw, jpg)
    }

    #[test]
    fn an_exported_raw_takes_its_companion_jpeg_along_and_links_the_copy() {
        let s = Scratch::new("k3-export-companion");
        let (c, id, raw, jpg) = raw_with_companion(&s, true);
        let opts = ExportOptions { photos: vec![id], include_originals: true, include_previews: false };
        let rep = export_catalog(&c, &opts, s.path(), "Out").unwrap();
        assert_eq!((rep.originals_copied, rep.companions_copied), (1, 1));
        assert!(rep.originals_failed.is_empty(), "{:?}", rep.originals_failed);
        let out = load_readonly(&rep.entry).unwrap();
        let p = out.photo(id).unwrap();
        let originals = s.path().join("Out").join("Originals");
        let Source::File { path } = &p.source else { panic!() };
        assert_eq!(Path::new(path), originals.join("a.nef"));
        assert_eq!(p.companion_jpeg.as_deref().map(Path::new), Some(originals.join("a.jpg").as_path()), "not the source library's file");
        assert_eq!(std::fs::read(originals.join("a.jpg")).unwrap(), b"the companion");
        assert_eq!(std::fs::read(originals.join("a.nef")).unwrap(), std::fs::read(&raw).unwrap());
        assert!(p.xmp.is_none(), "the stamp described the source's sidecar, which was not copied");
        assert!(raw.exists() && jpg.exists(), "the source is untouched");
        let leftovers: Vec<_> = std::fs::read_dir(&originals).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(leftovers.len(), 2, "no temporary files are left: {leftovers:?}");
    }

    #[test]
    fn a_companion_that_cannot_be_copied_is_unlinked_and_reported_never_left_pointing_at_the_source() {
        let s = Scratch::new("k3-export-nocompanion");
        let (c, id, _, jpg) = raw_with_companion(&s, false);
        let opts = ExportOptions { photos: vec![id], include_originals: true, include_previews: false };
        let rep = export_catalog(&c, &opts, s.path(), "Out").unwrap();
        assert_eq!((rep.originals_copied, rep.companions_copied), (1, 0));
        assert_eq!(rep.originals_failed.len(), 1);
        assert_eq!(rep.originals_failed[0].0, jpg.to_string_lossy());
        let out = load_readonly(&rep.entry).unwrap();
        assert_eq!(out.photo(id).unwrap().companion_jpeg, None);
        let originals = s.path().join("Out").join("Originals");
        assert!(originals.join("a.nef").exists());
    }

    #[test]
    fn without_originals_the_photo_and_its_companion_still_name_the_source_files() {
        let s = Scratch::new("k3-export-plain");
        let (c, id, raw, jpg) = raw_with_companion(&s, true);
        let opts = ExportOptions { photos: vec![id], include_originals: false, include_previews: false };
        let rep = export_catalog(&c, &opts, s.path(), "Out").unwrap();
        let p = load_readonly(&rep.entry).unwrap().photo(id).unwrap().clone();
        assert_eq!(p.source, Source::File { path: raw.to_string_lossy().into_owned() });
        assert_eq!(p.companion_jpeg.as_deref(), Some(&*jpg.to_string_lossy()));
        assert!(p.xmp.is_some(), "the stamp still describes the sidecar next to the file it names");
    }

    #[test]
    fn a_copy_never_replaces_a_file_that_is_there_and_leaves_no_partial() {
        let s = Scratch::new("k3-copy-durable");
        let dir = s.path().join("o");
        std::fs::create_dir_all(&dir).unwrap();
        let src = s.path().join("a.jpg");
        std::fs::write(&src, b"new").unwrap();
        std::fs::write(dir.join("a.jpg"), b"theirs").unwrap();
        let made = copy_durable(&src, &dir, "a.jpg", false).unwrap();
        assert_eq!(made, dir.join("a-2.jpg"));
        assert_eq!(std::fs::read(dir.join("a.jpg")).unwrap(), b"theirs");
        // a name that must be exact is refused, not numbered or replaced
        let e = copy_durable(&src, &dir, "a.jpg", true).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(dir.join("a.jpg")).unwrap(), b"theirs");
        // a source that can't be read leaves nothing behind
        assert!(copy_durable(&s.path().join("missing.jpg"), &dir, "m.jpg", false).is_err());
        let names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert!(names.iter().all(|n| !n.ends_with(".partial")), "{names:?}");
    }

    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    fn with_fault<T>(f: crate::upgrade_backup::Fault, run: impl FnOnce() -> T) -> T {
        crate::upgrade_backup::FAULT.with(|c| c.set(Some(f)));
        let out = run();
        crate::upgrade_backup::FAULT.with(|c| c.set(None));
        out
    }

    /// #172 / #106: a copy that reads back different from the source is refused, and nothing of it is left: not under
    /// the wanted name, not as a staging file.
    #[test]
    fn a_copy_that_reads_back_different_is_refused_and_nothing_is_published() {
        let s = Scratch::new("k3-copy-spoiled");
        let dir = s.path().join("o");
        std::fs::create_dir_all(&dir).unwrap();
        let src = s.path().join("a.jpg");
        std::fs::write(&src, vec![1u8; (1 << 20) + 5]).unwrap();
        let e = with_fault(crate::upgrade_backup::Fault::Spoiled, || copy_durable(&src, &dir, "a.jpg", false)).unwrap_err();
        assert!(e.to_string().contains("doesn't match"), "{e}");
        assert!(names_in(&dir).is_empty(), "nothing is left in Originals: {:?}", names_in(&dir));
        // the same copy, not spoiled, is made
        assert_eq!(copy_durable(&src, &dir, "a.jpg", false).unwrap(), dir.join("a.jpg"));
        assert_eq!(names_in(&dir), ["a.jpg"]);
    }

    /// The copy's data is flushed to disk before it is read back and published (a copy that is only in the cache is no
    /// durable copy of the user's original).
    #[test]
    fn a_copy_is_flushed_to_disk_before_it_is_published() {
        let s = Scratch::new("k3-copy-flushed");
        let dir = s.path().join("o");
        std::fs::create_dir_all(&dir).unwrap();
        let src = s.path().join("a.jpg");
        std::fs::write(&src, b"original").unwrap();
        let _plain = crate::safe_file::full_sync_unsupported();
        let before = crate::safe_file::plain_fsyncs_on_this_thread();
        copy_durable(&src, &dir, "a.jpg", false).unwrap();
        assert_eq!(crate::safe_file::plain_fsyncs_on_this_thread() - before, 1, "the copy was flushed once");
    }

    /// #003 / #130: a signal that interrupts a read of the original does not fail its copy (the backups and the export of
    /// originals are one copy).
    #[test]
    fn an_interrupted_read_of_an_original_does_not_fail_its_export() {
        let s = Scratch::new("k3-copy-eintr");
        let dir = s.path().join("o");
        std::fs::create_dir_all(&dir).unwrap();
        let src = s.path().join("a.jpg");
        std::fs::write(&src, b"original").unwrap();
        let made = with_fault(crate::upgrade_backup::Fault::InterruptedReads, || copy_durable(&src, &dir, "a.jpg", false));
        assert_eq!(made.unwrap(), dir.join("a.jpg"));
        assert_eq!(std::fs::read(dir.join("a.jpg")).unwrap(), b"original");
    }

    /// #007: the original is rewritten (a new file renamed over it) after it was copied: the copy still is the file that
    /// was read, and is accepted.
    #[test]
    fn an_original_rewritten_while_it_is_copied_is_not_a_mismatch() {
        let s = Scratch::new("k3-copy-rewritten");
        let dir = s.path().join("o");
        std::fs::create_dir_all(&dir).unwrap();
        let src = s.path().join("a.jpg");
        std::fs::write(&src, b"original").unwrap();
        let made = with_fault(crate::upgrade_backup::Fault::SourceRewritten, || copy_durable(&src, &dir, "a.jpg", false));
        assert_eq!(std::fs::read(made.unwrap()).unwrap(), b"original", "the bytes that were read");
        assert_ne!(std::fs::read(&src).unwrap(), b"original", "the source is the new file");
    }

    /// #023 / #087: the staging name does not grow with the original's: a name at the file-name limit is copied.
    #[cfg(unix)]
    #[test]
    fn an_original_with_a_name_at_the_file_name_limit_is_copied() {
        let s = Scratch::new("k3-copy-longname");
        let dir = s.path().join("o");
        std::fs::create_dir_all(&dir).unwrap();
        let name = format!("{}.jpg", "n".repeat(251));
        assert_eq!(name.len(), 255);
        let src = s.path().join(&name);
        std::fs::write(&src, b"long").unwrap();
        assert_eq!(copy_durable(&src, &dir, &name, false).unwrap(), dir.join(&name));
        assert_eq!(names_in(&dir), [name]);
    }

    // ---- #105: the folder of the copies is made durable, and a failure is the export's

    #[test]
    fn an_export_whose_originals_folder_cannot_be_flushed_fails_instead_of_reporting_success() {
        let s = Scratch::new("k3-export-dirsync");
        let (c, id, _, _) = raw_with_companion(&s, true);
        let opts = ExportOptions { photos: vec![id], include_originals: true, include_previews: false };
        let mut sub = subset(&c, &opts);
        let mut report = ExportReport::default();
        {
            let _fault = crate::safe_file::fail_dir_syncs();
            let e = copy_originals(&mut sub, s.path(), &mut report).expect_err("a folder that can't be flushed is no durable export");
            assert!(e.to_string().contains("the copied originals could not be made durable"), "{e}");
        }
        // the same export with a folder that flushes
        let (mut sub, mut report) = (subset(&c, &opts), ExportReport::default());
        copy_originals(&mut sub, &s.path().join("again"), &mut report).unwrap();
        assert_eq!(report.originals_copied, 1);
    }

    // ---- #190: ambiguous companion cases

    fn export_originals(c: &Catalog, ids: &[PhotoId], s: &Scratch) -> (ExportReport, Catalog, PathBuf) {
        let opts = ExportOptions { photos: ids.to_vec(), include_originals: true, include_previews: false };
        let rep = export_catalog(c, &opts, s.path(), "Out").unwrap();
        let out = load_readonly(&rep.entry).unwrap();
        (rep, out, s.path().join("Out").join("Originals"))
    }

    fn with_companion(c: &mut Catalog, id: PhotoId, jpg: &Path) {
        let mut p = (**c.photo(id).unwrap()).clone();
        p.companion_jpeg = Some(jpg.to_string_lossy().into_owned());
        c.photos.insert(id, Arc::new(p));
    }

    #[test]
    fn a_raw_renamed_in_originals_takes_its_own_companion_under_the_new_name() {
        let s = Scratch::new("k3-export-renamed");
        let mut c = Catalog::new();
        let mut ids = Vec::new();
        for (d, text) in [("d1", "first"), ("d2", "second")] {
            let dir = s.path().join(d);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("a.nef"), format!("raw {text}")).unwrap();
            std::fs::write(dir.join("a.jpg"), text).unwrap();
            let id = photo(&mut c, &dir.join("a.nef").to_string_lossy());
            with_companion(&mut c, id, &dir.join("a.jpg"));
            ids.push(id);
        }
        let (rep, out, originals) = export_originals(&c, &ids, &s);
        assert!(rep.originals_failed.is_empty(), "{:?}", rep.originals_failed);
        assert_eq!((rep.originals_copied, rep.companions_copied), (2, 2));
        let second = out.photo(ids[1]).unwrap();
        assert_eq!(second.companion_jpeg.as_deref().map(Path::new), Some(originals.join("a-2.jpg").as_path()), "beside a-2.nef, under its stem");
        assert_eq!(std::fs::read(originals.join("a-2.jpg")).unwrap(), b"second");
        assert_eq!(std::fs::read(originals.join("a.jpg")).unwrap(), b"first");
    }

    #[test]
    fn a_companion_whose_name_is_taken_in_originals_is_unlinked_and_the_file_there_is_kept() {
        let s = Scratch::new("k3-export-taken");
        let mut c = Catalog::new();
        let plain_dir = s.path().join("plain");
        let raw_dir = s.path().join("raw");
        std::fs::create_dir_all(&plain_dir).unwrap();
        std::fs::create_dir_all(&raw_dir).unwrap();
        std::fs::write(plain_dir.join("a.jpg"), b"a photo of its own").unwrap();
        std::fs::write(raw_dir.join("a.nef"), b"raw").unwrap();
        std::fs::write(raw_dir.join("a.jpg"), b"the companion").unwrap();
        let plain = photo(&mut c, &plain_dir.join("a.jpg").to_string_lossy());
        let raw = photo(&mut c, &raw_dir.join("a.nef").to_string_lossy());
        with_companion(&mut c, raw, &raw_dir.join("a.jpg"));
        let (rep, out, originals) = export_originals(&c, &[plain, raw], &s);
        assert_eq!((rep.originals_copied, rep.companions_copied), (2, 0));
        assert_eq!(rep.originals_failed.len(), 1, "{:?}", rep.originals_failed);
        assert!(rep.originals_failed[0].1.contains("left unlinked"), "{:?}", rep.originals_failed);
        assert_eq!(out.photo(raw).unwrap().companion_jpeg, None);
        assert_eq!(std::fs::read(originals.join("a.jpg")).unwrap(), b"a photo of its own", "never replaced");
    }

    #[test]
    fn virtual_copies_of_one_raw_share_one_copy_of_it_and_of_its_companion() {
        let s = Scratch::new("k3-export-shared");
        let (mut c, id, _, _) = raw_with_companion(&s, true);
        let mut vc = (**c.photo(id).unwrap()).clone();
        vc.id = c.alloc_photo_id();
        vc.copy_of = Some(id);
        let vc_id = vc.id;
        c.photos.insert(vc_id, Arc::new(vc));
        let (rep, out, originals) = export_originals(&c, &[id, vc_id], &s);
        assert!(rep.originals_failed.is_empty(), "{:?}", rep.originals_failed);
        assert_eq!((rep.originals_copied, rep.companions_copied), (1, 1), "one file each, however many photos name it");
        let want = Some(originals.join("a.jpg").to_string_lossy().into_owned());
        assert_eq!(out.photo(id).unwrap().companion_jpeg, want);
        assert_eq!(out.photo(vc_id).unwrap().companion_jpeg, want);
    }
}
