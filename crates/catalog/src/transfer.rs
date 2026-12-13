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
    /// Originals that couldn't be copied (missing, unreadable): path and reason. Their photos are
    /// exported pointing at the original location.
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

/// Export `opts` of `cat` as a new catalog `parent/name`.
pub fn export_catalog(cat: &Catalog, opts: &ExportOptions, parent: &Path, name: &str) -> Result<ExportReport> {
    let mut sub = subset(cat, opts);
    let entry = library::create(parent, name)?;
    let dir = entry.parent().map(Path::to_path_buf).ok_or_else(|| CatalogError::Invalid("catalog without a folder".into()))?;
    let mut report = ExportReport { entry: entry.clone(), ..Default::default() };
    if opts.include_originals {
        let originals = dir.join("Originals");
        std::fs::create_dir_all(&originals).map_err(ioe)?;
        // one copy per file (virtual copies share it)
        let mut copied: HashMap<String, String> = HashMap::new();
        let ids: Vec<PhotoId> = sub.photos.keys().copied().collect();
        for id in ids {
            let Some(p) = sub.photos.get_mut(&id) else { continue };
            let Source::File { path } = &p.source else { continue };
            let path = path.clone();
            let new = match copied.get(&path) {
                Some(n) => n.clone(),
                None => {
                    let file = Path::new(&path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "original".into());
                    let Some(dest) = unique_in(&originals, &file) else {
                        report.originals_failed.push((path.clone(), format!("{file}: no free file name in the Originals folder")));
                        continue;
                    };
                    match std::fs::copy(&path, &dest) {
                        Ok(_) => {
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
            Arc::make_mut(p).source = Source::File { path: new };
        }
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
    /// stacks, keyword-list entries, folder records, other entries, masks, records after a damaged one, photos whose
    /// edits came in unread): for a line that says "N left out". A legacy library's put-right lines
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

/// [`load_readonly`], and what reading it left out ([`ReadReport`]). Give the report to the plan
/// ([`ImportPlan::with_read_report`]) so whoever shows the plan can say what did not come across.
pub fn load_readonly_with_report(path: &Path) -> Result<(Catalog, ReadReport)> {
    let dir = library::resolve(path)?;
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
    if db_path.exists() {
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
        // the log as `Journal::open` follows it: records after the store's, in order, up to the first that is damaged or
        // doesn't follow (what comes after it is left out, and counted; a torn end is not)
        let log = std::fs::read(dir.join(LOG)).unwrap_or_default();
        let mut next = seq.saturating_add(1);
        let mut lines = log.split(|b| *b == b'\n').filter(|l| !l.iter().all(u8::is_ascii_whitespace));
        for line in lines.by_ref() {
            let Some((s, op)) = crate::journal::decode_line_or_resync(line, next.saturating_sub(1)) else {
                // a bad line with no record after it is the torn end of an append the app never finished (the open drops it as
                // torn, not as damage): nothing committed was left out. One with a record after it is damage.
                if lines.clone().any(crate::journal::line_is_a_record) {
                    report.log_records_failed += 1;
                } else {
                    let _ = lines.by_ref().count();
                }
                break;
            };
            if s < next {
                continue;
            }
            if s != next {
                report.log_records_failed += 1;
                break;
            }
            next = next.saturating_add(1);
            if cat.apply(op).is_err() {
                report.log_records_failed += 1;
            }
        }
        report.log_records_failed += lines.count();
        if report.any_loss() {
            log::warn!("{}: {report:?}", dir.display());
        }
        cat.revision = 0;
        return Ok((cat, report));
    }
    let m = MemStore::new();
    for f in [SNAPSHOT, LOG] {
        if let Ok(b) = std::fs::read(dir.join(f)) {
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
/// name a stranger here. Each count is of references, not of collections.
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
}

impl ImportDropped {
    /// Whether anything was left out.
    pub fn any(&self) -> bool {
        *self != ImportDropped::default()
    }

    /// Everything left out, counted in references (what each field says it counts), for a line that says "N left out".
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
    plan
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
/// catalog but for `pages[].cells[]` with `"type":"photo"` and the photo's id as text in `photo`; a document that is
/// not that JSON can't be mapped and is left out. A document with nothing to map is kept as it is, byte for byte.
fn remap_creation(c: Creation, to: &Lookup<'_>, dropped: &mut ImportDropped) -> Option<Creation> {
    let Ok(mut doc) = serde_json::from_str::<serde_json::Value>(&c.document) else {
        dropped.layouts += 1;
        return None;
    };
    let mut changed = false;
    if let Some(pages) = doc.get_mut("pages").and_then(serde_json::Value::as_array_mut) {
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
                    dropped.layout_photos += 1;
                    changed = true;
                }
            }
        }
    }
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
        for (a, place) in placed {
            match place {
                Place::Found(h) => {
                    let Some(h) = cat.album(h) else { continue };
                    if !h.folder && !h.is_smart() && !a.is_smart() {
                        let have: HashSet<PhotoId> = h.photos.iter().copied().collect();
                        let mut all = h.photos.clone();
                        all.extend(a.photos.iter().filter_map(|p| map.get(p).copied()).filter(|p| !have.contains(p)));
                        dropped.album_photos += a.photos.iter().filter(|p| !map.contains_key(p)).count();
                        // its Custom Order comes along when this one has none of its own (issue #2106): the
                        // other's order of the photos it now holds, the rest after them as they were added
                        let order: Vec<PhotoId> = if h.photo_order.is_empty() {
                            let members: HashSet<PhotoId> = all.iter().copied().collect();
                            let mut seen = HashSet::with_capacity(a.photo_order.len());
                            a.photo_order.iter().filter_map(|p| map.get(p).copied()).filter(|p| members.contains(p) && seen.insert(*p)).collect()
                        } else {
                            Vec::new()
                        };
                        if all.len() != h.photos.len() {
                            ops.push(Op::SetAlbumPhotos { id: h.id, photos: all });
                        }
                        if !order.is_empty() {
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
