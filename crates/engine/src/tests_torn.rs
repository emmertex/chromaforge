//! A catalog an internal error left half changed is never saved, never written beside the originals, and the library is
//! opened again from what is on disk; and what that costs the user is said, once, and not repeated for ever.

use std::path::Path;

use lcc_catalog::fault::{self, Fault};
use lcc_catalog::{Op, PhotoId};
use serde_json::{Value, json};

use crate::torn::{LeftClosedWhy, TornEnd, TornState};
use crate::{EngineError, ErrorKind, Session};

/// An op batch whose second op fails, so the first has to be taken back.
fn failing_batch(id: PhotoId, rating: u8) -> Op {
    Op::Batch { ops: vec![Op::SetRating { id, rating }, Op::SetRating { id: PhotoId(987_654), rating: 1 }] }
}

/// A command that tears the catalog: its batch fails and the rollback of the first op fails too (a fault point), and it
/// says nothing of it.
pub(crate) fn tearing(s: &mut Session) -> crate::Result<Value> {
    let id = s.selection.active.expect("an active photo");
    fault::arm(Fault::RollbackFails);
    let r = s.catalog.apply(failing_batch(id, 5));
    assert!(r.is_err());
    fault::disarm();
    Ok(json!({"swallowed": true}))
}

fn files_of(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut v: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.path().is_file())
        .filter(|e| ["catalog.log", "catalog.db", "catalog.snap"].contains(&e.file_name().to_string_lossy().as_ref()))
        .map(|e| (e.file_name().to_string_lossy().into_owned(), std::fs::read(e.path()).unwrap()))
        .collect();
    v.sort();
    v
}

fn rating_of(s: &Session, id: PhotoId) -> u8 {
    s.catalog.photo(id).unwrap().rating
}

fn torn_state(e: &EngineError) -> TornState {
    match e {
        EngineError::LibraryTorn { state, .. } => *state,
        other => panic!("not a torn error: {other:?}"),
    }
}

#[test]
fn a_torn_batch_is_not_saved_and_the_library_is_opened_again() {
    let (_src, lib, mut s) = crate::tests_library_state_files::used_library("torn-batch");
    let id = s.selection.active.unwrap();
    s.execute("photo.rate", &json!({"rating": 2})).unwrap();
    let generation = s.library_generation();
    let on_disk = files_of(&lib);

    let e = s.execute_fn("test.tear", tearing).unwrap_err();
    assert_eq!(e.kind(), ErrorKind::LibraryTorn, "{e}");
    assert_eq!(torn_state(&e), TornState::Reopened);
    assert_eq!(e.wire_data(), Some(json!({"state": "reopened"})));

    assert!(!s.is_torn(), "the reopened catalog is whole");
    assert_ne!(s.library_generation(), generation, "a reopen is a new library generation, as every open");
    assert_eq!(rating_of(&s, id), 2, "what the torn batch changed is gone, what was saved is there");
    assert_eq!(files_of(&lib), on_disk, "nothing of the torn catalog reached the store or the log");
    assert_eq!(s.take_torn_end(), Some(TornEnd::Reopened));
    assert_eq!(s.take_torn_end(), None, "the window takes it once");
    // the library works again
    s.execute("photo.rate", &json!({"rating": 3})).unwrap();
    s.close_library().unwrap();
}

#[test]
fn a_panic_in_an_apply_is_a_tear_too() {
    let (_src, lib, mut s) = crate::tests_library_state_files::used_library("torn-panic");
    let id = s.selection.active.unwrap();
    s.execute("photo.rate", &json!({"rating": 2})).unwrap();
    let on_disk = files_of(&lib);

    fault::arm(Fault::PanicInApply);
    let e = s.execute("photo.rate", &json!({"rating": 5})).unwrap_err();
    fault::disarm();
    assert_eq!(torn_state(&e), TornState::Reopened, "{e}");
    assert_eq!(rating_of(&s, id), 2);
    assert_eq!(files_of(&lib), on_disk);
    s.close_library().unwrap();
}

