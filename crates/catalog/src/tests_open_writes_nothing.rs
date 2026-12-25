//! Opening a library writes nothing to it: backup media (Time Machine, Backblaze) copy every file that changed, so an
//! open that touched the store, the log or the snapshot stub would cost a copy of the whole catalog for no edit. Every
//! file of the library folder keeps its bytes and its modification time across an open and a close without an edit,
//! for a sound library and for one that doesn't hold together; the first edit of a damaged one writes only what the edit
//! changes.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::SystemTime;

use redb::{ReadableDatabase, ReadableTable};

use crate::db::DB_FILE;
use crate::tests_v4::{Scratch, fill};
use crate::*;

/// Every file under `dir` (relative path): its bytes and its modification time.
pub(crate) fn state(dir: &Path) -> BTreeMap<String, (Vec<u8>, SystemTime)> {
    fn walk(dir: &Path, root: &Path, out: &mut BTreeMap<String, (Vec<u8>, SystemTime)>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, root, out);
            } else {
                let rel = p.strip_prefix(root).unwrap().to_string_lossy().into_owned();
                out.insert(rel, (std::fs::read(&p).unwrap(), std::fs::metadata(&p).unwrap().modified().unwrap()));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

fn open(dir: &Path) -> (Journal, Catalog, LoadReport) {
    Journal::open(Box::new(FsStore::open(dir).unwrap())).unwrap()
}

/// One table's records as text pairs (keys and values), in key order.
fn dump<K: redb::Key + 'static>(r: &redb::ReadTransaction, def: redb::TableDefinition<K, &'static [u8]>) -> Vec<(String, Vec<u8>)>
where
    for<'a> K::SelfType<'a>: std::fmt::Debug,
{
    match r.open_table(def) {
        Ok(t) => t.iter().unwrap().map(|e| e.unwrap()).map(|(k, v)| (format!("{:?}", k.value()), v.value().to_vec())).collect(),
        Err(_) => Vec::new(),
    }
}

/// The records of every table of the store the checkpoint writes, by table name. `meta` is split: the head record (the id
/// counters and the lists), and the rest (seq, generation, version).
fn tables(dir: &Path) -> BTreeMap<&'static str, Vec<(String, Vec<u8>)>> {
    let db = redb::Database::open(dir.join(DB_FILE)).unwrap();
    let r = db.begin_read().unwrap();
    let mut out = BTreeMap::new();
    out.insert("photos", dump(&r, redb::TableDefinition::<u64, &[u8]>::new("photos")));
    out.insert("develop_settings", dump(&r, redb::TableDefinition::<u128, &[u8]>::new("develop_settings")));
    out.insert("collections", dump(&r, redb::TableDefinition::<u64, &[u8]>::new("collections")));
    out.insert("stacks", dump(&r, redb::TableDefinition::<u64, &[u8]>::new("stacks")));
    out.insert("previews", dump(&r, redb::TableDefinition::<u64, &[u8]>::new("previews")));
    out.insert("vignetting_maps", dump(&r, redb::TableDefinition::<&str, &[u8]>::new("vignetting_maps")));
    out.insert("remote_identity", dump(&r, redb::TableDefinition::<(u64, &str, &str), &[u8]>::new("remote_identity")));
    let meta = dump(&r, redb::TableDefinition::<&str, &[u8]>::new("meta"));
    out.insert("meta.head", meta.iter().filter(|(k, _)| k == "\"head\"").cloned().collect());
    out.insert("meta.other", meta.into_iter().filter(|(k, _)| k != "\"head\"").collect());
    out
}

/// A library of 12 photos with collections and stacks, a few edits left in its log (not yet compacted), closed.
pub(crate) fn sound_library(s: &Scratch) {
    let (mut j, mut c, _) = open(s.path());
    fill(&mut j, &mut c, 12);
    j.snapshot(&c).unwrap();
    let ids: Vec<PhotoId> = c.photos().map(|p| p.id).collect();
    let ops = [Op::SetRating { id: ids[7], rating: 5 }, Op::SetFlag { id: ids[8], flag: Flag::Pick }];
    for op in &ops {
        c.apply(op.clone()).unwrap();
    }
    j.append(&c, &ops).unwrap();
    j.flush().unwrap();
}

/// A file's bytes and its modification time are what they were: nothing was written, not even the same bytes again.
pub(crate) fn assert_untouched(before: &BTreeMap<String, (Vec<u8>, SystemTime)>, dir: &Path, what: &str) {
    let after = state(dir);
    assert_eq!(after.keys().collect::<Vec<_>>(), before.keys().collect::<Vec<_>>(), "{what}: the same files");
    for (name, (bytes, mtime)) in before {
        let (b2, m2) = &after[name];
        assert!(bytes == b2, "{what}: {name} has other bytes after the open");
        assert_eq!(mtime, m2, "{what}: {name} was written to (its modification time changed)");
    }
}

