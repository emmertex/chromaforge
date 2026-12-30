//! The formats of the caches a restore cuts down to what the restored catalog backs ([`lcc_catalog::restore_caches`]).
//!
//! The stores' own loaders reset to an empty store on anything they don't like and keep their state in a session; these read
//! the files as bytes, change nothing about how the app loads them, and write a new file. An entry is kept only when the
//! restored catalog backs it. The two embedding files are also merged with the backup's own where it holds them: the
//! library's records win, and the backup's fill in for the photos (or faces) the library has none for.
//!
//! - **ML embeddings** (`ml-embeddings-<model>.bin`): the photo is in the catalog, its id is below the trim point, and the
//!   record's fingerprint is that of the photo's pixels (a replaced file's record fails it).
//! - **Face embeddings** (`face-embeddings-<model>.bin`): the same, and the record's box is the box of a `Face` region of the
//!   photo (`region_key`), in the file's order.
//! - **Face scanned set** (`face-scanned.bin`): the library's marks below the trim point for photos in the catalog, plus the
//!   backup's own set whole; a mark the backup does not hold is dropped when its photo has no face region (what the scan found
//!   there is not in the catalog the restore brings back, so it is searched again), and without a backup set the marks of
//!   photos with embeddings and no face region go (approximate).
//! - **Focus scanned set** (`focus-scanned.bin`): the same without the face rule (a photo with a focus point carries it in the
//!   catalog).
//! - **Skip record** (`background-skipped.json`): left as it is; each entry is checked against the photo's pixels and path when it
//!   is used.

use std::collections::{BTreeSet, HashSet};
use std::path::Path;

use lcc_catalog::db::PhotoFacts;
use lcc_catalog::library_files::{FACE_EMBEDDINGS, ML_EMBEDDINGS, name_matches};
use lcc_catalog::restore_caches::{CacheJob, CacheOps, CacheResult};

use crate::faces_index::{self, SCAN_MAGIC, SCAN_TAG, region_key};
use crate::focus_scan;

/// What the engine knows of the caches it keeps beside a library's catalog.
pub struct EngineCaches;

const SKIP_RECORD: &str = "background-skipped.json";

impl CacheOps for EngineCaches {
    fn handles(&self, name: &str) -> bool {
        name_matches(ML_EMBEDDINGS, name)
            || name_matches(FACE_EMBEDDINGS, name)
            || name == lcc_catalog::library_files::FACE_SCANNED
            || name == focus_scan::RECORD_FILE
            || name == SKIP_RECORD
    }

    fn fingerprint(&self, photo: &PhotoFacts) -> u64 {
        let browsed = crate::media::browsed_when(photo.local, photo.captured.as_deref(), photo.captured_fallback.as_deref());
        let hash = lcc_catalog::first_content_hash(photo.content_hash.as_deref(), photo.rewritten.as_ref());
        lcc_ml::fingerprint(&crate::media::content_key_of(hash.as_deref(), &photo.source, photo.file_size, browsed))
    }

    fn rework(&self, job: &CacheJob<'_>) -> Result<CacheResult, String> {
        if name_matches(ML_EMBEDDINGS, job.name) {
            ml(job)
        } else if name_matches(FACE_EMBEDDINGS, job.name) {
            face_embeddings(job)
        } else if job.name == lcc_catalog::library_files::FACE_SCANNED {
            scanned(job, SCAN_MAGIC.to_owned(), SCAN_TAG, true)
        } else if job.name == focus_scan::RECORD_FILE {
            scanned(job, *b"LCFP", &lcc_meta::focus::decoder_tag(), false)
        } else if job.name == SKIP_RECORD {
            Ok(CacheResult::Unchanged)
        } else {
            Err(format!("{} is not a cache this reworks", job.name))
        }
    }
}

fn below(limit: Option<u64>, photo: u64) -> bool {
    limit.is_none_or(|t| photo < t)
}

/// A search index file as the app would load it: whatever model version made it (the merge below compares the tag
/// and dimension), one record at a time, and bounded by the memory the app's own loader allows for it. The decoder
/// skips a half-written last record and merges two records of one photo.
fn read_ml(path: &Path) -> Result<lcc_ml::store::Store, String> {
    lcc_ml::store::Store::load_any(path, crate::ml::index_memory_limit()).map_err(|e| e.to_string())
}

fn ml(job: &CacheJob<'_>) -> Result<CacheResult, String> {
    let mut store = read_ml(job.inplace)?;
    let backed = |store: &lcc_ml::store::Store, id: u64| job.facts.get(id).is_some_and(|f| store.has(id, f.fingerprint));
    let before = store.len() as u64;
    let keep: HashSet<u64> = store.ids().filter(|id| below(job.limit, *id) && backed(&store, *id)).collect();
    store.retain(|id| keep.contains(&id));
    let kept = keep.len() as u64;
    // the backup's records of photos the library has none for, where the same model made them (its ids are the restored
    // catalog's own, so the trim point does not apply to them)
    let mut from_backup = 0u64;
    let theirs = job.backup.and_then(|p| read_ml(p).ok()).filter(|t| t.tag() == store.tag() && t.dim() == store.dim());
    if let Some(theirs) = theirs {
        for id in theirs.ids() {
            if keep.contains(&id) || !backed(&theirs, id) {
                continue;
            }
            let Some(record) = theirs.get_record(id) else { continue };
            match store.insert(id, record.fingerprint, record.embedding.clone()) {
                Ok(()) => from_backup += 1,
                Err(e) => log::warn!("restore: a search index record of the backup is left out: {e}"),
            }
        }
    }
    if kept == before && from_backup == 0 {
        return Ok(CacheResult::Unchanged);
    }
    if let Err(e) = lcc_catalog::safe_file::write_atomic(job.out, &store.encode()) {
        return Ok(CacheResult::NotWritten(e.to_string()));
    }
    Ok(CacheResult::Rewritten { kept, dropped: before - kept, from_backup, rescan: None })
}

