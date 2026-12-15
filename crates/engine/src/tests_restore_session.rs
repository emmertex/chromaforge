//! The session's part of a restore: the library is closed and its lock handed out, the stores forget what they hold, the
//! catalog crate's restore moves the files, and the library opens again as the backup's, with the lock in hand.

use std::path::{Path, PathBuf};

use lcc_catalog::lock::{LibraryLock, LockError};
use lcc_catalog::restore::plan_and_stage;
use lcc_catalog::restore_apply::apply;
use lcc_catalog::restore_journal as rj;
use lcc_catalog::upgrade_backup::CopyControl;
use serde_json::json;

use crate::tests_library_state_files::{used_library, write_png};
use crate::{EngineError, Session};

fn held_elsewhere(dir: &Path) -> bool {
    matches!(LibraryLock::acquire(dir, "other"), Err(LockError::InUse(_)))
}

fn a_backup_and_one_more_photo(tag: &str) -> (lcc_testkit::TempDir, lcc_testkit::TempDir, Session, PathBuf, usize) {
    let (src, lib, mut s) = used_library(tag);
    let at_backup = s.catalog.len();
    let made = s.backup_catalog(Some(&src.join("my-backups"))).unwrap();
    // the library moves on
    let extra = src.join("extra.png");
    write_png(&extra, 200);
    s.execute("library.import", &json!({"paths": [extra.to_string_lossy()]})).unwrap();
    assert_eq!(s.catalog.len(), at_backup + 1);
    (src, lib, s, made, at_backup)
}

/// The whole thing: close, plan, apply, reopen. The library that opens is the backup's, it holds its lock, and the
/// scan result the session had in memory did not find its way into the restored folder.
#[test]
fn a_library_is_closed_for_a_restore_and_opened_again_as_the_backup() {
    let (_src, lib, mut s, made, at_backup) = a_backup_and_one_more_photo("rsess-flow");
    // a scan result the faces learned and nothing has saved: the store has a file of its own in the library
    s.faces.scanned.reset(Some(lib.join(lcc_catalog::library_files::FACE_SCANNED)));
    s.faces.scanned.insert(4242);
    assert!(!lib.join("face-scanned.bin").exists());

    let lock = s.close_for_restore().unwrap();
    assert!(lock.as_ref().is_some_and(LibraryLock::held), "the library's lock is handed out");
    assert_eq!(s.restoring(), Some(lib.path()));
    assert!(s.library.is_none(), "no library is open: its files are closed to this process");
    assert!(held_elsewhere(&lib), "and nobody else can take the folder meanwhile");
    assert!(s.faces.scanned.path().is_none() && s.faces.scanned.len() == 0, "the faces let go of what they held");
    // what was learned is saved before it goes: the library as it was is whole, if the restore is cancelled
    assert!(lib.join("face-scanned.bin").is_file());

    let plan = plan_and_stage(&lib, &made, lock, &CopyControl::NONE).unwrap();
    assert!(plan.targets().iter().any(|t| t.path == "face-scanned.bin"), "the scan result is set aside: the backup holds none");
    let applied = apply(plan).unwrap();
    s.reopen_after_restore(applied.lock).unwrap();

    assert!(s.restoring().is_none());
    assert_eq!(s.catalog.len(), at_backup, "the library that opened is the backup's");
    assert!(held_elsewhere(&lib), "the session holds the lock again, which it was never without");
    assert_eq!(std::fs::read(lib.join("people.json")).unwrap(), std::fs::read(made.join("people.json")).unwrap());
    assert!(!lib.join("face-scanned.bin").exists(), "the old library's scan result did not come back over the restored folder");
    let aside: Vec<_> = std::fs::read_dir(&lib)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("before-restore "))
        .collect();
    assert_eq!(aside.len(), 1);
    assert!(lib.join(&aside[0]).join("face-scanned.bin").is_file(), "it is in the set-aside folder, with the rest of what the restore replaced");
    // the library works again
    s.execute("library.info", &json!({})).unwrap();
    assert_eq!(rj::state(&lib), rj::JournalState::Present(rj::Direction::Committed));
}

#[test]
fn a_restore_that_is_cancelled_after_the_close_opens_the_library_as_it_was_with_its_lock() {
    let (_src, lib, mut s, made, at_backup) = a_backup_and_one_more_photo("rsess-cancel");
    let lock = s.close_for_restore().unwrap();
    // a plan made and dropped: the staging goes with it, the library's files are as they were
    let plan = plan_and_stage(&lib, &made, lock, &CopyControl::NONE).unwrap();
    let mut plan = plan;
    let lock = plan.take_lock();
    drop(plan);
    assert!(!std::fs::read_dir(&lib).unwrap().any(|e| e.unwrap().file_name().to_string_lossy().starts_with(".restore-")));
    s.reopen_after_restore(lock).unwrap();
    assert_eq!(s.catalog.len(), at_backup + 1, "the library as it was, with the photo made since the backup");
    assert!(held_elsewhere(&lib));
}

