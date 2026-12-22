//! A start over that is stopped (the process ends, a step fails, the library is let go, the user cancels) and continued: the
//! library it comes to is the one an uninterrupted start over leaves, and the final counts are the same.
//!
//! Each case opens a copy of one template library (an import stopped just before it completes), so that the sweeps do not pay
//! for an import each time.

use lcc_catalog::imports::ImportKind;

use super::*;

const ROWS: usize = 3;

/// A small source with a bit of everything.
fn tiny() -> (Src, Before) {
    let mut src = Src::masters(7, 3);
    src.colls = vec![
        SrcColl { id: 1, name: "Trips".into(), parent: None, kind: CollKind::Set, members: vec![], poison: false },
        SrcColl { id: 2, name: "Goa".into(), parent: Some(1), kind: CollKind::Collection, members: vec![10, 20, 30], poison: false },
        SrcColl { id: 3, name: "Existing".into(), parent: None, kind: CollKind::Collection, members: vec![40, 50], poison: false },
    ];
    src.stacks = vec![SrcStack { id: 1, members: vec![50, 60], poison: false }];
    let before =
        Before { masters: [(10, Was::Different), (20, Was::Different), (40, Was::Same)].into(), existing_album: Some(("Existing".into(), vec![10])) };
    (src, before)
}

fn template() -> Template {
    let (src, before) = tiny();
    imported("over-template", &src, &before, true, 4).closed()
}

/// A whole undisturbed start over of a copy: how many steps it takes, how it ended.
fn reference(t: &Template) -> (usize, OverEnded) {
    let (_d, mut s) = t.open("ref");
    let mut run = s.begin_start_over(t.id, true).unwrap();
    run.set_turn_rows(ROWS);
    let mut n = 0;
    loop {
        n += 1;
        if let OverStep::Ended(e) = run.step(&mut s, TurnHost::Frame) {
            assert_eq!(e.end, End::Complete, "{e:?}");
            assert_eq!(dump(&s.catalog), t.was);
            assert_eq!(canonical(&s.catalog), t.canon_was);
            return (n, e);
        }
    }
}

fn sum(a: &OverCounts, b: &OverCounts) -> OverCounts {
    OverCounts {
        turns: a.turns + b.turns,
        stacks_removed: a.stacks_removed + b.stacks_removed,
        albums_removed: a.albums_removed + b.albums_removed,
        albums_stripped: a.albums_stripped + b.albums_stripped,
        photos_removed: a.photos_removed + b.photos_removed,
        photos_already_gone: a.photos_already_gone + b.photos_already_gone,
        photos_restored: a.photos_restored + b.photos_restored,
        photos_kept_changed_since: a.photos_kept_changed_since + b.photos_kept_changed_since,
        photos_restore_gone: a.photos_restore_gone + b.photos_restore_gone,
    }
}

#[test]
fn a_start_over_stopped_after_every_step_continues_to_the_same_library_and_the_same_counts() {
    let t = template();
    let (steps, want) = reference(&t);
    assert!(steps >= 8, "{steps}");
    assert!(want.counts.turns >= 6 && want.counts.photos_removed > 0 && want.counts.photos_restored == 2, "{want:?}");
    for stop_after in 0..steps - 1 {
        let (dir, mut s) = t.open(&format!("stop-{stop_after}"));
        let mut run = s.begin_start_over(t.id, true).unwrap();
        run.set_turn_rows(ROWS);
        for _ in 0..stop_after {
            assert!(!matches!(run.step(&mut s, TurnHost::Frame), OverStep::Ended(_)));
        }
        let first = run.counts().clone();
        // the process ends: nothing is closed
        drop(run);
        drop(s);
        let mut s = reopen(&dir);
        let again = go_on(&mut s, t.id, ROWS);
        assert_eq!(again.end, End::Complete, "stopped after {stop_after}: {again:?}");
        assert_eq!(dump(&s.catalog), t.was, "stopped after {stop_after}");
        assert_eq!(again.result, want.result, "stopped after {stop_after}: the final counts are the same");
        assert_eq!(sum(&first, &again.counts), want.counts, "stopped after {stop_after}: the work of the two runs is the work of one");
        assert!(s.catalog.imports().is_empty(), "stopped after {stop_after}");
    }
}

