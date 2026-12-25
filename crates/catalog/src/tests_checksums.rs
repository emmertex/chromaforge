//! Checksummed store records (format 28, issue #1903): a record damaged on disk is caught on open and on import,
//! instead of being read as wrong data.

use std::path::Path;

use redb::{ReadableDatabase, ReadableTable};

use crate::db::DB_FILE;
use crate::tests_v4::{Scratch, fill, mark_older};
use crate::*;

const PHOTOS: redb::TableDefinition<u64, &[u8]> = redb::TableDefinition::new("photos");
const COLLECTIONS: redb::TableDefinition<u64, &[u8]> = redb::TableDefinition::new("collections");
const UNIQUE: &str = "Qzxvbnq Holiday";

fn open(dir: &Path) -> (Journal, Catalog, LoadReport) {
    Journal::open(Box::new(FsStore::open(dir).unwrap())).unwrap()
}

/// A library of `n` photos (and an album named [`UNIQUE`]), checkpointed.
fn library(tag: &str, n: u64) -> (Scratch, AlbumId) {
    let s = Scratch::new(tag);
    let (mut j, mut c, _) = open(s.path());
    fill(&mut j, &mut c, n);
    let album = Album::new(c.alloc_album_id(), UNIQUE);
    let id = album.id;
    let op = Op::AddAlbum { album };
    c.apply(op.clone()).unwrap();
    j.append(&c, &[op]).unwrap();
    j.snapshot(&c).unwrap();
    (s, id)
}

/// Change the stored bytes of `key` in `table` with `f`, as the disk would (no checksum is updated).
fn tamper(dir: &Path, table: redb::TableDefinition<u64, &[u8]>, key: u64, f: impl FnOnce(&mut Vec<u8>)) {
    let db = redb::Database::open(dir.join(DB_FILE)).unwrap();
    let w = db.begin_write().unwrap();
    {
        let mut t = w.open_table(table).unwrap();
        let mut v = t.get(key).unwrap().unwrap().value().to_vec();
        f(&mut v);
        t.insert(key, v.as_slice()).unwrap();
    }
    w.commit().unwrap();
}

fn raw(dir: &Path, table: redb::TableDefinition<u64, &[u8]>, key: u64) -> Option<Vec<u8>> {
    let db = redb::Database::open(dir.join(DB_FILE)).unwrap();
    let r = db.begin_read().unwrap();
    r.open_table(table).unwrap().get(key).unwrap().map(|v| v.value().to_vec())
}

/// Flip one bit of the first letter of `text` in the JSON of a stored record, so that it still decodes.
fn flip_in(v: &mut [u8], text: &str) {
    let at = v.windows(text.len()).position(|w| w == text.as_bytes()).expect("the record holds the text");
    v[at] ^= 0x01;
}

#[test]
fn every_record_this_build_writes_is_sealed() {
    let (s, _) = library("sealed-all", 6);
    let db = redb::Database::open(s.path().join(DB_FILE)).unwrap();
    let r = db.begin_read().unwrap();
    for t in [PHOTOS, COLLECTIONS] {
        for e in r.open_table(t).unwrap().iter().unwrap() {
            assert!(crate::sealed::is_sealed(e.unwrap().1.value()));
        }
    }
    let meta = r.open_table(redb::TableDefinition::<&str, &[u8]>::new("meta")).unwrap();
    assert!(crate::sealed::is_sealed(meta.get("head").unwrap().unwrap().value()));
}

/// The issue's first case: a flipped bit that leaves the JSON valid used to show as the flipped value, with no warning.
#[test]
fn a_flipped_bit_that_still_decodes_is_left_out_and_said() {
    let (s, album) = library("flip-open", 6);
    tamper(s.path(), COLLECTIONS, album.0, |v| flip_in(v, UNIQUE));
    let (mut j, c, r) = open(s.path());
    assert!(c.album(album).is_none(), "the damaged collection is not shown with a wrong name");
    assert!(c.albums().all(|a| a.name != "Pzxvbnq Holiday"));
    assert_eq!((r.unreadable, r.checksum_failed), (1, 1), "{r:?}");
    j.optimize(&c).expect_err("refused while a damaged record is in the store");
    drop(j);
    // nothing repaired on open: the record is still there as the disk had it
    assert!(raw(s.path(), COLLECTIONS, album.0).is_some_and(|v| v.windows(15).any(|w| w == b"Pzxvbnq Holiday")));
}

