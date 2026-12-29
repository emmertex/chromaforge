//! Beginning and continuing: every typed refusal, and what goes on.

use lcc_catalog::imports::{BeforeChunk, ChunkRows, ExceptionChunk, ImportChunk, ImportKind, Packed, SourceStamp, WalStamp};

use super::*;
use crate::import_run::{BeginRefusal, Blocking, Cannot, ContinueRefusal, ImportState, SourceChanged};

/// An import of `Src::small()` that has run `steps` steps and is then let go of (a crash), in a library of its own.
fn stopped_after(tag: &str, steps: usize) -> (lcc_testkit::TempDir, Session, ImportId) {
    let (src, before) = mixed();
    let (dir, mut s) = library(tag, &src, &before);
    let mut run = s.begin_import(begin_source(true), RunOptions::default()).unwrap();
    run.set_chunk_rows(4);
    let mut synth = Synth::new(src);
    for _ in 0..steps {
        run.step(&mut s, TurnHost::Frame, &mut synth);
    }
    let id = run.import();
    drop(run);
    (dir, s, id)
}

/// The imports that stand in the way of a new one.
fn blocking(s: &mut Session) -> Vec<Blocking> {
    match s.begin_import(begin_source(false), RunOptions::default()) {
        Err(BeginRefusal::Unfinished(b)) => b,
        Err(other) => panic!("{other:?}"),
        Ok(_) => panic!("an import began"),
    }
}

/// A chunk value of the import that cannot be read, written into the store of a library that is closed.
fn damage_a_chunk(dir: &lcc_testkit::TempDir, import: ImportId) {
    let table: redb::TableDefinition<(u128, u64), &[u8]> = redb::TableDefinition::new("import_chunk");
    let db = redb::Database::open(dir.join(lcc_catalog::library_files::DB_FILE)).unwrap();
    let w = db.begin_write().unwrap();
    w.open_table(table).unwrap().insert((import.0, 0u64), b"{\"damaged\":".as_slice()).unwrap();
    w.commit().unwrap();
}

#[test]
fn a_new_import_is_refused_while_another_is_running_cancelled_failed_or_damaged_and_names_it() {
    // interrupted: stored as running, nothing works on it
    let (dir, mut s, id) = stopped_after("refuse-interrupted", 1);
    let want = |state| vec![Blocking { import: id, source: "/lr/cat.lrcat".into(), kind: ImportKind::Import, state, ordinal: 0 }];
    assert_eq!(blocking(&mut s), want(ImportState::Interrupted));
    drop(s);
    let mut s2 = reopen(&dir);
    assert_eq!(blocking(&mut s2), want(ImportState::Interrupted), "also after a reopen");
    // cancelled
    let (src, before) = mixed();
    let mut run = s2.continue_import(id, continue_source(true), RunOptions::default()).unwrap();
    run.set_chunk_rows(4);
    run.cancel();
    let mut synth = Synth::new(src.clone());
    assert_eq!(finish(&mut s2, &mut run, &mut synth).end, End::Cancelled);
    assert_eq!(blocking(&mut s2), want(ImportState::Cancelled));
    // failed
    let mut bad = src.clone();
    bad.master_mut(70).poison = true;
    let mut run = s2.continue_import(id, continue_source(true), RunOptions::default()).unwrap();
    run.set_chunk_rows(4);
    assert_eq!(finish(&mut s2, &mut run, &mut Synth::new(bad)).end, End::Failed(FailKind::RecordRejected));
    assert_eq!(blocking(&mut s2), want(ImportState::Failed(FailKind::RecordRejected)));
    // damaged wins over what it was
    drop(run);
    drop(s2);
    damage_a_chunk(&dir, id);
    let mut s3 = reopen(&dir);
    assert_eq!(blocking(&mut s3), want(ImportState::Damaged));
    // complete, and forgotten, do not block
    let (_d, mut s, id) = stopped_after("refuse-complete", 2);
    let mut run = s.continue_import(id, continue_source(true), RunOptions::default()).unwrap();
    assert_eq!(finish(&mut s, &mut run, &mut Synth::new(src.clone())).end, End::Complete);
    assert!(s.begin_import(begin_source(false), RunOptions::default()).is_ok());
    let (_d, mut s, id) = stopped_after("refuse-forgotten", 2);
    s.catalog.apply(Op::ImportStatus { import: id, status: ImportStatus::Forgotten }).unwrap();
    assert!(s.begin_import(begin_source(false), RunOptions::default()).is_ok(), "an import that was forgotten no longer stands in the way");
    let _ = before;
}

#[test]
fn another_import_cannot_begin_while_one_runs_and_a_library_that_is_not_in_a_folder_takes_none() {
    let (src, before) = mixed();
    let (_dir, mut s) = library("running", &src, &before);
    let run = s.begin_import(begin_source(false), RunOptions::default()).unwrap();
    assert_eq!(s.begin_import(begin_source(false), RunOptions::default()).err(), Some(BeginRefusal::Cannot(Cannot::RunActive)));
    assert_eq!(s.continue_import(ImportId(1), continue_source(false), RunOptions::default()).err(), Some(ContinueRefusal::Cannot(Cannot::RunActive)));
    drop(run);
    assert!(s.begin_import(begin_source(false), RunOptions::default()).is_ok(), "dropping the run let go of the library");
    let mut memory = Session::new();
    assert_eq!(memory.begin_import(begin_source(false), RunOptions::default()).err(), Some(BeginRefusal::Cannot(Cannot::NotOnDisk)));
}

