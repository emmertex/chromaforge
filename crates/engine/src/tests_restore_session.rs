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
use lcc_catalog::PhotoId;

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
        installing: false,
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

fn ml_store(entries: &[(u64, u64)]) -> Vec<u8> {
    let mut s = lcc_ml::store::Store::new("clip@abc", 4).unwrap();
    for (id, fp) in entries {
        s.insert(*id, *fp, vec![1.0, 0.5, 0.25, 0.125]).unwrap();
    }
    s.encode()
}

/// The invariant of the spec, through a whole restore: what the library has of its caches afterwards is what the restored
/// catalog backs, the photos made after the backup have nothing left in them, the backup's own record stands in for a stale
/// one, and the original is set aside whole.
#[test]
fn a_restore_keeps_the_cache_entries_the_restored_catalog_backs_and_nothing_else() {
    let (src, lib, mut s) = used_library("rsess-caches");
    let photos: Vec<(u64, u64)> = s.catalog.photos().map(|p| (p.id.0, lcc_ml::fingerprint(&crate::media::content_key(p)))).collect();
    assert!(photos.len() >= 2);
    let scanned =
        |ids: &[u64]| crate::faces_index::encode_scanned(*crate::faces_index::SCAN_MAGIC, crate::faces_index::SCAN_TAG, ids.iter().copied());
    let backed: Vec<u64> = photos.iter().map(|p| p.0).collect();
    let mut ml = photos.clone();
    ml.push((999, 1));
    std::fs::write(lib.join("ml-embeddings-clip.bin"), ml_store(&ml)).unwrap();
    std::fs::write(lib.join("face-scanned.bin"), scanned(&backed[..1])).unwrap();
    let made = s.backup_catalog(Some(&src.join("my-backups"))).unwrap();
    assert!(made.join("face-scanned.bin").is_file(), "the scanned set is in the backup");

    // the library moves on: a photo, its embedding and its scan mark; a record of a replaced file
    let extra = src.join("extra.png");
    write_png(&extra, 201);
    s.execute("library.import", &json!({"paths": [extra.to_string_lossy()]})).unwrap();
    let newest = s.catalog.photos().map(|p| (p.id.0, lcc_ml::fingerprint(&crate::media::content_key(p)))).find(|p| !backed.contains(&p.0)).unwrap();
    let mut grown = photos.clone();
    grown.push(newest);
    grown[0].1 ^= 1; // photo 1's file was replaced: its record no longer fits
    std::fs::write(lib.join("ml-embeddings-clip.bin"), ml_store(&grown)).unwrap();
    let mut marks = backed.clone();
    marks.push(newest.0);
    std::fs::write(lib.join("face-scanned.bin"), scanned(&marks)).unwrap();
    let before = std::fs::read(lib.join("ml-embeddings-clip.bin")).unwrap();

    let done = s.restore_library(&made, &lcc_catalog::upgrade_backup::CopyControl::NONE).unwrap();
    let ids = |path: &std::path::Path| lcc_ml::store::Store::decode(&std::fs::read(path).unwrap(), None, None).unwrap().ids().collect::<Vec<_>>();
    assert_eq!(ids(&lib.join("ml-embeddings-clip.bin")), backed, "the photo made since is gone");
    let store = lcc_ml::store::Store::decode(&std::fs::read(lib.join("ml-embeddings-clip.bin")).unwrap(), None, None).unwrap();
    assert!(store.has(photos[0].0, photos[0].1), "the replaced file's record gave way to the backup's");
    let aside = std::fs::read_dir(&lib)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.file_name().unwrap().to_string_lossy().starts_with("before-restore "))
        .unwrap();
    assert_eq!(std::fs::read(aside.join("ml-embeddings-clip.bin")).unwrap(), before, "the library's whole store is set aside");
    // the scanned set: the backup's own mark, and the photo made since is not in the catalog any more
    let marks_now = crate::faces_index::parse_scanned(
        &std::fs::read(lib.join("face-scanned.bin")).unwrap(),
        *crate::faces_index::SCAN_MAGIC,
        crate::faces_index::SCAN_TAG,
    )
    .unwrap()
    .unwrap()
    .0;
    assert!(!marks_now.contains(&newest.0) && marks_now.contains(&backed[0]), "{marks_now:?}");
    let by = |p: &str| done.caches.iter().find(|c| c.path == p).unwrap_or_else(|| panic!("{p}: {:?}", done.caches)).clone();
    assert_eq!(by("ml-embeddings-clip.bin").dropped, 2, "the replaced file's record and the photo made since");
    assert!(done.caches.iter().any(|c| c.path == "face-scanned.bin"));
    // the invariant: nothing in the caches is for a photo the catalog lacks
    let next = s.catalog.next_photo_id();
    assert!(ids(&lib.join("ml-embeddings-clip.bin")).iter().all(|id| *id < next));
    assert!(marks_now.iter().all(|id| *id < next));
}