#[test]
fn opening_a_sound_library_and_closing_it_writes_nothing() {
    let s = Scratch::new("open-sound");
    sound_library(&s);
    let before = state(s.path());
    assert!(before.contains_key(DB_FILE) && before.contains_key("catalog.log"), "setup: {:?}", before.keys().collect::<Vec<_>>());
    std::thread::sleep(std::time::Duration::from_millis(30));
    let (j, c, report) = open(s.path());
    assert_eq!((report.replayed, c.len()), (2, 12), "{report:?}");
    drop(j);
    assert_untouched(&before, s.path(), "a sound library");
}

#[test]
fn opening_a_damaged_library_and_closing_it_writes_nothing_and_says_so() {
    let s = Scratch::new("open-damaged");
    crate::tests_repair::v4::damaged_store(s.path());
    // a log of the edits made since, as an older build wrote it
    let log = crate::journal::encode_record(1, &Op::SetRating { id: PhotoId(3), rating: 5 }) + "\n";
    std::fs::write(s.path().join(crate::journal::LOG), log).unwrap();
    // (the fixture wrote only the store: one open adds the stub snapshot and the entry file every library has)
    drop(open(s.path()));
    let before = state(s.path());
    std::thread::sleep(std::time::Duration::from_millis(30));
    let (j, _, report) = open(s.path());
    assert!(!report.damage_found.is_empty() && report.repaired.is_empty(), "the damage is reported: {report:?}");
    drop(j);
    assert_untouched(&before, s.path(), "a damaged library");
}

#[test]
fn opening_a_library_with_unreadable_records_writes_nothing() {
    let s = Scratch::new("open-unreadable");
    sound_library(&s);
    {
        let db = redb::Database::open(s.path().join(DB_FILE)).unwrap();
        let w = db.begin_write().unwrap();
        w.open_table(redb::TableDefinition::<u64, &[u8]>::new("photos")).unwrap().insert(5, b"{\"damaged\":".as_slice()).unwrap();
        w.commit().unwrap();
    }
    let before = state(s.path());
    std::thread::sleep(std::time::Duration::from_millis(30));
    let (j, _, report) = open(s.path());
    assert_eq!(report.unreadable, 1);
    drop(j);
    assert_untouched(&before, s.path(), "a library with an unreadable record");
}

/// The id counters the open lifts are in memory: the store keeps its head record until the first checkpoint that happens
/// anyway, which writes the lifted head (so a photo removed meanwhile does not give its id away again); that save, and any
/// edit's, writes only what the edit changes besides the head, not the tables it did not touch.
#[test]
fn the_first_edit_of_a_damaged_library_writes_only_what_it_changes() {
    let s = Scratch::new("open-first-edit");
    let ids = crate::tests_repair::v4::damaged_store(s.path());
    let before = tables(s.path());
    {
        let (mut j, mut c, report) = open(s.path());
        assert!(report.damage_found.iter().any(|n| n.kind == RepairKind::Counters), "setup: the counters are behind");
        assert_eq!(tables(s.path()), before, "opening wrote none of it");
        let op = Op::SetRating { id: ids[3], rating: 5 };
        c.apply(op.clone()).unwrap();
        j.append(&c, &[op]).unwrap();
        j.snapshot(&c).unwrap();
    }
    let after = tables(s.path());
    for (table, rows) in &before {
        if matches!(*table, "photos" | "meta.other" | "meta.head") {
            continue;
        }
        assert_eq!(&after[table], rows, "the table {table} was not touched by the edit");
    }
    let lifted = |t: &BTreeMap<&str, Vec<(String, Vec<u8>)>>| {
        serde_json::from_slice::<serde_json::Value>(crate::sealed::json_of(&t["meta.head"][0].1)).unwrap()["next_album"].as_u64().unwrap()
    };
    assert_eq!(lifted(&before), 1, "setup: the stored counter was behind");
    assert!(lifted(&after) > 1, "the first checkpoint wrote the lifted head");
    let changed: Vec<&String> = after["photos"].iter().zip(&before["photos"]).filter(|(a, b)| a != b).map(|(a, _)| &a.0).collect();
    assert_eq!(changed.len(), 1, "only the edited photo's record is written: {changed:?}");
    assert_eq!(after["photos"].len(), before["photos"].len());
    // the lifted counters reach the store with an edit that changes the head, by the normal save
    let (mut j, mut c, _) = open(s.path());
    let new = c.alloc_album_id();
    c.apply(Op::AddAlbum { album: Album::new(new, "New") }).unwrap();
    j.append(&c, &[Op::AddAlbum { album: Album::new(new, "New") }]).unwrap();
    j.snapshot(&c).unwrap();
    drop(j);
    assert!(lifted(&tables(s.path())) > new.0, "now past the id in use");
}

/// Reading another catalog to import from it is no write to it either.
#[test]
fn reading_another_catalog_for_an_import_writes_nothing() {
    let s = Scratch::new("open-import");
    sound_library(&s);
    let before = state(s.path());
    std::thread::sleep(std::time::Duration::from_millis(30));
    let other = transfer::load_readonly(s.path()).unwrap();
    assert_eq!(other.len(), 12);
    assert_untouched(&before, s.path(), "a catalog read for an import");
}
