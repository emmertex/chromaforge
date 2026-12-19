//! The backup as a task beside the session: it starts, reports, can be stopped, holds the library still, and leaves the
//! library as it was when it is cancelled or the library closes.

use std::path::{Path, PathBuf};

use lcc_catalog::manifest;
use serde_json::json;

use crate::backup_task::{BackupEvent, Phase, Reason};
use crate::tests_library_state_files::used_library;

/// A library with 48 MB in the fills, so a backup takes long enough for a test to act while it runs.
fn heavy_library(tag: &str) -> (lcc_testkit::TempDir, lcc_testkit::TempDir, crate::Session) {
    let (src, lib, s) = used_library(tag);
    std::fs::create_dir_all(lib.join("genfill/4")).unwrap();
    for n in 0..6 {
        std::fs::write(lib.join(format!("genfill/4/{n}.lcpatch")), vec![n as u8 + 1; 8 << 20]).unwrap();
    }
    (src, lib, s)
}

fn finish(s: &mut crate::Session) -> BackupEvent {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(120);
    loop {
        if let Some(e) = s.poll_backup() {
            return e;
        }
        assert!(std::time::Instant::now() < until, "the backup did not end");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

fn hidden_in(root: &Path) -> Vec<String> {
    std::fs::read_dir(root)
        .map(|rd| rd.map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with('.')).collect())
        .unwrap_or_default()
}

#[test]
fn a_backup_task_makes_the_same_backup_and_marks_the_library_as_backed_up() {
    let (src, lib, mut s) = heavy_library("bk23-task");
    let root = src.join("my-backups");
    s.execute("catalog.settings", &json!({"backup": "everyExit"})).unwrap();
    assert!(s.catalog_backup_wanted(), "due: a library no backup has been made of");
    s.start_backup(Some(&root), Reason::Manual).unwrap();
    assert!(s.backup_running());
    let seen = s.backup_status().expect("a status while it runs");
    assert!(!seen.cancelling && seen.reason == Reason::Manual);
    // (a second one is refused while one runs)
    assert!(s.start_backup(Some(&root), Reason::Manual).unwrap_err().to_string().contains("already"));
    let made = match finish(&mut s) {
        BackupEvent::Done(folder, _) => folder,
        other => panic!("{other:?}"),
    };
    assert!(!s.backup_running() && s.backup_status().is_none() && s.poll_backup().is_none());
    let m = manifest::read(&made).unwrap().expect("a manifest");
    assert_eq!(m.reason, Reason::Manual);
    assert!(manifest::verify(&made, &m).is_empty());
    assert!(m.files.iter().any(|f| f.name == "genfill" && f.folder && f.files == Some(6)));
    assert_eq!(std::fs::read(made.join("people.json")).unwrap(), std::fs::read(lib.join("people.json")).unwrap());
    assert_eq!(hidden_in(&root), Vec::<String>::new(), "no hidden folder is left");
    assert!(!s.catalog_backup_wanted(), "and the library is not due another: the mark was taken at the start");
    s.close_library().unwrap();
}

/// What a running backup is of: the library as it was. The commands that change it, and the catalog's own, wait.
#[test]
fn while_a_backup_runs_what_changes_the_library_is_refused_and_a_query_is_not() {
    let (src, _lib, mut s) = heavy_library("bk23-hold");
    s.start_backup(Some(&src.join("b")), Reason::Manual).unwrap();
    let refused = |s: &mut crate::Session, id: &str, p: serde_json::Value| s.execute(id, &p).unwrap_err().to_string();
    assert!(refused(&mut s, "catalog.optimize", json!({})).contains("backup of the catalog is being made"));
    assert!(refused(&mut s, "catalog.backup", json!({})).contains("backup of the catalog is being made"), "the synchronous one too");
    assert!(refused(&mut s, "preset.create", json!({"name": "Cool", "groups": ["light"]})).contains("backup of the catalog is being made"));
    assert!(s.execute_fn("import.batch", |_| Ok(json!(null))).unwrap_err().to_string().contains("being made"));
    assert!(s.execute("catalog.info", &json!({})).is_ok(), "reading how the library is set up is not held");
    assert!(matches!(finish(&mut s), BackupEvent::Done(..)));
    assert!(s.execute("preset.create", &json!({"name": "Cool", "groups": ["light"]})).is_ok(), "released when it is over");
    s.close_library().unwrap();
}

#[test]
fn a_cancelled_backup_task_leaves_nothing_and_releases_the_library() {
    let (src, lib, mut s) = heavy_library("bk23-task-cancel");
    let root = src.join("my-backups");
    s.execute("catalog.settings", &json!({"backup": "everyExit"})).unwrap();
    // (the thread is held at its start: the flag is certainly set before it has copied a byte)
    s.hold_backup_start(true);
    s.start_backup(Some(&root), Reason::Exit).unwrap();
    s.cancel_backup();
    assert!(s.backup_status().is_some_and(|st| st.cancelling));
    assert_eq!(finish(&mut s), BackupEvent::Cancelled);
    assert!(!s.backup_running());
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0, "nothing published, nothing hidden: {:?}", hidden_in(&root));
    assert!(s.catalog_backup_wanted(), "the library still says it is due a backup");
    // released, and the next backup is made
    let r = s.execute("catalog.backup", &json!({"dir": root.to_string_lossy()})).unwrap();
    assert!(PathBuf::from(r["backup"].as_str().unwrap()).join(manifest::MANIFEST_FILE).is_file());
    assert!(lib.join("genfill/4/0.lcpatch").is_file());
    s.close_library().unwrap();
}

