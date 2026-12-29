//! `catalog.backups`, `catalog.restore`, `catalog.restoreFinish`, `catalog.restoreRollback` and `catalog.restoreUndo`: what a
//! headless caller (MCP, the control channel, the command line) sees of a restore.

use lcc_catalog::restore_journal::{self as rj, Direction, FORMAT, Kind, RestoreJournal, Restored, Target};
use serde_json::{Value, json};

use crate::tests_library_state_files::{names, used_library, write_png};
use crate::{EngineError, Session};

fn error_text(e: EngineError) -> String {
    e.to_string()
}

/// A library with a backup made of it and one photo more.
fn library_with_a_backup(tag: &str) -> (lcc_testkit::TempDir, lcc_testkit::TempDir, Session, String, usize) {
    let (src, lib, mut s) = used_library(tag);
    let at_backup = s.catalog.len();
    let made = s.execute("catalog.backup", &json!({"dir": src.join("my-backups").to_string_lossy()})).unwrap();
    let extra = src.join("extra.png");
    write_png(&extra, 202);
    s.execute("library.import", &json!({"paths": [extra.to_string_lossy()]})).unwrap();
    (src, lib, s, made["backup"].as_str().unwrap().to_string(), at_backup)
}

#[test]
fn the_backups_of_a_catalog_are_listed_newest_first_with_what_their_manifests_say() {
    let (_src, lib, mut s, _made, _) = library_with_a_backup("rcmd-list");
    // (the backup went to another folder than the library's own: make two in its own)
    s.execute("catalog.backup", &json!({})).unwrap();
    s.execute("catalog.backup", &json!({})).unwrap();
    let r = s.execute("catalog.backups", &json!({})).unwrap();
    let list = r["backups"].as_array().unwrap();
    assert!(list.len() >= 2, "{r}");
    assert!(list.windows(2).all(|w| w[0]["name"].as_str() >= w[1]["name"].as_str()), "newest first: {list:?}");
    let newest = &list[0];
    assert_eq!((newest["kind"].as_str(), newest["verified"].as_bool(), newest["reason"].as_str()), (Some("backup"), Some(true), Some("manual")));
    assert!(newest["nextPhoto"].as_u64().is_some() && newest["created"].as_i64().is_some() && newest["bytes"].as_u64().unwrap() > 0);
    assert_eq!(r["library"].as_str().unwrap(), lib.path().to_string_lossy());
}

#[test]
fn a_restore_without_confirm_shows_the_plan_and_changes_nothing_and_with_it_restores_and_can_be_undone() {
    let (_src, lib, mut s, made, at_backup) = library_with_a_backup("rcmd-restore");
    let before = names(&lib);
    let people_before = std::fs::read(lib.join("people.json")).unwrap();
    let plan = s.execute("catalog.restore", &json!({"backup": made})).unwrap();
    assert_eq!((plan["confirm"].as_bool(), plan["relation"].as_str(), plan["verified"].as_bool()), (Some(false), Some("consistent"), Some(true)));
    let digest = plan["digest"].as_str().unwrap().to_string();
    let items = plan["items"].as_array().unwrap();
    assert!(items.iter().any(|i| i["path"] == "catalog.redb" && i["action"] == "replace"), "{plan}");
    assert!(plan["estimate"].as_str().unwrap().contains("caches"), "the plan says what it can't know yet");
    assert_eq!(names(&lib), before, "nothing was staged or moved");
    assert_eq!(s.catalog.len(), at_backup + 1);

    // a plan that is not the one that was shown changes nothing
    let e = error_text(s.execute("catalog.restore", &json!({"backup": made, "confirm": true, "expect": "0000000000000000"})).unwrap_err());
    assert!(e.contains("not the one that was shown") && e.contains(&digest), "{e}");
    assert_eq!(names(&lib), before);
    assert!(
        s.execute("catalog.restore", &json!({"backup": made, "confirm": true, "caches": "everything"})).unwrap_err().to_string().contains("caches")
    );

    let done = s.execute("catalog.restore", &json!({"backup": made, "confirm": true, "expect": digest})).unwrap();
    assert_eq!(done["restored"], true);
    assert!(done["paths"].as_u64().unwrap() > 3 && done["stamp"].as_str().is_some() && done["undo"] == "catalog.restoreUndo");
    assert_eq!(s.catalog.len(), at_backup, "the library is the backup's");
    assert!(names(&lib).iter().any(|n| n.starts_with("before-restore ")), "what it had is set aside");

    // undone: the library as it was, with the photo made since
    let undone = s.execute("catalog.restoreUndo", &json!({})).unwrap();
    assert_eq!(undone["stamp"], done["stamp"]);
    assert_eq!(s.catalog.len(), at_backup + 1);
    assert_eq!(std::fs::read(lib.join("people.json")).unwrap(), people_before);
    // (nothing left to undo)
    assert!(s.execute("catalog.restoreUndo", &json!({})).unwrap_err().to_string().contains("no restore"));
}