#[test]
fn no_command_but_the_restores_own_runs_while_the_library_is_closed_for_one() {
    let (_src, lib, mut s, _made, _) = a_backup_and_one_more_photo("rsess-refuse");
    let lock = s.close_for_restore().unwrap();
    for id in ["library.info", "library.import", "catalog.backup", "photo.rate"] {
        let e = s.execute(id, &json!({})).expect_err("refused");
        assert!(e.to_string().contains("being restored"), "{id}: {e}");
    }
    let e = s.execute_fn("library.import", |_| Ok(json!({}))).expect_err("refused");
    assert!(matches!(e, EngineError::Other(m) if m.contains("being restored")));
    // the folder is the restore's, so checking it is not refused for its lock
    assert!(s.check_library(&lib).is_ok());
    s.reopen_after_restore(lock).unwrap();
    s.execute("library.info", &json!({})).unwrap();
}

#[test]
fn a_library_that_is_not_there_or_not_in_a_folder_or_being_backed_up_is_not_closed_for_a_restore() {
    assert!(Session::new().close_for_restore().is_err(), "no library is open");
    assert!(Session::with_demo().close_for_restore().is_err(), "a library in memory");

    let (src, _lib, mut s, _made, _) = a_backup_and_one_more_photo("rsess-busy");
    s.hold_backup_start(true);
    s.start_backup(Some(&src.join("more-backups")), lcc_catalog::manifest::Reason::Manual).unwrap();
    let e = s.close_for_restore().expect_err("refused while a backup is built");
    assert!(e.to_string().contains("backup"), "{e}");
    assert!(s.restoring().is_none() && s.library.is_some(), "nothing was closed");
    s.cancel_backup();
    s.hold_backup_start(false);
}

#[test]
fn the_library_opens_again_only_after_a_close_and_never_with_a_restore_unfinished() {
    let (_src, lib, mut s, made, _) = a_backup_and_one_more_photo("rsess-reopen");
    assert!(s.reopen_after_restore(None).is_err(), "the library was not closed for a restore");
    let lock = s.close_for_restore().unwrap();
    // a restore stopped half way: its record says forward, and the library is not opened over it
    let plan = plan_and_stage(&lib, &made, lock, &CopyControl::NONE).unwrap();
    let mut j = rj::RestoreJournal {
        format: rj::FORMAT,
        stamp: plan.stamp().to_string(),
        backup: made.display().to_string(),
        direction: rj::Direction::Forward,
        targets: plan.targets().to_vec(),
        restored: Some(plan.restored()),
    };
    let mut plan = plan;
    let lock = plan.take_lock();
    std::mem::forget(plan);
    rj::write(&lib, &j).unwrap();
    let e = s.reopen_after_restore(lock).expect_err("refused");
    assert!(matches!(e, EngineError::Catalog(lcc_catalog::CatalogError::RestorePending(_))), "{e}");
    assert!(s.library.is_none());
    j.direction = rj::Direction::RolledBack;
    rj::write(&lib, &j).unwrap();
}

/// The whole choreography through one call: the library is the backup's afterwards, and a plan that is refused leaves it as it
/// was, open, with its lock.
#[test]
fn restore_library_restores_in_place_and_a_refused_plan_leaves_the_library_open_with_its_lock() {
    let (src, lib, mut s, made, at_backup) = a_backup_and_one_more_photo("rsess-whole");
    let nothing = src.join("not-a-backup");
    std::fs::create_dir_all(&nothing).unwrap();
    let ctl = lcc_catalog::upgrade_backup::CopyControl::NONE;
    let e = s.restore_library(&nothing, &ctl).expect_err("refused");
    assert!(e.to_string().contains("holds no catalog"), "{e}");
    assert!(s.restoring().is_none() && s.library.is_some(), "the library is open again");
    assert_eq!(s.catalog.len(), at_backup + 1, "as it was");
    assert!(held_elsewhere(&lib), "and the lock was never let go");
    s.execute("library.info", &json!({})).unwrap();

    let done = s.restore_library(&made, &ctl).unwrap();
    assert!(done.targets > 3);
    assert_eq!(s.catalog.len(), at_backup);
    assert!(held_elsewhere(&lib));
    s.execute("library.info", &json!({})).unwrap();

    let stop = std::sync::atomic::AtomicBool::new(true);
    let e = s.restore_library(&made, &lcc_catalog::upgrade_backup::CopyControl { cancel: Some(&stop), progress: None }).expect_err("cancelled");
    assert!(matches!(e, EngineError::Cancelled(_)), "{e}");
    assert_eq!(s.catalog.len(), at_backup, "a cancelled restore opens the library as it was");
}

/// The session is `restoring` only until some library is open: a restore that stopped half way leaves it closed, and opening
/// another library must not leave every command refused.
#[test]
fn opening_another_library_ends_the_restoring_state() {
    let (src, _lib, mut s, _made, _) = a_backup_and_one_more_photo("rsess-other");
    let lock = s.close_for_restore().unwrap();
    assert!(s.restoring().is_some());
    drop(lock);
    s.open_library(src.join("another"), false).unwrap();
    assert!(s.restoring().is_none());
    s.execute("library.info", &json!({})).unwrap();
}