/// A library that closes while its backup is being built stops the backup and waits for it: no thread writes into a
/// folder after the library is closed, and nothing is left hidden.
#[test]
fn closing_the_library_stops_the_backup_in_the_making() {
    let (src, _lib, mut s) = heavy_library("bk23-task-close");
    let root = src.join("my-backups");
    s.hold_backup_start(true);
    s.start_backup(Some(&root), Reason::Manual).unwrap();
    s.close_library().unwrap();
    assert!(!s.backup_running());
    assert_eq!(std::fs::read_dir(&root).map(|r| r.count()).unwrap_or(0), 0, "{:?}", hidden_in(&root));
}

#[test]
fn a_backup_that_cannot_start_says_why_and_holds_nothing() {
    let (src, _lib, mut s) = used_library("bk23-task-fail");
    // the backup folder is a file
    let root = src.join("not-a-folder");
    std::fs::write(&root, b"x").unwrap();
    let e = s.start_backup(Some(&root), Reason::Manual).unwrap_err().to_string();
    assert!(!e.is_empty());
    assert!(!s.backup_running(), "no task is left");
    assert!(s.execute("preset.create", &json!({"name": "Cool", "groups": ["light"]})).is_ok(), "and the library is not held");
    assert_eq!(s.activity.list().iter().filter(|r| r.kind == "backup").count(), 0, "no row is left in the activity stack");
    s.close_library().unwrap();
}

#[test]
fn the_progress_a_task_reports_is_in_bytes_and_ends_at_its_total() {
    let (src, _lib, mut s) = heavy_library("bk23-task-progress");
    s.start_backup(Some(&src.join("b")), Reason::Manual).unwrap();
    let mut seen = Vec::new();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(120);
    let event = loop {
        if let Some(st) = s.backup_status() {
            seen.push((st.phase, st.done, st.total));
        }
        if let Some(e) = s.poll_backup() {
            break e;
        }
        assert!(std::time::Instant::now() < until);
        std::thread::sleep(std::time::Duration::from_millis(2));
    };
    assert!(matches!(event, BackupEvent::Done(..)));
    assert!(seen.iter().any(|s| s.2 >= 48 << 20), "the folder store is in the total: {seen:?}");
    assert!(seen.iter().any(|s| s.0 == Phase::Checking), "the check pass is reported too: {seen:?}");
    assert!(seen.iter().all(|s| s.1 <= s.2 || s.2 == 0), "never past the total");
    s.close_library().unwrap();
}