/// Every pass of every point of a whole start over, with how often each was passed before.
fn passes(t: &Template) -> Vec<(&'static str, usize)> {
    let (_d, mut s) = t.open("passes");
    let mut run = s.begin_start_over(t.id, true).unwrap();
    run.set_turn_rows(ROWS);
    fault::start_listing();
    let ended = over_finish(&mut s, &mut run);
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
fn a_failure_at_every_pass_of_every_point_of_a_whole_start_over_ends_in_the_same_library_after_a_continue() {
    let t = template();
    let (_, want) = reference(&t);
    let all = passes(&t);
    let names: BTreeSet<&str> = all.iter().map(|(p, _)| *p).collect();
    for point in ["turn.before-checkpoint", "checkpoint.before-commit", "turn.applied", "turn.before-persist", "startover.plan"] {
        assert!(names.contains(point), "{point}: {names:?}");
    }
    assert!(all.len() > 80, "{}", all.len());
    for (i, (point, nth)) in all.iter().enumerate() {
        for action in [Action::Fail, Action::Panic, Action::Full] {
            // (a full drive only at the first pass of each point: the same code runs)
            if action == Action::Full && *nth > 0 {
                continue;
            }
            let what = format!("{point}#{nth} {action:?} ({i})");
            // one: the process ends after the failure; the library is opened from what is on disk
            let (dir, mut s) = t.open(&format!("sweep-{i}"));
            let mut run = s.begin_start_over(t.id, true).unwrap();
            run.set_turn_rows(ROWS);
            fault::arm_point(point, *nth, action);
            let ended = over_finish(&mut s, &mut run);
            fault::disarm_points();
            drop(run);
            drop(s);
            let mut s = reopen(&dir);
            if s.catalog.import(t.id).is_some() {
                let again = go_on(&mut s, t.id, ROWS);
                assert_eq!(again.end, End::Complete, "{what}: {again:?} after {:?}", ended.end);
                assert_eq!(again.result, want.result, "{what}");
            }
            assert_eq!(dump(&s.catalog), t.was, "{what} ({:?})", ended.end);
            assert!(s.catalog.imports().is_empty(), "{what}");
            // two: the same session goes on once the cause is gone
            let (dir, mut s) = t.open(&format!("sweep-same-{i}"));
            let mut run = s.begin_start_over(t.id, true).unwrap();
            run.set_turn_rows(ROWS);
            fault::arm_point(point, *nth, action);
            let first = over_finish(&mut s, &mut run);
            fault::disarm_points();
            // (an ending that was not durable is over in memory: the next save writes it, there is nothing to continue)
            if first.end != End::Complete && s.catalog.import(t.id).is_some() {
                let again = go_on(&mut s, t.id, ROWS);
                assert_eq!(again.end, End::Complete, "{what} (same session): {again:?} after {:?}", first.end);
                assert_eq!(again.result, want.result, "{what} (same session)");
            }
            assert_eq!(dump(&s.catalog), t.was, "{what} (same session): {:?}", first.end);
            s.persist().unwrap_or_else(|e| panic!("{what}: {e}"));
            drop(s);
            let s = reopen(&dir);
            assert_eq!(dump(&s.catalog), t.was, "{what}, opened again");
            assert!(s.catalog.imports().is_empty(), "{what}, opened again");
        }
    }
}

// ---- a process that ends

const CHILD: &str = "import_run::tests::over_interrupted::child_that_ends";

fn kill(dir: &lcc_testkit::TempDir, env: &[(&str, String)]) {
    let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", CHILD, "--ignored", "--test-threads=1", "--nocapture"]).env("OVER_KILL_DIR", dir.path());
    for (k, v) in env {
        cmd.env(k, v);
    }
    let status = cmd.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().unwrap();
    assert!(!status.success(), "{env:?}: the child was to end there");
}

#[test]
fn a_process_that_ends_at_a_point_of_a_whole_start_over_leaves_a_library_that_continues_to_the_same_end() {
    let t = template();
    let (_, want) = reference(&t);
    let all = passes(&t);
    // the first, a middle and the last pass of each point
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
        let (dir, s) = t.open(&format!("kill-{k}"));
        drop(s);
        kill(&dir, &[("OVER_KILL_POINT", point.to_string()), ("OVER_KILL_NTH", nth.to_string())]);
        let mut s = reopen(&dir);
        if s.catalog.import(t.id).is_some() {
            let again = go_on(&mut s, t.id, ROWS);
            assert_eq!(again.end, End::Complete, "{point}#{nth}: {again:?}");
            assert_eq!(again.result, want.result, "{point}#{nth}");
        }
        assert_eq!(dump(&s.catalog), t.was, "{point}#{nth}");
    }
}

