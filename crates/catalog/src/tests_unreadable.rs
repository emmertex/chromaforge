//! Records in `catalog.redb` that a load can't decode (a deserialization change in a build, a value written as
//! `null`): the load skips them and opens the rest, and nothing that rewrites the store from what was loaded may
//! delete them (Optimise, the full rewrite after another writer changed the store, the scheduled backup's
//! optimise). They are counted, so the user can be told and the integrity test sees them.

use std::path::Path;

use redb::{ReadableDatabase, ReadableTable};

use crate::db::DB_FILE;
use crate::library::{BackupSchedule, CatalogSettings};
use crate::tests_v4::{Scratch, fill};
use crate::*;

const PHOTOS: redb::TableDefinition<u64, &[u8]> = redb::TableDefinition::new("photos");
const COLLECTIONS: redb::TableDefinition<u64, &[u8]> = redb::TableDefinition::new("collections");
const STACKS: redb::TableDefinition<u64, &[u8]> = redb::TableDefinition::new("stacks");
const PREVIEWS: redb::TableDefinition<u64, &[u8]> = redb::TableDefinition::new("previews");

/// What an unreadable record holds (cut-off JSON).
const DAMAGED: &[u8] = b"{\"damaged\":";

fn open(dir: &Path) -> (Journal, Catalog, LoadReport) {
    Journal::open(Box::new(FsStore::open(dir).unwrap())).unwrap()
}

/// A library of `n` photos (with an album, a stack and a preview entry), checkpointed and closed.
fn library(tag: &str, n: u64) -> Scratch {
    let s = Scratch::new(tag);
    let (mut j, mut c, _) = open(s.path());
    fill(&mut j, &mut c, n);
    j.snapshot(&c).unwrap();
    s
}

/// Replace the last record of `table` with bytes no build decodes; returns its key. (In a [`library`] of 6 photos
/// or more, the last photo is in no album or stack.)
fn damage(dir: &Path, table: redb::TableDefinition<u64, &[u8]>) -> u64 {
    let db = redb::Database::open(dir.join(DB_FILE)).unwrap();
    let w = db.begin_write().unwrap();
    let key = {
        let mut t = w.open_table(table).unwrap();
        let key = t.iter().unwrap().next_back().expect("the table has a record").unwrap().0.value();
        t.insert(key, DAMAGED).unwrap();
        key
    };
    w.commit().unwrap();
    key
}

/// The record `key` of `table` as it is on disk now.
fn stored(dir: &Path, table: redb::TableDefinition<u64, &[u8]>, key: u64) -> Option<Vec<u8>> {
    let db = redb::Database::open(dir.join(DB_FILE)).unwrap();
    let r = db.begin_read().unwrap();
    let t = r.open_table(table).unwrap();
    t.get(key).unwrap().map(|v| v.value().to_vec())
}

#[test]
fn an_unreadable_photo_record_is_counted_and_fails_the_integrity_test() {
    let s = library("unreadable-count", 6);
    damage(s.path(), PHOTOS);
    let (mut j, c, r) = open(s.path());
    assert_eq!(c.len(), 5, "the rest of the library opens");
    assert_eq!(r.unreadable, 1, "the skipped record is counted");
    assert_eq!(r.failed, 1, "and folded into the load's failures");
    let report = j.check_integrity(&c).unwrap();
    assert_eq!((report.stored_photos, report.photos), (6, 5));
    // (nothing else fails it: the photo counts are the only difference)
    assert!(report.store_ok && report.dangling_refs == 0, "{report:?}");
    assert!(!report.ok(), "a photo in the store that isn't in memory fails the test: {report:?}");
}

#[test]
fn every_unreadable_record_is_counted_whatever_its_table() {
    let s = library("unreadable-tables", 6);
    for t in [PHOTOS, COLLECTIONS, STACKS, PREVIEWS] {
        damage(s.path(), t);
    }
    let (_j, _c, r) = open(s.path());
    assert_eq!(r.unreadable, 4, "{r:?}");
}

#[test]
fn a_readable_store_has_no_unreadable_records() {
    let s = library("unreadable-none", 5);
    let (mut j, c, r) = open(s.path());
    assert_eq!((r.unreadable, r.failed), (0, 0));
    assert!(j.check_integrity(&c).unwrap().ok());
    j.optimize(&c).expect("a store the load read whole is optimised as before");
}

/// Optimise rewrites the store from the catalog in memory: a record the load skipped would be deleted for good. It
/// is refused, nothing is changed, and the library goes on saving as before.
#[test]
fn optimise_keeps_a_record_the_load_could_not_read() {
    let s = library("unreadable-optimise", 6);
    let key = damage(s.path(), PHOTOS);
    let (mut j, mut c, r) = open(s.path());
    assert_eq!(r.unreadable, 1);
    let e = j.optimize(&c).expect_err("refused while the store holds a record the load skipped");
    let msg = e.to_string();
    assert!(msg.contains("1 record") && msg.contains("could not be read") && msg.contains("nothing was changed"), "{msg}");
    assert_eq!(stored(s.path(), PHOTOS, key).as_deref(), Some(DAMAGED), "the record is still there, as it was");
    // the session goes on: an edit is checkpointed (incrementally) and the record is still kept
    let id = c.photos().next().unwrap().id;
    let op = Op::SetRating { id, rating: 4 };
    c.apply(op.clone()).unwrap();
    j.append(&[op]).unwrap();
    j.snapshot(&c).unwrap();
    drop(j);
    assert_eq!(stored(s.path(), PHOTOS, key).as_deref(), Some(DAMAGED));
    let (_, back, r) = open(s.path());
    assert_eq!(back.photo(id).map(|p| p.rating), Some(4));
    assert_eq!(r.unreadable, 1);
}

