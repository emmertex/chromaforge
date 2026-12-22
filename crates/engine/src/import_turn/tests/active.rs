//! `import_active`: what it refuses, what it does not, and every way it ends.

use serde_json::json;

use super::*;
use crate::EngineError;

fn refused_text(e: EngineError) -> String {
    let EngineError::Other(m) = e else { panic!("{e:?}") };
    m
}

#[test]
fn a_second_run_is_refused_while_one_lives_and_the_first_is_not_disturbed() {
    let (_d, mut s) = env("second-run");
    assert!(!s.import_active());
    let run = s.begin_import_run().unwrap();
    assert!(s.import_active() && run.is_current(&s));
    assert!(refused_text(s.begin_import_run().unwrap_err()).contains("import is running"));
    assert!(s.import_active() && run.is_current(&s));
    drop(run);
    assert!(!s.import_active(), "dropping the run ends it, whatever way it is dropped");
    let again = s.begin_import_run().unwrap();
    assert!(again.is_current(&s));
}

#[test]
fn a_catalog_not_kept_in_a_folder_takes_no_run() {
    let mut s = Session::new();
    assert!(s.begin_import_run().is_err());
    assert!(!s.import_active());
}

#[test]
fn opening_another_library_is_refused_and_leaves_the_open_one_open() {
    let (d, mut s) = env("switch");
    let other = lcc_testkit::TempDir::new("it-switch-other");
    let run = s.begin_import_run().unwrap();
    let e = s.open_library(&other, false).unwrap_err();
    assert!(refused_text(e).contains("another catalog can't be opened"));
    assert!(s.library.is_some() && s.catalog_dir().is_some_and(|c| c == d.path()));
    assert!(s.library_change_refusal().is_err());
    // (the same folder, as a reopen would)
    assert!(s.open_library(&d, false).is_err());
    drop(run);
    assert!(s.library_change_refusal().is_ok());
    s.open_library(&other, false).unwrap();
}

#[test]
fn a_restore_is_refused_in_every_form_before_anything_is_closed() {
    let (d, mut s) = env("restore");
    let run = s.begin_import_run().unwrap();
    let backup = d.join("no-such-backup");
    let ctl = lcc_catalog::upgrade_backup::CopyControl::NONE;
    let policy = || lcc_catalog::restore_caches::CachePolicy::Auto;
    assert!(refused_text(s.restore_library(&backup, &ctl).unwrap_err()).contains("can't be restored"));
    assert!(s.restore_library_with(&backup, &ctl, policy()).is_err());
    assert!(s.start_restore(&backup, policy()).is_err());
    assert!(s.undo_restore(None).is_err());
    assert!(s.close_for_restore().is_err());
    for e in [
        s.restore_closed(d.path(), &backup, &ctl, policy()).map(|_| ()),
        s.start_restore_closed(d.path(), &backup, policy()),
        s.undo_closed(d.path(), None).map(|_| ()),
    ] {
        assert!(e.is_err());
    }
    assert!(s.library.is_some() && s.restoring().is_none(), "the library is open, and not closed for a restore");
    assert!(run.is_current(&s));
    // the commands that reach them
    for (id, p) in [
        ("catalog.restore", json!({"backup": backup.to_string_lossy(), "confirm": true})),
        ("catalog.restoreFinish", json!({"library": d.to_string_lossy().to_string() + "-x"})),
        ("catalog.restoreRollback", json!({"library": d.to_string_lossy().to_string() + "-x"})),
        ("catalog.restoreUndo", json!({})),
    ] {
        assert!(s.execute(id, &p).is_err(), "{id}");
    }
    assert!(s.library.is_some());
    drop(run);
    // and when no import runs they are not refused for that
    let e = s.restore_library(&backup, &ctl).unwrap_err();
    assert!(!e.to_string().contains("import is running"), "{e}");
}