#[test]
fn a_catalog_that_only_failed_a_batch_whole_is_not_suspect() {
    let (_src, _lib, mut s) = crate::tests_library_state_files::used_library("torn-clean-failure");
    let id = s.selection.active.unwrap();
    let before = rating_of(&s, id);
    assert!(s.catalog.apply(failing_batch(id, 5)).is_err());
    assert!(!s.is_torn(), "a failed batch the rollback took back whole changes nothing");
    assert_eq!(rating_of(&s, id), before);
    s.execute("photo.rate", &json!({"rating": 4})).unwrap();
    s.close_library().unwrap();
}

/// A nested command that ignores the error of a command that tore the catalog, with automatic sidecar writing on: the
/// outermost command still ends in the reopen, and no sidecar is written.
#[test]
fn a_nested_command_that_ignores_the_tear_writes_no_sidecar() {
    let (src, _lib, mut s) = crate::tests_library_state_files::used_library("torn-nested");
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    let has_sidecar = || std::fs::read_dir(&*src).unwrap().filter_map(Result::ok).any(|e| e.file_name().to_string_lossy().ends_with(".xmp"));
    let id = s.selection.active.unwrap();

    let e = s
        .execute_fn("test.outer", |s| {
            // an ordinary change the command made (auto-write would write its sidecar) ...
            s.execute("photo.rate", &json!({"rating": 5}))?;
            // ... then a nested command that tears, whose error the outer one ignores ...
            let _ = s.execute_fn("test.inner", tearing);
            // ... and a further command, refused, whose error is ignored as well
            let again = s.execute("photo.rate", &json!({"rating": 1}));
            assert!(matches!(again, Err(EngineError::LibraryTorn { .. })), "{again:?}");
            Ok(json!({}))
        })
        .unwrap_err();
    assert_eq!(torn_state(&e), TornState::Reopened);
    assert!(!has_sidecar(), "a sidecar was written from a torn catalog");
    assert_ne!(rating_of(&s, id), 5, "the rating of the torn command is gone");
    // the same command on a whole catalog does write one: the check above can fail
    s.execute("photo.rate", &json!({"rating": 4})).unwrap();
    let written: Vec<_> = std::fs::read_dir(&*src).unwrap().filter_map(Result::ok).map(|e| e.file_name()).collect();
    assert!(written.iter().any(|n| n.to_string_lossy().ends_with(".xmp")), "auto-write wrote nothing for a whole catalog: {written:?}");
    s.close_library().unwrap();
}

/// The same with a panic, and a change the outer command commits itself afterwards: one that goes through does not make the
/// catalog whole.
#[test]
fn a_commit_after_a_nested_panic_does_not_save_the_torn_catalog() {
    let (_src, lib, mut s) = crate::tests_library_state_files::used_library("torn-nested-panic");
    s.execute("photo.rate", &json!({"rating": 2})).unwrap();
    let (id, on_disk) = (s.selection.active.unwrap(), files_of(&lib));
    let e = s
        .execute_fn("test.outer", |s| {
            fault::arm(Fault::PanicInApply);
            let inner = s.execute_fn("test.inner", |s| s.commit("Rate", Op::SetRating { id, rating: 4 }).map(|()| json!({})));
            fault::disarm();
            assert!(inner.is_err(), "the panic is the nested command's error");
            s.commit("Rate", Op::SetRating { id, rating: 5 })?;
            Ok(json!({}))
        })
        .unwrap_err();
    assert_eq!(torn_state(&e), TornState::Reopened);
    assert_eq!(rating_of(&s, id), 2, "what was saved before");
    assert_eq!(files_of(&lib), on_disk);
    s.close_library().unwrap();
}