/// A checkpoint that finds the store changed by another writer since it was loaded rewrites it whole from memory. With
/// a record the load skipped, that would delete it: the checkpoint is refused instead (the changes stay in the log).
/// The open that upgrades a store an older build wrote keeps the count of what its load skipped, so Optimise is
/// refused there too.
#[test]
fn optimise_after_an_upgrade_on_open_keeps_a_record_the_load_could_not_read() {
    let s = library("unreadable-upgrade", 6);
    let key = damage(s.path(), PHOTOS);
    crate::tests_v4::mark_older(s.path(), Some("11"));
    let (mut j, c, r) = open(s.path());
    assert_eq!((r.upgraded_from, r.unreadable), (Some(11), 1));
    j.optimize(&c).expect_err("refused while the store holds a record the load skipped");
    drop(j);
    assert_eq!(stored(s.path(), PHOTOS, key).as_deref(), Some(DAMAGED), "the record is still in the store");
}

#[test]
fn a_store_changed_by_another_writer_keeps_a_record_the_load_could_not_read() {
    let s = library("unreadable-generation", 6);
    let key = damage(s.path(), PHOTOS);
    let (mut a, mut ca, _) = open(s.path());
    let (mut b, mut cb, _) = open(s.path());
    let ids: Vec<PhotoId> = cb.photos().map(|p| p.id).collect();
    let op = Op::SetRating { id: ids[1], rating: 2 };
    cb.apply(op.clone()).unwrap();
    b.append(&[op]).unwrap();
    b.snapshot(&cb).unwrap();
    drop(b);
    // a is still on the generation it loaded
    let op = Op::SetRating { id: ids[2], rating: 3 };
    ca.apply(op.clone()).unwrap();
    a.append(&[op]).unwrap();
    let e = a.snapshot(&ca).expect_err("the whole rewrite is refused");
    assert!(e.to_string().contains("could not be read"), "{e}");
    drop(a);
    assert_eq!(stored(s.path(), PHOTOS, key).as_deref(), Some(DAMAGED), "the record is still there, as it was");
}

/// The exit-time backup with "optimise" on: the backup is made, the optimise that would delete the skipped record
/// is left out (the integrity test only sees photo records, so an unreadable album gets past it).
#[test]
fn the_scheduled_backup_keeps_a_record_the_load_could_not_read() {
    let s = library("unreadable-backup", 6);
    let key = damage(s.path(), COLLECTIONS);
    let st = CatalogSettings { backup: BackupSchedule::EveryExit, optimize: true, ..CatalogSettings::load(s.path()) };
    st.save(s.path()).unwrap();
    let (mut j, mut c, r) = open(s.path());
    assert_eq!(r.unreadable, 1);
    // something to back up
    let id = c.photos().next().unwrap().id;
    let op = Op::SetRating { id, rating: 5 };
    c.apply(op.clone()).unwrap();
    j.append(&[op]).unwrap();
    let made = j.backup_if_due(&c).unwrap();
    assert!(made.is_some(), "the backup is made");
    drop(j);
    assert_eq!(stored(s.path(), COLLECTIONS, key).as_deref(), Some(DAMAGED), "the record is still there, as it was");
}

/// Replace record `key` of `table` with bytes no build decodes.
fn damage_key(dir: &Path, table: redb::TableDefinition<u64, &[u8]>, key: u64) {
    let db = redb::Database::open(dir.join(DB_FILE)).unwrap();
    let w = db.begin_write().unwrap();
    {
        let mut t = w.open_table(table).unwrap();
        assert!(t.get(key).unwrap().is_some(), "setup: record {key} exists");
        t.insert(key, DAMAGED).unwrap();
    }
    w.commit().unwrap();
}

