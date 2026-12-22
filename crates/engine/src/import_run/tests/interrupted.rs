//! A run that is stopped (the process ends, a step fails, the library is let go) and continued: the library it comes to is the
//! one an uninterrupted run leaves, ids and times aside. Ids differ because a run that is read again allocates again (the
//! journal's counters never go back) and the import's `started` time and id are made by the caller and by chance; the
//! library is compared by what its records stand for ([`canonical`]) and so are the journal's rows ([`rows`]).

use super::*;

/// The unfinished import of a library, if there is one.
fn unfinished(s: &Session) -> Option<ImportId> {
    s.unfinished_imports().first().map(|b| b.import)
}

/// Continue (or begin) the import in `s` and finish it, in chunks of `rows`.
fn go_on(s: &mut Session, src: &Src, update_existing: bool, rows: usize, options: RunOptions) -> Ended {
    let mut run = match unfinished(s) {
        Some(id) => s.continue_import(id, continue_source(update_existing), options).expect("it continues"),
        None => s.begin_import(begin_source(update_existing), options).expect("an import begins"),
    };
    run.set_chunk_rows(rows);
    finish(s, &mut run, &mut Synth::new(src.clone()))
}

#[test]
fn an_import_stopped_after_every_turn_continues_to_the_library_an_uninterrupted_one_leaves() {
    let (src, before) = mixed();
    for update in [false, true] {
        let rows = 4;
        let (want, want_rows) = uninterrupted(&src, &before, update, rows);
        assert_eq!(want, expected(&src, &before, update, &no_left_out()));
        // how many steps a whole run takes
        let (_d, mut s) = library("count", &src, &before);
        let mut run = s.begin_import(begin_source(update), RunOptions::default()).unwrap();
        run.set_chunk_rows(rows);
        let mut synth = Synth::new(src.clone());
        let mut steps = 0;
        while !matches!(run.step(&mut s, TurnHost::Frame, &mut synth), Step::Ended(_)) {
            steps += 1;
        }
        assert!(steps >= 8, "{steps}");
        for stop_after in 0..=steps {
            let (dir, mut s) = library(&format!("stop-{update}-{stop_after}"), &src, &before);
            let mut run = s.begin_import(begin_source(update), RunOptions::default()).unwrap();
            run.set_chunk_rows(rows);
            let mut synth = Synth::new(src.clone());
            for _ in 0..stop_after {
                assert!(!matches!(run.step(&mut s, TurnHost::Frame, &mut synth), Step::Ended(_)));
            }
            // the process ends: nothing is closed
            drop(run);
            drop(s);
            let mut s = reopen(&dir);
            let ended = go_on(&mut s, &src, update, rows, RunOptions::default());
            assert_eq!(ended.end, End::Complete, "stopped after {stop_after} steps: {ended:?}");
            assert_eq!(canonical(&s.catalog), want, "update={update}, stopped after {stop_after} steps");
            assert_eq!(rows_of(&s), want_rows, "update={update}, stopped after {stop_after} steps");
            assert_eq!(s.catalog.imports().len(), 1, "one import, not two");
        }
    }
}

fn rows_of(s: &Session) -> Value {
    rows(&s.catalog)
}

