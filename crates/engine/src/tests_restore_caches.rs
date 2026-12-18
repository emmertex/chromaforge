//! The formats a restore cuts the caches down in: ML embeddings, face embeddings, the two scanned sets, the skip record. Each is
//! read as bytes, kept entry by entry against what the restored catalog backs, and the files the app would load afterwards hold
//! exactly what was kept. Plus the whole restore through a session, and hostile files.

use std::path::{Path, PathBuf};

use lcc_catalog::restore_caches::{CacheJob, CacheOps, CacheResult, Fact, Facts};
use lcc_geom::Rect;
use lcc_ml::store::Store;

use crate::faces_index::{self, Index, SCAN_MAGIC, SCAN_TAG, region_key};
use crate::restore_caches::EngineCaches;

fn dir(tag: &str) -> lcc_testkit::TempDir {
    lcc_testkit::TempDir::new(&format!("lc-restore-caches-{tag}"))
}

fn rect(x: f64) -> Rect {
    Rect { x0: x, y0: 0.1, x1: x + 0.2, y1: 0.4 }
}

fn arr(r: &Rect) -> [f64; 4] {
    [r.x0, r.y0, r.x1, r.y1]
}

/// What the restored catalog says: photos 1 and 2 (1 with a face at `rect(0.1)`), photo 3 with an ignored face and nothing else.
fn facts() -> Facts {
    Facts::from_photos([
        (1, Fact { fingerprint: 11, has_face_region: true, faces: vec![arr(&rect(0.1))] }),
        (2, Fact { fingerprint: 22, has_face_region: false, faces: vec![] }),
        (3, Fact { fingerprint: 33, has_face_region: true, faces: vec![] }),
    ])
}

struct Run {
    out: PathBuf,
}

fn go(lib: &Path, name: &str, backup: Option<&Path>, limit: Option<u64>, facts: &Facts, scratch: &Path) -> (Result<CacheResult, String>, Run) {
    let out = scratch.join("out.bin");
    let _ = std::fs::remove_file(&out);
    let inplace = lib.join(name);
    let r = EngineCaches.rework(&CacheJob { name, library: lib, inplace: &inplace, backup, out: &out, limit, reissued_from: None, facts });
    (r, Run { out })
}

fn ml_file(path: &Path, entries: &[(u64, u64)]) {
    let mut s = Store::new("clip@abc", 4).unwrap();
    for (id, fp) in entries {
        s.insert(*id, *fp, vec![1.0, 0.5, 0.25, 0.125]).unwrap();
    }
    std::fs::write(path, s.encode()).unwrap();
}

fn ml_ids(path: &Path) -> Vec<u64> {
    Store::decode(&std::fs::read(path).unwrap(), None, None).unwrap().ids().collect()
}

#[test]
fn an_ml_store_keeps_the_records_the_catalog_backs_below_the_point_and_a_store_that_needs_no_change_stays() {
    let (d, scratch) = (dir("ml"), dir("ml-out"));
    // photo 1's pixels are as the catalog says (11); photo 2's file was replaced (21, not 22); 3 is fine; 4 is not in the catalog
    ml_file(&d.join("ml-embeddings-a.bin"), &[(1, 11), (2, 21), (3, 33), (4, 44)]);
    let (r, run) = go(d.path(), "ml-embeddings-a.bin", None, Some(100), &facts(), scratch.path());
    assert_eq!(r.unwrap(), CacheResult::Rewritten { kept: 2, dropped: 2, from_backup: 0, rescan: None });
    assert_eq!(ml_ids(&run.out), vec![1, 3]);

    // the trim point: id 3 is at it, so it goes (the boundary is at, not below)
    let (r, run) = go(d.path(), "ml-embeddings-a.bin", None, Some(3), &facts(), scratch.path());
    assert!(matches!(r, Ok(CacheResult::Rewritten { kept: 1, dropped: 3, .. })));
    assert_eq!(ml_ids(&run.out), vec![1]);
    let (r, _) = go_with_limit(&d, 4, scratch.path());
    assert!(matches!(r, Ok(CacheResult::Rewritten { kept: 2, .. })), "T just above 3 keeps 3");

    // nothing to drop: the file stays where it is
    ml_file(&d.join("ml-embeddings-b.bin"), &[(1, 11), (3, 33)]);
    let (r, _) = go(d.path(), "ml-embeddings-b.bin", None, Some(100), &facts(), scratch.path());
    assert_eq!(r.unwrap(), CacheResult::Unchanged);
    // T undefined: every entry is checked against the catalog over the whole range
    let (r, _) = go(d.path(), "ml-embeddings-b.bin", None, None, &facts(), scratch.path());
    assert_eq!(r.unwrap(), CacheResult::Unchanged);
    let (r, run2) = go(d.path(), "ml-embeddings-a.bin", None, None, &facts(), scratch.path());
    assert!(matches!(r, Ok(CacheResult::Rewritten { kept: 2, .. })));
    assert_eq!(ml_ids(&run2.out), vec![1, 3]);
}

