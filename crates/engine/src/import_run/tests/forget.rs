//! Forget: in every state it is allowed or refused, the order of its two steps, every outcome of its turn, and what it leaves.

use lcc_catalog::imports::ImportKind;

use super::over_counts::damage_chunk;
use super::*;
use crate::import_run::{Blocking, Cannot, ForgetOutcome, ForgetRefusal, ImportState};

/// An import that stopped after `steps` steps (the process ended), in a library of its own: interrupted.
fn interrupted(tag: &str, steps: usize) -> (lcc_testkit::TempDir, Session, ImportId, Src, Before) {
    let (src, before) = mixed();
    let (dir, mut s) = library(tag, &src, &before);
    let mut run = s.begin_import(begin_source(true), RunOptions::default()).unwrap();
    run.set_chunk_rows(4);
    let mut synth = Synth::new(src.clone());
    for _ in 0..steps {
        run.step(&mut s, TurnHost::Frame, &mut synth);
    }
    let id = run.import();
    drop(run);
    s.persist().unwrap();
    (dir, s, id, src, before)
}

fn forget(s: &mut Session, id: ImportId) -> ForgetOutcome {
    s.forget_import(id, TurnHost::Frame)
}

fn forgotten(o: ForgetOutcome) -> crate::import_run::Forgotten {
    match o {
        ForgetOutcome::Forgotten(f) => f,
        other => panic!("{other:?}"),
    }
}

fn status(s: &Session, id: ImportId) -> ImportStatus {
    s.catalog.import(id).expect("the import").header.status
}

/// The state of the library and the journal, to say that nothing changed.
fn state(s: &Session) -> (Dump, std::collections::BTreeMap<ImportId, std::sync::Arc<lcc_catalog::imports::ImportRecord>>) {
    (dump(&s.catalog), s.catalog.imports().clone())
}

#[test]
fn an_import_that_is_interrupted_cancelled_failed_or_damaged_can_be_forgotten() {
    // interrupted
    let (dir, mut s, id, src, before) = interrupted("forget-interrupted", 4);
    drop(s);
    s = reopen(&dir);
    assert_eq!(s.unfinished_imports().iter().map(|b| b.state).collect::<Vec<_>>(), [ImportState::Interrupted]);
    let f = forgotten(forget(&mut s, id));
    assert!(matches!(f.file, FileOutcome::Written(_)), "the exceptions file is made first");
    assert!(exceptions_path(s.catalog_dir().unwrap(), id).exists());
    assert_eq!((status(&s, id), f.left), (ImportStatus::Forgotten, None));
    assert!(s.catalog.import(id).unwrap().before.is_empty(), "the before-images are dropped");
    assert!(!s.catalog.import(id).unwrap().chunks.is_empty(), "the rows stay");
    assert!(!s.import_active(), "Forget let go of the library");
    // cancelled
    let (_dir, mut s, id, ..) = interrupted("forget-cancelled", 4);
    s.catalog.apply(Op::ImportStatus { import: id, status: ImportStatus::Cancelled }).unwrap();
    assert!(matches!(forget(&mut s, id), ForgetOutcome::Forgotten(_)));
    assert_eq!(status(&s, id), ImportStatus::Forgotten);
    // failed
    let (_dir, mut s, id, ..) = interrupted("forget-failed", 4);
    s.catalog.apply(Op::ImportStatus { import: id, status: ImportStatus::Failed(FailKind::DiskFull) }).unwrap();
    assert!(matches!(forget(&mut s, id), ForgetOutcome::Forgotten(_)));
    // damaged
    let (dir, s, id, ..) = interrupted("forget-damaged", 4);
    drop(s);
    damage_chunk(&dir, id, 0);
    let mut s = reopen(&dir);
    assert_eq!(s.unfinished_imports().iter().map(|b| b.state).collect::<Vec<_>>(), [ImportState::Damaged]);
    assert!(matches!(forget(&mut s, id), ForgetOutcome::Forgotten(_)));
    // and a new import is allowed after it, which matches what the kept rows say: it adds nothing twice
    let mut run = s.begin_import(begin_source(true), RunOptions::default()).expect("a new import is allowed");
    run.set_chunk_rows(4);
    assert_eq!(finish(&mut s, &mut run, &mut Synth::new(src.clone())).end, End::Complete);
    assert_eq!(canonical(&s.catalog), expected(&src, &before, true, &no_left_out()));
}

