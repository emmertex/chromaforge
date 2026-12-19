//! Trim and splice: what a restore does with a cache tied to photo ids instead of setting it aside.
//!
//! A restore that sets every such cache aside throws away hours of work (a face scan of a large library takes days). A cache
//! entry is worth keeping when the catalog the restore brings back backs it: the photo is there, its pixels are the ones the
//! entry was made from, the region it holds an embedding of is one the photo has. This module reads those facts from the staged
//! catalog ([`Facts`], one record at a time) and hands each store to a [`CacheOps`] that knows its format, which writes the
//! store's new content into the staging folder. The formats live with the stores (the engine); this crate only plans, stages
//! and moves, and the new file goes through the same journal as any staged file (kind `trim`, the original set aside).
//!
//! It runs once the library is closed and flushed ([`Plan::rework_caches`]), so what it reads of the library's own caches is
//! what they will hold.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use crate::db::{CatalogDb, PhotoFacts};
use crate::restore::{Plan, RestoreError, Staged, exists, refused, report_of};
use crate::restore_journal::Kind;
use crate::restore_lineage::Outcome;

/// What the restored catalog says of one photo.
#[derive(Clone, Debug, PartialEq)]
pub struct Fact {
    /// What the pixels were made from, as the ML stores fingerprint it ([`CacheOps::fingerprint`]).
    pub fingerprint: u64,
    /// The photo has a face or an ignored face: its face search has a result in the catalog.
    pub has_face_region: bool,
    /// The rectangles of its `Face` regions, `[x0, y0, x1, y1]` (an embedding is matched to one by the engine's `region_key`).
    pub faces: Vec<[f64; 4]>,
}

/// What the staged catalog says of its photos, by id.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    photos: HashMap<u64, Fact>,
    /// Photo records that could not be read: their photos are not in `photos`, so nothing about them is kept.
    pub unreadable: u64,
}

impl Facts {
    /// Read the facts of the store at `store` (a v4 catalog, read without writing), one record at a time; `fingerprint` is the
    /// stores' own fingerprint of a photo's pixels.
    pub fn read(store: &Path, fingerprint: &dyn Fn(&PhotoFacts) -> u64) -> Result<Facts, String> {
        let mut db = CatalogDb::open(store).map_err(|e| e.to_string())?;
        let mut photos = HashMap::new();
        let mut take = |p: &PhotoFacts| {
            let faces = p
                .meta
                .regions
                .iter()
                .filter(|r| r.kind == lcc_meta::RegionKind::Face)
                .map(|r| [r.rect.x0, r.rect.y0, r.rect.x1, r.rect.y1])
                .collect();
            photos.insert(p.id.0, Fact { fingerprint: fingerprint(p), has_face_region: lcc_meta::has_face_region(&p.meta.regions), faces });
        };
        let log = crate::restore::staged_log(store).map_err(|e| format!("the log beside it can't be read: {e}"))?;
        let unreadable = match log {
            // (the log holds what the store does not yet: the catalog is loaded whole and asked)
            Some(log) => {
                let (catalog, _) = db.load_with_log(&log).map_err(|e| e.to_string())?;
                for photo in catalog.photos() {
                    let p = serde_json::to_value(photo).and_then(serde_json::from_value::<PhotoFacts>).map_err(|e| e.to_string())?;
                    take(&p);
                }
                db.unreadable() as u64
            }
            None => db.scan_photo_facts(&mut take).map_err(|e| e.to_string())?,
        };
        Ok(Facts { photos, unreadable })
    }

    /// Facts made by hand (for tests of a store's format).
    pub fn from_photos(photos: impl IntoIterator<Item = (u64, Fact)>) -> Facts {
        Facts { photos: photos.into_iter().collect(), unreadable: 0 }
    }

    pub fn get(&self, photo: u64) -> Option<&Fact> {
        self.photos.get(&photo)
    }

    /// The photo is in the restored catalog.
    pub fn has(&self, photo: u64) -> bool {
        self.photos.contains_key(&photo)
    }

    pub fn len(&self) -> usize {
        self.photos.len()
    }

    pub fn is_empty(&self) -> bool {
        self.photos.is_empty()
    }
}