fn go_with_limit(d: &lcc_testkit::TempDir, limit: u64, scratch: &Path) -> (Result<CacheResult, String>, Run) {
    go(d.path(), "ml-embeddings-a.bin", None, Some(limit), &facts(), scratch)
}

#[test]
fn face_embeddings_keep_the_records_of_a_face_region_the_photo_still_has_in_the_files_order() {
    let (d, scratch) = (dir("faces"), dir("faces-out"));
    let path = d.join("face-embeddings-m.bin");
    let mut idx = Index::default();
    idx.reset("model@x", 4, Some(path.clone()));
    idx.insert(1, &rect(0.1), vec![1.0; 4]); // photo 1's face: kept
    idx.insert(1, &rect(0.5), vec![2.0; 4]); // a box the photo no longer has: dropped
    idx.insert(2, &rect(0.1), vec![3.0; 4]); // photo 2 has no face region: dropped
    idx.insert(9, &rect(0.1), vec![4.0; 4]); // a photo the catalog lacks: dropped
    idx.save().unwrap();
    drop(idx);
    let (r, run) = go(d.path(), "face-embeddings-m.bin", None, Some(100), &facts(), scratch.path());
    assert_eq!(r.unwrap(), CacheResult::Rewritten { kept: 1, dropped: 3, from_backup: 0, rescan: None });
    // the file the app loads afterwards: the one face, with its embedding, under the same tag and size
    let mut again = Index::default();
    std::fs::copy(&run.out, d.join("copy.bin")).unwrap();
    again.reset("model@x", 4, Some(d.join("copy.bin")));
    assert_eq!(again.len(), 1);
    assert!(again.get(1, &rect(0.1)).is_some() && again.get(1, &rect(0.5)).is_none());
    assert_eq!(region_key(&rect(0.1)), region_key(&Rect { x0: 0.1 + 1e-6, ..rect(0.1) }), "a rect a hair off is the same box");

    // everything is backed: the file stays
    let keep_all = d.join("face-embeddings-n.bin");
    let mut idx = Index::default();
    idx.reset("model@x", 4, Some(keep_all));
    idx.insert(1, &rect(0.1), vec![1.0; 4]);
    idx.save().unwrap();
    drop(idx);
    let (r, _) = go(d.path(), "face-embeddings-n.bin", None, Some(100), &facts(), scratch.path());
    assert_eq!(r.unwrap(), CacheResult::Unchanged);
    // below the point only
    let (r, _) = go(d.path(), "face-embeddings-n.bin", None, Some(1), &facts(), scratch.path());
    assert!(matches!(r, Ok(CacheResult::Rewritten { kept: 0, dropped: 1, .. })), "T == the photo's id drops it");
}

fn scanned_file(path: &Path, magic: [u8; 4], tag: &str, ids: &[u64]) {
    std::fs::write(path, faces_index::encode_scanned(magic, tag, ids.iter().copied())).unwrap();
}

