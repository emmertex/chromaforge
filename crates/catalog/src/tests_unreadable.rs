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

/// The integrity report counts the records the load could not read, whatever their table, beside `ok()`. `ok()` is
/// unchanged by them (the backup's integrity test goes by it, and
/// `the_scheduled_backup_keeps_a_record_the_load_could_not_read` needs a library with an unreadable collection to be
/// backed up): it fails for an unreadable photo only because the photo counts differ.
#[test]
fn the_integrity_report_counts_unreadable_records_of_every_table() {
    for (name, table, photo) in
        [("photos", PHOTOS, true), ("collections", COLLECTIONS, false), ("stacks", STACKS, false), ("previews", PREVIEWS, false)]
    {
        let s = library(&format!("unreadable-report-{name}"), 6);
        damage(s.path(), table);
        let (mut j, c, r) = open(s.path());
        assert_eq!(r.unreadable, 1, "{name}");
        let report = j.check_integrity(&c).unwrap();
        assert_eq!(report.unreadable_records, 1, "{name}: {report:?}");
        assert_eq!(report.ok(), !photo, "{name}: {report:?}");
    }
    let s = library("unreadable-report-none", 6);
    let (mut j, c, _) = open(s.path());
    assert_eq!(j.check_integrity(&c).unwrap().unreadable_records, 0);
}

/// The exit-time backup with "optimise" on: the backup is made, the optimise that would delete the skipped record
/// is left out (the backup's integrity test, `ok()`, only sees photo records, so an unreadable album gets past it).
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

const META: redb::TableDefinition<&str, &[u8]> = redb::TableDefinition::new("meta");

/// Open, make an edit, save and reopen: the edit is written and what the unreadable record belongs to is not touched.
fn edit_save_reopen(dir: &Path) -> (LoadReport, LoadReport) {
    let (mut j, mut c, first) = open(dir);
    let id = c.photos().next().unwrap().id;
    let op = Op::SetRating { id, rating: 3 };
    c.apply(op.clone()).unwrap();
    j.append(&[op]).unwrap();
    j.snapshot(&c).unwrap();
    drop(j);
    let (_, _, second) = open(dir);
    (first, second)
}

/// A record the load could not read is not a record that is gone: the open prunes, cuts and renumbers nothing, so the
/// stack a photo belonged to (one unreadable member), or the folder an album sits in (one unreadable folder), is exactly as
/// stored after an edit, a save and a reopen. One record is enough: the commonest case of damage.
#[test]
fn one_unreadable_record_leaves_the_stack_and_the_folder_it_belonged_to_alone() {
    // an unreadable stack member
    let s = library("unreadable-stack-member", 6);
    let (stack, member) = {
        let (_, c, _) = open(s.path());
        let st = c.stacks().next().expect("the library has a stack").clone();
        (st.id, st.photos[1])
    };
    let before = stored(s.path(), STACKS, stack.0).expect("the stack is stored");
    damage_key(s.path(), PHOTOS, member.0);
    let (first, second) = edit_save_reopen(s.path());
    assert_eq!((first.unreadable, second.unreadable), (1, 1));
    assert_eq!(stored(s.path(), STACKS, stack.0), Some(before), "the stack record is as it was");
    assert_eq!(stored(s.path(), PHOTOS, member.0).as_deref(), Some(DAMAGED));

    // an unreadable folder with an album in it
    let s = library("unreadable-folder", 6);
    let (folder, child) = {
        let (mut j, mut c, _) = open(s.path());
        let (f, a) = (c.alloc_album_id(), c.alloc_album_id());
        for album in [Album { folder: true, ..Album::new(f, "Folder") }, Album { parent: Some(f), ..Album::new(a, "Inside") }] {
            c.apply(Op::AddAlbum { album }).unwrap();
        }
        j.snapshot(&c).unwrap();
        (f, a)
    };
    let before = stored(s.path(), COLLECTIONS, child.0).expect("the album is stored");
    damage_key(s.path(), COLLECTIONS, folder.0);
    let (first, _) = edit_save_reopen(s.path());
    assert_eq!(first.unreadable, 1);
    assert_eq!(stored(s.path(), COLLECTIONS, child.0), Some(before), "the album record is as it was, still inside its folder");
    assert_eq!(stored(s.path(), COLLECTIONS, folder.0).as_deref(), Some(DAMAGED));
    let (_, c, _) = open(s.path());
    assert_eq!(c.album(child).unwrap().parent, Some(folder));
}