/// The child: opens the library the parent made, and begins the start over; it ends at an armed point (`OVER_KILL_POINT`), or
/// after the nth turn of `RestorePhotos` (`OVER_KILL_AFTER_RESTORE`).
#[test]
#[ignore = "the child of the tests that end a process in the middle of a start over"]
fn child_that_ends() {
    let Some(dir) = std::env::var_os("OVER_KILL_DIR") else { return };
    let rows: usize = std::env::var("OVER_KILL_ROWS").ok().and_then(|v| v.parse().ok()).unwrap_or(ROWS);
    let mut s = Session::new().with_fs();
    s.open_library(std::path::Path::new(&dir), false).unwrap();
    let id = *s.catalog.imports().keys().next().unwrap();
    let mut run = s.begin_start_over(id, true).unwrap();
    run.set_turn_rows(rows);
    if let (Ok(point), Ok(nth)) = (std::env::var("OVER_KILL_POINT"), std::env::var("OVER_KILL_NTH")) {
        let point: &'static str = Box::leak(point.into_boxed_str());
        fault::arm_point(point, nth.parse().unwrap(), Action::Abort);
    }
    let after: Option<usize> = std::env::var("OVER_KILL_AFTER_RESTORE").ok().and_then(|v| v.parse().ok());
    let mut restore_turns = 0;
    loop {
        match run.step(&mut s, TurnHost::Frame) {
            OverStep::Ended(e) => panic!("the process was to end, and the start over ended {e:?}"),
            OverStep::Progress(OverProgress::Turn { phase: Phase::RestorePhotos, .. }) => {
                restore_turns += 1;
                if after == Some(restore_turns) {
                    std::process::abort();
                }
            }
            _ => {}
        }
    }
}

#[test]
fn a_process_that_ends_between_two_turns_of_the_restore_whose_border_is_inside_a_group_continues_to_the_same_end() {
    // 120 updated photos in one chunk: groups of 50, 50 and 20; turns of 30 end at 30, 60, 90 and 120 through the chunk
    let src = Src::masters(120, 0);
    let before = Before { masters: src.masters.iter().map(|m| (m.id, Was::Different)).collect(), existing_album: None };
    for sizes in [vec![50, 50, 20], vec![50, 49, 21], vec![40, 40, 40]] {
        for after in [1usize, 2, 3] {
            let tag = format!("kill-group-{sizes:?}-{after}");
            let (dir, mut s) = library(&tag, &src, &before);
            let c = craft_updates(&mut s, &src, &sizes, None);
            drop(s);
            kill(&dir, &[("OVER_KILL_AFTER_RESTORE", after.to_string()), ("OVER_KILL_ROWS", "30".into())]);
            let mut s = reopen(&dir);
            let rec = s.catalog.import(c.id).expect("the record is there");
            assert_eq!(rec.header.cursor, Cursor::RestorePhotos { chunk: 0, index: 30 * after as u64 }, "{tag}: the border is where the turn ended");
            assert_eq!(rec.header.kind, ImportKind::StartOver);
            let again = go_on(&mut s, c.id, 30);
            assert_eq!(again.end, End::Complete, "{tag}: {again:?}");
            assert_eq!(dump(&s.catalog), c.was, "{tag}");
            assert_eq!(again.counts.photos_restored, 120 - 30 * after as u64, "{tag}: only what was left");
            assert_eq!(again.counts.photos_kept_changed_since, 0, "{tag}: a photo behind the cursor is never judged again");
            assert_eq!(again.result.map(|r| (r.restored, r.kept_changed_since)), Some((120, 0)), "{tag}");
        }
    }
}

