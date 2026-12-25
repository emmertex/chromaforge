//! Every outcome of a turn, as the run handles it: the table of the module docs.

use super::*;

fn run_with(tag: &str, src: &Src, before: &Before, update: bool, rows: usize) -> (lcc_testkit::TempDir, Session, Run) {
    let (dir, mut s) = library(tag, src, before);
    let mut run = s.begin_import(begin_source(update), RunOptions::default()).unwrap();
    run.set_chunk_rows(rows);
    (dir, s, run)
}

#[test]
fn a_chunk_that_is_not_durable_ends_failed_with_the_kind_of_the_error_and_the_status_is_written() {
    let (src, before) = mixed();
    let (want, _) = uninterrupted(&src, &before, true, 4);
    for (nth, action, kind) in [(0usize, Action::Full, FailKind::DiskFull), (2, Action::Fail, FailKind::LogWriteFailed)] {
        let (dir, mut s, mut run) = run_with(&format!("nd-{nth}"), &src, &before, true, 4);
        fault::arm_point("checkpoint.before-commit", nth, action);
        let ended = finish(&mut s, &mut run, &mut Synth::new(src.clone()));
        fault::disarm_points();
        assert_eq!(ended.end, End::Failed(kind), "{nth} {action:?}: {ended:?}");
        assert_eq!(ended.status, StatusWritten::Written);
        assert_eq!(s.catalog.import(ended.import).unwrap().header.status, ImportStatus::Failed(kind));
        assert!(!s.import_active(), "the run let go of the library when it ended");
        drop(run);
        drop(s);
        let mut s = reopen(&dir);
        let id = s.unfinished_imports().first().map(|b| b.import);
        let mut run = match id {
            Some(id) => s.continue_import(id, continue_source(true), RunOptions::default()).unwrap(),
            None => s.begin_import(begin_source(true), RunOptions::default()).unwrap(),
        };
        run.set_chunk_rows(4);
        assert_eq!(finish(&mut s, &mut run, &mut Synth::new(src.clone())).end, End::Complete);
        assert_eq!(canonical(&s.catalog), want, "{nth} {action:?}");
    }
}

#[test]
fn an_ending_that_is_not_durable_ends_failed_and_writes_no_status() {
    let (src, before) = mixed();
    let (want, _) = uninterrupted(&src, &before, true, 4);
    // the last checkpoint of a whole run is the one of Complete
    let last = {
        let (_d, mut s, mut run) = run_with("nd-end-count", &src, &before, true, 4);
        fault::start_listing();
        finish(&mut s, &mut run, &mut Synth::new(src.clone()));
        fault::take_passed().iter().filter(|p| **p == "checkpoint.before-commit").count() - 1
    };
    for action in [Action::Full, Action::Fail] {
        let (dir, mut s, mut run) = run_with(&format!("nd-end-{action:?}"), &src, &before, true, 4);
        fault::arm_point("checkpoint.before-commit", last, action);
        let ended = finish(&mut s, &mut run, &mut Synth::new(src.clone()));
        fault::disarm_points();
        assert!(matches!(ended.end, End::Failed(FailKind::DiskFull | FailKind::LogWriteFailed)), "{action:?}: {ended:?}");
        assert_eq!(ended.status, StatusWritten::NotWritten);
        // the record is as the ending left it (before-images already dropped), never `Failed`
        let status = s.catalog.import(ended.import).unwrap().header.status;
        assert_eq!(status, ImportStatus::Complete);
        assert!(s.catalog.import(ended.import).unwrap().before.is_empty());
        drop(run);
        drop(s);
        // after a restart: the finished state, or the one before it, and Continue finishes the latter
        let mut s = reopen(&dir);
        let status = s.catalog.import(ended.import).unwrap().header.status;
        assert!(matches!(status, ImportStatus::Complete | ImportStatus::Running), "{status:?}");
        if status == ImportStatus::Running {
            let mut run = s.continue_import(ended.import, continue_source(true), RunOptions::default()).unwrap();
            assert_eq!(finish(&mut s, &mut run, &mut Synth::new(src.clone())).end, End::Complete);
        }
        assert_eq!(canonical(&s.catalog), want);
    }
}

