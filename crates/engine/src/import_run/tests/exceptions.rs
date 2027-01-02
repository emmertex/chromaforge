//! The exceptions file: when it is written, what it says, and what a failed write does.

use super::*;
use crate::import_run::exceptions_file::{exceptions_path, write_exceptions_file};
use lcc_catalog::imports::{ExceptionChunk, ExceptionCounter, ExceptionKind, ExceptionLine, ImportRecord};

fn lines_of(s: &Session, import: ImportId) -> Vec<Value> {
    let text = std::fs::read_to_string(exceptions_path(s.catalog_dir().unwrap(), import)).expect("the file is there");
    text.lines().map(|l| serde_json::from_str(l).expect("every line is JSON")).collect()
}

#[test]
fn a_completed_import_has_its_file_before_complete_and_the_file_is_whole() {
    let mut src = Src::masters(6, 0);
    src.master_mut(20).poison = true;
    src.master_mut(40).poison = true;
    let w = whole("file-complete", &src, &Before::default(), false, 3, RunOptions { on_rejected: OnRejected::Skip, skip_record: None });
    assert_eq!(w.ended.end, End::Complete);
    let FileOutcome::Written(written) = w.ended.file.clone() else { panic!("{:?}", w.ended.file) };
    assert_eq!((written.exceptions, written.counters, written.missing, written.overflows), (2, 0, 0, 0));
    let lines = lines_of(&w.s, w.ended.import);
    assert_eq!(lines.len(), 2);
    let ids: BTreeSet<i64> = lines.iter().map(|l| l["sourceId"].as_i64().unwrap()).collect();
    assert_eq!(ids, [20, 40].into());
    // no temporary file is left in the folder
    let names: Vec<_> = std::fs::read_dir(w.s.catalog_dir().unwrap().join("Interop"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, [format!("lightroom-import-{}.exceptions.jsonl", w.ended.import)]);
}

#[test]
fn an_import_with_nothing_to_say_has_an_empty_file() {
    let w = whole("file-empty", &Src::masters(3, 0), &Before::default(), false, 10, RunOptions::default());
    assert_eq!(w.ended.end, End::Complete);
    assert_eq!(w.ended.file, FileOutcome::Written(Written::default()));
    assert_eq!(std::fs::metadata(exceptions_path(w.s.catalog_dir().unwrap(), w.ended.import)).unwrap().len(), 0);
}

#[test]
fn counters_overflow_and_missing_chunks_are_said_in_the_file() {
    let (_dir, s) = library("file-hand", &Src::masters(1, 0), &Before::default());
    let id = ImportId(0xabc);
    let mut rec = ImportRecord::new(lcc_catalog::imports::ImportHeader {
        source: "x".into(),
        source_stamp: stamp(1),
        update_existing: false,
        started: "t".into(),
        labels: None,
        ordinal: 0,
        kind: lcc_catalog::imports::ImportKind::Import,
        status: ImportStatus::Cancelled,
        cursor: Cursor::Masters { after: None },
    });
    rec.exceptions.insert(
        1,
        std::sync::Arc::new(ExceptionChunk {
            lines: vec![ExceptionLine { kind: ExceptionKind::SetNotCreated, source_id: 5, name: "Set".into(), reason: "why".into() }],
            counters: vec![ExceptionCounter {
                kind: ExceptionKind::ApplyRejected,
                field: "title".into(),
                count: 7,
                examples: vec!["a".into(), "b".into()],
            }],
            overflow: 12,
        }),
    );
    let unread: BTreeSet<u64> = [0u64, 2].into();
    let w = write_exceptions_file(s.catalog_dir().unwrap(), id, &rec, &unread, &[]).unwrap();
    assert_eq!((w.exceptions, w.counters, w.overflows, w.missing), (1, 1, 1, 2));
    let text = std::fs::read_to_string(exceptions_path(s.catalog_dir().unwrap(), id)).unwrap();
    let lines: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let types: Vec<&str> = lines.iter().map(|l| l["type"].as_str().unwrap()).collect();
    assert_eq!(types, ["missing", "exception", "counter", "overflow", "missing"], "in chunk order");
    assert_eq!(lines[3]["count"], 12);
    assert_eq!(lines[2]["count"], 7);
}

#[test]
fn a_name_with_newlines_quotes_and_odd_characters_is_one_json_line() {
    let hostile =
        ["a\nb.cr3", "say \"hi\".cr3", "back\\slash.cr3", "tab\tnull\0.cr3", "\u{202e}rtl.cr3", "\u{fffd}replaced.cr3", "emoji \u{1F4F7}.cr3", ""];
    let mut src = Src::masters(hostile.len(), 0);
    for (m, name) in src.masters.iter_mut().zip(hostile) {
        m.path = format!("/lr/{name}");
        m.poison = true;
    }
    let w = whole("file-hostile", &src, &Before::default(), false, 20, RunOptions { on_rejected: OnRejected::Skip, skip_record: None });
    assert_eq!(w.ended.end, End::Complete, "{:?}", w.ended);
    let text = std::fs::read_to_string(exceptions_path(w.s.catalog_dir().unwrap(), w.ended.import)).unwrap();
    assert_eq!(text.lines().count(), hostile.len(), "a newline in a name is not a line break");
    let names: Vec<String> = lines_of(&w.s, w.ended.import).iter().map(|l| l["name"].as_str().unwrap().to_string()).collect();
    // (a name is the last part of the path: a name with a slash is cut there, as the maker names files)
    for (got, want) in names.iter().zip(hostile) {
        assert_eq!(got.as_str(), want.rsplit('/').next().unwrap());
    }
}

#[test]
fn a_file_that_cannot_be_written_before_complete_fails_the_import_and_nothing_is_dropped_and_continue_writes_it() {
    for (action, kind) in [(Action::Full, FailKind::DiskFull), (Action::Fail, FailKind::LogWriteFailed)] {
        let mut src = Src::masters(6, 0);
        src.master_mut(30).poison = true;
        let opts = RunOptions { on_rejected: OnRejected::Skip, skip_record: None };
        let (dir, mut s) = library(&format!("file-fails-{action:?}"), &src, &Before::default());
        let mut run = s.begin_import(begin_source(false), opts).unwrap();
        run.set_chunk_rows(3);
        fault::arm_point("exceptions.write", 0, action);
        let ended = finish(&mut s, &mut run, &mut Synth::new(src.clone()));
        fault::disarm_points();
        assert_eq!(ended.end, End::Failed(kind), "{action:?}");
        assert_eq!(ended.file, FileOutcome::Failed(kind));
        let rec = s.catalog.import(ended.import).unwrap();
        assert_eq!(rec.header.status, ImportStatus::Failed(kind), "not Complete: the lines are not dropped unwritten");
        assert!(rec.exceptions.values().any(|x| !x.lines.is_empty()), "the stored lines are still there");
        assert!(!exceptions_path(s.catalog_dir().unwrap(), ended.import).exists());
        // Continue tries again
        let mut run = s.continue_import(ended.import, continue_source(false), opts).unwrap();
        run.set_chunk_rows(3);
        let again = finish(&mut s, &mut run, &mut Synth::new(src.clone()));
        assert_eq!(again.end, End::Complete, "{again:?}");
        assert_eq!(lines_of(&s, again.import).len(), 1);
        drop(dir);
    }
}

#[test]
fn a_file_that_cannot_be_written_after_a_cancel_or_a_failure_is_logged_and_the_end_stays() {
    let mut src = Src::masters(6, 0);
    src.master_mut(40).poison = true;
    let (_dir, mut s) = library("file-after-cancel", &src, &Before::default());
    let mut run = s.begin_import(begin_source(false), RunOptions::default()).unwrap();
    run.set_chunk_rows(3);
    let mut synth = Synth::new(src.clone());
    run.step(&mut s, TurnHost::Frame, &mut synth);
    run.cancel();
    fault::arm_point("exceptions.write", 0, Action::Full);
    let ended = finish(&mut s, &mut run, &mut synth);
    fault::disarm_points();
    assert_eq!((ended.end, ended.status, ended.file), (End::Cancelled, StatusWritten::Written, FileOutcome::Failed(FailKind::DiskFull)));
    assert_eq!(s.catalog.import(ended.import).unwrap().header.status, ImportStatus::Cancelled);
    // a failure (the rejected record, stopped at) writes its file too
    let mut run = s.continue_import(ended.import, continue_source(false), RunOptions::default()).unwrap();
    run.set_chunk_rows(3);
    let failed = finish(&mut s, &mut run, &mut synth);
    assert_eq!(failed.end, End::Failed(FailKind::RecordRejected));
    assert!(matches!(failed.file, FileOutcome::Written(_)), "{:?}", failed.file);
    // and the same failure with a file that cannot be written does not change its end
    let mut run = s.continue_import(ended.import, continue_source(false), RunOptions::default()).unwrap();
    fault::arm_point("exceptions.write", 0, Action::Fail);
    let again = finish(&mut s, &mut run, &mut synth);
    fault::disarm_points();
    assert_eq!((again.end, again.file), (End::Failed(FailKind::RecordRejected), FileOutcome::Failed(FailKind::LogWriteFailed)));
}

#[test]
fn a_linked_interop_folder_does_not_receive_the_file() {
    #[cfg(unix)]
    {
        let src = Src::masters(2, 0);
        let (dir, mut s) = library("file-link", &src, &Before::default());
        let outside = lcc_testkit::TempDir::new("ir-outside");
        std::os::unix::fs::symlink(outside.path(), dir.join("Interop")).unwrap();
        let mut run = s.begin_import(begin_source(false), RunOptions::default()).unwrap();
        let ended = finish(&mut s, &mut run, &mut Synth::new(src));
        assert_eq!(ended.end, End::Failed(FailKind::LogWriteFailed));
        assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
    }
}

#[test]
fn the_ledger_of_a_library_that_could_not_read_an_exceptions_value_says_the_lines_are_missing() {
    let mut src = Src::masters(6, 0);
    src.master_mut(30).poison = true;
    let (dir, mut s) = library("file-unread", &src, &Before::default());
    let mut run = s.begin_import(begin_source(false), RunOptions { on_rejected: OnRejected::Skip, skip_record: None }).unwrap();
    run.set_chunk_rows(3);
    let mut synth = Synth::new(src.clone());
    // the chunk that holds the skipped record and its line has landed
    while s.catalog.import(run.import()).is_none_or(|r| r.exceptions.is_empty()) {
        assert!(!matches!(run.step(&mut s, TurnHost::Frame, &mut synth), Step::Ended(_)));
    }
    let id = run.import();
    drop(run);
    drop(s);
    let table: redb::TableDefinition<(u128, u64), &[u8]> = redb::TableDefinition::new("import_exceptions");
    {
        let db = redb::Database::open(dir.join(lcc_catalog::library_files::DB_FILE)).unwrap();
        let w = db.begin_write().unwrap();
        w.open_table(table).unwrap().insert((id.0, 0u64), b"{\"damaged\":".as_slice()).unwrap();
        w.commit().unwrap();
    }
    let mut s = reopen(&dir);
    assert_eq!(s.catalog.import_unread_exceptions(id), [0u64].into());
    assert!(s.unfinished_imports().iter().all(|b| b.state != ImportState::Damaged), "lines of a report, not data: the import is not damaged");
    let mut run = s.continue_import(id, continue_source(false), RunOptions { on_rejected: OnRejected::Skip, skip_record: None }).unwrap();
    let ended = finish(&mut s, &mut run, &mut synth);
    assert_eq!(ended.end, End::Complete, "{ended:?}");
    let FileOutcome::Written(w) = ended.file else { panic!() };
    assert_eq!(w.missing, 1);
    assert!(lines_of(&s, id).iter().any(|l| l["type"] == "missing" && l["chunk"] == 0));
}