#[test]
fn an_import_from_a_damaged_catalog_leaves_the_record_out_and_counts_it() {
    let (s, _) = library("flip-import", 6);
    let (j, c, _) = open(s.path());
    drop(j);
    let photo = c.photos().last().unwrap().clone();
    tamper(s.path(), PHOTOS, photo.id.0, |v| flip_in(v, &photo.file_name));
    let (other, report) = transfer::load_readonly_with_report(s.path()).unwrap();
    assert_eq!(other.len(), c.len() - 1, "the rest of the catalog is read (salvage)");
    assert!(other.photos().all(|p| p.id != photo.id));
    assert_eq!((report.unreadable_records, report.damaged_records), (1, 1), "{report:?}");
}

/// A record read from the wrong place: a valid record of another key.
#[test]
fn a_record_under_another_key_fails_its_checksum() {
    let (s, _) = library("misdirected", 6);
    let (j, c, _) = open(s.path());
    drop(j);
    let ids: Vec<u64> = c.photos().map(|p| p.id.0).collect();
    let other = raw(s.path(), PHOTOS, ids[0]).unwrap();
    tamper(s.path(), PHOTOS, ids[5], |v| *v = other);
    let (_j, c2, r) = open(s.path());
    assert_eq!((r.unreadable, r.checksum_failed), (1, 1), "{r:?}");
    assert_eq!(c2.len(), 5);
}

/// A hit on the mark itself leaves plain-looking bytes: in a format-27 store that is damage too.
#[test]
fn a_record_that_lost_its_mark_is_damaged() {
    let (s, album) = library("lost-mark", 6);
    tamper(s.path(), COLLECTIONS, album.0, |v| v[0] ^= 0x80);
    let (_j, c, r) = open(s.path());
    assert!(c.album(album).is_none());
    assert_eq!((r.unreadable, r.checksum_failed), (1, 1), "{r:?}");
}

/// A record cut short or emptied, as a torn or zeroed write leaves it: never a panic.
#[test]
fn short_and_empty_records_never_panic() {
    for (tag, cut) in [("cut-0", 0), ("cut-1", 1), ("cut-4", 4), ("cut-5", 5)] {
        let (s, album) = library(tag, 6);
        tamper(s.path(), COLLECTIONS, album.0, |v| v.truncate(cut));
        let (_j, _c, r) = open(s.path());
        assert_eq!(r.checksum_failed, 1, "{tag}: {r:?}");
    }
}

/// The open that upgrades an older store seals its records in the same write that sets the version, so they read
/// as before and are checked from then on; until then an older store's plain records are read as they are.
#[test]
fn an_older_store_is_sealed_as_it_is_upgraded() {
    let (s, album) = library("upgrade-seal", 6);
    // as a format-26 build left it: plain JSON everywhere
    let db = redb::Database::open(s.path().join(DB_FILE)).unwrap();
    let w = db.begin_write().unwrap();
    {
        for t in [PHOTOS, COLLECTIONS] {
            let mut t = w.open_table(t).unwrap();
            let all: Vec<(u64, Vec<u8>)> = t.iter().unwrap().map(|e| e.unwrap()).map(|(k, v)| (k.value(), v.value().to_vec())).collect();
            for (k, v) in all {
                t.insert(k, crate::sealed::json_of(&v)).unwrap();
            }
        }
        let mut meta = w.open_table(redb::TableDefinition::<&str, &[u8]>::new("meta")).unwrap();
        let head = meta.get("head").unwrap().unwrap().value().to_vec();
        meta.insert("head", crate::sealed::json_of(&head)).unwrap();
    }
    w.commit().unwrap();
    drop(db);
    mark_older(s.path(), Some("26"));
    // read-only, as an import source: plain records read without complaint
    let (other, report) = transfer::load_readonly_with_report(s.path()).unwrap();
    assert_eq!((other.len(), report.unreadable_records), (6, 0), "{report:?}");
    assert!(!crate::sealed::is_sealed(&raw(s.path(), COLLECTIONS, album.0).unwrap()), "reading changed nothing");
    // opened: upgraded and sealed
    let (j, c, r) = open(s.path());
    assert_eq!((r.upgraded_from, r.unreadable, c.len()), (Some(26), 0, 6), "{r:?}");
    drop(j);
    assert!(crate::sealed::is_sealed(&raw(s.path(), COLLECTIONS, album.0).unwrap()));
    tamper(s.path(), COLLECTIONS, album.0, |v| flip_in(v, UNIQUE));
    let (_j, c, r) = open(s.path());
    assert!(c.album(album).is_none());
    assert_eq!(r.checksum_failed, 1, "{r:?}");
}