#[test]
fn forget_is_refused_typed_for_an_unknown_an_ended_and_an_import_that_a_run_works_on() {
    let (_dir, mut s, id, ..) = interrupted("forget-refused", 4);
    let landed = state(&s);
    assert_eq!(forget(&mut s, ImportId(0x77)), ForgetOutcome::Refused(ForgetRefusal::Unknown));
    // a run works on it
    let run = s.continue_import(id, continue_source(true), RunOptions::default()).unwrap();
    assert_eq!(forget(&mut s, id), ForgetOutcome::Refused(ForgetRefusal::Cannot(Cannot::RunActive)));
    drop(run);
    assert_eq!(state(&s), landed, "nothing changed");
    // in memory only
    assert_eq!(Session::new().forget_import(id, TurnHost::Frame), ForgetOutcome::Refused(ForgetRefusal::Cannot(Cannot::NotOnDisk)));
    // over
    for end in [ImportStatus::Complete, ImportStatus::Forgotten] {
        let (_dir, mut s, id, ..) = interrupted("forget-ended", 4);
        s.catalog.apply(Op::ImportStatus { import: id, status: end }).unwrap();
        assert_eq!(forget(&mut s, id), ForgetOutcome::Refused(ForgetRefusal::Ended(end)));
    }
}

/// A start over that ran `steps` steps and was let go of (a crash), in a library of its own.
fn start_over_stopped(tag: &str, steps: usize) -> (lcc_testkit::TempDir, Session, ImportId, Dump) {
    let (src, before) = mixed();
    let mut i = imported(tag, &src, &before, true, 4);
    let mut run = i.s.begin_start_over(i.id, true).unwrap();
    run.set_turn_rows(3);
    for _ in 0..steps {
        assert!(!matches!(run.step(&mut i.s, TurnHost::Frame), OverStep::Ended(_)));
    }
    drop(run);
    i.s.persist().unwrap();
    (i.dir, i.s, i.id, i.was)
}

#[test]
fn a_start_over_that_is_unfinished_is_not_forgotten_and_one_that_failed_or_is_damaged_is() {
    // unfinished: running (interrupted), and cancelled
    let (dir, s, id, _) = start_over_stopped("forget-over-running", 5);
    drop(s);
    let mut s = reopen(&dir);
    assert_eq!(s.catalog.import(id).unwrap().header.kind, ImportKind::StartOver);
    let landed = state(&s);
    let file = exceptions_path(s.catalog_dir().unwrap(), id);
    let _ = std::fs::remove_file(&file);
    assert_eq!(forget(&mut s, id), ForgetOutcome::Refused(ForgetRefusal::UnfinishedStartOver));
    assert_eq!(state(&s), landed, "nothing changed");
    assert!(!file.exists(), "not the exceptions file either");
    s.catalog.apply(Op::ImportStatus { import: id, status: ImportStatus::Cancelled }).unwrap();
    assert_eq!(forget(&mut s, id), ForgetOutcome::Refused(ForgetRefusal::UnfinishedStartOver));
    // failed: a start over that fails every time needs a way out; it says what is left
    s.catalog.apply(Op::ImportStatus { import: id, status: ImportStatus::Failed(FailKind::DiskFull) }).unwrap();
    let f = forgotten(forget(&mut s, id));
    let left = f.left.expect("what a start over had done");
    assert!(left.photos_not_removed > 0 || left.photos_removed > 0, "{left:?}");
    assert_eq!(status(&s, id), ImportStatus::Forgotten);
    // damaged, whatever its status: it cannot be continued, so this is its only way out
    let (dir, s, id, _) = start_over_stopped("forget-over-damaged", 5);
    drop(s);
    damage_chunk(&dir, id, 0);
    let mut s = reopen(&dir);
    assert_eq!(s.catalog.import(id).unwrap().header.status, ImportStatus::Running);
    assert_eq!(s.continue_start_over(id).err(), Some(StartOverRefusal::Damaged));
    assert!(matches!(forget(&mut s, id), ForgetOutcome::Forgotten(_)));
    // the blocking list does not name a start over that was forgotten
    let blocking: Vec<Blocking> = s.unfinished_imports();
    assert!(blocking.is_empty());
}

