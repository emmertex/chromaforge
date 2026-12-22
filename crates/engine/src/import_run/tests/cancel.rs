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
