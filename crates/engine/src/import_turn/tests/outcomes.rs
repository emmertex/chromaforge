//! A chunk that lands, one that is refused, the waits, and what the session's caches and lists look like after a chunk.

use lcc_catalog::imports::{ImportStatus, Phase};
use lcc_catalog::{Op, PhotoId};
use serde_json::json;

use super::*;
use crate::{Selection, import_turn::Torn};

#[test]
fn a_chunk_that_lands_is_whole_after_a_reopen_and_the_log_holds_nothing_of_it() {
    let (dir, mut s) = env("lands");
    let before = dump(&s);
    let run = s.begin_import_run().unwrap();
    assert_eq!(run_chunk(&mut s, &run, TurnHost::Frame, &first_chunk()), TurnOutcome::Landed);
    assert_eq!(run_chunk(&mut s, &run, TurnHost::Frame, &second_chunk()), TurnOutcome::Landed);
    let after = dump(&s);
    assert_ne!(after, before);
    // nothing of it was queued or logged: the checkpoints saved it
    assert!(s.pending_log.is_empty());
    let lib = s.library.as_ref().unwrap();
    assert_eq!((lib.journal.log_records(), lib.journal.lost()), (0, 0));
    assert!(std::fs::metadata(dir.join(lcc_catalog::journal::LOG)).map_or(true, |m| m.len() == 0), "the log holds nothing of a chunk");
    drop(run);
    drop(s); // a crash: nothing is closed

    let s = reopen(&dir);
    assert_eq!(dump(&s), after, "every record, row and before-image is there");
    let rec = s.catalog.import(IMP).unwrap();
    assert_eq!(rec.chunks.len(), 2);
    assert_eq!(rec.header.status, ImportStatus::Running);
    assert_eq!(rec.header.cursor, Cursor::Masters { after: Some(20) });
    for row in rec.chunks.values().flat_map(|c| c.photos.iter()) {
        let live = s.catalog.photo(row.photo.unwrap()).unwrap();
        assert_eq!(lcc_catalog::record::fp(live).unwrap(), row.fp.unwrap(), "fp of photo {:?} read back is the stored one", row.photo);
    }
    // the before-image of the updated photo is the record as it was
    let group = &rec.before[&0].groups[0];
    let old = crate::before_group::unpack_group(group).unwrap();
    assert_eq!((old.len(), old[0].id, old[0].rating), (1, PhotoId(3), 0));
    assert_eq!(s.catalog.photo(PhotoId(3)).unwrap().rating, 4);
    assert_eq!(rec.before[&0].albums, vec![(AlbumId(1), vec![PhotoId(4)])]);
    assert_eq!(s.catalog.album(AlbumId(1)).unwrap().photos, vec![PhotoId(1), PhotoId(2), PhotoId(4)]);
}

#[test]
fn a_refused_chunk_leaves_the_records_as_they_were_and_a_later_one_lands() {
    let (_dir, mut s) = env("refused");
    let before = dump(&s);
    let run = s.begin_import_run().unwrap();
    // an add of a photo that is there: the catalog refuses it, half way through the batch
    let bad = Chunk { first: true, after: 5, adds: vec![102, 3], ..Default::default() };
    let out = run_chunk(&mut s, &run, TurnHost::Frame, &bad);
    assert!(matches!(out, TurnOutcome::Refused(Refusal::Rejected(_))), "{out:?}");
    assert_eq!(dump(&s), before, "the batch was rolled back, and nothing is the import's");
    assert!(!s.is_torn());
    // the closure that binds can refuse too
    let out = s.chunk_turn(&run, TurnHost::Frame, |_| Err(lcc_catalog::CatalogError::NoPhoto(PhotoId(9))));
    assert_eq!(out, TurnOutcome::Refused(Refusal::Rejected(lcc_catalog::CatalogError::NoPhoto(PhotoId(9)))));
    assert_eq!(dump(&s), before);
    assert_eq!(run_chunk(&mut s, &run, TurnHost::Frame, &first_chunk()), TurnOutcome::Landed);
}

#[test]
fn queued_changes_are_saved_first_and_are_not_counted_as_the_chunks() {
    let (dir, mut s) = env("ready");
    let run = s.begin_import_run().unwrap();
    s.commit("rate", Op::SetRating { id: PhotoId(5), rating: 2 }).unwrap();
    assert_eq!(s.pending_log.len(), 1);
    assert_eq!(run_chunk(&mut s, &run, TurnHost::Frame, &first_chunk()), TurnOutcome::Landed);
    let lib = s.library.as_ref().unwrap();
    assert_eq!(lib.journal.seq(), lib.journal.snapshot_seq(), "every change, the edit's and the chunk's, is in the checkpoint");
    let after = dump(&s);
    drop(run);
    drop(s);
    let s = reopen(&dir);
    assert_eq!(dump(&s), after);
    assert_eq!(s.catalog.photo(PhotoId(5)).unwrap().rating, 2, "the edit is there once, and the log does not replay it again");
}