/// A record the load could not read is not a record that is gone: the repair that runs on opening must not take the
/// stack it belonged to, or the folder it was, for damaged, or the next save would delete them for good (the record
/// stays in the store, the grouping would not). The report says the repair was partial.
#[test]
fn the_repair_on_opening_keeps_what_an_unreadable_record_belongs_to() {
    let s = library("unreadable-repair", 6);
    // a folder with an album in it, saved with the rest
    let (folder, child) = {
        let (mut j, mut c, _) = open(s.path());
        let (f, a) = (c.alloc_album_id(), c.alloc_album_id());
        let folder = Album { folder: true, ..Album::new(f, "Folder") };
        let child = Album { parent: Some(f), ..Album::new(a, "Inside") };
        for album in [folder, child] {
            c.apply(Op::AddAlbum { album }).unwrap();
        }
        j.append(&[]).unwrap();
        j.snapshot(&c).unwrap();
        (f, a)
    };
    let (stack_id, member) = {
        let (_, c, _) = open(s.path());
        let st = c.stacks().next().expect("the library has a stack").clone();
        (st.id, st.photos[1])
    };
    damage_key(s.path(), PHOTOS, member.0);
    damage_key(s.path(), COLLECTIONS, folder.0);
    let stacks_before = stored(s.path(), STACKS, stack_id.0).expect("the stack is stored");
    let child_before = stored(s.path(), COLLECTIONS, child.0).expect("the album is stored");

    let (mut j, mut c, r) = open(s.path());
    assert_eq!(r.unreadable, 2, "{r:?}");
    assert!(r.repair_partial, "the report says the repair was partial: {r:?}");
    assert!(r.repaired.iter().all(|m| !m.contains("stack") && !m.contains("moved to the top level")), "{:?}", r.repaired);
    assert_eq!(c.stack_of(c.stacks().next().unwrap().photos[0]).map(|s| s.photos.len()), Some(2), "the stack keeps its members");
    assert_eq!(c.album(child).unwrap().parent, Some(folder), "the album keeps its folder");
    // an ordinary edit and save, then again after reopening
    let id = c.photos().next().unwrap().id;
    let op = Op::SetRating { id, rating: 3 };
    c.apply(op.clone()).unwrap();
    j.append(&[op]).unwrap();
    j.snapshot(&c).unwrap();
    drop(j);
    assert_eq!(stored(s.path(), STACKS, stack_id.0), Some(stacks_before), "the stack record is still stored, unchanged");
    assert_eq!(stored(s.path(), COLLECTIONS, child.0), Some(child_before), "the album record is still stored, unchanged");
    assert_eq!(stored(s.path(), PHOTOS, member.0).as_deref(), Some(DAMAGED));
    let (_, c, r) = open(s.path());
    assert_eq!(c.album(child).unwrap().parent, Some(folder));
    assert!(r.repair_partial);
    // a store the load read whole is repaired in full, as before
    let whole = library("unreadable-repair-whole", 6);
    let (_, _, r) = open(whole.path());
    assert!(!r.repair_partial);
}

/// What does not depend on the unreadable records is still repaired in a partial repair: counters and a folder loop.
#[test]
fn a_partial_repair_still_does_what_the_unreadable_records_cannot_change() {
    let mut c = Catalog::new();
    let folder = |id: u64, parent: u64| Album { folder: true, parent: Some(AlbumId(parent)), ..Album::new(AlbumId(id), "F") };
    let mut v: serde_json::Value = serde_json::from_str(&c.to_snapshot()).unwrap();
    v["albums"] = serde_json::json!({
        "10": serde_json::to_value(folder(10, 11)).unwrap(),
        "11": serde_json::to_value(folder(11, 10)).unwrap(),
        "12": serde_json::to_value(folder(12, 404)).unwrap(),
    });
    v["next_album"] = serde_json::json!(1);
    c = serde_json::from_value(v).unwrap();
    let changed = c.repair_keeping_unread();
    assert_eq!(c.album(AlbumId(10)).unwrap().parent, None, "a loop among folders that were read is cut: {changed:?}");
    assert_eq!(c.album(AlbumId(11)).unwrap().parent, None);
    assert_eq!(c.album(AlbumId(12)).unwrap().parent, Some(AlbumId(404)), "a folder that isn't there may be one that wasn't read");
    assert!(c.alloc_album_id().0 > 12, "the counters are moved past the ids in use");
}

/// What reading another native catalog could not read is kept in the report, next to the LightCraft counters: an import
/// from a store with unreadable records brings less, and says so.
#[test]
fn reading_another_catalog_reports_the_records_it_could_not_read() {
    let s = library("unreadable-import", 6);
    let (_, c, _) = open(s.path());
    let id = c.photos().next().unwrap().id;
    damage(s.path(), PHOTOS);
    // a record of the log after the store whose op does not apply
    let seq = {
        let (j, _, r) = open(s.path());
        drop(j);
        r.snapshot_seq
    };
    let log = [
        crate::journal::encode_record(seq + 1, &Op::SetRating { id: PhotoId(9999), rating: 3 }),
        crate::journal::encode_record(seq + 2, &Op::SetRating { id, rating: 3 }),
    ]
    .map(|l| l + "\n")
    .concat();
    std::fs::write(s.path().join(crate::journal::LOG), log).unwrap();
    let (other, report) = transfer::load_readonly_with_report(s.path()).unwrap();
    assert_eq!(other.len(), 5, "the rest of the catalog is read");
    assert_eq!((report.unreadable_records, report.log_records_failed), (1, 1), "{report:?}");
    assert!(report.any_loss() && report.legacy.is_none());
    let plan = transfer::plan_import(&Catalog::new(), &other).with_read_report(report.clone());
    assert_eq!(plan.read, report);
}
