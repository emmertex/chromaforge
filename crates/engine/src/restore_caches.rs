//! The formats of the caches a restore cuts down to what the restored catalog backs ([`lcc_catalog::restore_caches`]).
//!
//! The stores' own loaders reset to an empty store on anything they don't like and keep their state in a session; these read
//! the files as bytes, change nothing about how the app loads them, and write a new file. An entry is kept only when the
//! restored catalog backs it:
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
/// The most an ML store file is read as (the loader's own cap).
const ML_MAX_BYTES: u64 = 1 << 30;

impl CacheOps for EngineCaches {
    fn handles(&self, name: &str) -> bool {
        name_matches(ML_EMBEDDINGS, name)
            || name_matches(FACE_EMBEDDINGS, name)
            || name == lcc_catalog::library_files::FACE_SCANNED
            || name == focus_scan::RECORD_FILE
            || name == SKIP_RECORD
    }

    fn fingerprint(&self, photo: &PhotoFacts) -> u64 {
        lcc_ml::fingerprint(&crate::media::content_key_of(photo.content_hash.as_deref(), &photo.source, photo.file_size))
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

fn ml(job: &CacheJob<'_>) -> Result<CacheResult, String> {
    let meta = std::fs::symlink_metadata(job.inplace).map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() > ML_MAX_BYTES {
        return Err("it is not a store the app reads".into());
    }
    let bytes = std::fs::read(job.inplace).map_err(|e| e.to_string())?;
    let mut store = lcc_ml::store::Store::decode(&bytes, None, None).map_err(|e| e.to_string())?;
    // (the decoder skips a half-written last record and merges two records of one photo: what it read is what the app would load)
    let before = store.len() as u64;
    let keep: HashSet<u64> =
        store.ids().filter(|id| below(job.limit, *id) && job.facts.get(*id).is_some_and(|f| store.has(*id, f.fingerprint))).collect();
    if keep.len() as u64 == before {
        return Ok(CacheResult::Unchanged);
    }
    store.retain(|id| keep.contains(&id));
    if let Err(e) = lcc_catalog::safe_file::write_atomic(job.out, &store.encode()) {
        return Ok(CacheResult::NotWritten(e.to_string()));
    }
    Ok(CacheResult::Rewritten { kept: keep.len() as u64, dropped: before - keep.len() as u64, from_backup: 0, rescan: None })
}

fn face_embeddings(job: &CacheJob<'_>) -> Result<CacheResult, String> {
    let facts = job.facts;
    let limit = job.limit;
    let rewritten = faces_index::rewrite_embeddings(job.inplace, job.out, &mut |photo, key| {
        below(limit, photo)
            && facts.get(photo).is_some_and(|f| f.faces.iter().any(|r| region_key(&lcc_geom::Rect { x0: r[0], y0: r[1], x1: r[2], y1: r[3] }) == key))
    });
    let (kept, dropped) = match rewritten {
        Ok(counts) => counts,
        Err(faces_index::Rewrite::Unreadable(why)) => return Err(why),
        Err(faces_index::Rewrite::NotWritten(why)) => return Ok(CacheResult::NotWritten(why)),
    };
    if dropped == 0 {
        // (nothing to drop: the library's file stays as it is, and the copy just written is not wanted)
        let _ = std::fs::remove_file(job.out);
        return Ok(CacheResult::Unchanged);
    }
    Ok(CacheResult::Rewritten { kept, dropped, from_backup: 0, rescan: None })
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
