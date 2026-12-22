//! A stop or a failure at every step of the turn and of the checkpoint: what the library holds after it, and what the turn says.

use lcc_catalog::imports::ImportStatus;
use lcc_catalog::{Op, PhotoId};

use super::*;

/// The points an undisturbed turn passes (and how often): a step added to the turn or the checkpoint is covered by itself.
fn points_of_a_turn() -> Vec<(&'static str, usize)> {
    let (_d, mut s) = env("points");
    let run = s.begin_import_run().unwrap();
    // (an edit in the log, so that the log is not empty and its reset is a step too)
    s.commit("rate", Op::SetRating { id: PhotoId(5), rating: 2 }).unwrap();
    s.persist().unwrap();
    fault::start_listing();
    assert_eq!(run_chunk(&mut s, &run, TurnHost::Frame, &first_chunk()), TurnOutcome::Landed);
    let passed = fault::take_passed();
    let mut counted: Vec<(&'static str, usize)> = Vec::new();
    for p in passed {
        match counted.iter_mut().find(|(q, _)| *q == p) {
            Some((_, n)) => *n += 1,
            None => counted.push((p, 1)),
        }
    }
    counted
}

#[test]
fn an_undisturbed_turn_lists_every_step_it_passed() {
    let points = points_of_a_turn();
    let names: Vec<&str> = points.iter().map(|(n, _)| *n).collect();
    for want in [
        "turn.before-persist",
        "turn.persisted",
        "turn.before-apply",
        "turn.applied",
        "turn.caches",
        "turn.before-checkpoint",
        "checkpoint.begin",
        "checkpoint.encoded",
        "checkpoint.half",
        "checkpoint.before-commit",
        "checkpoint.landed",
        "checkpoint.log-reset",
        "turn.after-checkpoint",
        "turn.durable",
    ] {
        assert!(names.contains(&want), "{want} was not passed: {names:?}");
    }
}

/// The library after a stop, told apart: what the turn says it is, and what a reopen of the disk says it is.
fn judge(tag: &str, point: &str, nth: usize, action: Action, before: &Dump, after: &Dump) -> &'static str {
    let case = format!("{point}#{nth} {action:?}");
    // run 1: the process dies after the fault (nothing is closed), the library is opened again from the disk
    let (dir, mut s) = env(&format!("{tag}-a"));
    let run = s.begin_import_run().unwrap();
    s.commit("rate", Op::SetRating { id: PhotoId(5), rating: 2 }).unwrap();
    s.persist().unwrap();
    let (before, after) = (with_edit(before), with_edit(after));
    fault::arm_point(point, nth, action);
    let out = run_chunk(&mut s, &run, TurnHost::Frame, &first_chunk());
    fault::disarm_points();
    let live = dump(&s);
    drop(run);
    drop(s);
    let disk = dump(&reopen(&dir));
    assert!(disk == before || disk == after, "{case}: the disk holds half of the chunk ({out:?})");
    let class = match &out {
        TurnOutcome::Landed => "landed",
        TurnOutcome::Refused(_) => "refused",
        TurnOutcome::NotDurable(_) => "not durable",
        TurnOutcome::Torn(_) => "torn",
        other => panic!("{case}: {other:?}"),
    };
    match &out {
        TurnOutcome::Landed => assert_eq!(disk, after, "{case}: landed, and the disk does not have it"),
        TurnOutcome::Refused(_) => {
            assert_eq!(live, before, "{case}: refused, and the records changed");
            assert_eq!(disk, before, "{case}");
        }
        TurnOutcome::NotDurable(_) => assert_eq!(live, after, "{case}: not durable but not applied"),
        TurnOutcome::Torn(_) => assert_eq!(live, disk, "{case}: after the reopen the session holds what the disk holds"),
        other => panic!("{case}: {other:?}"),
    }
    // run 2: the same, and the rescue snapshot that follows a lost change makes the library whole
    let (dir, mut s) = env(&format!("{tag}-b"));
    let run = s.begin_import_run().unwrap();
    s.commit("rate", Op::SetRating { id: PhotoId(5), rating: 2 }).unwrap();
    s.persist().unwrap();
    fault::arm_point(point, nth, action);
    let out = run_chunk(&mut s, &run, TurnHost::Frame, &first_chunk());
    fault::disarm_points();
    if matches!(out, TurnOutcome::NotDurable(_)) {
        s.persist_if_dirty();
        s.persist().unwrap();
        assert_eq!(s.library.as_ref().unwrap().journal.lost(), 0, "{case}: the rescue saved what was lost");
        drop(run);
        drop(s);
        assert_eq!(dump(&reopen(&dir)), after, "{case}: the rescue wrote the chunk and its rows together");
    }
    class
}