#[test]
fn the_turn_waits_for_a_backup_an_interaction_and_another_command_and_does_nothing() {
    let (dir, mut s) = env("waits");
    let before = dump(&s);
    let run = s.begin_import_run().unwrap();
    let c = first_chunk();

    s.selection = Selection::single(PhotoId(1));
    s.begin_interaction("drag").unwrap();
    assert_eq!(run_chunk(&mut s, &run, TurnHost::Frame, &c), TurnOutcome::Wait(Wait::Interaction));
    s.end_interaction().unwrap();

    let root = dir.join("bk");
    s.hold_backup_start(true);
    s.start_backup(Some(&root), lcc_catalog::manifest::Reason::Manual).unwrap();
    assert_eq!(run_chunk(&mut s, &run, TurnHost::Frame, &c), TurnOutcome::Wait(Wait::Backup));
    s.hold_backup_start(false);
    s.cancel_backup();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while s.poll_backup().is_none() {
        assert!(std::time::Instant::now() < until);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }

    // another command runs: the frame loop's turn waits; the import's own command's turn goes on
    let mut out = None;
    s.execute_fn("test.other", |s| {
        out = Some(run_chunk(s, &run, TurnHost::Frame, &c));
        Ok(json!(null))
    })
    .unwrap();
    assert_eq!(out, Some(TurnOutcome::Wait(Wait::OtherCommand)));
    assert!(s.catalog.imports().is_empty(), "nothing was done by any of the waits");
    assert_eq!(dump(&s), before);
    let mut out = None;
    s.execute_fn("test.import", |s| {
        out = Some(run_chunk(s, &run, TurnHost::OwnCommand, &c));
        Ok(json!(null))
    })
    .unwrap();
    assert_eq!(out, Some(TurnOutcome::Landed));
}

#[test]
fn a_logged_status_is_queued_and_with_a_checkpoint_it_is_in_the_store() {
    let (dir, mut s) = env("status");
    let run = s.begin_import_run().unwrap();
    assert_eq!(run_chunk(&mut s, &run, TurnHost::Frame, &first_chunk()), TurnOutcome::Landed);
    assert_eq!(s.set_import_status(&run, TurnHost::Frame, IMP, ImportStatus::Cancelled, false), TurnOutcome::Queued);
    assert_eq!(s.pending_log.len(), 1, "logged like any op");
    s.persist().unwrap();
    assert_eq!(s.set_import_status(&run, TurnHost::Frame, IMP, ImportStatus::Running, true), TurnOutcome::Landed);
    assert_eq!(s.library.as_ref().unwrap().journal.log_records(), 0, "the checkpoint holds it");
    // a status that ends the import is not a logged one
    let out = s.set_import_status(&run, TurnHost::Frame, IMP, ImportStatus::Complete, false);
    assert!(matches!(out, TurnOutcome::Refused(Refusal::Rejected(_))), "{out:?}");
    // an import that is not there
    let out = s.set_import_status(&run, TurnHost::Frame, ImportId(7), ImportStatus::Cancelled, false);
    assert!(matches!(out, TurnOutcome::Refused(Refusal::Rejected(_))), "{out:?}");
    drop(run);
    drop(s);
    let s = reopen(&dir);
    assert_eq!(s.catalog.import(IMP).unwrap().header.status, ImportStatus::Running);
    assert_eq!(s.catalog.import(IMP).unwrap().header.cursor.phase(), Phase::Masters);
}

/// The ops of a chunk without its journal op, for the same changes made by `commit`.
fn without_chunk(op: Op) -> Op {
    let Op::Batch { ops } = op else { panic!("a batch") };
    Op::Batch { ops: ops.into_iter().skip(1).collect() }
}

#[test]
fn the_lists_and_caches_after_a_chunk_are_those_of_the_same_ops_committed() {
    let c = Chunk { first: true, after: 7, adds: vec![101, 102], updates: vec![3, 4], members: vec![5], new_album: true };
    let (_d1, mut a) = env("same-a");
    let (_d2, mut b) = env("same-b");
    for s in [&mut a, &mut b] {
        s.selection = Selection { ids: vec![PhotoId(3), PhotoId(4)], active: Some(PhotoId(3)) };
        s.visible();
    }
    let run = a.begin_import_run().unwrap();
    assert_eq!(run_chunk(&mut a, &run, TurnHost::Frame, &c), TurnOutcome::Landed);
    let op = without_chunk(build(&b.catalog, &c));
    b.commit("same", op).unwrap();

    assert_eq!(a.visible().to_vec(), b.visible().to_vec());
    assert_eq!(a.visible().to_vec(), a.visible_in_full(), "the list that followed the chunk is the list worked out from every photo");
    assert_eq!(a.selection.ids, b.selection.ids);
    assert_eq!(a.selection.active, b.selection.active);
    let (da, db) = (dump(&a), dump(&b));
    assert_eq!((da.photos, da.albums), (db.photos, db.albums));
    assert_eq!(a.catalog.len(), b.catalog.len());
    assert_eq!(a.catalog.next_photo_id(), b.catalog.next_photo_id());
    // and a chunk is no undo step, as the commit is
    assert!(a.undo.is_empty() && !b.undo.is_empty());
}

