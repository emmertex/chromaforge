//! Beginning and continuing a start over: every typed refusal; a group that does not unpack; a refused op; every outcome of a
//! turn as the start over handles it; and the camera profile ids that the shared store renamed.

use lcc_catalog::imports::ImportKind;

use super::over_counts::damage_chunk;
use super::*;
use crate::import_run::{BeginRefusal, Cannot, ContinueRefusal, Torn};

fn base() -> Imported {
    let (src, before) = mixed();
    imported("over-refuse", &src, &before, true, 4)
}

#[test]
fn a_start_over_is_refused_typed_for_each_reason_and_nothing_is_changed() {
    let mut i = base();
    let (id, header) = (i.id, (*i.s.catalog.import(i.id).unwrap().header).clone());
    let landed = (dump(&i.s.catalog), i.s.catalog.imports().clone());
    assert_eq!(i.s.begin_start_over(ImportId(0x99), true).err(), Some(StartOverRefusal::Unknown));
    assert_eq!(i.s.begin_start_over(id, false).err(), Some(StartOverRefusal::NeedsConfirmation), "without the user's yes");
    assert_eq!(i.s.continue_start_over(id).err(), Some(StartOverRefusal::NotStartOver), "an import that was not started over");
    // another run is active
    let active = i.s.begin_import(begin_source(false), RunOptions::default());
    assert!(active.is_err(), "an unfinished import refuses a new one");
    let run = i.s.begin_start_over(id, true).unwrap();
    assert_eq!(i.s.begin_start_over(id, true).err(), Some(StartOverRefusal::Cannot(Cannot::RunActive)));
    assert_eq!(i.s.continue_start_over(id).err(), Some(StartOverRefusal::Cannot(Cannot::RunActive)));
    drop(run);
    // (the record is as it was: nothing was written by a refusal, nor by a run that took no step)
    assert_eq!((dump(&i.s.catalog), i.s.catalog.imports().clone()), landed);
    assert_eq!(*i.s.catalog.import(id).unwrap().header, header);
    // a library that is not in a folder
    let mut mem = Session::new();
    assert_eq!(mem.begin_start_over(id, true).err(), Some(StartOverRefusal::Cannot(Cannot::NotOnDisk)));
    assert_eq!(mem.continue_start_over(id).err(), Some(StartOverRefusal::Cannot(Cannot::NotOnDisk)));
}

#[test]
fn a_start_over_is_refused_for_an_import_that_is_over_damaged_or_already_a_start_over() {
    for end in [ImportStatus::Complete, ImportStatus::Forgotten] {
        let mut i = base();
        i.s.catalog.apply(Op::ImportStatus { import: i.id, status: end }).unwrap();
        assert_eq!(i.s.begin_start_over(i.id, true).err(), Some(StartOverRefusal::Ended(end)));
        assert_eq!(i.s.continue_start_over(i.id).err(), Some(StartOverRefusal::Ended(end)));
    }
    // damaged: Forget is the way out
    let i = base();
    let (dir, id) = (i.dir, i.id);
    let mut s = i.s;
    s.persist().unwrap();
    drop(s);
    damage_chunk(&dir, id, 0);
    let mut s = reopen(&dir);
    assert_eq!(s.begin_start_over(id, true).err(), Some(StartOverRefusal::Damaged));
    assert_eq!(s.continue_start_over(id).err(), Some(StartOverRefusal::Damaged));
    // a start over that was begun: its own entry continues it, the other refuses
    let mut i = base();
    let mut run = i.s.begin_start_over(i.id, true).unwrap();
    for _ in 0..3 {
        run.step(&mut i.s, TurnHost::Frame);
    }
    drop(run);
    assert_eq!(i.s.catalog.import(i.id).unwrap().header.kind, ImportKind::StartOver);
    assert_eq!(i.s.begin_start_over(i.id, true).err(), Some(StartOverRefusal::AlreadyStartOver));
    // and Continue of an import refuses it, typed
    assert_eq!(i.s.continue_import(i.id, continue_source(true), RunOptions::default()).err(), Some(ContinueRefusal::StartOver));
    // a new import is refused while it is unfinished, and names it
    match i.s.begin_import(begin_source(false), RunOptions::default()) {
        Err(BeginRefusal::Unfinished(b)) => assert_eq!((b.len(), b[0].kind), (1, ImportKind::StartOver)),
        other => panic!("{:?}", other.err()),
    }
    let ended = go_on(&mut i.s, i.id, 3);
    assert_eq!(ended.end, End::Complete);
    assert_eq!(dump(&i.s.catalog), i.was);
}