#[test]
fn a_tear_in_a_chunk_ends_torn_and_nothing_is_written() {
    let src = Src::masters(10, 0);
    for first in [true, false] {
        let (_dir, mut s, mut run) = run_with(&format!("tear-{first}"), &src, &Before::default(), false, 5);
        let mut synth = Synth::new(src.clone());
        if !first {
            assert!(matches!(run.step(&mut s, TurnHost::Frame, &mut synth), Step::Progress(Progress::Chunk { .. })));
        }
        let landed = (dump(&s.catalog), s.catalog.imports().clone());
        fault::arm(fault::Fault::PanicInApply);
        let ended = finish(&mut s, &mut run, &mut synth);
        fault::disarm();
        let End::Torn(t) = &ended.end else { panic!("{ended:?}") };
        assert_eq!((ended.status, t.landed, t.reopened.is_some()), (StatusWritten::NotWritten, false, true));
        // the library was opened again from what is on disk: what landed before, and no trace of the chunk
        assert_eq!(dump(&s.catalog), if first { dump(&library("tear-ref", &src, &Before::default()).1.catalog) } else { landed.0 });
        assert_eq!(s.catalog.imports().len(), usize::from(!first));
        assert!(!s.import_active());
    }
}

#[test]
fn a_turn_that_cannot_make_ready_ends_failed_with_the_kind_and_nothing_applied() {
    let src = Src::masters(10, 0);
    for (action, kind) in [(Action::Full, FailKind::DiskFull), (Action::Fail, FailKind::LogWriteFailed)] {
        let (_dir, mut s, mut run) = run_with(&format!("ready-{action:?}"), &src, &Before::default(), false, 5);
        let mut synth = Synth::new(src.clone());
        assert!(matches!(run.step(&mut s, TurnHost::Frame, &mut synth), Step::Progress(Progress::Chunk { .. })));
        let landed = dump(&s.catalog);
        fault::arm_point("turn.before-persist", 0, action);
        let ended = finish(&mut s, &mut run, &mut synth);
        fault::disarm_points();
        assert_eq!((ended.end, ended.status), (End::Failed(kind), StatusWritten::Written), "{action:?}");
        assert_eq!(dump(&s.catalog), landed, "nothing of the chunk was applied");
    }
}

#[test]
fn a_source_that_fails_in_the_middle_ends_the_import_failed_with_its_status_and_one_that_panics_is_caught() {
    let src = Src::masters(10, 0);
    let (_dir, mut s, mut run) = run_with("source-fails", &src, &Before::default(), false, 5);
    let mut synth = Synth::new(src.clone());
    assert!(matches!(run.step(&mut s, TurnHost::Frame, &mut synth), Step::Progress(Progress::Chunk { .. })));
    synth.fail = Some(FailKind::Internal);
    let ended = finish(&mut s, &mut run, &mut synth);
    assert_eq!((ended.end, ended.status), (End::Failed(FailKind::Internal), StatusWritten::Written));
    assert_eq!(s.catalog.import(ended.import).unwrap().header.status, ImportStatus::Failed(FailKind::Internal));
    // a panic in the maker: the step ends the run as failed, writes no status, and the import reads as interrupted
    let (_dir, mut s, mut run) = run_with("source-panics", &src, &Before::default(), false, 5);
    let mut synth = Synth::new(src.clone());
    assert!(matches!(run.step(&mut s, TurnHost::Frame, &mut synth), Step::Progress(Progress::Chunk { .. })));
    synth.on_ask = Some(Box::new(|_| panic!("the maker has a bug")));
    let ended = finish(&mut s, &mut run, &mut synth);
    assert_eq!((ended.end, ended.status), (End::Failed(FailKind::Internal), StatusWritten::NotWritten));
    assert_eq!(s.catalog.import(ended.import).unwrap().header.status, ImportStatus::Running);
    assert!(!s.import_active() && !s.is_torn());
}

#[test]
fn nothing_else_replaces_the_library_while_a_run_lives() {
    let src = Src::masters(3, 0);
    let (dir, mut s, run) = run_with("holds", &src, &Before::default(), false, 5);
    let other = lcc_testkit::TempDir::new("ir-other");
    assert!(s.open_library(&other, false).is_err(), "a library switch is refused");
    assert!(s.begin_import(begin_source(false), RunOptions::default()).is_err(), "and a second import");
    drop(run);
    assert!(s.open_library(&other, false).is_ok());
    drop(dir);
}