fn scanned_ids(path: &Path, magic: [u8; 4], tag: &str) -> Vec<u64> {
    let mut v = faces_index::parse_scanned(&std::fs::read(path).unwrap(), magic, tag).unwrap().unwrap().0;
    v.sort_unstable();
    v
}

/// The spec's face reconcile: marks the backup does not hold are dropped when the photo has no face region (what the scan found is
/// not in the catalog the restore brings back), and the backup's own set comes in whole.
#[test]
fn the_face_scanned_set_is_spliced_with_the_backups_and_reconciled_against_the_regions() {
    let (d, scratch, bk) = (dir("scan"), dir("scan-out"), dir("scan-bk"));
    // the library: 1 (face found), 2 (nothing found, after the backup), 3 (ignored face), 7 (not a photo of the catalog)
    scanned_file(&d.join("face-scanned.bin"), *SCAN_MAGIC, SCAN_TAG, &[1, 2, 3, 7]);
    // the backup's own set holds 1 only; it is in the staging folder as the backup's copy
    scanned_file(&bk.join("face-scanned.bin"), *SCAN_MAGIC, SCAN_TAG, &[1, 5]);
    let (r, run1) = go(d.path(), "face-scanned.bin", Some(&bk.join("face-scanned.bin")), Some(100), &facts(), scratch.path());
    // result: library's below T and in the catalog {1,2,3}, less 2 (no face region, not the backup's) = {1,3}; plus the backup's {1,5}
    assert_eq!(scanned_ids(&run1.out, *SCAN_MAGIC, SCAN_TAG), vec![1, 3, 5]);
    assert_eq!(r.unwrap(), CacheResult::Rewritten { kept: 2, dropped: 2, from_backup: 2, rescan: Some(2) });

    // without a usable backup set (another detector made it): the marks with embeddings and no face region go instead
    scanned_file(&bk.join("face-scanned.bin"), *SCAN_MAGIC, "yunet-1", &[1, 5]);
    let mut idx = Index::default();
    idx.reset("model@x", 4, Some(d.join("face-embeddings-m.bin")));
    idx.insert(2, &rect(0.1), vec![1.0; 4]);
    idx.save().unwrap();
    drop(idx);
    let (r, run2) = go(d.path(), "face-scanned.bin", Some(&bk.join("face-scanned.bin")), Some(100), &facts(), scratch.path());
    assert!(r.is_ok());
    assert_eq!(scanned_ids(&run2.out, *SCAN_MAGIC, SCAN_TAG), vec![1, 3], "2 had embeddings and no region; 7 is no photo of the catalog");

    // no backup file at all, and T undefined: the same, over the whole range
    let (_, run3) = go(d.path(), "face-scanned.bin", None, None, &facts(), scratch.path());
    assert_eq!(scanned_ids(&run3.out, *SCAN_MAGIC, SCAN_TAG), vec![1, 3]);
    // the trim point: a mark at T goes
    let (_, run4) = go(d.path(), "face-scanned.bin", None, Some(3), &facts(), scratch.path());
    assert_eq!(scanned_ids(&run4.out, *SCAN_MAGIC, SCAN_TAG), vec![1]);
}

#[test]
fn the_focus_set_is_trimmed_and_spliced_with_no_face_rule_and_a_set_that_is_right_stays() {
    let (d, scratch, bk) = (dir("focus"), dir("focus-out"), dir("focus-bk"));
    let tag = lcc_meta::focus::decoder_tag();
    scanned_file(&d.join("focus-scanned.bin"), *b"LCFP", &tag, &[1, 2, 8]);
    scanned_file(&bk.join("focus-scanned.bin"), *b"LCFP", &tag, &[3]);
    let (r, run1) = go(d.path(), "focus-scanned.bin", Some(&bk.join("focus-scanned.bin")), Some(100), &facts(), scratch.path());
    assert_eq!(scanned_ids(&run1.out, *b"LCFP", &tag), vec![1, 2, 3], "2 has no face region and is kept: focus has no such rule");
    assert!(matches!(r, Ok(CacheResult::Rewritten { rescan: None, .. })));
    scanned_file(&d.join("focus-scanned.bin"), *b"LCFP", &tag, &[1, 2]);
    let (r, _) = go(d.path(), "focus-scanned.bin", None, Some(100), &facts(), scratch.path());
    assert_eq!(r.unwrap(), CacheResult::Unchanged);
}