/// What the face scan and the indexing still hold in memory is saved before a backup copies their files.
#[test]
fn a_backup_holds_the_face_embeddings_and_search_index_not_yet_saved() {
    let (src, lib, mut s) = used_library("rsess-unsaved");
    let faces = lib.join("face-embeddings-m.bin");
    let rect = lcc_geom::Rect { x0: 0.1, y0: 0.1, x1: 0.3, y1: 0.4 };
    s.faces.index.reset("model@x", 4, Some(faces.clone()));
    s.faces.index.insert(1, &rect, vec![1.0; 4]);
    let mut store = lcc_ml::store::Store::new("clip@abc", 4).unwrap();
    store.insert(1, 11, vec![1.0, 0.5, 0.25, 0.125]).unwrap();
    s.ml.store = Some(store);
    s.ml.store_path = Some(lib.join("ml-embeddings-clip.bin"));
    assert!(!faces.exists() && !lib.join("ml-embeddings-clip.bin").exists(), "neither is on disk yet");

    let made = s.backup_catalog(Some(&src.join("my-backups"))).unwrap();
    assert!(made.join("ml-embeddings-clip.bin").is_file());
    let mut held = crate::faces_index::Index::default();
    held.reset("model@x", 4, Some(made.join("face-embeddings-m.bin")));
    assert!(held.get(1, &rect).is_some());
}

/// What the session had read of the library before a restore does not come back over the restored files: the people and
/// remembered objects it shows are the restored ones, and the focus scan's record is not written again.
#[test]
fn nothing_read_before_a_restore_is_written_over_what_it_restored() {
    let (src, lib, mut s, made, _) = a_backup_and_one_more_photo("rsess-stale");
    let none = |s: &mut Session| {
        assert!(!s.people_store().roles.iter().any(|r| r.role == "Made since"));
        assert!(s.concept_store().get("made since").is_none());
    };
    none(&mut s);
    s.with_people(|p| p.set_role("Made since", "Jamie", crate::people_store::Scope::Album(1))).unwrap().unwrap();
    s.store_concept_example("made since", PhotoId(1), json!({})).unwrap();
    crate::focus_scan::record_for_test(&mut s, &[4242]);
    // (device sync holds a replica of the catalog being replaced: kept, its next pass would send the differences on)
    s.device_sync.store_path = Some(src.join("device.json"));
    s.execute("sync.rename", &json!({"name": "Here"})).unwrap();
    crate::device_sync::ensure_lib(&mut s);
    assert!(s.device_sync.lib.is_some());
    s.restore_library(&made, &CopyControl::NONE).unwrap();
    assert!(s.device_sync.lib.is_none(), "read again from the restored folder at the next use");
    none(&mut s);
    // (the next use of the scan reads the restored folder's record)
    crate::focus_scan::record_for_test(&mut s, &[]);
    assert!(!crate::focus_scan::record_contains(&s, PhotoId(4242)));
    crate::focus_scan::save_record(&mut s);
    assert!(std::fs::read(lib.join("focus-scanned.bin")).map_or(true, |b| !b.windows(8).any(|w| w == 4242u64.to_le_bytes())));
}