// ---- a group that does not unpack

fn updated(tag: &str) -> (lcc_testkit::TempDir, Session, Crafted, Src) {
    let src = Src::masters(120, 0);
    let before = Before { masters: src.masters.iter().map(|m| (m.id, Was::Different)).collect(), existing_album: None };
    let (dir, mut s) = library(tag, &src, &before);
    let c = craft_updates(&mut s, &src, &[50, 49, 21], Some((1, Garble::Bytes)));
    (dir, s, c, src)
}

#[test]
fn a_group_that_does_not_unpack_restores_nothing_of_it_keeps_the_record_and_fails_the_same_way_again() {
    let (dir, mut s, c, src) = updated("garbled");
    let imported_state = dump(&s.catalog);
    let ended = start_over(&mut s, c.id, 30);
    assert_eq!((ended.end.clone(), ended.status), (End::Failed(FailKind::Internal), StatusWritten::Written), "{ended:?}");
    // the first group (photos 0..50) is back as it was, the second and the third are not touched
    for (k, id) in c.photos.iter().enumerate() {
        let now = live(&s, *id);
        let was = c.was.photos.iter().find(|p| p.id == *id).unwrap();
        if k < 50 {
            assert_eq!(&now, was, "photo {k}: an earlier group stays restored");
        } else {
            assert_eq!(now, *imported_state.photos.iter().find(|p| p.id == *id).unwrap(), "photo {k}: nothing of the group is restored");
        }
    }
    assert_eq!(ended.counts.photos_restored, 50);
    // the record is kept, whole, with the cursor at the group
    let rec = s.catalog.import(c.id).expect("the record is kept");
    assert_eq!(rec.header.status, ImportStatus::Failed(FailKind::Internal));
    assert_eq!(rec.header.cursor, Cursor::RestorePhotos { chunk: 0, index: 50 });
    assert_eq!(rec.before[&0].groups.len(), 3);
    // Continue fails the same way, and changes nothing
    let again = go_on(&mut s, c.id, 30);
    assert_eq!(again.end, End::Failed(FailKind::Internal));
    assert_eq!(again.counts.photos_restored, 0);
    assert_eq!(s.catalog.import(c.id).unwrap().header.cursor, Cursor::RestorePhotos { chunk: 0, index: 50 });
    // and after a restart
    drop(s);
    let mut s = reopen(&dir);
    assert_eq!(go_on(&mut s, c.id, 30).end, End::Failed(FailKind::Internal));
    // Forget is the way out, and says what was left
    match s.forget_import(c.id, TurnHost::Frame) {
        ForgetOutcome::Forgotten(f) => {
            let left = f.left.expect("a start over says what it did");
            assert_eq!((left.photos_restore_passed, left.photos_not_restored), (50, 70), "{left:?}");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(s.catalog.import(c.id).unwrap().header.status, ImportStatus::Forgotten);
    let _ = src;
}

#[test]
fn a_group_whose_photos_are_not_the_ones_it_names_does_not_restore_either() {
    let src = Src::masters(60, 0);
    let before = Before { masters: src.masters.iter().map(|m| (m.id, Was::Different)).collect(), existing_album: None };
    let (_dir, mut s) = library("ids-differ", &src, &before);
    let c = craft_updates(&mut s, &src, &[30, 30], Some((1, Garble::Ids)));
    let ended = start_over(&mut s, c.id, 40);
    assert_eq!(ended.end, End::Failed(FailKind::Internal), "{ended:?}");
    assert_eq!(ended.counts.photos_restored, 30, "the first group was restored, nothing of the second");
    assert_eq!(s.catalog.import(c.id).unwrap().header.cursor, Cursor::RestorePhotos { chunk: 0, index: 30 });
}

// ---- a refused op, and every outcome of a turn

#[test]
fn a_turn_the_catalog_refuses_ends_failed_with_the_record_kept() {
    // (no record the importer writes makes the catalog refuse a start over's op: the import is ended under it, as another
    // writer of the library could, so that the chunk that moves the cursor is refused)
    let mut i = base();
    let mut run = i.s.begin_start_over(i.id, true).unwrap();
    run.set_turn_rows(2);
    for _ in 0..3 {
        assert!(!matches!(run.step(&mut i.s, TurnHost::Frame), OverStep::Ended(_)));
    }
    let landed = dump(&i.s.catalog);
    i.s.catalog.apply(Op::ImportStatus { import: i.id, status: ImportStatus::Forgotten }).unwrap();
    let ended = over_finish(&mut i.s, &mut run);
    assert_eq!(ended.end, End::Failed(FailKind::Internal));
    assert_eq!(ended.status, StatusWritten::NotWritten, "the status cannot be changed either");
    assert_eq!(dump(&i.s.catalog), landed, "nothing was applied");
    assert!(i.s.catalog.import(i.id).is_some(), "the record is kept");
    assert!(!i.s.import_active());
}

#[test]
fn a_panic_in_the_plan_of_a_turn_ends_the_start_over_failed_and_it_goes_on_after() {
    let t = {
        let (src, before) = mixed();
        imported("plan-panics", &src, &before, true, 4).closed()
    };
    let (_dir, mut s) = t.open("plan-panics");
    let mut run = s.begin_start_over(t.id, true).unwrap();
    run.set_turn_rows(3);
    fault::arm_point("startover.plan", 2, Action::Panic);
    let ended = over_finish(&mut s, &mut run);
    fault::disarm_points();
    assert_eq!((ended.end, ended.status), (End::Failed(FailKind::Internal), StatusWritten::Written));
    assert!(!s.is_torn(), "the plan only reads");
    assert_eq!(go_on(&mut s, t.id, 3).end, End::Complete);
    assert_eq!(dump(&s.catalog), t.was);
}

#[test]
fn a_turn_that_is_not_durable_ends_failed_with_the_kind_of_the_error_and_a_later_run_goes_on() {
    let t = {
        let (src, before) = mixed();
        imported("not-durable", &src, &before, true, 4).closed()
    };
    for (nth, action, kind) in
        [(0usize, Action::Full, FailKind::DiskFull), (3, Action::Fail, FailKind::LogWriteFailed), (7, Action::Full, FailKind::DiskFull)]
    {
        let (dir, mut s) = t.open(&format!("nd-{nth}"));
        let mut run = s.begin_start_over(t.id, true).unwrap();
        run.set_turn_rows(3);
        fault::arm_point("checkpoint.before-commit", nth, action);
        let ended = over_finish(&mut s, &mut run);
        fault::disarm_points();
        assert_eq!((ended.end.clone(), ended.status), (End::Failed(kind), StatusWritten::Written), "{nth}: {ended:?}");
        assert_eq!(s.catalog.import(t.id).unwrap().header.status, ImportStatus::Failed(kind));
        assert!(!s.import_active(), "the run let go of the library when it ended");
        drop(run);
        drop(s);
        let mut s = reopen(&dir);
        assert_eq!(go_on(&mut s, t.id, 3).end, End::Complete, "{nth}");
        assert_eq!(dump(&s.catalog), t.was, "{nth}");
    }
}

#[test]
fn an_ending_that_is_not_durable_ends_failed_and_writes_no_status() {
    let t = {
        let (src, before) = mixed();
        imported("nd-end", &src, &before, true, 4).closed()
    };
    let last = {
        let (_d, mut s) = t.open("nd-end-count");
        let mut run = s.begin_start_over(t.id, true).unwrap();
        run.set_turn_rows(3);
        fault::start_listing();
        over_finish(&mut s, &mut run);
        fault::take_passed().iter().filter(|p| **p == "checkpoint.before-commit").count() - 1
    };
    for action in [Action::Full, Action::Fail] {
        let (dir, mut s) = t.open(&format!("nd-end-{action:?}"));
        let mut run = s.begin_start_over(t.id, true).unwrap();
        run.set_turn_rows(3);
        fault::arm_point("checkpoint.before-commit", last, action);
        let ended = over_finish(&mut s, &mut run);
        fault::disarm_points();
        assert!(matches!(ended.end, End::Failed(FailKind::DiskFull | FailKind::LogWriteFailed)), "{action:?}: {ended:?}");
        assert_eq!(ended.status, StatusWritten::NotWritten);
        // (no `Failed` status over a record that no longer has its before-images: it is gone in memory, as the ending left it)
        assert!(s.catalog.import(t.id).is_none());
        drop(run);
        drop(s);
        // after a restart: the finished state, or the one before it, which Continue finishes
        let mut s = reopen(&dir);
        if s.catalog.import(t.id).is_some() {
            assert_eq!(go_on(&mut s, t.id, 3).end, End::Complete);
        }
        assert_eq!(dump(&s.catalog), t.was);
    }
}

#[test]
fn a_tear_in_a_turn_ends_torn_and_nothing_is_written() {
    let t = {
        let (src, before) = mixed();
        imported("tear", &src, &before, true, 4).closed()
    };
    for turns_before in [1usize, 4, 9] {
        let (_dir, mut s) = t.open(&format!("tear-{turns_before}"));
        let mut run = s.begin_start_over(t.id, true).unwrap();
        run.set_turn_rows(3);
        for _ in 0..turns_before {
            assert!(!matches!(run.step(&mut s, TurnHost::Frame), OverStep::Ended(_)));
        }
        let landed = dump(&s.catalog);
        fault::arm(fault::Fault::PanicInApply);
        let ended = over_finish(&mut s, &mut run);
        fault::disarm();
        let End::Torn(Torn { landed: durable, reopened }) = &ended.end else { panic!("{ended:?}") };
        assert_eq!((ended.status, *durable, reopened.is_some()), (StatusWritten::NotWritten, false, true), "{turns_before}");
        // the library was opened again from what is on disk: what landed before, and no trace of the turn
        assert_eq!(dump(&s.catalog), landed, "{turns_before}");
        assert!(!s.import_active());
        assert_eq!(go_on(&mut s, t.id, 3).end, End::Complete, "{turns_before}");
        assert_eq!(dump(&s.catalog), t.was, "{turns_before}");
    }
}

#[test]
fn a_turn_that_cannot_make_ready_ends_failed_with_the_kind_and_nothing_applied() {
    let t = {
        let (src, before) = mixed();
        imported("not-ready", &src, &before, true, 4).closed()
    };
    for (action, kind) in [(Action::Full, FailKind::DiskFull), (Action::Fail, FailKind::LogWriteFailed)] {
        let (_dir, mut s) = t.open(&format!("ready-{action:?}"));
        let mut run = s.begin_start_over(t.id, true).unwrap();
        run.set_turn_rows(3);
        for _ in 0..3 {
            run.step(&mut s, TurnHost::Frame);
        }
        let landed = dump(&s.catalog);
        fault::arm_point("turn.before-persist", 0, action);
        let ended = over_finish(&mut s, &mut run);
        fault::disarm_points();
        assert_eq!((ended.end, ended.status), (End::Failed(kind), StatusWritten::Written), "{action:?}");
        assert_eq!(dump(&s.catalog), landed, "nothing of the turn was applied");
    }
}

#[test]
fn the_library_closed_under_a_start_over_ends_it_as_interrupted_and_writes_nothing() {
    let t = {
        let (src, before) = mixed();
        imported("closed-under", &src, &before, true, 4).closed()
    };
    let (dir, mut s) = t.open("closed-under");
    let mut run = s.begin_start_over(t.id, true).unwrap();
    run.set_turn_rows(3);
    for _ in 0..4 {
        run.step(&mut s, TurnHost::Frame);
    }
    s.close_library().unwrap();
    let ended = over_finish(&mut s, &mut run);
    assert_eq!((ended.end, ended.status), (End::Interrupted, StatusWritten::NotWritten));
    drop(run);
    drop(s);
    let mut s = reopen(&dir);
    assert_eq!(s.unfinished_imports().iter().map(|b| b.state).collect::<Vec<_>>(), [crate::import_run::ImportState::Interrupted]);
    assert_eq!(go_on(&mut s, t.id, 3).end, End::Complete);
    assert_eq!(dump(&s.catalog), t.was);
}

#[test]
fn nothing_else_replaces_the_library_while_a_start_over_lives() {
    let t = {
        let (src, before) = mixed();
        imported("holds", &src, &before, true, 4).closed()
    };
    let (_dir, mut s) = t.open("holds");
    let run = s.begin_start_over(t.id, true).unwrap();
    let other = lcc_testkit::TempDir::new("ir-over-other");
    assert!(s.open_library(&other, false).is_err(), "a library switch is refused");
    assert!(s.begin_import(begin_source(false), RunOptions::default()).is_err(), "and a second import");
    drop(run);
    assert!(s.open_library(&other, false).is_ok());
}

#[test]
fn a_start_over_writes_no_exceptions_file_whatever_way_it_ends() {
    let t = {
        let (src, before) = mixed();
        imported("no-file", &src, &before, true, 4).closed()
    };
    let file = |s: &Session| exceptions_path(s.catalog_dir().unwrap(), t.id);
    for how in ["complete", "cancelled", "failed"] {
        let (_dir, mut s) = t.open(&format!("no-file-{how}"));
        // (the import's own cancel made one: it is taken away, and none is made again)
        let _ = std::fs::remove_file(file(&s));
        let mut run = s.begin_start_over(t.id, true).unwrap();
        run.set_turn_rows(3);
        match how {
            "cancelled" => run.cancel(),
            "failed" => fault::arm_point("checkpoint.before-commit", 4, Action::Fail),
            _ => {}
        }
        let ended = over_finish(&mut s, &mut run);
        fault::disarm_points();
        assert_eq!(matches!(ended.end, End::Complete), how == "complete", "{how}: {ended:?}");
        assert!(!file(&s).exists(), "{how}: a start over makes no exceptions file");
    }
}

// ---- the shared store's profile renames

#[test]
fn a_restored_record_names_the_profile_the_shared_store_renamed_it_to_if_the_store_did_so_after_the_import_began() {
    let root = lcc_testkit::TempDir::new("ir-over-store");
    let (store, lib) = (root.join("store"), root.join("lib"));
    let src = Src::masters(6, 0);
    let before = Before { masters: src.masters.iter().map(|m| (m.id, Was::Different)).collect(), existing_album: None };
    // (the import began at 2026-12-22T10:00:00, read as UTC. When the library was merged, and what a restored photo is to name.)
    const AFTER: &str = "2026-12-22T10:00:01";
    let cases = [
        (true, Some(AFTER), "lut:new"),
        (true, None, "lut:old"),
        (false, Some(AFTER), "lut:old"),
        // merged before the import began: "lut:old" of the before-image is the store's own profile, which has kept that id
        (true, Some("2026-12-22T09:59:59"), "lut:old"),
        (true, Some("2026-12-22T10:00:00"), "lut:old"),
        // times with a zone are compared as times, not as text
        (true, Some("2026-12-22T09:00:00-05:00"), "lut:new"),
        (true, Some("2026-12-22T11:00:00+05:00"), "lut:old"),
        // a time that cannot be read: the record comes back as it was
        (true, Some(""), "lut:old"),
    ];
    for (k, (uses_store, merged_at, want)) in cases.into_iter().enumerate() {
        let tag = format!("profile-{k}-{uses_store}");
        let lib = lib.join(&tag);
        let mut s = Session::new().with_app_store(&store);
        s.open_library(&lib, false).unwrap();
        seed_library(&mut s, &src, &before);
        // (the photos name a profile of the library's own, as they did when the import began)
        let ids: Vec<PhotoId> = src.masters.iter().map(|m| master(&s, &src, m.id)).collect();
        let ops: Vec<Op> = ids
            .iter()
            .map(|id| {
                let mut d = (*s.catalog.photo(*id).unwrap().develop).clone();
                d.profile.id = "lut:old".into();
                Op::SetDevelop { id: *id, settings: std::sync::Arc::new(d), label: String::new(), edited: None }
            })
            .collect();
        s.commit("profile", Op::Batch { ops }).unwrap();
        let c = craft_updates(&mut s, &src, &[6], None);
        assert!(s.uses_app_store(), "{tag}: a library opened with a store uses it");
        if !uses_store {
            s.store_use_library(true).unwrap();
            assert!(!s.uses_app_store());
        }
        if let Some(at_time) = merged_at {
            // (the store gave the profile of this library a new id when the library was merged into it; the photos moved, once)
            let here = s.library.as_ref().unwrap().dir.clone();
            let merged = &mut s.app_store.as_mut().unwrap().merged;
            let at = merged.iter().position(|m| crate::app_store::same_path(std::path::Path::new(&m.library), &here));
            if at.is_none() {
                merged.push(crate::app_store::Merged { library: here.to_string_lossy().to_string(), ..Default::default() });
            }
            let record = merged.iter_mut().find(|m| crate::app_store::same_path(std::path::Path::new(&m.library), &here)).expect("a record");
            record.remap = [("lut:old".to_string(), "lut:new".to_string())].into();
            record.remapped = true;
            record.at = at_time.to_string();
        }
        let ended = start_over(&mut s, c.id, 4);
        assert_eq!(ended.end, End::Complete, "{tag}");
        // (a photo that comes back with the profile under its new id is put back, not one that changed since)
        assert_eq!(ended.result.map(|r| (r.restored, r.kept_changed_since)), Some((6, 0)), "{tag}: merged at {merged_at:?}");
        for id in &ids {
            assert_eq!(live(&s, *id).develop.profile.id, want, "{tag}: merged at {merged_at:?}");
        }
        // everything but the profile id is as it was
        let mut now = dump(&s.catalog);
        for p in &mut now.photos {
            if ids.contains(&p.id) {
                std::sync::Arc::make_mut(&mut p.develop).profile.id = "lut:old".into();
            }
        }
        assert_eq!(now, c.was, "{tag}");
    }
}

fn live(s: &Session, id: PhotoId) -> lcc_catalog::Photo {
    (**s.catalog.photo(id).unwrap()).clone()
}

/// A library whose newest rows are lost, with the before-image that belongs to them still there: nothing says how the import left
/// the photo, so nobody can tell whether it has changed since, and it stays as it is.
#[test]
fn a_before_image_whose_photo_has_no_row_is_not_put_back() {
    let src = Src::masters(2, 0);
    let before = Before { masters: src.masters.iter().map(|m| (m.id, Was::Different)).collect(), existing_album: None };
    let (dir, mut s) = library("no-row", &src, &before);
    let mut run = s.begin_import(begin_source(true), RunOptions::default()).unwrap();
    run.set_chunk_rows(1);
    let id = run.import();
    let mut synth = Synth::new(src.clone());
    while s.catalog.import(id).is_none_or(|r| r.before.len() < 2) {
        assert!(!matches!(run.step(&mut s, TurnHost::Frame, &mut synth), Step::Ended(_)));
    }
    drop(run);
    let photos = [10, 20].map(|m| master(&s, &src, m));
    s.commit("Rate", Op::SetRating { id: photos[1], rating: 5 }).unwrap();
    s.close_library().unwrap();
    drop(s);
    {
        let table: redb::TableDefinition<(u128, u64), &[u8]> = redb::TableDefinition::new("import_chunk");
        let db = redb::Database::open(dir.join(lcc_catalog::library_files::DB_FILE)).unwrap();
        let w = db.begin_write().unwrap();
        assert!(w.open_table(table).unwrap().remove((id.0, 1u64)).unwrap().is_some());
        w.commit().unwrap();
    }
    let mut s = reopen(&dir);
    assert!(!s.catalog.import_is_damaged(id), "nothing tells that the last rows are missing");
    let ended = start_over(&mut s, id, 10);
    assert_eq!((ended.end, ended.counts.photos_restored), (End::Complete, 1));
    assert_eq!(ended.result.unwrap().kept_changed_since, 1);
    assert_eq!(s.catalog.photo(photos[0]).unwrap().meta.title, "User's title");
    let kept = s.catalog.photo(photos[1]).unwrap();
    assert_eq!((kept.meta.title.as_str(), kept.rating), ("Title 2", 5));
}