/// The reopen waits for a running backup: meanwhile nothing is saved, no command runs, and closing writes nothing.
#[test]
fn a_tear_during_a_backup_waits_for_it_and_closing_writes_nothing() {
    use lcc_catalog::manifest::Reason;
    let (src, lib, mut s) = crate::tests_library_state_files::used_library("torn-backup");
    s.execute("photo.rate", &json!({"rating": 2})).unwrap();
    s.hold_backup_start(true);
    s.start_backup(Some(&src.join("b")), Reason::Manual).unwrap();
    let on_disk = files_of(&lib);
    let generation = s.library_generation();

    // (the tear happens in a command that is not refused by the backup: a direct apply in a command of its own)
    let e = s.run_command("test.tear", None, tearing).unwrap_err();
    assert_eq!(torn_state(&e), TornState::ReopenPending, "{e}");
    assert!(s.is_torn() && s.library_generation() == generation, "not reopened while the backup runs");
    assert_eq!(s.take_torn_end(), None);
    // no command runs; a refusal says so in a typed way
    let refused = s.execute("photo.rate", &json!({"rating": 1})).unwrap_err();
    assert_eq!(torn_state(&refused), TornState::ReopenPending);
    // the frame loop does not reopen it while the backup runs
    s.persist_if_dirty();
    assert!(s.is_torn() && s.take_torn_end().is_none());
    assert_eq!(files_of(&lib), on_disk, "nothing was saved meanwhile");

    // just after the backup has ended, the frame loop reopens it
    s.cancel_backup();
    s.hold_backup_start(false);
    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while s.backup_running() {
        let _ = s.poll_backup();
        assert!(std::time::Instant::now() < until);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    s.persist_if_dirty();
    assert!(!s.is_torn());
    assert_eq!(s.take_torn_end(), Some(TornEnd::Reopened));
    s.close_library().unwrap();
}

#[test]
fn quitting_during_the_wait_for_a_backup_writes_nothing() {
    use lcc_catalog::manifest::Reason;
    let (src, lib, mut s) = crate::tests_library_state_files::used_library("torn-quit");
    s.execute("photo.rate", &json!({"rating": 2})).unwrap();
    s.hold_backup_start(true);
    s.start_backup(Some(&src.join("b")), Reason::Manual).unwrap();
    let on_disk = files_of(&lib);
    let _ = s.run_command("test.tear", None, tearing);
    assert!(s.is_torn());
    s.close_library().unwrap();
    assert!(!s.backup_running(), "closing stops the backup");
    assert_eq!(files_of(&lib), on_disk, "no checkpoint of the torn catalog");
    s.hold_backup_start(false);
    drop(s);
    // and what was saved before the tear is what opens
    let mut again = Session::new().with_fs();
    again.open_library(&lib, false).unwrap();
    assert!(!again.is_torn());
}

#[test]
fn without_a_folder_the_command_fails_typed_and_the_session_stays() {
    let mut s = Session::new();
    s.open_library_in(
        crate::library::LibraryStores {
            dir: "mem".into(),
            catalog: Box::new(lcc_catalog::MemStore::new()),
            files: Box::new(lcc_catalog::MemStore::new()),
            on_disk: false,
        },
        true,
    )
    .unwrap();
    let e = s.execute_fn("test.tear", tearing).unwrap_err();
    assert_eq!(torn_state(&e), TornState::NotReopenable, "{e}");
    assert!(s.is_torn());
    let refused = s.execute("photo.rate", &json!({"rating": 1})).unwrap_err();
    assert_eq!(torn_state(&refused), TornState::NotReopenable);
    // what asks only to look still runs
    let looked = s.execute("catalog.info", &json!({}));
    assert!(!matches!(looked, Err(EngineError::LibraryTorn { .. })), "{looked:?}");
}

/// A second tear before the first has been seen leaves the library closed; after it was dismissed it reopens again. A command
/// the app runs by itself in between is not the user's action.
#[test]
fn a_second_tear_before_the_notice_is_dismissed_leaves_the_library_closed() {
    let (_src, lib, mut s) = crate::tests_library_state_files::used_library("torn-second-tear");
    s.set_torn_notice_by_window(true);
    assert!(s.execute_fn("test.tear", tearing).is_err());
    assert_eq!(s.take_torn_end(), Some(TornEnd::Reopened));
    assert!(s.torn_notice_unseen());
    // an app timer's command between the two is not the user's action
    s.execute("catalog.info", &json!({})).unwrap();
    assert!(s.torn_notice_unseen());

    let e = s.execute_fn("test.tear", tearing).unwrap_err();
    assert_eq!(torn_state(&e), TornState::LeftClosed, "{e}");
    assert_eq!(s.take_torn_end(), Some(TornEnd::LeftClosed(LeftClosedWhy::SecondTear)));
    assert!(s.library.is_none() && s.torn_closed() == Some(LeftClosedWhy::SecondTear));
    assert_eq!(s.restore_stopped().map(Path::to_path_buf), Some(lib.to_path_buf()), "the problem window has the folder");
    // commands say so, typed
    let refused = s.execute("photo.rate", &json!({"rating": 1})).unwrap_err();
    assert_eq!(torn_state(&refused), TornState::LeftClosed);
    // opening a library ends it
    s.open_library(&lib, false).unwrap();
    assert!(s.torn_closed().is_none() && !s.torn_notice_unseen());
    s.close_library().unwrap();
}

#[test]
fn a_tear_after_the_notice_was_dismissed_reopens_again() {
    let (_src, _lib, mut s) = crate::tests_library_state_files::used_library("torn-dismissed");
    s.set_torn_notice_by_window(true);
    assert!(s.execute_fn("test.tear", tearing).is_err());
    s.dismiss_torn_notice();
    let e = s.execute_fn("test.tear", tearing).unwrap_err();
    assert_eq!(torn_state(&e), TornState::Reopened, "{e}");
    assert_eq!(s.take_torn_end(), Some(TornEnd::Reopened));
    s.close_library().unwrap();
}

#[test]
fn without_a_window_the_next_command_from_outside_counts() {
    let (_src, _lib, mut s) = crate::tests_library_state_files::used_library("torn-no-window");
    assert!(s.execute_fn("test.tear", tearing).is_err());
    assert!(s.torn_notice_unseen());
    // the next command from outside is the user's action: a tear in it reopens
    let e = s.execute_fn("test.tear", tearing).unwrap_err();
    assert_eq!(torn_state(&e), TornState::Reopened, "{e}");
    s.close_library().unwrap();
}

#[test]
fn opening_another_library_ends_the_notice() {
    let (_src, _lib, mut s) = crate::tests_library_state_files::used_library("torn-other-a");
    s.set_torn_notice_by_window(true);
    assert!(s.execute_fn("test.tear", tearing).is_err());
    let other = crate::tests_library_state_files::temp_dir("torn-other-b");
    s.close_library().unwrap();
    s.open_library(&other, false).unwrap();
    assert!(!s.torn_notice_unseen(), "a tear in the new library is the first there");
    s.close_library().unwrap();
}

/// A reopen that cannot open what is on disk leaves the library closed, with its own reason.
#[test]
fn a_reopen_that_fails_leaves_the_library_closed() {
    let (_src, lib, mut s) = crate::tests_library_state_files::used_library("torn-reopen-fails");
    // the folder is gone when the reopen looks for it
    let r = s.execute_fn("test.tear", |s| {
        let r = tearing(s);
        std::fs::remove_dir_all(&lib).unwrap();
        r
    });
    let e = r.unwrap_err();
    assert_eq!(torn_state(&e), TornState::LeftClosed, "{e}");
    assert_eq!(s.take_torn_end(), Some(TornEnd::LeftClosed(LeftClosedWhy::ReopenFailed)));
    assert_eq!(s.torn_closed(), Some(LeftClosedWhy::ReopenFailed));
}

/// The first two photos of a used library with where their sidecars go.
#[cfg(unix)]
fn two_photos(s: &mut Session) -> [(PhotoId, std::path::PathBuf); 2] {
    let ids = s.visible_cloned();
    [ids[0], ids[1]].map(|id| {
        let original = crate::sidecar::file_path(s.catalog.photo(id).unwrap()).unwrap();
        (id, Path::new(original).with_extension("xmp"))
    })
}

#[cfg(unix)]
fn holds_rating(sidecar: &Path, rating: u8) -> bool {
    std::fs::read_to_string(sidecar).is_ok_and(|x| x.contains(&format!("<xmp:Rating>{rating}</xmp:Rating>")))
}

/// Background sidecar writes of saved edits still to be made when the catalog tears are made from the library as it is
/// opened again: the one the writer is in the middle of is waited for and recorded, the queued one is made anew.
#[cfg(unix)]
#[test]
fn a_reopen_makes_the_queued_sidecar_writes_of_saved_edits() {
    let (_src, _lib, mut s) = crate::tests_library_state_files::used_library("torn-queued-sidecars");
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    s.set_background_sidecar_writes(true);
    let [(a, side_a), (b, side_b)] = two_photos(&mut s);
    crate::sidecar_writer::stall::hold(&side_a);
    s.execute("photo.rate", &json!({"rating": 2, "ids": [a.0]})).unwrap();
    s.execute("photo.rate", &json!({"rating": 3, "ids": [b.0]})).unwrap();
    assert!(!side_b.exists(), "queued behind the held write");
    // (the tear comes while the first write is being made; it ends while the reopen waits for it)
    let held = side_a.clone();
    let release = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(2));
        crate::sidecar_writer::stall::release(&held);
    });

    let e = s.execute_fn("test.tear", tearing).unwrap_err();
    assert_eq!(torn_state(&e), TornState::Reopened, "{e}");
    release.join().unwrap();
    s.flush_sidecar_writes();

    assert!(holds_rating(&side_a, 2), "the write that was being made");
    assert!(holds_rating(&side_b, 3), "the queued write was dropped with the torn library");
    for id in [a, b] {
        assert!(s.catalog.photo(id).unwrap().xmp.is_some_and(|x| !x.disagrees), "photo {} is in step with its sidecar", id.0);
    }
    s.close_library().unwrap();
}