/// The backup made when the app quits is preceded by the integrity test, as `catalog.backupIfDue` is: a catalog that
/// fails it is not backed up, so no earlier backup is pruned to make room for it. A backup the user asks for is made.
#[test]
fn the_quit_backup_of_a_catalog_that_fails_its_integrity_test_is_not_made() {
    let (src, _lib, mut s) = used_library("bk23-integrity");
    let root = src.join("my-backups");
    s.execute("catalog.settings", &json!({"backup": "everyExit", "testIntegrity": true})).unwrap();
    let album = s.execute("album.create", &json!({"name": "Dangling"})).unwrap()["id"].as_u64().unwrap();
    s.catalog.apply(lcc_catalog::Op::SetAlbumPhotos { id: lcc_catalog::AlbumId(album), photos: vec![lcc_catalog::PhotoId(999_999)] }).unwrap();
    let e = s.start_backup(Some(&root), Reason::Exit).unwrap_err().to_string();
    assert!(e.contains("integrity test failed"), "{e}");
    assert!(!s.backup_running());
    assert_eq!(std::fs::read_dir(&root).map(|r| r.count()).unwrap_or(0), 0, "nothing made: {:?}", hidden_in(&root));
    // the test is the exit backup's: with it off, or asked for by hand, the backup is made
    s.start_backup(Some(&root), Reason::Manual).unwrap();
    assert!(matches!(finish(&mut s), BackupEvent::Done(..)));
    s.execute("catalog.settings", &json!({"testIntegrity": false})).unwrap();
    s.start_backup(Some(&root), Reason::Exit).unwrap();
    assert!(matches!(finish(&mut s), BackupEvent::Done(..)));
    s.close_library().unwrap();
}

/// What writes the library without being journaled is held too, and every id named for that is a command.
#[test]
fn commands_that_write_beside_the_journal_wait_for_the_backup() {
    for id in crate::Session::WRITES_BESIDE_THE_JOURNAL {
        assert!(crate::cmd::command_specs().iter().any(|c| c.id == *id), "not a command: {id}");
    }
    let (src, _lib, mut s) = heavy_library("bk23-hold-writers");
    s.hold_backup_start(true);
    s.start_backup(Some(&src.join("b")), Reason::Manual).unwrap();
    let e = s.execute("faces.pump", &json!({})).unwrap_err().to_string();
    assert!(e.contains("backup of the catalog is being made"), "{e}");
    s.cancel_backup();
    assert_eq!(finish(&mut s), BackupEvent::Cancelled);
    s.close_library().unwrap();
}

/// What changes the catalog while it is copied, however it was made, is written when the backup has ended.
#[test]
fn changes_made_while_the_catalog_is_copied_are_written_afterwards() {
    let (src, lib, mut s) = heavy_library("bk23-held-writes");
    s.persist().unwrap();
    let log = || std::fs::read(lib.join("catalog.log")).unwrap_or_default();
    s.hold_backup_start(true);
    s.start_backup(Some(&src.join("b")), Reason::Manual).unwrap();
    let before = log();
    // (a change that reaches the save without going through a command)
    let id = s.catalog.photos().next().unwrap().id;
    let mut meta = s.catalog.photo(id).unwrap().meta.clone();
    meta.keywords = vec!["one\ntwo".to_string()];
    s.catalog.apply(lcc_catalog::Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    assert_eq!(s.split_multiline_keywords(), 1);
    s.persist().unwrap();
    assert_eq!(log(), before, "held");
    s.hold_backup_start(false);
    assert!(matches!(finish(&mut s), BackupEvent::Done(..)));
    s.persist().unwrap();
    s.flush_catalog().unwrap();
    assert_ne!(log(), before, "written once it is over");
    s.close_library().unwrap();
}

/// A task can be stopped while a backup is built.
#[test]
fn stopping_a_task_is_not_held_by_a_backup() {
    let (src, _lib, mut s) = heavy_library("bk23-stop");
    s.hold_backup_start(true);
    s.start_backup(Some(&src.join("b")), Reason::Manual).unwrap();
    s.execute("activity.cancel", &json!({"all": true})).unwrap();
    assert_eq!(finish(&mut s), BackupEvent::Cancelled, "Stop all stops the backup too");
    s.close_library().unwrap();
}