#[test]
fn the_skip_record_stays_and_what_this_does_not_rework_is_an_error() {
    let (d, scratch) = (dir("skip"), dir("skip-out"));
    std::fs::write(d.join("background-skipped.json"), b"{\"version\":1,\"entries\":[]}").unwrap();
    let (r, _) = go(d.path(), "background-skipped.json", None, Some(1), &facts(), scratch.path());
    assert_eq!(r.unwrap(), CacheResult::Unchanged);
    assert!(
        EngineCaches.handles("ml-embeddings-clip.bin") && EngineCaches.handles("face-embeddings-x.bin") && EngineCaches.handles("focus-scanned.bin")
    );
    assert!(!EngineCaches.handles("folder-stamps.json") && !EngineCaches.handles("people.json") && !EngineCaches.handles("catalog.redb"));
}

/// Files that are not what they claim to be are unreadable, never trimmed into something: a store cut short, one with a hostile
/// size, one of another detector, one that is not a store at all.
#[test]
fn hostile_cache_files_are_refused_not_trimmed() {
    let (d, scratch) = (dir("hostile"), dir("hostile-out"));
    let err = |name: &str| go(d.path(), name, None, Some(100), &facts(), scratch.path()).0.expect_err(name);

    std::fs::write(d.join("ml-embeddings-a.bin"), b"LCME").unwrap();
    err("ml-embeddings-a.bin");
    std::fs::write(d.join("ml-embeddings-b.bin"), b"garbage that is not a store at all, long enough to have a header in it").unwrap();
    err("ml-embeddings-b.bin");
    // a count that is not the records the file holds, with a dimension over the cap
    let mut huge = Vec::new();
    huge.extend_from_slice(b"LCME");
    huge.extend_from_slice(&1u32.to_le_bytes());
    huge.extend_from_slice(&3u16.to_le_bytes());
    huge.extend_from_slice(b"abc");
    huge.extend_from_slice(&u32::MAX.to_le_bytes());
    huge.extend_from_slice(&u32::MAX.to_le_bytes());
    std::fs::write(d.join("ml-embeddings-c.bin"), huge).unwrap();
    err("ml-embeddings-c.bin");

    // face embeddings: bad magic, a head cut short, a dimension no model makes (and the record size it would imply)
    std::fs::write(d.join("face-embeddings-a.bin"), b"NOPE").unwrap();
    err("face-embeddings-a.bin");
    let mut head = Vec::new();
    head.extend_from_slice(b"LCFE");
    head.push(4);
    head.extend_from_slice(&1u16.to_le_bytes());
    head.push(b'm');
    head.extend_from_slice(&u32::MAX.to_le_bytes());
    std::fs::write(d.join("face-embeddings-b.bin"), &head).unwrap();
    err("face-embeddings-b.bin");
    head.truncate(8);
    std::fs::write(d.join("face-embeddings-c.bin"), &head).unwrap();
    err("face-embeddings-c.bin");
    // a tag that says it is longer than the file
    std::fs::write(d.join("face-embeddings-d.bin"), b"LCFE\x04\xff\xff").unwrap();
    err("face-embeddings-d.bin");

    // scanned: another detector's record, and one larger than the app reads
    scanned_file(&d.join("face-scanned.bin"), *SCAN_MAGIC, "yunet-1", &[1]);
    err("face-scanned.bin");
    std::fs::write(d.join("focus-scanned.bin"), b"").unwrap();
    err("focus-scanned.bin");

    // a half-written last id is not an error: the marks before it are read, and a set that needs no change stays as it is
    let mut torn = faces_index::encode_scanned(*SCAN_MAGIC, SCAN_TAG, [1u64, 2]);
    torn.extend_from_slice(&[1, 2, 3]);
    std::fs::write(d.join("face-scanned.bin"), &torn).unwrap();
    let (r, _) = go(d.path(), "face-scanned.bin", None, Some(100), &facts(), scratch.path());
    assert_eq!(r.unwrap(), CacheResult::Unchanged);
    // ... and one that needs changing is written without it
    let (r, run) = go(d.path(), "face-scanned.bin", None, Some(2), &facts(), scratch.path());
    assert!(r.is_ok());
    assert_eq!(scanned_ids(&run.out, *SCAN_MAGIC, SCAN_TAG), vec![1]);
}