/// A background write that finished but was not yet taken in when the catalog tore is recorded in the reopened one.
#[cfg(unix)]
#[test]
fn a_reopen_records_a_finished_sidecar_write() {
    let (_src, _lib, mut s) = crate::tests_library_state_files::used_library("torn-finished-sidecar");
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    s.set_background_sidecar_writes(true);
    let [(a, side_a), _] = two_photos(&mut s);
    s.execute("photo.rate", &json!({"rating": 2, "ids": [a.0]})).unwrap();
    assert!(s.sidecar_writer.as_ref().unwrap().wait_idle(std::time::Duration::from_secs(30)));
    // (written but not recorded: the record is still the one made before the write)
    assert_ne!(s.xmp_status(a), lcc_catalog::XmpStatus::InSync, "not taken in yet");

    let _ = s.execute_fn("test.tear", tearing);
    assert!(holds_rating(&side_a, 2));
    assert_eq!(s.xmp_status(a), lcc_catalog::XmpStatus::InSync, "the finished write was forgotten");
    s.close_library().unwrap();
}

/// A sidecar write waiting after a failure is not made from the torn catalog, by the frame loop's retry either, and is
/// made once the library has been opened again.
#[cfg(unix)]
#[test]
fn a_waiting_sidecar_write_outlasts_a_tear_and_is_not_made_while_torn() {
    use lcc_catalog::manifest::Reason;
    use std::os::unix::fs::PermissionsExt;
    let (src, _lib, mut s) = crate::tests_library_state_files::used_library("torn-waiting-sidecar");
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    let [(a, side_a), _] = two_photos(&mut s);
    let read_only = |on: bool| std::fs::set_permissions(&*src, std::fs::Permissions::from_mode(if on { 0o555 } else { 0o755 })).unwrap();
    read_only(true);
    // (root writes anyway: nothing to test there)
    if std::fs::write(src.join(".probe"), b"x").is_ok() {
        read_only(false);
        return;
    }
    s.execute("photo.rate", &json!({"rating": 4, "ids": [a.0]})).unwrap();
    read_only(false);
    assert_eq!(s.unsaved_sidecars(), 1, "the failed write waits");

    s.hold_backup_start(true);
    s.start_backup(Some(&src.join("b")), Reason::Manual).unwrap();
    let e = s.run_command("test.tear", None, tearing).unwrap_err();
    assert_eq!(torn_state(&e), TornState::ReopenPending, "{e}");
    assert_eq!(s.retry_unsaved_sidecars(), 0);
    assert!(!side_a.exists(), "a sidecar was written from a torn catalog");

    s.cancel_backup();
    s.hold_backup_start(false);
    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while s.backup_running() {
        let _ = s.poll_backup();
        assert!(std::time::Instant::now() < until);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    s.persist_if_dirty();
    assert_eq!(s.take_torn_end(), Some(TornEnd::Reopened));
    assert!(holds_rating(&side_a, 4), "the waiting write was dropped with the torn library");
    assert_eq!(s.unsaved_sidecars(), 0);
    s.close_library().unwrap();
}

/// A sidecar write that does not return (a share that stopped answering) does not keep a torn library from being opened
/// again: other files' sidecars are written meanwhile. Its own file gets no newer write until it has ended (the older one
/// would land over it), nothing that would race it is done, and what it did is then recorded and written over.
#[cfg(unix)]
#[test]
fn a_stuck_sidecar_write_does_not_keep_a_torn_library_from_working() {
    use crate::sidecar_writer::stall;
    let (src, _lib, mut s) = crate::tests_library_state_files::used_library("torn-stuck-sidecar");
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    s.set_background_sidecar_writes(true);
    s.flush_sidecar_writes();
    let id = |s: &Session, name: &str| s.catalog.photos().find(|p| p.file_name == name).unwrap().id;
    let (first, second) = (id(&s, "p0.png"), id(&s, "p1.png"));
    s.set_sidecar_flush_limit(std::time::Duration::from_millis(100));
    let held = src.join("p0.xmp");
    let _ = std::fs::remove_file(&held);
    stall::hold(&held);
    s.execute("photo.rate", &json!({"ids": [first.0], "rating": 3})).unwrap();
    let e = s.execute_fn("test.tear", tearing).unwrap_err();
    assert_eq!(torn_state(&e), TornState::Reopened, "{e}");

    // newer edits of both: the other file's is written, the held file's waits
    s.execute("photo.rate", &json!({"ids": [second.0], "rating": 4})).unwrap();
    s.execute("photo.rate", &json!({"ids": [first.0], "rating": 5})).unwrap();
    assert!(s.sidecar_writer.as_ref().unwrap().wait_idle(std::time::Duration::from_secs(10)), "a write waits behind the stuck one");
    s.poll_sidecar_writes();
    assert!(holds_rating(&src.join("p1.xmp"), 4), "written while the other write is still stuck");
    assert!(!held.exists());
    assert_eq!(s.unsaved_sidecars(), 1, "the held file's write waits");
    s.retry_unsaved_sidecars();
    assert_eq!(s.sidecar_writes_pending(), 0, "a retry made a second write of the held file");
    assert!(!held.exists());
    let e = s.settle_sidecar_writes().unwrap_err().to_string();
    assert!(e.contains("still running"), "{e}");
    s.ready_to_apply().expect("an import that the tear stopped can go on meanwhile");

    stall::release(&held);
    let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !(s.stuck_sidecars.is_empty() && s.sidecar_writes_pending() == 0) {
        assert!(std::time::Instant::now() < until, "the released write was never taken in");
        std::thread::sleep(std::time::Duration::from_millis(10));
        s.poll_sidecar_writes();
    }
    s.flush_sidecar_writes();
    assert!(holds_rating(&held, 5), "the newest rating is what the file holds");
    assert!(s.catalog.photo(first).unwrap().xmp.is_some_and(|x| !x.disagrees), "our own late write was taken for another app's");
    assert_eq!(s.unsaved_sidecars(), 0);
    s.set_background_sidecar_writes(false);
    s.close_library().unwrap();
}

/// Sidecar writes that had not started when a torn catalog is closed are never made: nothing of it goes out beside the
/// originals. (A reopen makes them again from what was saved:
/// [`a_reopen_makes_the_queued_sidecar_writes_of_saved_edits`].)
#[cfg(unix)]
#[test]
fn queued_sidecar_writes_of_a_torn_catalog_are_not_made_when_it_is_closed() {
    use crate::sidecar_writer::stall;
    let (src, _lib, mut s) = crate::tests_library_state_files::used_library("torn-queued-close");
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    s.set_background_sidecar_writes(true);
    s.flush_sidecar_writes();
    let id = |s: &Session, name: &str| s.catalog.photos().find(|p| p.file_name == name).unwrap().id.0;
    let (first, second) = (id(&s, "p0.png"), id(&s, "p1.png"));
    s.set_sidecar_flush_limit(std::time::Duration::from_millis(100));
    let held = src.join("p0.xmp");
    let _ = std::fs::remove_file(&held);
    stall::hold(&held);
    s.execute("photo.rate", &json!({"ids": [first], "rating": 3})).unwrap();
    s.execute("photo.rate", &json!({"ids": [second], "rating": 4})).unwrap();
    fault::arm(Fault::RollbackFails);
    assert!(s.catalog.apply(failing_batch(PhotoId(first), 5)).is_err());
    fault::disarm();
    s.close_library().unwrap();
    stall::release(&held);
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !held.exists() && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(held.exists(), "the write that had started ends");
    // (a queued write would follow it at once)
    std::thread::sleep(std::time::Duration::from_millis(300));
    let other = std::fs::read_to_string(src.join("p1.xmp")).unwrap_or_default();
    assert!(!other.contains("<xmp:Rating>4</xmp:Rating>"), "{other}");
}

/// While the catalog is suspect nothing runs through `execute_fn` either (the window's own imports commit through it),
/// and nothing of it is saved.
#[test]
fn a_suspect_catalog_runs_nothing_and_is_not_saved() {
    let (_src, lib, mut s) = crate::tests_library_state_files::used_library("torn-refused");
    let id = s.selection.active.unwrap();
    let on_disk = files_of(&lib);
    fault::arm(Fault::RollbackFails);
    assert!(s.catalog.apply(failing_batch(id, 5)).is_err());
    fault::disarm();
    let mut ran = false;
    let e = s.execute_fn("test.after", |_| {
        ran = true;
        Ok(json!({}))
    });
    assert_eq!(torn_state(&e.unwrap_err()), TornState::ReopenPending);
    assert!(!ran, "the command did not run");
    assert_eq!(torn_state(&s.persist().unwrap_err()), TornState::ReopenPending);
    assert_eq!(files_of(&lib), on_disk);
    s.close_library().unwrap();
}

/// What counts as the user's next action after a reopen, with no window: a command from outside, not one that another
/// command runs.
#[test]
fn a_nested_command_is_not_the_users_next_action() {
    let (_src, _lib, mut s) = crate::tests_library_state_files::used_library("torn-next-action");
    assert!(s.execute_fn("test.tear", tearing).is_err());
    let e = s.execute_fn("test.outer", |s| {
        s.command_from_outside();
        Ok(json!({}))
    });
    assert!(e.is_ok(), "{e:?}");
    // the command above was the user's: seen. A tear now reopens, and a tear inside a nested command of it counts once
    assert!(!s.torn_notice_unseen());
    s.set_torn_notice_by_window(true);
    assert!(s.execute_fn("test.tear", tearing).is_err());
    assert!(s.torn_notice_unseen());
    s.set_torn_notice_by_window(false);
    s.depth += 1;
    s.command_from_outside();
    assert!(s.torn_notice_unseen(), "a command inside another is not the user's action");
    s.depth -= 1;
    s.execute("photo.rate", &json!({"rating": 2})).unwrap();
    assert!(!s.torn_notice_unseen(), "`execute` is");
    s.close_library().unwrap();
}

/// A save of the presets still on its way lands before a torn library reads the file again.
#[test]
fn a_preset_save_on_its_way_is_not_lost_to_the_reopen() {
    use lcc_catalog::{FsStore, Store};
    /// The library's folder, written to late.
    struct Slow(FsStore);
    impl Store for Slow {
        fn read(&mut self, name: &str) -> std::io::Result<Option<Vec<u8>>> {
            self.0.read(name)
        }
        fn write_atomic(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
            std::thread::sleep(std::time::Duration::from_millis(1500));
            self.0.write_atomic(name, data)
        }
        fn append(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
            self.0.append(name, data)
        }
        fn truncate(&mut self, name: &str, len: u64) -> std::io::Result<()> {
            self.0.truncate(name, len)
        }
        fn describe(&self) -> String {
            "slow".into()
        }
    }
    let (_src, lib, mut s) = crate::tests_library_state_files::used_library("torn-presets");
    s.persist().unwrap();
    assert!(s.flush_presets());
    s.preset_folders.push("Landing".into());
    let snapshot = crate::presets_save::Snapshot::of(&s);
    s.preset_folders.retain(|f| f != "Landing");
    let saver = s.presets_saver.get_or_insert_with(|| crate::presets_save::Saver::start().unwrap());
    saver.save(snapshot, Box::new(Slow(FsStore::open(&lib).unwrap())), "presets.json", 0);
    let e = s.execute_fn("test.tear", tearing).unwrap_err();
    assert_eq!(torn_state(&e), TornState::Reopened, "{e}");
    assert!(s.preset_folders.iter().any(|f| f == "Landing"), "{:?}", s.preset_folders);
    s.close_library().unwrap();
}