#[test]
fn an_undo_is_refused_once_the_library_moved_and_leaves_it_open_as_it_was() {
    let (src, lib, mut s, made, at_backup) = library_with_a_backup("rcmd-undo-refused");
    s.execute("catalog.restore", &json!({"backup": made, "confirm": true})).unwrap();
    let extra = src.join("another.png");
    write_png(&extra, 203);
    s.execute("library.import", &json!({"paths": [extra.to_string_lossy()]})).unwrap();
    let e = s.execute("catalog.restoreUndo", &json!({})).unwrap_err().to_string();
    assert!(e.contains("changed since"), "{e}");
    assert_eq!(s.catalog.len(), at_backup + 1, "open, with the photo made after the restore");
    assert!(s.restoring().is_none());
    s.execute("library.info", &json!({})).unwrap();
    drop(lib);
}

#[test]
fn a_restore_that_stopped_is_finished_or_rolled_back_by_command_in_a_library_that_is_not_open() {
    let (_src, lib, mut s, _made, _) = library_with_a_backup("rcmd-recover");
    s.close_library().unwrap();
    drop(s);
    let journal = |direction| RestoreJournal {
        format: FORMAT,
        stamp: "2026-12-15 120000".to_string(),
        backup: "a backup".to_string(),
        direction,
        targets: vec![Target { path: "people.json".into(), kind: Kind::Replace, original: true, folder: false, bytes: 1, files: 1 }],
        installing: false,
        restored: Some(Restored::default()),
    };
    // a record that says the restore had not begun to move: rolled back, the library is as it was and opens
    rj::write(lib.path(), &journal(Direction::Forward)).unwrap();
    let mut s = Session::new();
    assert!(s.open_library(lib.path(), false).is_err(), "it will not open until it is dealt with");
    let e = s.execute("catalog.restoreRollback", &json!({})).unwrap_err().to_string();
    assert!(e.contains("library"), "it says which library: {e}");
    let r = s.execute("catalog.restoreRollback", &json!({"library": lib.path().to_string_lossy()})).unwrap();
    assert_eq!((r["alreadyDone"].as_bool(), r["opened"].as_bool()), (Some(false), Some(true)), "{r}");
    assert_eq!(rj::state(lib.path()), rj::JournalState::Absent);
    assert!(!s.catalog.is_empty());

    // finishing a restore that is done says so, and does nothing
    drop(s);
    rj::write(lib.path(), &journal(Direction::Committed)).unwrap();
    let mut s = Session::new();
    let r = s.execute("catalog.restoreFinish", &json!({"library": lib.path().to_string_lossy(), "open": false})).unwrap();
    assert_eq!(r["alreadyDone"], true);
    // and a library that is open is not one a restore stopped in
    let mut open = Session::new();
    open.open_library(lib.path(), false).unwrap();
    let e = open.execute("catalog.restoreFinish", &json!({"library": lib.path().to_string_lossy()})).unwrap_err().to_string();
    assert!(e.contains("is open"), "{e}");
    let _: Value = Value::Null;
}

/// A change that adds no photo (a collection, a rating) moves the library past its restore too. The store's own counter
/// lags the log after a short session, so the guard must go by the session's.
#[test]
fn an_undo_is_refused_after_a_change_that_adds_no_photo() {
    let (_src, lib, mut s, made, _) = library_with_a_backup("rcmd-undo-edit");
    s.execute("catalog.restore", &json!({"backup": made, "confirm": true})).unwrap();
    s.execute("album.create", &json!({"name": "Since the restore"})).unwrap();
    let e = s.execute("catalog.restoreUndo", &json!({})).unwrap_err().to_string();
    assert!(e.contains("changed since"), "{e}");
    assert!(s.catalog.albums().any(|a| a.name == "Since the restore"), "the change is still there");
    // the same after the library was closed and opened again
    s.close_library().unwrap();
    s.open_library(lib.path(), false).unwrap();
    let e = s.execute("catalog.restoreUndo", &json!({})).unwrap_err().to_string();
    assert!(e.contains("changed since"), "{e}");
}