#[test]
fn the_eager_lightroom_import_and_a_catalog_merge_are_refused() {
    let (d, mut s) = env("second-import");
    let run = s.begin_import_run().unwrap();
    let e = s.execute("library.importLightroom", &json!({"path": d.join("none.lrcat").to_string_lossy()})).unwrap_err();
    assert!(e.to_string().contains("import is running"), "{e}");
    let job = crate::lightroom_job::LightroomJob::new(&mut s, d.join("none.lrcat"), false);
    assert!(job.is_err());

    // another catalog to merge from
    let other = lcc_testkit::TempDir::new("it-merge-other");
    {
        let mut o = Session::new().with_fs();
        o.open_library(&other, false).unwrap();
        o.commit("add", Op::AddPhoto { photo: Box::new(photo_at(900)) }).unwrap();
        o.close_library().unwrap();
    }
    let p = json!({"path": other.to_string_lossy(), "preview": true});
    assert!(s.execute("catalog.import", &p).is_ok(), "its preview reads and changes nothing");
    let e = s.execute("catalog.import", &json!({"path": other.to_string_lossy()})).unwrap_err();
    assert!(e.to_string().contains("import is running"), "{e}");
    assert_eq!(s.catalog.len(), 5);
    drop(run);
    let r = s.execute("catalog.import", &json!({"path": other.to_string_lossy()})).unwrap();
    assert_eq!((r["imported"].clone(), s.catalog.len()), (json!(true), 6), "{r}");
    // the eager import is a different error now (the file is not there), not a refusal
    let e = s.execute("library.importLightroom", &json!({"path": d.join("none.lrcat").to_string_lossy()})).unwrap_err();
    assert!(!e.to_string().contains("import is running"), "{e}");
}

#[test]
fn closing_is_not_refused_and_stops_the_run_between_two_turns() {
    let (dir, mut s) = env("closing");
    let run = s.begin_import_run().unwrap();
    assert_eq!(run_chunk(&mut s, &run, TurnHost::Frame, &first_chunk()), TurnOutcome::Landed);
    s.close_library().expect("closing is not refused");
    assert!(!s.import_active() && !run.is_current(&s), "closing ends the run, though its holder still holds it");
    assert_eq!(run_chunk(&mut s, &run, TurnHost::Frame, &second_chunk()), TurnOutcome::Refused(Refusal::NotRunning));
    // another library, or the same one, can be opened at once: the holder may not have looked yet
    let other = lcc_testkit::TempDir::new("it-closing-other");
    s.open_library(&other, false).unwrap();
    s.close_library().unwrap();
    s.open_library(&dir, false).unwrap();
    assert_eq!(run_chunk(&mut s, &run, TurnHost::Frame, &second_chunk()), TurnOutcome::Refused(Refusal::NotRunning), "the old run stays ended");
    // the import reads as interrupted: a `Running` header that nothing works on
    assert_eq!(s.catalog.import(IMP).unwrap().header.status, ImportStatus::Running);
    assert_eq!(s.catalog.import(IMP).unwrap().chunks.len(), 1);
}

#[test]
fn the_run_ends_after_an_error_and_after_a_reopen_on_every_path() {
    // an error on the way out: the run is a guard
    fn drive(s: &mut Session) -> Result<(), String> {
        let run = s.begin_import_run().map_err(|e| e.to_string())?;
        let out = run_chunk(s, &run, TurnHost::Frame, &Chunk { first: true, after: 1, adds: vec![3], ..Default::default() });
        match out {
            TurnOutcome::Landed => Ok(()),
            other => Err(format!("{other:?}")),
        }
    }
    let (_d, mut s) = env("ends");
    assert!(drive(&mut s).is_err());
    assert!(!s.import_active(), "an early return ended it");
    // a panic that unwinds through the run's holder
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _run = s.begin_import_run().unwrap();
        panic!("the driver failed");
    }));
    assert!(r.is_err() && !s.import_active());
    // a reopen under it (the library let go after a tear, and opened again) ends it while its holder still holds it
    let run = s.begin_import_run().unwrap();
    lcc_catalog::fault::arm(lcc_catalog::fault::Fault::PanicInApply);
    let out = run_chunk(&mut s, &run, TurnHost::Frame, &first_chunk());
    lcc_catalog::fault::disarm();
    assert!(matches!(out, TurnOutcome::Torn(_)));
    assert!(!s.import_active() && !run.is_current(&s));
    // ... also when the reopen leaves it closed (a second tear before the first was seen)
    let run = s.begin_import_run().unwrap();
    lcc_catalog::fault::arm(lcc_catalog::fault::Fault::PanicInApply);
    let out = run_chunk(&mut s, &run, TurnHost::Frame, &first_chunk());
    lcc_catalog::fault::disarm();
    let TurnOutcome::Torn(t) = out else { panic!("{out:?}") };
    assert_eq!(t.reopened, Some(crate::torn::TornEnd::LeftClosed(crate::torn::LeftClosedWhy::SecondTear)));
    assert!(!s.import_active());
    // a run that is begun again after a close and a reopen is a new one
    let _ = (run, s);
}