/// A backup with no chain, against a library that recorded a fork: from there up, an id may name another photo in the
/// backup, so a mark is kept only where the backup's own set or a face region in the restored catalog backs it.
#[test]
fn a_scan_mark_from_the_librarys_fork_on_needs_something_to_back_it() {
    let (d, scratch, bk) = (dir("fork"), dir("fork-out"), dir("fork-bk"));
    scanned_file(&d.join("face-scanned.bin"), *SCAN_MAGIC, SCAN_TAG, &[1, 2, 3]);
    scanned_file(&bk.join("face-scanned.bin"), *SCAN_MAGIC, SCAN_TAG, &[]);
    let out = scratch.join("out.bin");
    let inplace = d.join("face-scanned.bin");
    let backup = bk.join("face-scanned.bin");
    let (name, library, facts) = ("face-scanned.bin", d.path(), facts());
    let kept = |from: Option<u64>| {
        let _ = std::fs::remove_file(&out);
        let job =
            CacheJob { name, library, inplace: &inplace, backup: Some(&backup), out: &out, limit: Some(100), reissued_from: from, facts: &facts };
        match EngineCaches.rework(&job).unwrap() {
            CacheResult::Unchanged => vec![1, 2, 3],
            _ => scanned_ids(&out, *SCAN_MAGIC, SCAN_TAG),
        }
    };
    // 2 has no face region and is not the backup's, fork or no fork; 1 and 3 have one, so they stay from any fork
    assert_eq!(kept(None), vec![1, 3]);
    assert_eq!(kept(Some(1)), vec![1, 3]);
    // the focus record has no face to go by: from the fork on, only the backup's own marks stay
    scanned_file(&d.join("focus-scanned.bin"), *b"LCFP", &lcc_meta::focus::decoder_tag(), &[1, 2, 3]);
    scanned_file(&bk.join("focus-scanned.bin"), *b"LCFP", &lcc_meta::focus::decoder_tag(), &[3]);
    let inplace = d.join("focus-scanned.bin");
    let backup = bk.join("focus-scanned.bin");
    for (from, expect) in [(None, vec![1, 2, 3]), (Some(2), vec![1, 3]), (Some(3), vec![1, 2, 3]), (Some(4), vec![1, 2, 3])] {
        let _ = std::fs::remove_file(&out);
        let job = CacheJob {
            name: "focus-scanned.bin",
            library,
            inplace: &inplace,
            backup: Some(&backup),
            out: &out,
            limit: Some(100),
            reissued_from: from,
            facts: &facts,
        };
        let got = match EngineCaches.rework(&job).unwrap() {
            CacheResult::Unchanged => vec![1, 2, 3],
            _ => scanned_ids(&out, *b"LCFP", &lcc_meta::focus::decoder_tag()),
        };
        assert_eq!(got, expect, "from {from:?}");
    }
}

/// A new file that can't be written is not a store that can't be read: the store would be set aside and the restore
/// called done.
#[test]
fn a_cache_whose_new_file_cannot_be_written_is_said_to_be_so() {
    let (d, scratch) = (dir("nowrite"), dir("nowrite-out"));
    scanned_file(&d.join("face-scanned.bin"), *SCAN_MAGIC, SCAN_TAG, &[1, 2, 7]);
    let out = scratch.join("no-such-folder/out.bin");
    let inplace = d.join("face-scanned.bin");
    let facts = facts();
    let job = CacheJob {
        name: "face-scanned.bin",
        library: d.path(),
        inplace: &inplace,
        backup: None,
        out: &out,
        limit: None,
        reissued_from: None,
        facts: &facts,
    };
    assert!(matches!(EngineCaches.rework(&job), Ok(CacheResult::NotWritten(_))));
    // and one that can't be read is an error, as before
    std::fs::write(&inplace, b"not a record").unwrap();
    assert!(EngineCaches.rework(&job).is_err());
}