/// The head record's id counters can lag behind the store (damage to it, or a store a foreign writer touched). An id
/// that belongs to a record the load could not read is still in use: the counters are lifted past every key of the
/// photos, collections and stacks tables, so the next ids are new and the next save doesn't write over those records.
#[test]
fn the_counters_lie_past_the_ids_of_records_that_could_not_be_read() {
    let s = library("unreadable-counters", 6);
    let (photo, album, stack) = (damage(s.path(), PHOTOS), damage(s.path(), COLLECTIONS), damage(s.path(), STACKS));
    // a head record whose counters are behind everything
    {
        let db = redb::Database::open(s.path().join(DB_FILE)).unwrap();
        let w = db.begin_write().unwrap();
        {
            let mut t = w.open_table(META).unwrap();
            let head: serde_json::Value = serde_json::from_slice(t.get("head").unwrap().unwrap().value()).unwrap();
            let mut head = head;
            for k in ["next_photo", "next_album", "next_stack"] {
                head[k] = serde_json::json!(1);
            }
            t.insert("head", serde_json::to_vec(&head).unwrap().as_slice()).unwrap();
        }
        w.commit().unwrap();
    }
    let (mut j, mut c, r) = open(s.path());
    assert_eq!(r.unreadable, 3, "{r:?}");
    assert!(r.damage_found.iter().any(|n| n.kind == crate::RepairKind::Counters), "{:?}", r.damage_found);
    let (p, a, st) = (c.alloc_photo_id(), c.alloc_album_id(), c.alloc_stack_id());
    assert!(
        p.0 > photo && a.0 > album && st.0 > stack,
        "new ids ({}, {}, {}) are past the unreadable records ({photo}, {album}, {stack})",
        p.0,
        a.0,
        st.0
    );
    let ids: Vec<PhotoId> = c.photos().map(|p| p.id).take(2).collect();
    let mut ops = vec![
        Op::AddPhoto { photo: Box::new(Photo::new(p, Source::File { path: "/new.jpg".into() }, "new.jpg", "JPEG", 4, 3, "2026-01-01")) },
        Op::AddAlbum { album: Album::new(a, "New") },
    ];
    ops.push(Op::AddStack { stack: Stack { id: st, photos: ids, collapsed: false } });
    for op in &ops {
        c.apply(op.clone()).unwrap();
    }
    j.append(&ops).unwrap();
    j.snapshot(&c).unwrap();
    drop(j);
    for (table, key) in [(PHOTOS, photo), (COLLECTIONS, album), (STACKS, stack)] {
        assert_eq!(stored(s.path(), table, key).as_deref(), Some(DAMAGED), "the unreadable record {key} is kept as it was");
    }
}

/// A collection or stack filed under a key that is not its own id is left in the store, counted, and never put over the
/// record of its real key (the later key used to win silently).
#[test]
fn a_misfiled_record_never_replaces_the_record_of_its_real_key() {
    let s = library("misfiled", 6);
    let (album, stack) = {
        let (_, c, _) = open(s.path());
        (c.albums().next().unwrap().id, c.stacks().next().unwrap().id)
    };
    for (table, real) in [(COLLECTIONS, album.0), (STACKS, stack.0)] {
        let db = redb::Database::open(s.path().join(DB_FILE)).unwrap();
        let w = db.begin_write().unwrap();
        {
            let mut t = w.open_table(table).unwrap();
            let mut rec: serde_json::Value = serde_json::from_slice(t.get(real).unwrap().unwrap().value()).unwrap();
            if let Some(name) = rec.get_mut("name") {
                *name = serde_json::json!("Impostor");
            } else {
                rec["photos"] = serde_json::json!([]);
            }
            t.insert(real + 8, serde_json::to_vec(&rec).unwrap().as_slice()).unwrap();
        }
        w.commit().unwrap();
    }
    let real_album = stored(s.path(), COLLECTIONS, album.0).unwrap();
    let real_stack = stored(s.path(), STACKS, stack.0).unwrap();
    let (mut j, mut c, r) = open(s.path());
    assert_eq!((r.misfiled, r.unreadable), (2, 2), "{r:?}");
    assert_eq!(c.album(album).unwrap().name, "Best", "the album of its real key is the one loaded");
    assert_eq!(c.stack(stack).unwrap().photos.len(), 2);
    assert!(c.albums().count() == 1 && c.stacks().count() == 1, "the misfiled records are not loaded");
    let op = Op::RenameAlbum { id: album, name: "Renamed".into() };
    c.apply(op.clone()).unwrap();
    j.append(&[op]).unwrap();
    j.snapshot(&c).unwrap();
    drop(j);
    assert_ne!(stored(s.path(), COLLECTIONS, album.0), Some(real_album), "the real album was renamed");
    assert!(String::from_utf8_lossy(&stored(s.path(), COLLECTIONS, album.0 + 8).unwrap()).contains("Impostor"), "the misfiled record is kept");
    assert_eq!(stored(s.path(), STACKS, stack.0), Some(real_stack));
}
/// What reading another native catalog could not read is kept in the report, next to the legacy-library counters: an import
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