#[test]
fn continue_is_refused_for_an_unknown_an_ended_a_damaged_and_a_start_over_import() {
    let (_dir, mut s, id) = stopped_after("cont-unknown", 1);
    let cont = |s: &mut Session, id: ImportId| s.continue_import(id, continue_source(true), RunOptions::default()).err();
    assert_eq!(cont(&mut s, ImportId(0x77)), Some(ContinueRefusal::Unknown));
    // a start over: its own run continues it
    let chunk = ImportChunk {
        import: id,
        begin: None,
        kind: ImportKind::StartOver,
        cursor: Cursor::RemoveAlbums,
        rows: ChunkRows::default(),
        before: BeforeChunk::default(),
        exceptions: ExceptionChunk::default(),
    };
    s.catalog.apply(Op::ImportChunk { chunk: Box::new(chunk) }).unwrap();
    assert_eq!(cont(&mut s, id), Some(ContinueRefusal::StartOver));
    // over
    for end in [ImportStatus::Complete, ImportStatus::Forgotten] {
        let (_d, mut s, id) = stopped_after("cont-ended", 3);
        s.catalog.apply(Op::ImportStatus { import: id, status: end }).unwrap();
        assert_eq!(cont(&mut s, id), Some(ContinueRefusal::Ended(end)));
    }
    // damaged
    let (dir, s, id) = stopped_after("cont-damaged", 3);
    drop(s);
    damage_a_chunk(&dir, id);
    let mut s = reopen(&dir);
    assert_eq!(cont(&mut s, id), Some(ContinueRefusal::Damaged));
}

#[test]
fn a_continue_with_another_update_existing_is_refused_and_the_stored_one_goes_on() {
    let (src, before) = mixed();
    let (_dir, mut s, id) = stopped_after("cont-update", 3);
    assert_eq!(
        s.continue_import(id, continue_source(false), RunOptions::default()).err(),
        Some(ContinueRefusal::UpdateExistingDiffers { stored: true })
    );
    let mut run = s.continue_import(id, continue_source(true), RunOptions::default()).unwrap();
    run.set_chunk_rows(4);
    assert_eq!(finish(&mut s, &mut run, &mut Synth::new(src.clone())).end, End::Complete);
    assert_eq!(canonical(&s.catalog), expected(&src, &before, true, &no_left_out()));
    // and the one that was stored false is refused for true
    let (_d, mut s) = library("cont-update-false", &src, &before);
    let mut run = s.begin_import(begin_source(false), RunOptions::default()).unwrap();
    run.set_chunk_rows(4);
    run.step(&mut s, TurnHost::Frame, &mut Synth::new(src));
    let id = run.import();
    drop(run);
    assert_eq!(
        s.continue_import(id, continue_source(true), RunOptions::default()).err(),
        Some(ContinueRefusal::UpdateExistingDiffers { stored: false })
    );
}

#[test]
fn a_source_that_changed_needs_confirmation_and_goes_on_once_confirmed_and_the_stored_stamp_never_changes() {
    let (src, before) = mixed();
    let (_dir, mut s, id) = stopped_after("cont-stamp", 3);
    let stored = s.catalog.import(id).unwrap().header.source_stamp.clone();
    assert_eq!(stored, stamp(1000));
    let source = |stamp: SourceStamp, confirmed| ContinueSource { stamp, update_existing: true, confirmed_source_changed: confirmed };
    // the same: no question
    assert!(s.continue_import(id, source(stamp(1000), false), RunOptions::default()).is_ok());
    // (that run is dropped at the end of the statement)
    // different: a typed question, in each part of the stamp
    let other_len = stamp(2000);
    let other_head = SourceStamp { head: Packed(vec![9; 8]), ..stamp(1000) };
    let other_wal = SourceStamp { wal: Some(WalStamp { len: 5, head: Packed(vec![1]) }), ..stamp(1000) };
    for now in [other_len.clone(), other_head, other_wal] {
        assert_eq!(
            s.continue_import(id, source(now.clone(), false), RunOptions::default()).err(),
            Some(ContinueRefusal::NeedsConfirmation(Box::new(SourceChanged { stored: stored.clone(), now }))),
        );
    }
    // confirmed: it goes on, and the stored stamp is the first one
    let mut run = s.continue_import(id, source(other_len, true), RunOptions::default()).unwrap();
    run.set_chunk_rows(4);
    assert_eq!(finish(&mut s, &mut run, &mut Synth::new(src.clone())).end, End::Complete);
    assert_eq!(s.catalog.import(id).unwrap().header.source_stamp, stored);
    assert_eq!(canonical(&s.catalog), expected(&src, &before, true, &no_left_out()));
}

#[test]
fn a_continue_begins_with_a_status_and_a_checkpoint_and_finds_the_follow_ups_of_the_whole_import() {
    let (_dir, mut s, id) = stopped_after("cont-begin", 4);
    assert_eq!(s.catalog.import(id).unwrap().header.status, ImportStatus::Running);
    let mut run = s.continue_import(id, continue_source(true), RunOptions::default()).unwrap();
    let mut synth = Synth::new(mixed().0);
    fault::start_listing();
    assert_eq!(run.step(&mut s, TurnHost::Frame, &mut synth), Step::Progress(Progress::Resumed));
    let passed = fault::take_passed();
    assert!(passed.contains(&"checkpoint.landed"), "a checkpoint: {passed:?}");
    assert!(synth.seen.asks.is_empty(), "no unit was asked for in that step");
    assert_eq!(s.library.as_ref().unwrap().journal.log_records(), 0, "the status is in the checkpoint");
}