/// The dumps of `env` with the edit that `judge` makes first (photo 5 rated 2).
fn with_edit(d: &Dump) -> Dump {
    let mut photos = d.photos.clone();
    if let Some(p) = photos.iter_mut().find(|p| p.id == PhotoId(5)) {
        p.rating = 2;
    }
    Dump { photos, albums: d.albums.clone(), imports: d.imports.clone() }
}

#[test]
fn a_fault_at_every_point_of_the_turn_leaves_the_library_before_the_chunk_or_after_it_and_nothing_between() {
    let (before, after) = before_and_after("matrix-ref", &first_chunk());
    let mut cases = 0;
    let mut classes = std::collections::BTreeSet::new();
    for (point, passes) in points_of_a_turn() {
        for nth in 0..passes {
            for action in [Action::Fail, Action::Full, Action::Panic] {
                classes.insert(judge(&format!("m{cases}"), point, nth, action, &before, &after));
                cases += 1;
            }
        }
    }
    assert!(cases >= 40, "{cases} cases");
    // (a matrix that only ever lands would prove nothing)
    assert_eq!(classes.into_iter().collect::<Vec<_>>(), ["landed", "not durable", "refused"]);
}

fn outcome_at(point: &'static str, action: Action) -> TurnOutcome {
    let (_d, mut s) = env("outcome-at");
    let run = s.begin_import_run().unwrap();
    s.commit("rate", Op::SetRating { id: PhotoId(5), rating: 2 }).unwrap();
    fault::arm_point(point, 0, action);
    let out = run_chunk(&mut s, &run, TurnHost::Frame, &first_chunk());
    fault::disarm_points();
    out
}

