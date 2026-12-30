//! A catalog an apply left half changed ([`Catalog::is_suspect`]) is never written, by any of the journal's writers; a full
//! drive is told by its kind through every place the error passes.

use std::path::PathBuf;

use crate::fault::{self, Fault};
use crate::journal::LOG;
use crate::*;

fn photo(c: &mut Catalog) -> (PhotoId, Op) {
    let id = c.alloc_photo_id();
    let op = Op::AddPhoto { photo: Box::new(Photo::new(id, Source::File { path: format!("/p/{}.jpg", id.0) }, "p.jpg", "JPEG", 4, 3, "2026-01-01")) };
    (id, op)
}

/// A batch whose second op fails, so the first has to be taken back.
fn failing_batch(id: PhotoId, rating: u8) -> Op {
    Op::Batch { ops: vec![Op::SetRating { id, rating }, Op::SetRating { id: PhotoId(987_654), rating: 1 }] }
}

fn catalog_with_photo() -> (Catalog, PhotoId) {
    let mut c = Catalog::new();
    let (id, op) = photo(&mut c);
    c.apply(op).unwrap();
    (c, id)
}

fn tear(c: &mut Catalog, id: PhotoId) {
    fault::arm(Fault::RollbackFails);
    assert!(c.apply(failing_batch(id, 5)).is_err());
    fault::disarm();
}

#[test]
fn a_batch_the_rollback_took_back_whole_does_not_make_the_catalog_suspect() {
    let (mut c, id) = catalog_with_photo();
    assert!(c.apply(failing_batch(id, 5)).is_err());
    assert!(!c.is_suspect());
    assert_eq!(c.photo(id).unwrap().rating, 0);
    // a failed single op and a refused op change nothing either
    assert!(c.apply(Op::SetRating { id: PhotoId(987_654), rating: 1 }).is_err());
    assert!(c.apply(Op::SetRating { id, rating: 9 }).is_ok() || !c.is_suspect());
    assert!(!c.is_suspect());
}

#[test]
fn a_batch_the_rollback_could_not_take_back_makes_it_suspect_and_a_later_success_does_not_clear_it() {
    let (mut c, id) = catalog_with_photo();
    tear(&mut c, id);
    assert!(c.is_suspect());
    assert_eq!(c.photo(id).unwrap().rating, 5, "the first op of the batch stayed");
    c.apply(Op::SetRating { id, rating: 2 }).unwrap();
    assert!(c.is_suspect(), "an op that goes through later does not make the records whole again");
}

#[test]
fn a_panic_in_an_apply_leaves_it_suspect_whoever_catches_it() {
    let (mut c, id) = catalog_with_photo();
    fault::arm(Fault::PanicInApply);
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| c.apply(Op::SetRating { id, rating: 3 })));
    fault::disarm();
    assert!(caught.is_err(), "the fault point panics");
    assert!(c.is_suspect());
}

/// A caller that catches the panic and goes on (a command that ignores a nested one's error) does not make it whole.
#[test]
fn an_op_that_goes_through_after_a_panic_does_not_clear_it() {
    let (mut c, id) = catalog_with_photo();
    fault::arm(Fault::PanicInApply);
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| c.apply(Op::SetRating { id, rating: 3 })));
    fault::disarm();
    assert!(caught.is_err(), "the fault point panics");
    c.apply(Op::SetRating { id, rating: 2 }).unwrap();
    assert!(c.is_suspect(), "after one that went through");
    assert!(c.apply(failing_batch(id, 4)).is_err());
    assert!(c.is_suspect(), "after a batch that failed and was taken back whole");
}

#[test]
fn the_flags_are_carried_by_clone_but_not_compared_or_saved() {
    let (mut c, id) = catalog_with_photo();
    let whole = c.clone();
    tear(&mut c, id);
    let copy = c.clone();
    assert!(copy.is_suspect(), "a copy of a half-changed catalog is half changed");
    // (records differ after the tear, so compare an untouched pair: the flag alone is not a difference)
    let (mut a, _) = catalog_with_photo();
    let b = a.clone();
    a.suspect = Suspect { applying: false, torn_seen: true };
    assert_eq!(a, b);
    assert!(a.is_suspect() && !b.is_suspect() && !whole.is_suspect());
    let json = serde_json::to_string(&a).unwrap();
    let back: Catalog = serde_json::from_str(&json).unwrap();
    assert!(!back.is_suspect(), "never saved");
}

fn assert_refused<T: std::fmt::Debug>(what: &str, r: Result<T>) {
    assert!(matches!(r, Err(CatalogError::Suspect)), "{what}: {r:?}");
}

#[test]
fn every_writer_refuses_a_suspect_catalog_and_writes_nothing() {
    let m = MemStore::new();
    let (mut j, mut c, _) = Journal::open(Box::new(m.clone())).unwrap();
    let (id, op) = photo(&mut c);
    c.apply(op.clone()).unwrap();
    j.append(&c, &[op]).unwrap();
    j.snapshot(&c).unwrap();
    let files = m.files.lock().unwrap().clone();

    tear(&mut c, id);
    let rating = Op::SetRating { id, rating: 5 };
    assert_refused("append", j.append(&c, std::slice::from_ref(&rating)));
    assert_refused("append of nothing", j.append(&c, &[]));
    assert_refused("snapshot", j.snapshot(&c));
    assert_refused("snapshot_with_unlogged", j.snapshot_with_unlogged(&c, 1));
    assert_refused("snapshot_in_background", j.snapshot_in_background(&c));
    assert_refused("close_with_unlogged", j.close_with_unlogged(&c, 0));
    assert_eq!(*m.files.lock().unwrap(), files, "nothing reached the store or the log");
    assert_eq!(j.lost(), 0);

    // the same calls with a whole catalog go through: the refusals above are the catalog's, not the store's
    let (mut whole, id) = catalog_with_photo();
    let (mut j2, _, _) = Journal::open(Box::new(MemStore::new())).unwrap();
    let add = Op::AddPhoto { photo: Box::new((**whole.photo(id).unwrap()).clone()) };
    j2.append(&whole, &[add]).unwrap();
    whole.apply(rating).unwrap();
    j2.snapshot(&whole).unwrap();
}