/// A library that did not come back after a restore is closed: no command runs on what was in memory, which nothing
/// would save.
#[test]
fn a_library_that_does_not_open_again_after_a_restore_takes_no_commands() {
    let (_src, lib, mut s, _made, _) = library_with_a_backup("rcmd-closed");
    let lock = s.close_for_restore().unwrap();
    let journal = RestoreJournal {
        format: FORMAT,
        stamp: "2026-12-15 120000".to_string(),
        backup: "a backup".to_string(),
        direction: Direction::Forward,
        targets: vec![Target { path: "people.json".into(), kind: Kind::Replace, original: true, folder: false, bytes: 1, files: 1 }],
        installing: false,
        restored: Some(Restored::default()),
    };
    rj::write(lib.path(), &journal).unwrap();
    assert!(s.reopen_after_restore(lock).is_err());
    assert_eq!(s.catalog.len(), 0, "nothing of the closed library is left to edit");
    assert!(s.execute("album.create", &json!({"name": "Lost"})).is_err());
    assert!(s.execute("library.info", &json!({})).is_err());
    assert!(s.restore_stopped().is_some_and(|d| crate::library::same_dir(d, lib.path())));
    // rolled back, it opens and takes commands again
    s.execute("catalog.restoreRollback", &json!({"library": lib.path().to_string_lossy()})).unwrap();
    assert!(s.restore_stopped().is_none());
    s.execute("album.create", &json!({"name": "Kept"})).unwrap();
}

/// The plan of a library that is not open is shown from its folder, and nothing there is written. The restore and its
/// undo work from the folder too, on a library that will not open; not beside an open one.
#[test]
fn a_library_that_is_not_open_is_planned_restored_and_undone_from_its_folder() {
    let (_src, lib, mut s, made, at_backup) = library_with_a_backup("rcmd-closed-plan");
    s.close_library().unwrap();
    drop(s);
    let library = lib.path().to_string_lossy().to_string();
    let before = names(&lib);
    let mut other = Session::new().with_fs();
    let plan = other.execute("catalog.restore", &json!({"library": library, "backup": made})).unwrap();
    assert_eq!(plan["confirm"], false);
    assert_eq!(names(&lib), before);
    assert!(other.library.is_none());

    // a catalog that will not open: its store is damaged
    let store = std::fs::read(lib.join("catalog.redb")).unwrap();
    std::fs::write(lib.join("catalog.redb"), b"not a store").unwrap();
    assert!(Session::new().with_fs().open_library(lib.path(), false).is_err(), "setup: it will not open");
    let done = other.execute("catalog.restore", &json!({"library": library, "backup": made, "confirm": true})).unwrap();
    assert_eq!(done["restored"], true);
    assert_eq!(other.catalog.len(), at_backup, "open, as the backup has it");
    other.close_library().unwrap();

    // and undone from the folder, by a session that holds no library: the damaged store comes back, so it does not open again
    drop(other);
    let mut other = Session::new().with_fs();
    let e = other.execute("catalog.restoreUndo", &json!({"library": library})).unwrap_err().to_string();
    assert!(e.contains("undone, but the library can't be opened"), "{e}");
    assert_eq!(std::fs::read(lib.join("catalog.redb")).unwrap(), b"not a store", "the undo ran");
    assert!(other.restore_stopped().is_some());
    std::fs::write(lib.join("catalog.redb"), store).unwrap();

    // beside an open library, another one's restore is refused
    let (_src2, lib2, mut open, made2, _) = library_with_a_backup("rcmd-closed-other");
    let e = open.execute("catalog.restore", &json!({"library": library, "backup": made, "confirm": true})).unwrap_err().to_string();
    assert!(e.contains("beside"), "{e}");
    let e = open.execute("catalog.restoreUndo", &json!({"library": library})).unwrap_err().to_string();
    assert!(e.contains("beside"), "{e}");
    let _ = (lib2, made2);
}