// ---- merging the backup's embeddings -------------------------------------------------------------------------------

/// The library's records win, the backup's fill in for photos the library has none for (or a stale one), and only those
/// the restored catalog backs.
#[test]
fn an_ml_store_takes_from_the_backups_the_records_the_librarys_lacks() {
    let (d, scratch, bk) = (dir("ml-merge"), dir("ml-merge-out"), dir("ml-merge-bk"));
    let name = "ml-embeddings-a.bin";
    // the library: 1 stale, 2 good. The backup: 1 good, 2 (also held by the library), 3 good, 4 of no photo
    ml_file(&d.join(name), &[(1, 99), (2, 22)]);
    ml_file(&bk.join(name), &[(1, 11), (2, 22), (3, 33), (4, 44)]);
    // (a trim point below the backup's ids: they are the restored catalog's own, so it does not apply to them)
    let (r, run) = go(d.path(), name, Some(&bk.join(name)), Some(3), &facts(), scratch.path());
    assert_eq!(r.unwrap(), CacheResult::Rewritten { kept: 1, dropped: 1, from_backup: 2, rescan: None });
    assert_eq!(ml_ids(&run.out), vec![1, 2, 3]);

    // the backup adds nothing and nothing is stale: the library's file stays
    ml_file(&d.join(name), &[(1, 11), (2, 22), (3, 33)]);
    let (r, _) = go(d.path(), name, Some(&bk.join(name)), Some(100), &facts(), scratch.path());
    assert_eq!(r.unwrap(), CacheResult::Unchanged);

    // another model's store, and a backup copy that is not a store, are left out
    ml_file(&d.join(name), &[(2, 22)]);
    let mut other = Store::new("clip@other", 4).unwrap();
    other.insert(1, 11, vec![1.0; 4]).unwrap();
    std::fs::write(bk.join(name), other.encode()).unwrap();
    let (r, _) = go(d.path(), name, Some(&bk.join(name)), Some(100), &facts(), scratch.path());
    assert_eq!(r.unwrap(), CacheResult::Unchanged);
    std::fs::write(bk.join(name), b"not a store").unwrap();
    let (r, _) = go(d.path(), name, Some(&bk.join(name)), Some(100), &facts(), scratch.path());
    assert_eq!(r.unwrap(), CacheResult::Unchanged);
}

fn faces_file(path: &Path, tag: &str, entries: &[(u64, Rect, f32)]) {
    let _ = std::fs::remove_file(path);
    let mut idx = Index::default();
    idx.reset(tag, 4, Some(path.to_path_buf()));
    for (photo, r, v) in entries {
        idx.insert(*photo, r, vec![*v; 4]);
    }
    idx.save().unwrap();
}

fn loaded(path: &Path) -> Index {
    let mut idx = Index::default();
    idx.reset("model@x", 4, Some(path.to_path_buf()));
    idx
}