#[test]
fn a_failed_start_over_says_what_it_had_done_by_its_cursor() {
    let (src, before) = mixed();
    let i = imported("forget-left", &src, &before, true, 4);
    let (added, updated) = {
        let rec = i.s.catalog.import(i.id).unwrap();
        let added = rec.chunks.values().flat_map(|c| c.photos.iter()).filter(|r| r.added && !r.skipped).count() as u64;
        (added, rec.before.values().map(|b| b.photo_count()).sum::<u64>())
    };
    let mut s = i.s;
    let mut run = s.begin_start_over(i.id, true).unwrap();
    run.set_turn_rows(2);
    // to the middle of the removal
    loop {
        run.step(&mut s, TurnHost::Frame);
        if matches!(s.catalog.import(i.id).unwrap().header.cursor, Cursor::RemovePhotos { row, .. } if row > 0) {
            break;
        }
    }
    fault::arm_point("checkpoint.before-commit", 0, Action::Full);
    let ended = over_finish(&mut s, &mut run);
    fault::disarm_points();
    assert_eq!(ended.end, End::Failed(FailKind::DiskFull));
    let left = forgotten(forget(&mut s, i.id)).left.unwrap();
    assert_eq!(left.photos_removed + left.photos_not_removed, added, "{left:?}: every added photo is one or the other");
    assert!(left.photos_removed >= 2 && left.photos_not_removed > 0, "{left:?}");
    assert_eq!((left.photos_restore_passed, left.photos_not_restored), (0, updated), "the restore was not reached: {left:?}");
}

#[test]
fn the_exceptions_file_is_made_first_and_if_it_cannot_be_nothing_else_happens() {
    for (action, kind) in [(Action::Fail, FailKind::LogWriteFailed), (Action::Full, FailKind::DiskFull)] {
        let (_dir, mut s, id, ..) = interrupted("forget-file-fails", 4);
        let landed = state(&s);
        fault::arm_point("exceptions.write", 0, action);
        let outcome = forget(&mut s, id);
        fault::disarm_points();
        assert_eq!(outcome, ForgetOutcome::ExceptionsFailed(kind), "{action:?}");
        assert_eq!(state(&s), landed, "{action:?}: the import is not forgotten");
        assert_eq!(status(&s, id), ImportStatus::Running);
        assert!(!s.import_active(), "{action:?}: the run guard is let go");
        // and it can be tried again
        assert!(matches!(forget(&mut s, id), ForgetOutcome::Forgotten(_)));
    }
    // the other way round: the ending that is not durable still had the file written before it
    let (_dir, mut s, id, ..) = interrupted("forget-file-first", 4);
    let path = exceptions_path(s.catalog_dir().unwrap(), id);
    let _ = std::fs::remove_file(&path);
    fault::arm_point("checkpoint.before-commit", 0, Action::Fail);
    let outcome = forget(&mut s, id);
    fault::disarm_points();
    assert_eq!(outcome, ForgetOutcome::NotDurable(FailKind::LogWriteFailed));
    assert!(path.exists(), "the file was made before the status was set");
}