#[test]
fn a_full_drive_and_a_failing_write_at_each_step_are_told_by_their_kind() {
    use FailKind::{DiskFull, Internal, LogWriteFailed};
    // (point, what a failed write there ends in, what a full drive ends in)
    type Mk = fn(FailKind) -> TurnOutcome;
    let not_ready: Mk = |k| TurnOutcome::Refused(Refusal::NotReady(k));
    let not_durable: Mk = TurnOutcome::NotDurable;
    let table: [(&'static str, Mk); 8] = [
        ("turn.before-persist", not_ready),
        ("turn.persisted", not_ready),
        ("turn.before-apply", not_ready),
        ("turn.applied", not_durable),
        ("turn.caches", not_durable),
        ("turn.before-checkpoint", not_durable),
        ("checkpoint.encoded", not_durable),
        ("checkpoint.before-commit", not_durable),
    ];
    for (point, make) in table {
        assert_eq!(outcome_at(point, Action::Fail), make(LogWriteFailed), "{point}: a write fails");
        assert_eq!(outcome_at(point, Action::Full), make(DiskFull), "{point}: the drive is full");
        // (a panic before the chunk is applied is a refusal; after it, not durable. One inside the store is told by the store as
        // a damaged one, which reaches the turn as a failed write)
        let panicked = outcome_at(point, Action::Panic);
        match make(Internal) {
            TurnOutcome::Refused(_) => assert_eq!(panicked, TurnOutcome::Refused(Refusal::NotReady(Internal)), "{point}: a panic"),
            _ => assert!(matches!(panicked, TurnOutcome::NotDurable(_)), "{point}: a panic: {panicked:?}"),
        }
    }
    // the checkpoint's own steps: the store's error, typed
    assert_eq!(outcome_at("checkpoint.half", Action::Full), TurnOutcome::NotDurable(DiskFull));
    assert_eq!(outcome_at("checkpoint.begin", Action::Fail), TurnOutcome::NotDurable(LogWriteFailed));
}

#[test]
fn a_log_that_cannot_be_written_does_not_stop_the_chunk_and_loses_neither_it_nor_the_edit() {
    let (dir, mut s) = env("log-down");
    let run = s.begin_import_run().unwrap();
    let guard = lcc_catalog::fail_log_writes_under(dir.path());
    s.commit("rate", Op::SetRating { id: PhotoId(5), rating: 3 }).unwrap();
    let out = run_chunk(&mut s, &run, TurnHost::Frame, &first_chunk());
    drop(guard);
    // the checkpoint does not go through the log: it saves the chunk, and with it the change the log lost
    assert_eq!(out, TurnOutcome::Landed);
    let after = dump(&s);
    drop(run);
    drop(s);
    let s = reopen(&dir);
    assert_eq!(dump(&s), after);
    assert_eq!(s.catalog.photo(PhotoId(5)).unwrap().rating, 3);
}

#[test]
fn a_checkpoint_that_returns_an_error_after_its_commit_landed_is_durable_by_the_counters() {
    // the log's reset fails after the store holds the chunk: the journal counts it, whatever the call returned
    let (dir, mut s) = env("landed-then-error");
    let run = s.begin_import_run().unwrap();
    s.commit("rate", Op::SetRating { id: PhotoId(5), rating: 2 }).unwrap();
    fault::arm_point("checkpoint.log-reset", 0, Action::Fail);
    let out = run_chunk(&mut s, &run, TurnHost::Frame, &first_chunk());
    fault::disarm_points();
    assert_eq!(out, TurnOutcome::Landed, "the store has it");
    let lib = s.library.as_ref().unwrap();
    assert_eq!(lib.journal.lost(), 0);
    let after = dump(&s);
    drop(run);
    drop(s);
    assert_eq!(dump(&reopen(&dir)), after);
}

#[test]
fn a_store_that_has_the_chunk_when_the_call_failed_is_not_counted_and_the_rescue_writes_nothing_twice() {
    // the other way round: the checkpoint's own call fails after the store's commit, and the journal's counters did not move
    let (dir, mut s) = env("landed-in-store");
    let run = s.begin_import_run().unwrap();
    fault::arm_point("checkpoint.landed", 0, Action::Fail);
    let out = run_chunk(&mut s, &run, TurnHost::Frame, &first_chunk());
    fault::disarm_points();
    assert_eq!(out, TurnOutcome::NotDurable(FailKind::LogWriteFailed), "the counters did not say it was saved");
    let after = dump(&s);
    // a crash now: the store has the chunk, wholly
    let crashed = {
        let (d2, mut s2) = env("landed-in-store-2");
        let run2 = s2.begin_import_run().unwrap();
        fault::arm_point("checkpoint.landed", 0, Action::Fail);
        let _ = run_chunk(&mut s2, &run2, TurnHost::Frame, &first_chunk());
        fault::disarm_points();
        drop(run2);
        drop(s2);
        dump(&reopen(&d2))
    };
    assert_eq!(crashed, after);
    // and the rescue, which the engine makes at its next save, leaves the library as it is
    s.persist_if_dirty();
    s.persist().unwrap();
    assert_eq!(s.library.as_ref().unwrap().journal.lost(), 0);
    drop(run);
    drop(s);
    assert_eq!(dump(&reopen(&dir)), after);
}

#[test]
fn a_chunk_applied_and_not_saved_is_saved_with_its_rows_by_the_rescue_with_the_users_edit_after_it() {
    let (dir, mut s) = env("rescue-edit");
    let run = s.begin_import_run().unwrap();
    fault::arm_point("checkpoint.before-commit", 0, Action::Fail);
    let out = run_chunk(&mut s, &run, TurnHost::Frame, &first_chunk());
    fault::disarm_points();
    assert_eq!(out, TurnOutcome::NotDurable(FailKind::LogWriteFailed));
    assert_eq!(s.library.as_ref().unwrap().journal.lost(), 1, "counted as a lost change");
    // the user edits a photo of the chunk, and one that was there
    s.commit("rate", Op::SetRating { id: PhotoId(101), rating: 5 }).unwrap();
    s.commit("rate", Op::SetRating { id: PhotoId(1), rating: 1 }).unwrap();
    // the log cannot take them: appends wait for the snapshot that saves the lost change
    s.persist().unwrap();
    assert_eq!(s.library.as_ref().unwrap().journal.lost(), 0);
    assert_eq!(s.library.as_ref().unwrap().journal.log_records(), 0, "chunk, rows and both edits are in one checkpoint, not in the log");
    let after = dump(&s);
    drop(run);
    drop(s);
    let s = reopen(&dir);
    assert_eq!(dump(&s), after, "the chunk, its rows and the edits are all there");
    assert_eq!(s.catalog.photo(PhotoId(101)).unwrap().rating, 5);
    assert_eq!(s.catalog.import(IMP).unwrap().chunks.len(), 1);
}

#[test]
fn the_same_and_then_a_crash_loses_the_chunk_the_rows_and_the_edit_together() {
    let (dir, mut s) = env("crash-edit");
    let before = dump(&s);
    let run = s.begin_import_run().unwrap();
    fault::arm_point("checkpoint.before-commit", 0, Action::Fail);
    let out = run_chunk(&mut s, &run, TurnHost::Frame, &first_chunk());
    fault::disarm_points();
    assert!(matches!(out, TurnOutcome::NotDurable(_)));
    s.commit("rate", Op::SetRating { id: PhotoId(1), rating: 1 }).unwrap();
    // the edit was not written to the log (that would replay it over a library that lacks the chunk), it waits with the chunk
    assert_eq!(s.pending_log.len(), 1);
    drop(run);
    drop(s); // the crash
    let s = reopen(&dir);
    assert_eq!(dump(&s), before, "neither the chunk nor half of it, and the edit with it: it never reached the disk");
    assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().rating, 0);
}