/// What a restore of a library that was not open does not do, it leaves undone: the folder is not opened (which could
/// create or upgrade a catalog), a folder that is no catalog is not touched, and the session holds nothing.
#[test]
fn a_restore_of_a_library_that_is_not_open_leaves_it_closed_when_it_does_not_happen() {
    let (src, lib, mut s, made, _) = library_with_a_backup("rcmd-closed-fail");
    s.close_library().unwrap();
    drop(s);
    let elsewhere = src.join("not-a-catalog");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let mut other = Session::new().with_fs();
    let e =
        other.execute("catalog.restore", &json!({"library": elsewhere.to_string_lossy(), "backup": made, "confirm": true})).unwrap_err().to_string();
    assert!(e.contains("not a catalog"), "{e}");
    assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0, "nothing was made in it");

    let library = lib.path().to_string_lossy().to_string();
    let not_a_backup = src.join("empty-backup");
    std::fs::create_dir_all(&not_a_backup).unwrap();
    let before = names(&lib);
    assert!(other.restore_closed(lib.path(), &not_a_backup, &lcc_catalog::upgrade_backup::CopyControl::NONE, Default::default()).is_err());
    assert!(other.library.is_none() && other.restoring().is_none(), "nothing is held");
    assert_eq!(names(&lib), before);
    // and a refused undo (there is no restore to undo) leaves the session free too
    assert!(other.execute("catalog.restoreUndo", &json!({"library": library})).is_err());
    assert!(other.restoring().is_none());
    other.open_library(lib.path(), false).unwrap();
}

/// An undo whose set-aside files are gone is refused with nothing moved, and the folder that was deleted does not stop
/// the next restore.
#[test]
fn an_undo_without_what_was_set_aside_is_refused_and_a_later_restore_still_runs() {
    let (_src, lib, mut s, made, at_backup) = library_with_a_backup("rcmd-undo-deleted");
    let done = s.execute("catalog.restore", &json!({"backup": made, "confirm": true})).unwrap();
    assert_eq!((done["undoable"].as_bool(), done["undo"].as_str()), (Some(true), Some("catalog.restoreUndo")));
    let aside = lib.join(format!("before-restore {}", done["stamp"].as_str().unwrap()));
    std::fs::remove_dir_all(&aside).unwrap();
    let e = s.execute("catalog.restoreUndo", &json!({})).unwrap_err().to_string();
    assert!(e.contains("is missing"), "{e}");
    assert_eq!(s.catalog.len(), at_backup, "open, as restored");
    assert!(!names(&lib).iter().any(|n| n.starts_with("restore-abandoned-")), "nothing moved");
    let again = s.execute("catalog.restore", &json!({"backup": made, "confirm": true})).unwrap();
    assert_eq!(again["restored"], true);
}

/// What opening the restored library writes of its own (here, a keyword list an older version left in one keyword, split
/// at the open) is not a change the user made: the restore can still be undone.
#[test]
fn what_the_reopen_writes_does_not_count_against_the_undo() {
    let (src, _lib, mut s) = used_library("rcmd-undo-open-writes");
    let id = s.catalog.photos().next().unwrap().id;
    let mut meta = s.catalog.photo(id).unwrap().meta.clone();
    meta.keywords = vec!["one\ntwo".to_string()];
    s.catalog.apply(lcc_catalog::Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    let made = s.execute("catalog.backup", &json!({"dir": src.join("b").to_string_lossy()})).unwrap()["backup"].as_str().unwrap().to_string();
    s.execute("catalog.restore", &json!({"backup": made, "confirm": true})).unwrap();
    s.execute("catalog.restoreUndo", &json!({})).unwrap();
}

/// Going on without the library a restore left closed frees the session.
#[test]
fn giving_up_on_a_library_a_restore_left_closed_frees_the_session() {
    let (_src, lib, mut s, _made, _) = library_with_a_backup("rcmd-abandon");
    let lock = s.close_for_restore().unwrap();
    std::fs::write(lib.join("restore.journal"), b"not a journal").unwrap();
    assert!(s.reopen_after_restore(lock).is_err());
    assert!(s.restore_stopped().is_some());
    s.abandon_stopped_restore();
    assert!(s.restoring().is_none());
    s.execute("album.create", &json!({"name": "In memory"})).unwrap();
}