#[test]
fn a_forget_that_waits_is_returned_not_looped_and_goes_through_when_the_wait_is_over() {
    let (_dir, mut s, id, ..) = interrupted("forget-waits", 4);
    s.selection = crate::Selection::single(s.catalog.photos().next().unwrap().id);
    s.begin_interaction("drag").unwrap();
    let landed = state(&s);
    let file = exceptions_path(s.catalog_dir().unwrap(), id);
    let _ = std::fs::remove_file(&file);
    assert_eq!(forget(&mut s, id), ForgetOutcome::Waits(Wait::Interaction));
    assert_eq!(state(&s), landed);
    assert!(!file.exists(), "a Forget that waits is asked again every frame: it does not write the file each time");
    assert!(!s.import_active());
    s.end_interaction().unwrap();
    assert!(matches!(forget(&mut s, id), ForgetOutcome::Forgotten(_)));
}

#[test]
fn every_other_outcome_of_the_ending_turn_is_answered() {
    // not ready: nothing applied
    let (_dir, mut s, id, ..) = interrupted("forget-notready", 4);
    let landed = state(&s);
    fault::arm_point("turn.before-persist", 0, Action::Full);
    assert_eq!(forget(&mut s, id), ForgetOutcome::NotDone(FailKind::DiskFull));
    fault::disarm_points();
    assert_eq!(state(&s), landed);
    // not durable: applied in memory, the rescue snapshot saves it; and after a restart it is either way
    let (dir, mut s, id, ..) = interrupted("forget-notdurable", 4);
    fault::arm_point("checkpoint.before-commit", 0, Action::Full);
    assert_eq!(forget(&mut s, id), ForgetOutcome::NotDurable(FailKind::DiskFull));
    fault::disarm_points();
    assert_eq!(status(&s, id), ImportStatus::Forgotten, "in memory");
    assert!(!s.import_active());
    drop(s);
    let mut s = reopen(&dir);
    if status(&s, id) != ImportStatus::Forgotten {
        assert!(matches!(forget(&mut s, id), ForgetOutcome::Forgotten(_)), "the state before it: Forget again");
    }
    // torn
    let (_dir, mut s, id, ..) = interrupted("forget-torn", 4);
    fault::arm(fault::Fault::PanicInApply);
    let outcome = forget(&mut s, id);
    fault::disarm();
    assert!(matches!(outcome, ForgetOutcome::Torn(_)), "{outcome:?}");
    assert!(!s.import_active());
    assert!(matches!(forget(&mut s, id), ForgetOutcome::Forgotten(_)), "and after the reopen it goes through");
}

#[test]
fn forgetting_a_damaged_import_leaves_a_library_without_a_notice_that_optimises_and_whose_other_rows_still_match() {
    let (dir, s, id, src, before) = interrupted("forget-damaged-store", 6);
    let rows_before: Vec<_> = s.catalog.import(id).unwrap().chunks.iter().map(|(n, c)| (*n, (**c).clone())).collect();
    assert!(rows_before.len() >= 3, "{}", rows_before.len());
    drop(s);
    damage_chunk(&dir, id, 1);
    let mut s = reopen(&dir);
    let notice = |s: &Session| s.library.as_ref().unwrap().report.unreadable;
    assert_eq!(notice(&s), 1);
    {
        let lib = s.library.as_mut().unwrap();
        assert!(lib.journal.optimize(&s.catalog).is_err(), "Optimise is refused while the store holds what could not be read");
    }
    assert!(matches!(forget(&mut s, id), ForgetOutcome::Forgotten(_)));
    {
        let lib = s.library.as_mut().unwrap();
        lib.journal.optimize(&s.catalog).expect("Optimise works at once");
    }
    drop(s);
    let s = reopen(&dir);
    assert_eq!(notice(&s), 0, "no notice at the next open");
    assert!(!s.catalog.import_is_damaged(id));
    let rec = s.catalog.import(id).unwrap();
    let kept: Vec<_> = rec.chunks.iter().map(|(n, c)| (*n, (**c).clone())).collect();
    let want: Vec<_> = rows_before.into_iter().filter(|(n, _)| *n != 1).collect();
    assert_eq!(kept, want, "the rows of the other chunks are as they were");
    drop(s);
    // a new import of the same catalog matches them: nothing is added twice
    let mut s = reopen(&dir);
    let mut run = s.begin_import(begin_source(true), RunOptions::default()).unwrap();
    run.set_chunk_rows(4);
    assert_eq!(finish(&mut s, &mut run, &mut Synth::new(src.clone())).end, End::Complete);
    assert_eq!(canonical(&s.catalog), expected(&src, &before, true, &no_left_out()));
}