/// Every pass of every point of a whole import, with how often each was passed before.
fn passes(src: &Src, before: &Before, update: bool, rows: usize) -> Vec<(&'static str, usize)> {
    let (_d, mut s) = library("passes", src, before);
    let mut run = s.begin_import(begin_source(update), RunOptions::default()).unwrap();
    run.set_chunk_rows(rows);
    fault::start_listing();
    let ended = finish(&mut s, &mut run, &mut Synth::new(src.clone()));
    let passed = fault::take_passed();
    assert_eq!(ended.end, End::Complete);
    let mut seen: Vec<(&'static str, usize)> = Vec::new();
    let mut out = Vec::new();
    for p in passed {
        let n = match seen.iter_mut().find(|(q, _)| *q == p) {
            Some((_, n)) => {
                *n += 1;
                *n
            }
            None => {
                seen.push((p, 0));
                0
            }
        };
        out.push((p, n));
    }
    out
}

#[test]
fn a_failure_at_every_step_of_a_whole_import_ends_in_the_same_library_after_a_continue() {
    let (src, before) = mixed();
    let (update, rows) = (true, 4);
    let (want, want_rows) = uninterrupted(&src, &before, update, rows);
    let all = passes(&src, &before, update, rows);
    let names: BTreeSet<&str> = all.iter().map(|(p, _)| *p).collect();
    for point in ["turn.before-checkpoint", "checkpoint.before-commit", "exceptions.write", "turn.applied", "search.try"] {
        // ("search.try" is passed only when a record is refused: its own test)
        assert!(names.contains(point) || point == "search.try", "{point}: {names:?}");
    }
    assert!(all.len() > 100, "{}", all.len());
    let mut ended_how: BTreeMap<String, usize> = BTreeMap::new();
    for (i, (point, nth)) in all.iter().enumerate() {
        for action in [Action::Fail, Action::Panic, Action::Full] {
            // (a full drive only at the first pass of each point: the same code runs)
            if action == Action::Full && *nth > 0 {
                continue;
            }
            let (dir, mut s) = library(&format!("sweep-{i}-{action:?}"), &src, &before);
            let mut run = s.begin_import(begin_source(update), RunOptions::default()).unwrap();
            run.set_chunk_rows(rows);
            fault::arm_point(point, *nth, action);
            let ended = finish(&mut s, &mut run, &mut Synth::new(src.clone()));
            fault::disarm_points();
            *ended_how.entry(format!("{:?}", std::mem::discriminant(&ended.end))).or_default() += 1;
            // the process ends here: the library is opened from what is on disk
            drop(run);
            drop(s);
            let mut s = reopen(&dir);
            if s.catalog.imports().values().all(|r| r.header.status == ImportStatus::Complete) && !s.catalog.imports().is_empty() {
                // (the fault came at the last step: it was after the end, or the end did not need it)
            } else {
                let again = go_on(&mut s, &src, update, rows, RunOptions::default());
                assert_eq!(again.end, End::Complete, "{point}#{nth} {action:?}: {again:?} after {:?}", ended.end);
            }
            assert_eq!(canonical(&s.catalog), want, "{point}#{nth} {action:?} ({:?})", ended.end);
            assert_eq!(rows_of(&s), want_rows, "{point}#{nth} {action:?}");
            assert_eq!(s.catalog.imports().len(), 1, "{point}#{nth} {action:?}");
        }
    }
    // (every kind of end was met: the sweep reached failures, tears and completions)
    assert!(ended_how.len() >= 2, "{ended_how:?}");
}

const CHILD: &str = "import_run::tests::interrupted::child_that_ends_at_a_point";

#[test]
fn a_process_that_ends_at_a_point_of_a_whole_import_leaves_a_library_that_continues_to_the_same_end() {
    let (src, before) = mixed();
    let (update, rows) = (true, 4);
    let (want, want_rows) = uninterrupted(&src, &before, update, rows);
    let all = passes(&src, &before, update, rows);
    // the first and the last pass of each point, and one in the middle
    let mut picks: Vec<(&'static str, usize)> = Vec::new();
    let mut names: Vec<&'static str> = Vec::new();
    for (p, _) in &all {
        if !names.contains(p) {
            names.push(p);
        }
    }
    for name in names {
        let of: Vec<usize> = all.iter().filter(|(p, _)| *p == name).map(|(_, n)| *n).collect();
        for n in [of.first(), of.get(of.len() / 2), of.last()].into_iter().flatten() {
            if !picks.contains(&(name, *n)) {
                picks.push((name, *n));
            }
        }
    }
    for (k, (point, nth)) in picks.iter().enumerate() {
        let (dir, s) = library(&format!("kill-{k}"), &src, &before);
        drop(s);
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", CHILD, "--ignored", "--test-threads=1", "--nocapture"])
            .env("IMPORT_RUN_KILL_DIR", dir.path())
            .env("IMPORT_RUN_KILL_POINT", point)
            .env("IMPORT_RUN_KILL_NTH", nth.to_string())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(!status.success(), "{point}#{nth}: the child was to end there");
        let mut s = reopen(&dir);
        if !s.catalog.imports().values().any(|r| r.header.status == ImportStatus::Complete) {
            let again = go_on(&mut s, &src, update, rows, RunOptions::default());
            assert_eq!(again.end, End::Complete, "{point}#{nth}: {again:?}");
        }
        assert_eq!(canonical(&s.catalog), want, "{point}#{nth}");
        assert_eq!(rows_of(&s), want_rows, "{point}#{nth}");
    }
}

/// The child: opens the library the parent made, arms an abort at the point, and runs the import.
#[test]
#[ignore = "the child of a_process_that_ends_at_a_point_of_a_whole_import_leaves_a_library_that_continues_to_the_same_end"]
fn child_that_ends_at_a_point() {
    let (Some(dir), Some(point), Some(nth)) =
        (std::env::var_os("IMPORT_RUN_KILL_DIR"), std::env::var("IMPORT_RUN_KILL_POINT").ok(), std::env::var("IMPORT_RUN_KILL_NTH").ok())
    else {
        return;
    };
    let (src, _) = mixed();
    let mut s = Session::new().with_fs();
    s.open_library(&dir, false).unwrap();
    let mut run = s.begin_import(begin_source(true), RunOptions::default()).unwrap();
    run.set_chunk_rows(4);
    let point: &'static str = Box::leak(point.into_boxed_str());
    fault::arm_point(point, nth.parse().unwrap(), Action::Abort);
    let ended = finish(&mut s, &mut run, &mut Synth::new(src));
    panic!("the process was to end at `{point}`, and the run ended {ended:?}");
}

#[test]
fn the_library_closed_under_a_run_ends_it_as_interrupted_and_writes_nothing() {
    let (src, before) = mixed();
    let (dir, mut s) = library("closed", &src, &before);
    let mut run = s.begin_import(begin_source(true), RunOptions::default()).unwrap();
    run.set_chunk_rows(4);
    let mut synth = Synth::new(src.clone());
    for _ in 0..3 {
        run.step(&mut s, TurnHost::Frame, &mut synth);
    }
    s.close_library().unwrap();
    let ended = finish(&mut s, &mut run, &mut synth);
    assert_eq!((ended.end, ended.status), (End::Interrupted, StatusWritten::NotWritten));
    drop(run);
    drop(s);
    // the import reads as interrupted at the next open, and goes on from where it was
    let mut s = reopen(&dir);
    assert_eq!(s.unfinished_imports().iter().map(|b| b.state).collect::<Vec<_>>(), [ImportState::Interrupted]);
    let again = go_on(&mut s, &src, true, 4, RunOptions::default());
    assert_eq!(again.end, End::Complete);
    assert_eq!(canonical(&s.catalog), expected(&src, &before, true, &no_left_out()));
}

#[test]
fn an_import_that_failed_goes_on_in_the_same_session_once_the_cause_is_gone() {
    let (src, before) = mixed();
    let (update, rows) = (true, 4);
    let (want, want_rows) = uninterrupted(&src, &before, update, rows);
    let all = passes(&src, &before, update, rows);
    let names: BTreeSet<&'static str> = all.iter().map(|(p, _)| *p).collect();
    for point in names {
        let last = all.iter().filter(|(p, _)| *p == point).count() - 1;
        for nth in BTreeSet::from([0, last / 2, last]) {
            for action in [Action::Full, Action::Fail, Action::Panic] {
                let what = format!("{point}#{nth} {action:?}");
                let (dir, mut s) = library("same-session", &src, &before);
                let mut run = s.begin_import(begin_source(update), RunOptions::default()).unwrap();
                run.set_chunk_rows(rows);
                fault::arm_point(point, nth, action);
                let first = finish(&mut s, &mut run, &mut Synth::new(src.clone()));
                fault::disarm_points();
                // (an ending that was not durable is over in memory: the next save writes it, there is nothing to continue)
                let over = s.catalog.import(first.import).is_some_and(|r| r.header.status.is_terminal());
                if first.end != End::Complete && !over {
                    let again = go_on(&mut s, &src, update, rows, RunOptions::default());
                    assert_eq!(again.end, End::Complete, "{what}: {again:?} after {:?}", first.end);
                }
                assert_eq!(canonical(&s.catalog), want, "{what}: {:?}", first.end);
                s.persist().unwrap_or_else(|e| panic!("{what}: {e}"));
                drop(s);
                // and what the session showed is what is on disk
                let s = reopen(&dir);
                assert_eq!(canonical(&s.catalog), want, "{what}, opened again");
                assert_eq!(rows_of(&s), want_rows, "{what}, opened again");
                let status = s.catalog.import(s.catalog.imports().keys().copied().next().unwrap()).unwrap().header.status;
                assert_eq!((s.catalog.imports().len(), status), (1, ImportStatus::Complete), "{what}");
            }
        }
    }
}