/// One cache the plan hands to its [`CacheOps`].
pub struct CacheJob<'a> {
    /// The file's name in the library's folder (`ml-embeddings-clip.bin`).
    pub name: &'a str,
    /// The library's folder, closed and flushed: a store may read its siblings (the scanned set is reconciled against the face
    /// embeddings the library holds).
    pub library: &'a Path,
    /// The library's own file.
    pub inplace: &'a Path,
    /// The backup's own file (its staged copy), when the backup has one: the library's is spliced with it.
    pub backup: Option<&'a Path>,
    /// Where the new file goes if there is one to write.
    pub out: &'a Path,
    /// The trim point: ids below it may be kept (`None`: not defined, every entry is checked against the catalog over the whole
    /// range).
    pub limit: Option<u64>,
    /// The backup has no chain and the library's records a fork: ids from there up may name other photos in the backup than
    /// the library's of the same number, so a record with nothing else to back it (a scan mark) is not kept for them.
    pub reissued_from: Option<u64>,
    pub facts: &'a Facts,
}

/// What a store did with its job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CacheResult {
    /// The library's file is right as it is (nothing to drop, nothing to add): it stays where it is, untouched.
    Unchanged,
    /// A new file was written to `out`: `kept` entries came from the library's, `dropped` of the library's were not kept.
    Rewritten { kept: u64, dropped: u64, from_backup: u64, rescan: Option<u64> },
    /// The store can't be read as it is (the app would ignore and overwrite it): it is set aside, whole, as without a rework.
    Unloadable(String),
    /// The store is readable and its new file could not be written (a full disk): the restore is refused.
    NotWritten(String),
}

/// What knows the formats of the caches.
pub trait CacheOps {
    /// A name of a file in the library's folder this reworks.
    fn handles(&self, name: &str) -> bool;
    /// What identifies a photo's pixels in the stores that fingerprint them.
    fn fingerprint(&self, photo: &PhotoFacts) -> u64;
    /// Rework one store. An error is the store being unreadable: it is set aside.
    fn rework(&self, job: &CacheJob<'_>) -> Result<CacheResult, String>;
}

/// What a restore does with the caches it can rework.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CachePolicy {
    /// What the relation of the library and the backup says: rework them, unless the backup is another library's.
    #[default]
    Auto,
    /// Set them aside whatever the relation (the user's choice where the history is unproven).
    SetAside,
    /// Rework them even where the backup is another library's (the user's choice, with the cost shown).
    KeepAnyway,
}

/// Options of [`Plan::rework_caches`].
#[derive(Clone, Copy, Debug, Default)]
pub struct ReworkOptions {
    pub policy: CachePolicy,
    /// The library's counter, exactly, where the caller has it (an open library's, from the session). `None`: what the plan read.
    pub library_next: Option<u64>,
}

/// What became of one cache.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheFate {
    /// Left in place, as it is.
    Kept,
    /// The library's store cut down to what the catalog backs.
    Trimmed,
    /// The library's store cut down, with the backup's own entries added.
    Spliced,
    /// Not readable: set aside whole.
    Unloadable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheChange {
    pub path: String,
    pub fate: CacheFate,
    pub kept: u64,
    pub dropped: u64,
    pub from_backup: u64,
    pub why: Option<String>,
}