/// Plug-ins keep their values outside the library, by photo number: those of a photo the restore discarded are not given
/// to the photo that gets its number, and an undo brings them back.
#[test]
fn plug_in_values_of_discarded_photos_are_set_aside_and_an_undo_brings_them_back() {
    let _held = crate::cmd::plugins::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = crate::cmd::plugins::tests::turn();
    let (src, _lib, mut s, made, _) = a_backup_and_one_more_photo("rsess-plugin-values");
    let newest = s.catalog.photos().map(|p| p.id.0).max().unwrap();
    let plugins = src.join("plug-ins");
    std::fs::create_dir_all(plugins.join("data")).unwrap();
    let library = s.plugin_library().to_string();
    assert!(!library.is_empty());
    let data = plugins.join("data/com.example.p.json");
    let values = json!({"format": 2, "libraries": {&library: {"1": {"job": "kept"}, newest.to_string(): {"job": "discarded"}}}});
    std::fs::write(&data, values.to_string()).unwrap();
    let stored = || serde_json::from_slice::<serde_json::Value>(&std::fs::read(&data).unwrap()).unwrap()["libraries"][&library].clone();
    let before = crate::cmd::plugins::swap_manager_for_test(Some(lcc_plugins::Manager::open(&plugins).unwrap()));
    let done = s.restore_library(&made, &CopyControl::NONE);
    let restored = done.as_ref().ok().map(|_| stored());
    let undone = s.undo_restore(None);
    crate::cmd::plugins::swap_manager_for_test(before);
    let done = done.unwrap();
    assert!(done.notes.iter().any(|n| n.contains("were set aside")), "{:?}", done.notes);
    assert_eq!(restored.unwrap(), json!({"1": {"job": "kept"}}), "the discarded photo's number is free");
    undone.unwrap();
    assert_eq!(stored()[newest.to_string()]["job"], "discarded");
}

/// A restore that was finished after it stopped sets the values aside the same; one that was done already leaves those of
/// photos imported since alone.
#[test]
fn finishing_a_stopped_restore_sets_the_plug_in_values_aside_once() {
    let _held = crate::cmd::plugins::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = crate::cmd::plugins::tests::turn();
    let (src, lib, mut s, made, _) = a_backup_and_one_more_photo("rsess-plugin-finish");
    let newest = s.catalog.photos().map(|p| p.id.0).max().unwrap();
    let library = s.plugin_library().to_string();
    let plugins = src.join("plug-ins");
    std::fs::create_dir_all(plugins.join("data")).unwrap();
    let data = plugins.join("data/com.example.p.json");
    let values = json!({"format": 2, "libraries": {&library: {"1": {"job": "kept"}, newest.to_string(): {"job": "discarded"}}}});
    std::fs::write(&data, values.to_string()).unwrap();
    let stored = || serde_json::from_slice::<serde_json::Value>(&std::fs::read(&data).unwrap()).unwrap()["libraries"][&library].clone();
    let lock = s.close_for_restore().unwrap();
    let plan = plan_and_stage(&lib, &made, lock, &CopyControl::NONE).unwrap();
    let j = rj::RestoreJournal {
        format: rj::FORMAT,
        stamp: plan.stamp().to_string(),
        backup: made.display().to_string(),
        direction: rj::Direction::Forward,
        targets: plan.targets().to_vec(),
        installing: false,
        restored: Some(plan.restored()),
    };
    let mut plan = plan;
    let lock = plan.take_lock();
    std::mem::forget(plan);
    rj::write(&lib, &j).unwrap();
    // (as after a crash: nothing holds the library)
    drop(lock);
    drop(s);
    let before = crate::cmd::plugins::swap_manager_for_test(Some(lcc_plugins::Manager::open(&plugins).unwrap()));
    let finished = crate::restore_session::finish_restore(&lib);
    let after_finish = stored();
    // (a photo imported since, with a value of its own)
    std::fs::write(&data, json!({"format": 2, "libraries": {&library: {newest.to_string(): {"job": "new photo"}}}}).to_string()).unwrap();
    crate::cmd::plugins::swap_manager_for_test(Some(lcc_plugins::Manager::open(&plugins).unwrap()));
    let again = crate::restore_session::finish_restore(&lib);
    let after_again = stored();
    crate::cmd::plugins::swap_manager_for_test(before);
    assert!(!finished.unwrap().already);
    assert_eq!(after_finish, json!({"1": {"job": "kept"}}));
    assert!(again.unwrap().already);
    assert_eq!(after_again[newest.to_string()]["job"], "new photo");
}