#[test]
fn forget_keeps_the_warnings_of_the_file_that_is_there() {
    let (_dir, mut s, id, ..) = interrupted("forget-warnings", 4);
    let rec = s.catalog.import(id).unwrap().clone();
    let said = ["one table could not be read".to_string(), "a name with \"quotes\"\nand a line".to_string()];
    crate::import_run::exceptions_file::write_exceptions_file(s.catalog_dir().unwrap(), id, &rec, &Default::default(), &said).unwrap();
    let FileOutcome::Written(w) = forgotten(forget(&mut s, id)).file else { panic!("no file") };
    assert_eq!(w.warnings, 2);
    let text = std::fs::read_to_string(exceptions_path(s.catalog_dir().unwrap(), id)).unwrap();
    let lines: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let texts: Vec<&str> = lines.iter().filter(|l| l["type"] == "warning").map(|l| l["text"].as_str().unwrap()).collect();
    assert_eq!(texts, said);
}

const CHILD: &str = "import_run::tests::forget::child_that_ends_in_a_forget";

/// The process ends at each point that a Forget passes: the import is then forgotten, or is as it was and can be forgotten.
#[test]
fn a_process_that_ends_in_a_forget_leaves_an_import_that_is_forgotten_or_can_be() {
    let landed = |s: &Session, id| (dump(&s.catalog), s.catalog.import(id).unwrap().chunks.clone());
    let points = {
        let (_dir, mut s, id, ..) = interrupted("forget-kill-points", 4);
        fault::start_listing();
        forgotten(forget(&mut s, id));
        numbered(fault::take_passed())
    };
    for must in ["exceptions.written", "turn.applied", "checkpoint.before-commit"] {
        assert!(points.iter().any(|(p, _)| *p == must), "{must}: {points:?}");
    }
    let mut left_as_it_was = 0;
    for (point, nth) in points {
        let (dir, s, id, ..) = interrupted("forget-kill", 4);
        let want = landed(&s, id);
        drop(s);
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", CHILD, "--ignored", "--test-threads=1", "--nocapture"])
            .env("IMPORT_RUN_KILL_DIR", dir.path())
            .env("IMPORT_RUN_KILL_POINT", point)
            .env("IMPORT_RUN_KILL_NTH", nth.to_string())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(!child.success(), "{point}#{nth}: the child was to end there");
        let mut s = reopen(&dir);
        assert_eq!(landed(&s, id), want, "{point}#{nth}: what came in stays, with its rows");
        if status(&s, id) != ImportStatus::Forgotten {
            left_as_it_was += 1;
            assert!(!s.catalog.import(id).unwrap().before.is_empty(), "{point}#{nth}: not forgotten, so it can still be taken back");
            forgotten(forget(&mut s, id));
        }
        assert!(s.unfinished_imports().is_empty(), "{point}#{nth}");
        assert!(exceptions_path(s.catalog_dir().unwrap(), id).exists(), "{point}#{nth}");
    }
    assert!(left_as_it_was > 0);
}

/// The child: opens the library the parent made, arms an abort at the point, and forgets its import.
#[test]
#[ignore = "the child of a_process_that_ends_in_a_forget_leaves_an_import_that_is_forgotten_or_can_be"]
fn child_that_ends_in_a_forget() {
    let (Some(dir), Some(point), Some(nth)) =
        (std::env::var_os("IMPORT_RUN_KILL_DIR"), std::env::var("IMPORT_RUN_KILL_POINT").ok(), std::env::var("IMPORT_RUN_KILL_NTH").ok())
    else {
        return;
    };
    let mut s = Session::new().with_fs();
    s.open_library(&dir, false).unwrap();
    let id = the_import(&s);
    fault::arm_point(Box::leak(point.clone().into_boxed_str()), nth.parse().unwrap(), Action::Abort);
    let outcome = forget(&mut s, id);
    panic!("the process was to end at `{point}`, and the Forget ended {outcome:?}");
}