impl Plan {
    /// Rework the caches the plan would set aside, against the staged catalog: each is cut down to the entries the restored
    /// catalog backs (and spliced with the backup's own where it has one), and the new file is staged in its place; a store that
    /// needs no change stays where it is. Run it with the library closed and flushed, after [`Plan::recompute`] and before
    /// [`crate::restore_apply::apply`]; the plan can't be recomputed afterwards.
    ///
    /// A backup of another library, or a policy that says so, reworks nothing: the caches stay set aside. A v3 copy has no staged
    /// store to read the facts from, so the same.
    pub fn rework_caches(&mut self, ops: &dyn CacheOps, opts: &ReworkOptions) -> Result<(), RestoreError> {
        let contradicted = self.assessment.outcome == Outcome::Contradicted;
        let rework = match opts.policy {
            CachePolicy::SetAside => false,
            CachePolicy::Auto => !contradicted,
            CachePolicy::KeepAnyway => true,
        };
        if !rework {
            self.report.notes.push("The library's caches are set aside whole, not cut down to what the restored catalog backs.".into());
            self.report.caches_set_aside = true;
            self.reworked = true;
            return Ok(());
        }
        let store = self.staging.dir.join(crate::library_files::DB_FILE);
        if !exists(&store).map_err(|e| refused(format!("the staged catalog can't be read: {e}")))? {
            self.report.notes.push("The backup holds no catalog store to check the caches against, so they are set aside whole.".into());
            self.report.caches_set_aside = true;
            self.reworked = true;
            return Ok(());
        }
        let facts =
            Facts::read(&store, &|p| ops.fingerprint(p)).map_err(|why| refused(format!("the staged catalog can't be read for the caches: {why}")))?;
        let limit = if contradicted { self.relation.backup_next } else { self.trim_point(opts.library_next.or(self.relation.library_next)) };
        let scratch = self.staging.dir.join(".rework");
        fs::create_dir_all(&scratch).map_err(|e| refused(format!("the caches can't be reworked: {e}")))?;

        let mut changes = Vec::new();
        let mut rescan: Option<u64> = None;
        let mut targets = self.targets.clone();
        let mut gone: Vec<String> = Vec::new();
        for t in &mut targets {
            let replace = t.kind == Kind::Replace && t.original && !t.folder;
            if !(t.kind == Kind::SetAside || replace) || !ops.handles(&t.path) {
                continue;
            }
            let inplace = self.dir.join(&t.path);
            let staged_file = self.staging.dir.join(&t.path);
            let out = scratch.join(t.path.replace('/', "_"));
            let mut job = CacheJob {
                name: &t.path,
                library: &self.dir,
                inplace: &inplace,
                backup: replace.then_some(staged_file.as_path()),
                out: &out,
                limit,
                reissued_from: self.relation.reissued_from(),
                facts: &facts,
            };
            let mut result = ops.rework(&job).unwrap_or_else(CacheResult::Unloadable);
            // a merge with the backup's records is larger than what is there, and can fail where cutting the library's own
            // down does not: a cache must not stop the restore, so the backup's records are done without
            if matches!(result, CacheResult::NotWritten(_)) && job.backup.is_some() && crate::restore::remade(&t.path) {
                job.backup = None;
                result = ops.rework(&job).unwrap_or_else(CacheResult::Unloadable);
                self.report.caches_not_restored.skipped += 1;
                self.report.notes.push(format!("The backup's {} could not be merged in, so the library's own is kept.", t.path));
            }
            match result {
                CacheResult::NotWritten(why) => {
                    return Err(refused(format!("{} can't be rewritten ({why}), so nothing was changed. Free some space, then try again.", t.path)));
                }
                CacheResult::Unchanged => {
                    changes.push(CacheChange { path: t.path.clone(), fate: CacheFate::Kept, kept: 0, dropped: 0, from_backup: 0, why: None });
                    gone.push(t.path.clone());
                }
                CacheResult::Rewritten { kept, dropped, from_backup, rescan: r } => {
                    // the new file takes the place of the staged one (or is the first), and the library's is set aside
                    fs::rename(&out, &staged_file).map_err(|e| refused(format!("{} can't be staged: {e}", t.path)))?;
                    let bytes = fs::symlink_metadata(&staged_file).map_err(|e| refused(format!("{} can't be staged: {e}", t.path)))?.len();
                    *t = crate::restore_journal::Target { path: t.path.clone(), kind: Kind::Trim, original: true, folder: false, bytes, files: 1 };
                    let fate = if replace { CacheFate::Spliced } else { CacheFate::Trimmed };
                    changes.push(CacheChange { path: t.path.clone(), fate, kept, dropped, from_backup, why: None });
                    rescan = match (rescan, r) {
                        (Some(a), Some(b)) => Some(a.saturating_add(b)),
                        (a, b) => a.or(b),
                    };
                }
                CacheResult::Unloadable(why) => {
                    changes.push(CacheChange {
                        path: t.path.clone(),
                        fate: CacheFate::Unloadable,
                        kept: 0,
                        dropped: 0,
                        from_backup: 0,
                        why: Some(why),
                    });
                }
            }
        }
        // a store that stays as it is needs no move, and the backup's copy of it (when there was one) is not wanted
        for path in &gone {
            if let Some(t) = targets.iter().find(|t| &t.path == path)
                && t.kind == Kind::Replace
            {
                let staged_file = self.staging.dir.join(path);
                if let Err(e) = fs::remove_file(&staged_file) {
                    return Err(refused(format!("{path} can't be left out of the staging: {e}")));
                }
                self.staged.retain(|s: &Staged| &s.path != path);
            }
        }
        targets.retain(|t| !gone.contains(&t.path));
        // (our own scratch folder, under the staging folder: nothing of the library's)
        let _ = fs::remove_dir_all(&scratch);
        self.targets = targets;
        self.report = report_of(&self.targets, &self.report);
        self.report.caches = changes;
        self.report.rescan_photos = rescan;
        self.reworked = true;
        Ok(())
    }
}