/// A log whose record fails on replay (a batch that cannot be taken back whole) still opens: the catalog is what the library
/// now is, and nothing is refused.
#[test]
fn a_log_with_a_record_that_fails_on_replay_still_opens_whole() {
    let m = MemStore::new();
    let (mut j, mut c, _) = Journal::open(Box::new(m.clone())).unwrap();
    let (id, op) = photo(&mut c);
    c.apply(op.clone()).unwrap();
    j.append(&c, &[op]).unwrap();
    // (appended as a record without being applied to the live catalog: the log holds a batch that fails when replayed)
    j.append(&c, &[failing_batch(id, 5)]).unwrap();
    drop(j);

    fault::arm(Fault::RollbackFails);
    let (mut j, mut opened, report) = Journal::open(Box::new(m.clone())).unwrap();
    fault::disarm();
    assert_eq!(report.failed, 1, "{report:?}");
    assert!(!opened.is_suspect(), "what replay tolerated is what the library now is");
    // the change that was refused is not thrown away with the log: a copy is kept, and named
    let kept = report.damaged.clone().expect("a copy of the log");
    assert!(m.files.lock().unwrap().contains_key(&kept), "{kept}");
    // and it saves
    let (_, add) = photo(&mut opened);
    opened.apply(add.clone()).unwrap();
    j.append(&opened, &[add]).unwrap();
    j.snapshot(&opened).unwrap();
}

struct Dir(PathBuf);
impl Dir {
    fn new(tag: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("lc-torn-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A full drive keeps its kind through the places the error passes: the I/O error's own conversion, the store's error, the
/// log's writer (told by its failure's kind), and the advice of a failed upgrade.
#[test]
fn a_full_drive_is_told_by_its_kind_everywhere() {
    let full = || std::io::Error::new(std::io::ErrorKind::StorageFull, "No space left on device");
    let other = || std::io::Error::other("something else");
    assert!(matches!(crate::journal::io_for_test(full()), CatalogError::StorageFull(_)));
    assert!(matches!(crate::journal::io_for_test(other()), CatalogError::Io(_)));
    // a message that merely says so is not a full drive
    let says = std::io::Error::other("No space left on device");
    assert!(matches!(crate::journal::io_for_test(says), CatalogError::Io(_)));

    #[cfg(not(target_arch = "wasm32"))]
    {
        let e = crate::db::dberr(redb::Error::from(redb::StorageError::Io(full())));
        assert!(matches!(e, CatalogError::StorageFull(_)), "{e:?}");
        let e = crate::db::dberr(redb::Error::from(redb::StorageError::Io(other())));
        assert!(matches!(e, CatalogError::Io(_)), "{e:?}");
    }

    // the advice of a failed upgrade stays, on a full drive most of all
    let p = std::path::Path::new("/x/catalog.db");
    for e in [CatalogError::Io("disk".into()), CatalogError::StorageFull("disk".into())] {
        let full_drive = matches!(e, CatalogError::StorageFull(_));
        let said = crate::library::upgrade_failed_for_test(e, p, 31);
        assert_eq!(matches!(said, CatalogError::StorageFull(_)), full_drive, "{said:?}");
        let text = said.to_string();
        assert!(text.contains("has free space") && text.contains("left unchanged"), "{text}");
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_log_write_that_failed_on_a_full_drive_is_a_storage_full_error() {
    let d = Dir::new("log-full");
    let (mut j, mut c, _) = Journal::open(Box::new(FsStore::open(&d.0).unwrap())).unwrap();
    let (_, add) = photo(&mut c);
    c.apply(add.clone()).unwrap();
    j.append(&c, &[add]).unwrap();
    j.flush().unwrap();
    let (_, second) = photo(&mut c);
    c.apply(second.clone()).unwrap();
    let fault = crate::log_writer::fail_log_writes_under(&d.0);
    j.append(&c, &[second]).unwrap();
    let e = j.flush().unwrap_err();
    drop(fault);
    assert!(matches!(e, CatalogError::StorageFull(_)), "{e:?}");
    assert!(j.lost() > 0);
    assert!(d.0.join(LOG).exists());
}

/// The same on a drive, where a snapshot in the background writes the store on a thread of its own.
#[test]
fn a_background_snapshot_refuses_a_suspect_catalog_on_a_drive_too() {
    let dir = Dir::new("background");
    let open = || Journal::open(Box::new(crate::FsStore::open(&dir.0).unwrap())).unwrap();
    let (mut j, mut c, _) = open();
    let (id, op) = photo(&mut c);
    c.apply(op.clone()).unwrap();
    j.append(&c, &[op]).unwrap();
    j.snapshot(&c).unwrap();
    let was = c.photo(id).unwrap().rating;
    tear(&mut c, id);
    assert_refused("snapshot_in_background", j.snapshot_in_background(&c));
    drop(j);
    let (_j, back, _) = open();
    assert_eq!(back.photo(id).unwrap().rating, was);
}
