//! Cancel between two turns, in each phase, and what comes after it.

use super::*;

#[test]
fn cancel_in_each_phase_keeps_what_landed_and_a_continue_goes_on_to_the_same_library() {
    let (src, before) = mixed();
    let (want, want_rows) = uninterrupted(&src, &before, true, 4);
    for phase in [Phase::Masters, Phase::Copies, Phase::Albums, Phase::Stacks] {
        for extra_steps in [0usize, 1] {
            let (dir, mut s) = library(&format!("cancel-{phase:?}-{extra_steps}"), &src, &before);
            let mut run = s.begin_import(begin_source(true), RunOptions::default()).unwrap();
            run.set_chunk_rows(4);
            let mut synth = Synth::new(src.clone());
            // (steps taken since the stored cursor reached the phase)
            let mut since: Option<usize> = None;
            loop {
                assert!(!matches!(run.step(&mut s, TurnHost::Frame, &mut synth), Step::Ended(_)), "{phase:?}");
                if since.is_none() && s.catalog.import(run.import()).is_some_and(|r| r.header.cursor.phase() == phase) {
                    since = Some(0);
                } else if let Some(n) = since.as_mut() {
                    *n += 1;
                }
                if since.is_some_and(|n| n >= extra_steps) {
                    break;
                }
            }
            let landed = dump(&s.catalog);
            run.cancel();
            let ended = finish(&mut s, &mut run, &mut synth);
            assert_eq!((ended.end, ended.status), (End::Cancelled, StatusWritten::Written), "{phase:?}");
            assert!(matches!(ended.file, FileOutcome::Written(_)), "{phase:?}: the exceptions file is made when an import is cancelled");
            assert_eq!(dump(&s.catalog), landed, "{phase:?}: what landed stays");
            assert_eq!(s.catalog.import(ended.import).unwrap().header.status, ImportStatus::Cancelled);
            // the status is saved: a crash now reads it
            drop(run);
            drop(s);
            let mut s = reopen(&dir);
            assert_eq!(s.catalog.import(ended.import).unwrap().header.status, ImportStatus::Cancelled, "{phase:?}");
            assert_eq!(s.unfinished_imports().iter().map(|b| b.state).collect::<Vec<_>>(), [ImportState::Cancelled]);
            let mut run = s.continue_import(ended.import, continue_source(true), RunOptions::default()).unwrap();
            run.set_chunk_rows(4);
            let again = finish(&mut s, &mut run, &mut Synth::new(src.clone()));
            assert_eq!(again.end, End::Complete, "{phase:?}: {again:?}");
            assert_eq!(canonical(&s.catalog), want, "{phase:?}");
            assert_eq!(rows(&s.catalog), want_rows, "{phase:?}");
        }
    }
}

#[test]
fn a_driven_run_stops_between_two_turns_when_it_is_told_to() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let src = Src::masters(10, 0);
    let (_dir, mut s) = library("stop", &src, &Before::default());
    let before = s.catalog.len();
    let mut run = s.begin_import(begin_source(false), RunOptions::default()).unwrap();
    run.set_chunk_rows(4);
    let (stop, mut told) = (AtomicBool::new(false), 0);
    let ended = run
        .drive_until(&mut s, TurnHost::Frame, &mut Synth::new(src.clone()), &stop, &mut |_| {
            told += 1;
            stop.store(true, Ordering::Relaxed);
        })
        .unwrap();
    drop(run);
    assert_eq!((ended.end, ended.status, told), (End::Cancelled, StatusWritten::Written, 1));
    assert_eq!(s.catalog.len(), before + 4, "what landed stays");

    // taking it back is stopped the same way (here once a turn has landed), and says what it did
    let (stop, mut told) = (AtomicBool::new(false), Vec::new());
    let mut run = s.begin_start_over(ended.import, true).unwrap();
    let over = run
        .drive_until(&mut s, TurnHost::Frame, &stop, &mut |counts| {
            told.push(counts.clone());
            stop.store(counts.turns > 0, Ordering::Relaxed);
        })
        .unwrap();
    drop(run);
    assert_eq!((over.end, over.counts.turns, told.last()), (End::Cancelled, 1, Some(&over.counts)));
    let over = s.continue_start_over(ended.import).unwrap().drive_until(&mut s, TurnHost::Frame, &AtomicBool::new(false), &mut |_| {}).unwrap();
    assert_eq!((over.end, s.catalog.len()), (End::Complete, before));
}

#[test]
fn cancel_before_the_first_chunk_writes_nothing_and_cancel_while_waiting_ends_it_at_once() {
    let src = Src::masters(5, 0);
    let (_dir, mut s) = library("cancel-first", &src, &Before::default());
    let mut run = s.begin_import(begin_source(false), RunOptions::default()).unwrap();
    run.cancel();
    let ended = finish(&mut s, &mut run, &mut Synth::new(src.clone()));
    assert_eq!((ended.end, ended.status, ended.file), (End::Cancelled, StatusWritten::NoRecord, FileOutcome::NotAttempted));
    assert!(s.catalog.imports().is_empty());
    assert!(s.begin_import(begin_source(false), RunOptions::default()).is_ok(), "and the library is free");
    // a step that waits can be cancelled
    let (_dir, mut s) = library("cancel-wait", &src, &Before::default());
    let mut run = s.begin_import(begin_source(false), RunOptions::default()).unwrap();
    s.selection = crate::Selection::single(PhotoId(1));
    s.begin_interaction("drag").unwrap();
    let mut synth = Synth::new(src);
    assert_eq!(run.step(&mut s, TurnHost::Frame, &mut synth), Step::Waits(Wait::Interaction));
    run.cancel();
    assert_eq!(
        run.step(&mut s, TurnHost::Frame, &mut synth),
        Step::Ended(Ended {
            import: run.import(),
            end: End::Cancelled,
            status: StatusWritten::NoRecord,
            file: FileOutcome::NotAttempted,
            rejected: None,
            counts: Counts::default()
        })
    );
    s.end_interaction().unwrap();
}

#[test]
fn an_ended_run_says_the_same_end_again_and_does_nothing() {
    let src = Src::masters(2, 0);
    let (_dir, mut s) = library("ended-twice", &src, &Before::default());
    let mut run = s.begin_import(begin_source(false), RunOptions::default()).unwrap();
    let mut synth = Synth::new(src);
    let first = finish(&mut s, &mut run, &mut synth);
    let asks = synth.seen.asks.len();
    assert_eq!(run.step(&mut s, TurnHost::Frame, &mut synth), Step::Ended(first));
    assert_eq!(synth.seen.asks.len(), asks);
    assert!(run.is_over());
}