#[test]
fn face_embeddings_take_from_the_backups_the_faces_the_librarys_lacks() {
    let (d, scratch, bk) = (dir("faces-merge"), dir("faces-merge-out"), dir("faces-merge-bk"));
    let name = "face-embeddings-m.bin";
    let facts = Facts::from_photos([
        (1, Fact { fingerprint: 11, has_face_region: true, faces: vec![arr(&rect(0.1)), arr(&rect(0.5))] }),
        (2, Fact { fingerprint: 22, has_face_region: true, faces: vec![arr(&rect(0.1))] }),
    ]);
    faces_file(&d.join(name), "model@x", &[(1, rect(0.1), 1.0)]);
    // the backup: the same face (the library's wins), a face the library lost, one of another photo, one of no region
    faces_file(&bk.join(name), "model@x", &[(1, rect(0.1), 7.0), (1, rect(0.5), 2.0), (2, rect(0.1), 3.0), (2, rect(0.7), 4.0)]);
    let (r, run) = go(d.path(), name, Some(&bk.join(name)), Some(1), &facts, scratch.path());
    // (the trim point drops the library's own record of photo 1, so the backup's stands in for it)
    assert_eq!(r.unwrap(), CacheResult::Rewritten { kept: 0, dropped: 1, from_backup: 3, rescan: None });
    let (r, run2) = go(d.path(), name, Some(&bk.join(name)), Some(100), &facts, scratch.path());
    assert_eq!(r.unwrap(), CacheResult::Rewritten { kept: 1, dropped: 0, from_backup: 2, rescan: None });
    drop(run);
    let merged = loaded(&run2.out);
    assert_eq!(merged.len(), 3);
    assert_eq!(merged.get(1, &rect(0.1)).map(|e| e[0]), Some(1.0), "the library's own record of a face it has");
    assert!(merged.get(1, &rect(0.5)).is_some() && merged.get(2, &rect(0.1)).is_some() && merged.get(2, &rect(0.7)).is_none());

    // another model's file is left out; so is one cut short in its head
    faces_file(&bk.join(name), "model@y", &[(2, rect(0.1), 3.0)]);
    let (r, _) = go(d.path(), name, Some(&bk.join(name)), Some(100), &facts, scratch.path());
    assert_eq!(r.unwrap(), CacheResult::Unchanged);
    std::fs::write(bk.join(name), b"LCF").unwrap();
    let (r, _) = go(d.path(), name, Some(&bk.join(name)), Some(100), &facts, scratch.path());
    assert_eq!(r.unwrap(), CacheResult::Unchanged);
}

/// A half-written last record is dropped from either file and counted for the library's; a face that the backup holds twice
/// keeps both records in order, so that the last wins as it does when the app loads it.
#[test]
fn face_embeddings_with_a_half_written_last_record_or_a_face_twice_are_merged_as_loaded() {
    let (d, scratch, bk) = (dir("faces-torn"), dir("faces-torn-out"), dir("faces-torn-bk"));
    let name = "face-embeddings-m.bin";
    let facts = Facts::from_photos([
        (1, Fact { fingerprint: 11, has_face_region: true, faces: vec![arr(&rect(0.1)), arr(&rect(0.5))] }),
        (2, Fact { fingerprint: 22, has_face_region: true, faces: vec![arr(&rect(0.1))] }),
    ]);
    faces_file(&d.join(name), "model@x", &[(1, rect(0.1), 1.0)]);
    let mut torn = std::fs::read(d.join(name)).unwrap();
    torn.extend_from_slice(&[7u8; 20]);
    std::fs::write(d.join(name), &torn).unwrap();
    // (the index never writes a face twice; a file that two saves appended to can hold it: the same record, once more, with
    // another embedding)
    faces_file(&bk.join(name), "model@x", &[(2, rect(0.1), 3.0)]);
    faces_file(&bk.join("again.bin"), "model@x", &[(2, rect(0.1), 4.0)]);
    let record = 40 + 4 * 4;
    let again = std::fs::read(bk.join("again.bin")).unwrap();
    let mut theirs = std::fs::read(bk.join(name)).unwrap();
    theirs.extend_from_slice(&again[again.len() - record..]);
    theirs.extend_from_slice(&[9u8; 11]);
    std::fs::write(bk.join(name), &theirs).unwrap();
    let (r, run) = go(d.path(), name, Some(&bk.join(name)), Some(100), &facts, scratch.path());
    assert_eq!(
        r.unwrap(),
        CacheResult::Rewritten { kept: 1, dropped: 1, from_backup: 2, rescan: None },
        "the library's torn record is the one dropped"
    );
    let merged = loaded(&run.out);
    assert_eq!(merged.len(), 2);
    assert_eq!(merged.get(2, &rect(0.1)).map(|e| e[0]), Some(4.0), "the last of the backup's two records wins");
}