#[test]
fn the_ending_waits_for_an_interaction_and_the_file_is_not_made_twice() {
    let src = Src::masters(4, 0);
    let steps = {
        let (_d, mut s, mut run) = run_with("end-wait-count", &src, &Before::default(), false, 5);
        let mut synth = Synth::new(src.clone());
        let mut n = 0;
        while !matches!(run.step(&mut s, TurnHost::Frame, &mut synth), Step::Ended(_)) {
            n += 1;
        }
        n
    };
    let (_dir, mut s, mut run) = run_with("end-wait", &src, &Before::default(), false, 5);
    let mut synth = Synth::new(src);
    for _ in 0..steps {
        assert!(matches!(run.step(&mut s, TurnHost::Frame, &mut synth), Step::Progress(_)));
    }
    s.selection = crate::Selection::single(PhotoId(1));
    s.begin_interaction("drag").unwrap();
    assert_eq!(run.step(&mut s, TurnHost::Frame, &mut synth), Step::Waits(Wait::Interaction));
    let path = exceptions_path(s.catalog_dir().unwrap(), run.import());
    assert!(path.exists(), "the file is made before the terminal turn, which waits");
    let made = std::fs::metadata(&path).unwrap().modified().unwrap();
    s.end_interaction().unwrap();
    let ended = finish(&mut s, &mut run, &mut synth);
    assert_eq!(ended.end, End::Complete);
    assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), made, "not made again");
}

/// The report was made from lines that the ending then dropped: it must not be made a second time, from nothing.
#[test]
fn an_ending_that_is_not_durable_keeps_the_exceptions_file_that_was_made_before_it() {
    let mut src = Src::masters(6, 0);
    src.master_mut(30).poison = true;
    let options = RunOptions { on_rejected: OnRejected::Skip, skip_record: None };
    let start = |tag: &str| {
        let (dir, mut s) = library(tag, &src, &Before::default());
        let run = s.begin_import(begin_source(false), options).unwrap();
        (dir, s, run)
    };
    let last = {
        let (_d, mut s, mut run) = start("nd-file-count");
        fault::start_listing();
        assert_eq!(finish(&mut s, &mut run, &mut Synth::new(src.clone())).end, End::Complete);
        fault::take_passed().iter().filter(|p| **p == "checkpoint.before-commit").count() - 1
    };
    let (_dir, mut s, mut run) = start("nd-file");
    fault::arm_point("checkpoint.before-commit", last, Action::Fail);
    let ended = finish(&mut s, &mut run, &mut Synth::new(src.clone()));
    fault::disarm_points();
    assert_eq!((&ended.end, ended.status), (&End::Failed(FailKind::LogWriteFailed), StatusWritten::NotWritten));
    let FileOutcome::Written(written) = ended.file else { panic!("the file that was made is named: {:?}", ended.file) };
    assert_eq!(written.exceptions, 1);
    let text = std::fs::read_to_string(crate::import_run::exceptions_file::exceptions_path(s.catalog_dir().unwrap(), ended.import)).unwrap();
    assert_eq!(text.lines().count(), 1, "{text}");
}

#[test]
fn units_that_went_stale_are_asked_for_again_as_often_as_it_says_and_no_more() {
    for (stale, end) in [(MAX_REPLANS, End::Complete), (MAX_REPLANS + 1, End::Failed(FailKind::Internal))] {
        let src = Src::masters(3, 0);
        let before = Before { masters: [(20, Was::Different)].into(), existing_album: None };
        let (_dir, mut s, mut run) = run_with(&format!("stale-{stale}"), &src, &before, true, 10);
        let photo = master(&s, &src, 20);
        let mut synth = Synth::new(src.clone());
        // (the photo changes under the units, so many times in a row)
        let mut left = stale;
        synth.after_plan = Some(Box::new(move |ids| {
            if left > 0 {
                left -= 1;
                ids.catalog_mut().apply(Op::SetRating { id: photo, rating: (left % 5) as u8 }).unwrap();
            }
        }));
        let ended = finish(&mut s, &mut run, &mut synth);
        assert_eq!((ended.end, ended.counts.replans), (end, u64::from(stale)));
    }
}