// ---- cancel

#[test]
fn a_start_over_cancelled_between_any_two_turns_ends_cancelled_and_a_continue_goes_on() {
    let t = template();
    let (steps, want) = reference(&t);
    for stop_after in 0..steps - 1 {
        let (dir, mut s) = t.open(&format!("cancel-{stop_after}"));
        let mut run = s.begin_start_over(t.id, true).unwrap();
        run.set_turn_rows(ROWS);
        for _ in 0..stop_after {
            assert!(!matches!(run.step(&mut s, TurnHost::Frame), OverStep::Ended(_)));
        }
        let landed = dump(&s.catalog);
        run.cancel();
        let ended = over_finish(&mut s, &mut run);
        assert_eq!(ended.end, End::Cancelled, "{stop_after}: {ended:?}");
        assert_eq!(ended.status, StatusWritten::Written, "{stop_after}");
        assert_eq!(dump(&s.catalog), landed, "{stop_after}: what landed stays");
        assert!(!s.import_active(), "{stop_after}: the run let go of the library");
        assert_eq!(s.catalog.import(t.id).unwrap().header.status, ImportStatus::Cancelled);
        // the status is saved: a crash now reads it
        drop(run);
        drop(s);
        let mut s = reopen(&dir);
        assert_eq!(s.catalog.import(t.id).unwrap().header.status, ImportStatus::Cancelled, "{stop_after}");
        let again = go_on(&mut s, t.id, ROWS);
        assert_eq!(again.end, End::Complete, "{stop_after}: {again:?}");
        assert_eq!(again.result, want.result, "{stop_after}");
        assert_eq!(dump(&s.catalog), t.was, "{stop_after}");
    }
}

#[test]
fn a_step_that_waits_changes_nothing_and_a_start_over_goes_on_when_the_wait_is_over() {
    let t = template();
    let (steps, want) = reference(&t);
    for wait_at in 0..steps - 1 {
        let (_dir, mut s) = t.open(&format!("wait-{wait_at}"));
        let mut run = s.begin_start_over(t.id, true).unwrap();
        run.set_turn_rows(ROWS);
        for _ in 0..wait_at {
            assert!(!matches!(run.step(&mut s, TurnHost::Frame), OverStep::Ended(_)));
        }
        let landed = (dump(&s.catalog), s.catalog.imports().clone());
        s.selection = crate::Selection::single(s.catalog.photos().next().unwrap().id);
        s.begin_interaction("drag").unwrap();
        // (some steps need no turn and do not wait: the counting)
        let step = run.step(&mut s, TurnHost::Frame);
        let waited = matches!(step, OverStep::Waits(Wait::Interaction));
        if waited {
            assert_eq!((dump(&s.catalog), s.catalog.imports().clone()), landed, "{wait_at}: a wait changes nothing");
        }
        s.end_interaction().unwrap();
        let ended = over_finish(&mut s, &mut run);
        assert_eq!(ended.end, End::Complete, "{wait_at}");
        assert_eq!(dump(&s.catalog), t.was, "{wait_at}");
        assert_eq!(ended.result, want.result, "{wait_at}");
    }
}