/// A library with a value of a plug-in on a photo the backup has and one on a photo made since: (folders, session,
/// backup, the newest photo's number, the plug-ins folder, what is stored for the library).
struct PluginValues {
    /// Holds the folder the backup and the plug-ins are in.
    _src: lcc_testkit::TempDir,
    lib: lcc_testkit::TempDir,
    s: Session,
    made: PathBuf,
    newest: u64,
    library: String,
    plugins: PathBuf,
}

impl PluginValues {
    fn new(tag: &str) -> Self {
        let (src, lib, s, made, _) = a_backup_and_one_more_photo(tag);
        let newest = s.catalog.photos().map(|p| p.id.0).max().unwrap();
        let library = s.plugin_library().to_string();
        let plugins = src.join("plug-ins");
        std::fs::create_dir_all(plugins.join("data")).unwrap();
        let values = json!({"format": 2, "libraries": {&library: {"1": {"job": "kept"}, newest.to_string(): {"job": "discarded"}}}});
        std::fs::write(plugins.join("data/com.example.p.json"), values.to_string()).unwrap();
        Self { _src: src, lib, s, made, newest, library, plugins }
    }

    fn manager(&self) -> Option<lcc_plugins::Manager> {
        Some(lcc_plugins::Manager::open(&self.plugins).unwrap())
    }

    fn stored(&self) -> serde_json::Value {
        let data = std::fs::read(self.plugins.join("data/com.example.p.json")).unwrap();
        serde_json::from_slice::<serde_json::Value>(&data).unwrap()["libraries"][&self.library].clone()
    }
}

/// Opening a library moves no plug-in values, after a restore as at any time: a copy of the folder, further on, has the
/// same id and shares the store, so what is stored for numbers this folder has not reached may be the copy's.
#[test]
fn opening_a_restored_library_moves_no_plug_in_values() {
    let _held = crate::cmd::plugins::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = crate::cmd::plugins::tests::turn();
    let mut p = PluginValues::new("rsess-plugin-open");
    let before = crate::cmd::plugins::swap_manager_for_test(p.manager());
    let restored = p.s.restore_library(&p.made, &CopyControl::NONE).map(|_| ());
    p.s.close_library().unwrap();
    p.s = Session::new();
    let further = (p.newest + 5).to_string();
    let file = p.plugins.join("data/com.example.p.json");
    let mut values: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    values["libraries"][&p.library][p.newest.to_string()] = json!({"job": "the copy's"});
    values["libraries"][&p.library][&further] = json!({"job": "further on"});
    std::fs::write(&file, values.to_string()).unwrap();
    let written = std::fs::read(&file).unwrap();
    crate::cmd::plugins::swap_manager_for_test(p.manager());
    let mut s = Session::new();
    let opened = s.open_library(&p.lib, false).map(|_| ());
    let after = std::fs::read(&file).unwrap();
    crate::cmd::plugins::swap_manager_for_test(before);
    restored.unwrap();
    opened.unwrap();
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&after).unwrap(), serde_json::from_slice::<serde_json::Value>(&written).unwrap());
}