#[test]
fn a_photo_a_chunk_removes_leaves_the_selection() {
    let (_d, mut s) = env("gone");
    s.selection = Selection { ids: vec![PhotoId(2), PhotoId(5)], active: Some(PhotoId(5)) };
    let run = s.begin_import_run().unwrap();
    let out = s.chunk_turn(&run, TurnHost::Frame, |cat| {
        let Op::Batch { mut ops } = build(cat, &first_chunk()) else { panic!() };
        ops.push(Op::RemovePhoto { id: PhotoId(5) });
        Ok(Op::Batch { ops })
    });
    assert_eq!(out, TurnOutcome::Landed);
    assert_eq!((s.selection.ids.clone(), s.selection.active), (vec![PhotoId(2)], Some(PhotoId(2))));
}

#[test]
fn follow_ups_are_asked_from_the_photos_of_the_rows_and_again_for_the_whole_import() {
    let (_d, mut s) = env("follow");
    s.upright_jobs.background = true;
    let run = s.begin_import_run().unwrap();
    let c = Chunk { first: true, after: 7, adds: vec![101, 102], updates: vec![3], ..Default::default() };
    let out = s.chunk_turn(&run, TurnHost::Frame, |cat| {
        let Op::Batch { mut ops } = build(cat, &c) else { panic!() };
        // the photos of the rows have an automatic Upright mode and no correction; the chunk holds no `SetDevelop`
        for op in &mut ops {
            if let Op::AddPhoto { photo } = op {
                let mut d = lcc_develop::DevelopSettings::default();
                d.geometry.upright = lcc_develop::Upright::Auto;
                photo.develop = Arc::new(d);
            }
        }
        Ok(Op::Batch { ops })
    });
    assert_eq!(out, TurnOutcome::Landed);
    assert_eq!(s.upright_jobs.pending(), 2, "both added photos were queued, and the updated one has nothing to find");
    // a whole import again: the photos already waiting are passed over
    s.follow_ups_for_import(IMP);
    assert_eq!(s.upright_jobs.pending(), 2);
    // nothing of it is in the journal's rows' way: a queued op would be counted by the next checkpoint
    assert!(s.pending_log.is_empty());
}

#[test]
fn a_panic_in_the_apply_ends_in_the_catalog_being_torn_and_the_library_opened_again() {
    let (dir, mut s) = env("panic-apply");
    let before = dump(&s);
    let run = s.begin_import_run().unwrap();
    fault::disarm();
    lcc_catalog::fault::arm(lcc_catalog::fault::Fault::PanicInApply);
    let out = run_chunk(&mut s, &run, TurnHost::Frame, &first_chunk());
    fault::disarm();
    let TurnOutcome::Torn(Torn { landed: false, reopened: Some(crate::torn::TornEnd::Reopened) }) = out else { panic!("{out:?}") };
    assert!(!s.is_torn());
    assert_eq!(dump(&s), before, "the library is what the disk held");
    assert!(!s.import_active() && !run.is_current(&s), "the run ended with the reopen");
    // the import reads as interrupted: its next turn is refused
    assert_eq!(run_chunk(&mut s, &run, TurnHost::Frame, &first_chunk()), TurnOutcome::Refused(Refusal::NotRunning));
    drop(s);
    assert_eq!(dump(&reopen(&dir)), before);
}

#[test]
fn a_batch_that_cannot_take_itself_back_ends_the_same_way_inside_a_command_and_the_reopen_comes_at_its_end() {
    let (dir, mut s) = env("torn-in-command");
    let before = dump(&s);
    let run = s.begin_import_run().unwrap();
    let bad = Chunk { first: true, after: 5, adds: vec![102, 3], ..Default::default() };
    lcc_catalog::fault::arm(lcc_catalog::fault::Fault::RollbackFails);
    let mut out = None;
    let r = s.execute_fn("test.import", |s| {
        out = Some(run_chunk(s, &run, TurnHost::OwnCommand, &bad));
        Ok(json!(null))
    });
    fault::disarm();
    assert!(matches!(out, Some(TurnOutcome::Torn(Torn { landed: false, reopened: None }))), "{out:?}");
    assert!(matches!(r, Err(crate::EngineError::LibraryTorn { .. })), "the command that hit it fails: {r:?}");
    assert!(!s.is_torn() && !s.import_active());
    assert_eq!(dump(&s), before);
    drop(s);
    assert_eq!(dump(&reopen(&dir)), before);
}
