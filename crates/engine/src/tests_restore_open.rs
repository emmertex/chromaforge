//! A library whose restore did not finish is not opened, and is not taken for a place to make a new one: the guard at the
//! engine's places that open a library (`lcc_catalog::restore_apply::guard`).

use std::path::Path;

use lcc_catalog::restore_journal::{self as rj, Direction, FORMAT, Kind, RestoreJournal, Restored, Target};

use crate::tests_library_state_files::{names, temp_dir};
use crate::{EngineError, Session, library};

/// A library with a restore half done in it: the journal, going forward.
fn half_restored(tag: &str) -> lcc_testkit::TempDir {
    let dir = temp_dir(tag);
    {
        let mut s = Session::new();
        s.open_library(dir.path(), false).unwrap();
        s.close_library().unwrap();
    }
    let journal = RestoreJournal {
        format: FORMAT,
        stamp: "2026-12-15 120000".to_string(),
        backup: "a backup".to_string(),
        direction: Direction::Forward,
        targets: vec![Target { path: "people.json".into(), kind: Kind::Replace, original: false, folder: false, bytes: 1, files: 1 }],
        installing: false,
        restored: Some(Restored::default()),
    };
    rj::write(dir.path(), &journal).unwrap();
    dir
}

fn unfinished(e: &EngineError) -> bool {
    matches!(e, EngineError::Catalog(lcc_catalog::CatalogError::RestorePending(m)) if m.contains("did not finish"))
}

fn snapshot(dir: &Path) -> Vec<String> {
    // (the lock file is made by taking the lock, which the open always does; nothing else may appear or change)
    names(dir).into_iter().filter(|n| !n.starts_with("catalog.lock")).collect()
}

#[test]
fn every_way_of_opening_a_half_restored_library_refuses_and_writes_nothing() {
    let dir = half_restored("open-guard");
    let before = snapshot(dir.path());
    let journal = std::fs::read(dir.path().join(rj::JOURNAL_FILE)).unwrap();

    assert!(library::is_library(dir.path()), "a folder with a restore journal is a library, so no new one is made in it");
    let e = Session::new().open_library(dir.path(), false).expect_err("refused");
    assert!(unfinished(&e), "{e}");
    assert!(unfinished(&library::load_catalog(dir.path()).err().expect("refused")));
    assert!(unfinished(&library::prepare_library(dir.path()).expect_err("refused")));
    assert!(unfinished(&library::migrate_library(dir.path()).expect_err("refused")));
    assert!(!library::needs_migration(dir.path()));
    assert!(Session::new().check_library(dir.path()).is_ok(), "checking is a read: the library is there, and it is the open that says why not");

    assert_eq!(snapshot(dir.path()), before, "nothing was made or changed");
    assert_eq!(std::fs::read(dir.path().join(rj::JOURNAL_FILE)).unwrap(), journal);
    // the lock is let go with the refusal: a restore's finish takes it
    drop(lcc_catalog::lock::LibraryLock::acquire(dir.path(), "test").unwrap());
}

#[test]
fn a_committed_restore_opens_and_a_journal_that_is_not_one_does_not() {
    let dir = half_restored("open-guard-committed");
    let mut j = rj::read(dir.path()).unwrap().unwrap();
    j.direction = Direction::Committed;
    rj::write(dir.path(), &j).unwrap();
    Session::new().open_library(dir.path(), false).unwrap();

    let bad = half_restored("open-guard-bad");
    std::fs::write(bad.path().join(rj::JOURNAL_FILE), b"{ not a journal").unwrap();
    assert!(library::is_library(bad.path()));
    let e = Session::new().open_library(bad.path(), false).expect_err("refused");
    assert!(matches!(&e, EngineError::Catalog(lcc_catalog::CatalogError::RestorePending(m)) if m.contains("can't be used")), "{e}");
}