/// A backup whose head record lags the photos in it (damage): the numbers given out are counted as a load counts them,
/// so no value of a photo the restored catalog has is set aside. Both for a restore that runs through and for one that
/// is finished after it stopped.
#[test]
fn a_stale_head_record_sets_no_value_of_a_restored_photo_aside() {
    let _held = crate::cmd::plugins::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = crate::cmd::plugins::tests::turn();
    for stopped in [false, true] {
        let (src, lib, mut s) = used_library(&format!("rsess-plugin-head-{stopped}"));
        let import = |s: &mut Session, name: &str, shade: u8| {
            let file = src.join(name);
            write_png(&file, shade);
            s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
            s.catalog.photos().map(|p| p.id.0).max().unwrap()
        };
        let older = s.backup_catalog(Some(&src.join("older"))).unwrap();
        let in_backup = import(&mut s, "second.png", 120);
        let made = s.backup_catalog(Some(&src.join("newer"))).unwrap();
        let discarded = import(&mut s, "third.png", 200);
        // the head record from before the second import, in the backup made after it
        use redb::ReadableDatabase;
        let meta = redb::TableDefinition::<&str, &[u8]>::new("meta");
        let head = {
            let db = redb::Database::open(older.join(lcc_catalog::db::DB_FILE)).unwrap();
            let r = db.begin_read().unwrap();
            r.open_table(meta).unwrap().get("head").unwrap().unwrap().value().to_vec()
        };
        {
            let db = redb::Database::open(made.join(lcc_catalog::db::DB_FILE)).unwrap();
            let w = db.begin_write().unwrap();
            w.open_table(meta).unwrap().insert("head", head.as_slice()).unwrap();
            w.commit().unwrap();
        }
        // (a backup without checksums is restored as it is)
        std::fs::remove_file(made.join(lcc_catalog::manifest::MANIFEST_FILE)).unwrap();
        let library = s.plugin_library().to_string();
        let plugins = src.join("plug-ins");
        std::fs::create_dir_all(plugins.join("data")).unwrap();
        let data = plugins.join("data/com.example.p.json");
        let values =
            json!({"format": 2, "libraries": {&library: {in_backup.to_string(): {"job": "restored"}, discarded.to_string(): {"job": "discarded"}}}});
        std::fs::write(&data, values.to_string()).unwrap();
        let before = crate::cmd::plugins::swap_manager_for_test(Some(lcc_plugins::Manager::open(&plugins).unwrap()));
        let done = if stopped {
            let lock = s.close_for_restore().unwrap();
            let mut plan = plan_and_stage(&lib, &made, lock, &CopyControl::NONE).unwrap();
            let j = rj::RestoreJournal {
                format: rj::FORMAT,
                stamp: plan.stamp().to_string(),
                backup: made.display().to_string(),
                direction: rj::Direction::Forward,
                targets: plan.targets().to_vec(),
                installing: false,
                restored: Some(plan.restored()),
            };
            let lock = plan.take_lock();
            std::mem::forget(plan);
            rj::write(&lib, &j).unwrap();
            drop(lock);
            drop(s);
            crate::restore_session::finish_restore(&lib).map(|_| ())
        } else {
            s.restore_library(&made, &CopyControl::NONE).map(|_| ())
        };
        let stored = serde_json::from_slice::<serde_json::Value>(&std::fs::read(&data).unwrap()).unwrap()["libraries"][&library].clone();
        crate::cmd::plugins::swap_manager_for_test(before);
        done.unwrap();
        assert_eq!(stored, json!({in_backup.to_string(): {"job": "restored"}}), "stopped: {stopped}");
    }
}

/// An undo that stopped part-way and is completed with Roll Back brings the values back, as an undo that ran through does.
#[test]
fn an_undo_that_is_completed_by_a_roll_back_brings_the_plug_in_values_back() {
    let _held = crate::cmd::plugins::TEST_PLUGINS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let _turn = crate::cmd::plugins::tests::turn();
    let mut p = PluginValues::new("rsess-plugin-rollback");
    let before = crate::cmd::plugins::swap_manager_for_test(p.manager());
    let restored = p.s.restore_library(&p.made, &CopyControl::NONE).map(|_| ());
    let after_restore = p.stored();
    p.s.close_library().unwrap();
    // the undo as it is after its first step: the journal says rolling back, and nothing has moved
    let mut j = rj::read(&p.lib).unwrap().unwrap();
    j.direction = rj::Direction::RollingBack;
    rj::write(&p.lib, &j).unwrap();
    p.s = Session::new();
    let done = crate::restore_session::roll_back_restore(&p.lib);
    let after_back = p.stored();
    crate::cmd::plugins::swap_manager_for_test(before);
    restored.unwrap();
    assert_eq!(after_restore, json!({"1": {"job": "kept"}}));
    assert!(!done.unwrap().already);
    assert_eq!(after_back[p.newest.to_string()]["job"], "discarded");
}