/// A start over removes a photo the import added, and puts nothing back on it.
#[test]
fn a_start_over_puts_nothing_back_on_a_photo_the_import_added() {
    let (_dir, mut s, c) = added_and_updated("over-added-updated");
    let mut run = s.begin_start_over(c.id, true).unwrap();
    let ended = over_finish(&mut s, &mut run);
    assert_eq!(ended.end, End::Complete);
    assert!(s.catalog.photo(c.photos[0]).is_none_or(|p| p.deleted), "removed");
    let result = ended.result.unwrap();
    // (it was removed: not one of the updated photos that are gone, nor one kept, in the turns' counts or the final ones)
    assert_eq!((ended.counts.photos_restored, ended.counts.photos_restore_gone), (5, 0));
    assert_eq!((result.restored, result.kept_changed_since, result.passed_over_gone), (5, 0, 0));
}

/// The same in the counts shown before: an added photo the user has since removed is not an updated one that is gone.
#[test]
fn the_counts_before_a_start_over_do_not_miss_an_added_photo_the_user_removed() {
    let (_dir, mut s, c) = added_and_updated("over-added-gone");
    s.catalog.apply(Op::RemovePhoto { id: c.photos[0] }).unwrap();
    let counts = start_over_counts(&s.catalog, c.id, &AtomicBool::new(false)).unwrap().unwrap();
    assert_eq!((counts.photos_to_restore, counts.photos_to_restore_gone), (5, 0));
}

/// Six photos the import updated, the first of which it also added.
fn added_and_updated(tag: &str) -> (lcc_testkit::TempDir, Session, Crafted) {
    use lcc_catalog::imports::{BeforeChunk, ChunkRows, ImportChunk, PhotoRow};
    let src = Src::masters(6, 0);
    let before = Before { masters: src.masters.iter().map(|m| (m.id, Was::Different)).collect(), existing_album: None };
    let (dir, mut s) = library(tag, &src, &before);
    let c = craft_updates(&mut s, &src, &[6], None);
    let row = PhotoRow { identity: "added".into(), source_id: 100, photo: Some(c.photos[0]), added: true, skipped: false, fp: None };
    let chunk = ImportChunk {
        import: c.id,
        begin: None,
        kind: ImportKind::Import,
        cursor: Cursor::Masters { after: Some(1001) },
        rows: ChunkRows { photos: vec![row], ..Default::default() },
        before: BeforeChunk::default(),
        exceptions: Default::default(),
    };
    s.catalog.apply(Op::ImportChunk { chunk: Box::new(chunk) }).unwrap();
    s.checkpoint_now();
    (dir, s, c)
}

/// A photo the import added and later updated has a before-image too: what is left counts it as added, once.
#[test]
fn a_failed_start_over_does_not_count_a_photo_the_import_added_among_those_to_put_back() {
    let (_dir, mut s, c) = added_and_updated("forget-added-updated");
    let mut run = s.begin_start_over(c.id, true).unwrap();
    // (to where it is a start over in the journal)
    while s.catalog.import(c.id).unwrap().header.kind != ImportKind::StartOver {
        run.step(&mut s, TurnHost::Frame);
    }
    fault::arm_point("checkpoint.before-commit", 0, Action::Full);
    let ended = over_finish(&mut s, &mut run);
    fault::disarm_points();
    assert_eq!(ended.end, End::Failed(FailKind::DiskFull));
    let left = forgotten(forget(&mut s, c.id)).left.unwrap();
    assert_eq!(left.photos_restore_passed + left.photos_not_restored, 5, "{left:?}");
}