#[test]
fn a_close_after_a_chunk_that_is_not_saved_saves_it_whole() {
    let (dir, mut s) = env("close-after");
    let run = s.begin_import_run().unwrap();
    fault::arm_point("checkpoint.before-commit", 0, Action::Fail);
    let out = run_chunk(&mut s, &run, TurnHost::Frame, &first_chunk());
    fault::disarm_points();
    assert!(matches!(out, TurnOutcome::NotDurable(_)));
    let after = dump(&s);
    // closing is not refused while an import runs, and it saves the whole catalog
    s.close_library().unwrap();
    drop(run);
    drop(s);
    assert_eq!(dump(&reopen(&dir)), after);
}

#[test]
fn a_backup_made_after_a_chunk_that_is_not_saved_holds_the_chunk_with_its_rows() {
    let (dir, mut s) = env("backup-after");
    let run = s.begin_import_run().unwrap();
    fault::arm_point("checkpoint.before-commit", 0, Action::Fail);
    let out = run_chunk(&mut s, &run, TurnHost::Frame, &first_chunk());
    fault::disarm_points();
    assert!(matches!(out, TurnOutcome::NotDurable(_)));
    let root = dir.join("backups");
    let started = s.start_backup(Some(&root), lcc_catalog::manifest::Reason::Manual);
    let mut made = None;
    if started.is_ok() {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            if let Some(e) = s.poll_backup() {
                if let crate::backup_task::BackupEvent::Done(folder, _) = e {
                    made = Some(folder);
                }
                break;
            }
            assert!(std::time::Instant::now() < until);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    // (the backup starts with a checkpoint of the whole catalog, which is the rescue: it is made, and holds both)
    assert!(started.is_ok() && made.is_some());
    s.persist_if_dirty();
    s.persist().unwrap();
    if let Some(folder) = made {
        let copy = lcc_testkit::TempDir::new("it-backup-after-copy");
        let mut other = Session::new().with_fs();
        copy_dir(&folder, &copy);
        other.open_library(&copy, false).unwrap();
        let d = dump(&other);
        let has_photos = d.photos.iter().any(|p| p.id == PhotoId(101));
        let has_rows = d.imports.get(&IMP).is_some_and(|r| !r.chunks.is_empty());
        assert!(has_photos && has_rows, "the backup holds the chunk and its rows");
    }
    drop(run);
    let after = dump(&s);
    drop(s);
    assert_eq!(dump(&reopen(&dir)), after);
}

#[test]
fn an_ending_that_is_not_durable_writes_no_status_and_the_record_stays_as_applied() {
    for ending in ["complete", "forgotten", "drop"] {
        let (dir, mut s) = env(&format!("end-{ending}"));
        let run = s.begin_import_run().unwrap();
        assert_eq!(run_chunk(&mut s, &run, TurnHost::Frame, &first_chunk()), TurnOutcome::Landed);
        let landed = dump(&s);
        assert!(!landed.imports[&IMP].before.is_empty());
        let op = match ending {
            "complete" => Op::ImportStatus { import: IMP, status: ImportStatus::Complete },
            "forgotten" => Op::ImportStatus { import: IMP, status: ImportStatus::Forgotten },
            _ => Op::ImportDrop { import: IMP },
        };
        fault::arm_point("checkpoint.before-commit", 0, Action::Fail);
        let out = s.terminal_turn(&run, TurnHost::Frame, op.clone());
        fault::disarm_points();
        assert_eq!(out, TurnOutcome::NotDurable(FailKind::LogWriteFailed), "{ending}");
        // the record is as the ending left it, in memory: no `Failed` over it
        match ending {
            "drop" => assert!(s.catalog.import(IMP).is_none()),
            _ => {
                let rec = s.catalog.import(IMP).unwrap();
                assert!(rec.before.is_empty() && rec.exceptions.is_empty());
                assert!(matches!(rec.header.status, ImportStatus::Complete | ImportStatus::Forgotten), "{ending}: {:?}", rec.header.status);
            }
        }
        assert_eq!(s.pending_log.len(), 0, "no status was queued either");
        // after a crash the library holds the state before the ending: Continue finishes it
        let (d2, mut s2) = env(&format!("end2-{ending}"));
        let run2 = s2.begin_import_run().unwrap();
        assert_eq!(run_chunk(&mut s2, &run2, TurnHost::Frame, &first_chunk()), TurnOutcome::Landed);
        fault::arm_point("checkpoint.before-commit", 0, Action::Fail);
        let _ = s2.terminal_turn(&run2, TurnHost::Frame, op.clone());
        fault::disarm_points();
        drop((run2, s2));
        assert_eq!(dump(&reopen(&d2)), landed, "{ending}: a crash leaves the import as it was before the ending");
        // the rescue saves the ending whole
        s.persist_if_dirty();
        s.persist().unwrap();
        let rescued = dump(&s);
        drop((run, s));
        assert_eq!(dump(&reopen(&dir)), rescued, "{ending}");
    }
}

#[test]
fn something_that_is_not_an_ending_is_refused_by_the_terminal_turn() {
    let (_d, mut s) = env("not-an-ending");
    let run = s.begin_import_run().unwrap();
    let out = s.terminal_turn(&run, TurnHost::Frame, Op::ImportStatus { import: IMP, status: ImportStatus::Running });
    assert_eq!(out, TurnOutcome::Refused(Refusal::NotAnEnding));
    let out = s.terminal_turn(&run, TurnHost::Frame, Op::Batch { ops: vec![Op::ImportDrop { import: IMP }] });
    assert_eq!(out, TurnOutcome::Refused(Refusal::NotAnEnding));
}

fn copy_dir(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let target = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &target);
        } else {
            std::fs::copy(e.path(), target).unwrap();
        }
    }
}

#[test]
fn the_failed_status_written_after_a_chunk_that_is_not_saved_is_saved_with_it() {
    let (dir, mut s) = env("failed-status");
    let run = s.begin_import_run().unwrap();
    fault::arm_point("checkpoint.before-commit", 0, Action::Full);
    let out = run_chunk(&mut s, &run, TurnHost::Frame, &first_chunk());
    fault::disarm_points();
    let TurnOutcome::NotDurable(kind) = out else { panic!("{out:?}") };
    assert_eq!(kind, FailKind::DiskFull);
    assert_eq!(s.set_import_status(&run, TurnHost::Frame, IMP, ImportStatus::Failed(kind), false), TurnOutcome::Queued);
    s.persist().unwrap();
    let after = dump(&s);
    drop(run);
    drop(s);
    let s = reopen(&dir);
    assert_eq!(dump(&s), after);
    let rec = s.catalog.import(IMP).unwrap();
    assert_eq!((rec.header.status, rec.chunks.len()), (ImportStatus::Failed(FailKind::DiskFull), 1), "the chunk, its rows and the status");
    assert!(s.catalog.photo(PhotoId(101)).is_some());
}