fn face_embeddings(job: &CacheJob<'_>) -> Result<CacheResult, String> {
    let facts = job.facts;
    let limit = job.limit;
    let has_face = |photo: u64, key: [i32; 4]| {
        facts.get(photo).is_some_and(|f| f.faces.iter().any(|r| region_key(&lcc_geom::Rect { x0: r[0], y0: r[1], x1: r[2], y1: r[3] }) == key))
    };
    let rewritten = faces_index::rewrite_embeddings(
        job.inplace,
        job.out,
        &mut |photo, key| below(limit, photo) && has_face(photo, key),
        job.backup,
        &mut |photo, key| has_face(photo, key),
    );
    let done = match rewritten {
        Ok(done) => done,
        Err(faces_index::Rewrite::Unreadable(why)) => return Err(why),
        Err(faces_index::Rewrite::NotWritten(why)) => return Ok(CacheResult::NotWritten(why)),
    };
    if done.dropped == 0 && done.from_backup == 0 {
        // (nothing to drop or add: the library's file stays as it is, and the copy just written is not wanted)
        let _ = std::fs::remove_file(job.out);
        return Ok(CacheResult::Unchanged);
    }
    Ok(CacheResult::Rewritten { kept: done.kept, dropped: done.dropped, from_backup: done.from_backup, rescan: None })
}

/// The ids of a scanned record file: the file's own marks, or `None` when another detector made it (the app would ignore it).
fn read_scanned(path: &Path, magic: [u8; 4], tag: &str) -> Result<Option<Vec<u64>>, String> {
    let bytes = crate::bounded_read::read_bounded(path, 64 << 20).map_err(|e| e.to_string())?;
    Ok(faces_index::parse_scanned(&bytes, magic, tag)?.map(|(ids, _torn)| ids))
}

fn scanned(job: &CacheJob<'_>, magic: [u8; 4], tag: &str, faces: bool) -> Result<CacheResult, String> {
    let Some(mine) = read_scanned(job.inplace, magic, tag)? else {
        return Err("another detector made it, so the app would not read it".into());
    };
    // the backup's own set counts when its detector is this build's, else it is as if the backup had none
    let theirs = match job.backup {
        Some(p) => read_scanned(p, magic, tag).unwrap_or(None),
        None => None,
    };
    let backing: HashSet<u64> = theirs.iter().flatten().copied().collect();
    // marks with embeddings and no face region, which stand in for the backup's set when it has none
    let embedded: HashSet<u64> = if faces && theirs.is_none() { embedded_photos(job.library) } else { HashSet::new() };
    let mut result: BTreeSet<u64> = BTreeSet::new();
    for id in &mine {
        let Some(fact) = job.facts.get(*id) else { continue };
        if !below(job.limit, *id) {
            continue;
        }
        // (an id issued again since the library's fork: only the backup's own set, added below, or a face region in the
        // restored catalog says the mark is of this photo)
        if job.reissued_from.is_some_and(|from| *id >= from) && !(faces && fact.has_face_region) {
            continue;
        }
        let dropped_by_face_rule = faces && !fact.has_face_region && if theirs.is_some() { !backing.contains(id) } else { embedded.contains(id) };
        if !dropped_by_face_rule {
            result.insert(*id);
        }
    }
    result.extend(backing.iter().copied());
    let mine_set: BTreeSet<u64> = mine.iter().copied().collect();
    if result == mine_set {
        return Ok(CacheResult::Unchanged);
    }
    let kept = result.intersection(&mine_set).count() as u64;
    let dropped = (mine_set.len() as u64) - kept;
    if let Err(e) = lcc_catalog::safe_file::write_atomic(job.out, &faces_index::encode_scanned(magic, tag, result.iter().copied())) {
        return Ok(CacheResult::NotWritten(e.to_string()));
    }
    Ok(CacheResult::Rewritten { kept, dropped, from_backup: backing.len() as u64, rescan: faces.then_some(dropped) })
}

/// The photos any face embeddings file of the library holds a record of.
fn embedded_photos(library: &Path) -> HashSet<u64> {
    let mut all = HashSet::new();
    let Ok(rd) = std::fs::read_dir(library) else { return all };
    for item in rd.flatten() {
        if item.file_name().to_str().is_some_and(|n| name_matches(FACE_EMBEDDINGS, n))
            && let Ok(photos) = faces_index::embedding_photos(&item.path())
        {
            all.extend(photos);
        }
    }
    all
}
