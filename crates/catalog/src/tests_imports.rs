//! The import journal ([`crate::imports`]): its ops and their refusals, its four store tables through checkpoint, reopen,
//! Optimise, backup and restore, the damage a stored value can have, and the deletion that ends an import.

use std::path::Path;

use redb::{ReadableDatabase, ReadableTable};

use crate::db::{CatalogDb, DB_FILE};
use crate::imports::*;
use crate::lock::LibraryLock;
use crate::restore::plan_and_stage;
use crate::restore_apply::apply;
use crate::tests_v4::{Scratch, fill, mark_older, photo};
use crate::upgrade_backup::CopyControl;
use crate::*;

const HEADER: redb::TableDefinition<u128, &[u8]> = redb::TableDefinition::new("import_header");
const CHUNK: redb::TableDefinition<(u128, u64), &[u8]> = redb::TableDefinition::new("import_chunk");
const BEFORE: redb::TableDefinition<(u128, u64), &[u8]> = redb::TableDefinition::new("import_before");
const EXCEPTIONS: redb::TableDefinition<(u128, u64), &[u8]> = redb::TableDefinition::new("import_exceptions");

const A: ImportId = ImportId(0xA);
const B: ImportId = ImportId(0xB);

fn open(dir: &Path) -> (Journal, Catalog, LoadReport) {
    Journal::open(Box::new(FsStore::open(dir).unwrap())).unwrap()
}

fn group(first: u64, n: usize) -> BeforeGroup {
    BeforeGroup { photos: (0..n as u64).map(|i| PhotoId(first + i)).collect(), packed: Packed(vec![1, 2, 3, n as u8]) }
}

fn rows(first: i64, n: usize) -> ChunkRows {
    ChunkRows {
        photos: (0..n as i64)
            .map(|i| PhotoRow {
                identity: format!("/src/{}", first + i),
                source_id: first + i,
                photo: Some(PhotoId(u64::try_from(first + i).unwrap_or(1))),
                added: false,
                skipped: false,
                fp: Some(7),
            })
            .collect(),
        ..Default::default()
    }
}

fn line(source_id: i64) -> ExceptionLine {
    ExceptionLine { kind: ExceptionKind::ApplyRejected, source_id, name: format!("n{source_id}"), reason: "no".into() }
}

fn exceptions(source_id: i64) -> ExceptionChunk {
    ExceptionChunk {
        lines: vec![line(source_id)],
        counters: vec![ExceptionCounter { kind: ExceptionKind::SetNotCreated, field: "rating".into(), count: 3, examples: vec!["a".into()] }],
        overflow: 2,
    }
}

/// A chunk with `n` photo rows, a before-image for each, and an exception line.
fn stamp() -> SourceStamp {
    SourceStamp { len: 1 << 40, head: Packed(vec![0xff; 100]), wal: Some(WalStamp { len: 0, head: Packed(vec![0; 32]) }) }
}

fn chunk(import: ImportId, begin: bool, first: i64, n: usize) -> ImportChunk {
    ImportChunk {
        import,
        begin: begin.then(|| ImportBegin {
            source: "/lr/cat.lrcat".into(),
            source_stamp: stamp(),
            update_existing: true,
            started: "2026-12-22T10:00:00".into(),
            labels: None,
        }),
        kind: ImportKind::Import,
        cursor: Cursor::Masters { after: Some(first + n as i64) },
        rows: rows(first, n),
        before: BeforeChunk {
            groups: vec![group(u64::try_from(first).unwrap_or(1), n.min(GROUP_MAX))],
            albums: vec![(AlbumId(1), vec![PhotoId(2)])],
            labels: vec![LabelMark::Folder { folder: "/p".into(), before: None, set: crate::ColorLabel::Red }],
        },
        exceptions: exceptions(first),
    }
}

fn op(c: ImportChunk) -> Op {
    Op::ImportChunk { chunk: Box::new(c) }
}

fn status(import: ImportId, status: ImportStatus) -> Op {
    Op::ImportStatus { import, status }
}

fn refusal(r: Result<Op>) -> ImportRefusal {
    match r {
        Err(CatalogError::Import(why)) => why,
        other => panic!("expected an import refusal, got {other:?}"),
    }
}

/// A library of `photos` photos with import `A` of three chunks (each with rows, before-images and exceptions), checkpointed.
fn library(tag: &str) -> (Scratch, Catalog) {
    let s = Scratch::new(tag);
    let (mut j, mut c, _) = open(s.path());
    fill(&mut j, &mut c, 8);
    for (n, begin) in [(0, true), (1, false), (2, false)] {
        c.apply(op(chunk(A, begin, 10 * (n + 1), 3))).unwrap();
    }
    j.snapshot_with_unlogged(&c, 3).unwrap();
    (s, c)
}

fn stored_keys(dir: &Path, table: redb::TableDefinition<(u128, u64), &[u8]>) -> Vec<(u128, u64)> {
    let db = redb::Database::open(dir.join(DB_FILE)).unwrap();
    let r = db.begin_read().unwrap();
    let t = r.open_table(table).unwrap();
    t.iter().unwrap().map(|e| e.unwrap().0.value()).collect()
}

fn put(dir: &Path, table: redb::TableDefinition<(u128, u64), &[u8]>, key: (u128, u64), value: &[u8]) {
    let db = redb::Database::open(dir.join(DB_FILE)).unwrap();
    let w = db.begin_write().unwrap();
    w.open_table(table).unwrap().insert(key, value).unwrap();
    w.commit().unwrap();
}

fn delete(dir: &Path, table: redb::TableDefinition<(u128, u64), &[u8]>, key: (u128, u64)) {
    let db = redb::Database::open(dir.join(DB_FILE)).unwrap();
    let w = db.begin_write().unwrap();
    w.open_table(table).unwrap().remove(key).unwrap();
    w.commit().unwrap();
}

const DAMAGED: &[u8] = b"{\"damaged\":";

// ---- the ops

#[test]
fn a_chunk_adds_its_rows_and_its_inverse_takes_them_away_again() {
    let mut c = Catalog::new();
    let first = c.apply(op(chunk(A, true, 10, 3))).unwrap();
    let rec = c.import(A).unwrap();
    assert_eq!((rec.header.ordinal, rec.header.status, rec.header.kind), (0, ImportStatus::Running, ImportKind::Import));
    assert_eq!((rec.chunks.len(), rec.before.len(), rec.exceptions.len()), (1, 1, 1));
    let second = c.apply(op(chunk(A, false, 20, 2))).unwrap();
    let rec = c.import(A).unwrap();
    assert_eq!(rec.chunks.keys().copied().collect::<Vec<_>>(), [0, 1], "chunks are numbered in the order they are applied");
    assert_eq!(rec.header.cursor, Cursor::Masters { after: Some(22) });
    // the inverse of the second: the header and the chunk are as they were
    assert!(matches!(&second, Op::ImportUnchunk { header: Some(h), chunk: Some(1), .. } if h.cursor == Cursor::Masters { after: Some(13) }));
    c.apply(second).unwrap();
    let rec = c.import(A).unwrap();
    assert_eq!(rec.chunks.keys().copied().collect::<Vec<_>>(), [0]);
    assert!(!rec.before.contains_key(&1) && !rec.exceptions.contains_key(&1));
    assert_eq!(rec.header.cursor, Cursor::Masters { after: Some(13) });
    // the inverse of the first removes the record, which the first created
    assert!(matches!(&first, Op::ImportUnchunk { header: None, chunk: Some(0), .. }));
    c.apply(first).unwrap();
    assert!(c.import(A).is_none());
}

#[test]
fn a_chunk_without_rows_moves_the_header_and_stores_no_chunk() {
    let mut c = Catalog::new();
    c.apply(op(chunk(A, true, 10, 3))).unwrap();
    let advance = ImportChunk {
        import: A,
        begin: None,
        kind: ImportKind::Import,
        cursor: Cursor::Copies { after: None },
        rows: ChunkRows::default(),
        before: BeforeChunk::default(),
        exceptions: ExceptionChunk::default(),
    };
    let inv = c.apply(op(advance.clone())).unwrap();
    let rec = c.import(A).unwrap();
    assert_eq!((rec.chunks.len(), rec.header.cursor), (1, Cursor::Copies { after: None }));
    // switching to a start over is the same: the kind and the first phase of it
    let over = ImportChunk { kind: ImportKind::StartOver, cursor: Cursor::RemoveAlbums, ..advance };
    c.apply(op(over)).unwrap();
    assert_eq!(c.import(A).unwrap().header.kind, ImportKind::StartOver);
    assert!(matches!(inv, Op::ImportUnchunk { chunk: None, .. }), "no chunk was made, so none is taken away");
}

#[test]
fn a_chunk_that_does_not_fit_is_refused_and_changes_nothing() {
    let mut c = Catalog::new();
    c.apply(op(chunk(A, true, 10, 3))).unwrap();
    let before = c.imports().clone();
    let too_big = BeforeGroup { photos: (0..=GROUP_MAX as u64).map(PhotoId).collect(), packed: Packed::default() };
    let many_keys: Vec<_> = (0..=COUNTER_KEYS_MAX)
        .map(|n| ExceptionCounter { kind: ExceptionKind::ApplyRejected, field: n.to_string(), count: 1, examples: vec![] })
        .collect();
    let counter = |examples: Vec<String>| ExceptionChunk {
        counters: vec![ExceptionCounter { kind: ExceptionKind::ApplyRejected, field: "f".into(), count: 1, examples }],
        ..Default::default()
    };
    let with_before = |b: BeforeChunk| ImportChunk { before: b, ..chunk(A, false, 20, 1) };
    let with_exceptions = |x: ExceptionChunk| ImportChunk { exceptions: x, ..chunk(A, false, 20, 1) };
    let cases: Vec<(&str, ImportChunk, ImportRefusal)> = vec![
        ("a first chunk of an import that exists", chunk(A, true, 20, 1), ImportRefusal::ImportExists),
        ("a later chunk of one that does not", chunk(B, false, 20, 1), ImportRefusal::NoSuchImport),
        (
            "a kind that does not go with the phase",
            ImportChunk { kind: ImportKind::StartOver, ..chunk(A, false, 20, 1) },
            ImportRefusal::KindAndPhaseDisagree,
        ),
        ("an empty group", with_before(BeforeChunk { groups: vec![group(1, 0)], albums: vec![], labels: vec![] }), ImportRefusal::BadBeforeChunk),
        ("a group of 51", with_before(BeforeChunk { groups: vec![too_big], albums: vec![], labels: vec![] }), ImportRefusal::BadBeforeChunk),
        (
            "a photo in two groups",
            with_before(BeforeChunk { groups: vec![group(1, 2), group(2, 2)], albums: vec![], labels: vec![] }),
            ImportRefusal::BadBeforeChunk,
        ),
        ("1,001 counter keys", with_exceptions(ExceptionChunk { counters: many_keys, ..Default::default() }), ImportRefusal::BadExceptionChunk),
        ("six examples", with_exceptions(counter(vec!["x".into(); COUNTER_EXAMPLES_MAX + 1])), ImportRefusal::BadExceptionChunk),
        ("an example of 257 bytes", with_exceptions(counter(vec!["x".repeat(COUNTER_EXAMPLE_BYTES_MAX + 1)])), ImportRefusal::BadExceptionChunk),
    ];
    for (what, bad, why) in cases {
        assert_eq!(refusal(c.apply(op(bad))), why, "{what}");
        assert_eq!(c.imports(), &before, "{what}: the catalog is as it was");
    }
    // the same at the caps themselves is let through (the limit is contract: at, not past)
    let at_caps = ImportChunk {
        before: BeforeChunk { groups: vec![group(100, GROUP_MAX), group(200, 1)], albums: vec![], labels: vec![] },
        exceptions: ExceptionChunk {
            counters: (0..COUNTER_KEYS_MAX)
                .map(|n| ExceptionCounter {
                    kind: ExceptionKind::ApplyRejected,
                    field: n.to_string(),
                    count: 1,
                    examples: vec!["x".repeat(COUNTER_EXAMPLE_BYTES_MAX); COUNTER_EXAMPLES_MAX],
                })
                .collect(),
            ..Default::default()
        },
        ..chunk(A, false, 20, 1)
    };
    c.apply(op(at_caps)).unwrap();
    // the same key twice is not one key
    let twice = ExceptionCounter { kind: ExceptionKind::ApplyRejected, field: "f".into(), count: 1, examples: vec![] };
    let dup = ExceptionChunk { counters: vec![twice.clone(), twice], ..Default::default() };
    assert_eq!(refusal(c.apply(op(ImportChunk { exceptions: dup, ..chunk(A, false, 30, 1) }))), ImportRefusal::BadExceptionChunk);
}

#[test]
fn the_source_stamp_and_update_existing_are_set_once_and_stay_through_chunks_a_status_and_a_reopen() {
    let (s, c) = library("imports-stamp");
    drop(c);
    let (mut j, mut c, _) = open(s.path());
    let holds = |c: &Catalog| {
        let h = &c.import(A).unwrap().header;
        (h.source_stamp.clone(), h.update_existing)
    };
    assert_eq!(holds(&c), (stamp(), true), "read back from the store");
    c.apply(op(chunk(A, false, 50, 2))).unwrap();
    let over = ImportChunk { kind: ImportKind::StartOver, cursor: Cursor::RemoveAlbums, ..chunk(A, false, 60, 1) };
    c.apply(op(over)).unwrap();
    c.apply(status(A, ImportStatus::Cancelled)).unwrap();
    assert_eq!(holds(&c), (stamp(), true));
    j.snapshot_with_unlogged(&c, 1).unwrap();
    drop(j);
    assert_eq!(holds(&open(s.path()).1), (stamp(), true));
}

#[test]
fn a_source_stamp_holds_at_most_a_hundred_bytes_and_thirty_two_of_the_log() {
    let with = |head: usize, wal: Option<usize>| SourceStamp {
        len: 1,
        head: Packed(vec![7; head]),
        wal: wal.map(|n| WalStamp { len: 1, head: Packed(vec![7; n]) }),
    };
    for (stamp, fits) in [(with(100, Some(32)), true), (with(101, Some(32)), false), (with(100, Some(33)), false), (with(0, None), true)] {
        let mut c = Catalog::new();
        let mut first = chunk(A, true, 1, 1);
        first.begin.as_mut().unwrap().source_stamp = stamp.clone();
        let done = c.apply(op(first));
        if fits {
            assert!(done.is_ok() && c.import(A).unwrap().header.is_consistent());
        } else {
            assert_eq!(refusal(done), ImportRefusal::BadSourceStamp);
            assert!(c.imports().is_empty());
            // and a stored header that holds such a stamp is unreadable
            c.apply(op(chunk(A, true, 1, 1))).unwrap();
            let h = ImportHeader { source_stamp: stamp, ..(*c.import(A).unwrap().header).clone() };
            assert!(!h.is_consistent());
        }
    }
    // any difference is another source
    assert_ne!(with(5, None), with(5, Some(0)), "a log that is there and empty is not one that is not there");
}

#[test]
fn the_ordinal_counts_the_imports_and_a_chunk_number_is_never_reused() {
    let mut c = Catalog::new();
    c.apply(op(chunk(A, true, 10, 1))).unwrap();
    c.apply(op(chunk(B, true, 10, 1))).unwrap();
    assert_eq!((c.import(A).unwrap().header.ordinal, c.import(B).unwrap().header.ordinal), (0, 1));
    let inv = c.apply(op(chunk(A, false, 20, 1))).unwrap();
    c.apply(inv).unwrap();
    c.apply(op(chunk(A, false, 30, 1))).unwrap();
    assert_eq!(c.import(A).unwrap().chunks.keys().copied().collect::<Vec<_>>(), [0, 1]);
}

#[test]
fn a_chunk_raises_the_id_counters_past_the_ids_its_rows_name() {
    let mut c = Catalog::new();
    let mut ck = chunk(A, true, 10, 1);
    ck.rows.photos[0].photo = Some(PhotoId(500));
    ck.rows.albums.push(AlbumRow { source_id: 1, album: Some(AlbumId(60)), added: true, skipped: false });
    ck.rows.stacks.push(StackRow { source_id: 1, stack: Some(StackId(70)), added: true, skipped: false });
    c.apply(op(ck)).unwrap();
    assert_eq!((c.alloc_photo_id(), c.alloc_album_id(), c.alloc_stack_id()), (PhotoId(501), AlbumId(61), StackId(71)));
}

#[test]
fn a_status_is_set_and_taken_back_and_an_ended_import_stays_ended() {
    let mut c = Catalog::new();
    c.apply(op(chunk(A, true, 10, 3))).unwrap();
    let inv = c.apply(status(A, ImportStatus::Failed(FailKind::DiskFull))).unwrap();
    assert_eq!(c.import(A).unwrap().header.status, ImportStatus::Failed(FailKind::DiskFull));
    assert_eq!(inv, status(A, ImportStatus::Running));
    c.apply(inv).unwrap();
    assert_eq!(c.import(A).unwrap().header.status, ImportStatus::Running);
    assert_eq!(refusal(c.apply(status(B, ImportStatus::Cancelled))), ImportRefusal::NoSuchImport);

    // ending it drops the before-images and the exceptions, keeps the rows, and has no inverse
    let inv = c.apply(status(A, ImportStatus::Complete)).unwrap();
    assert_eq!(inv, Op::Batch { ops: vec![] });
    let rec = c.import(A).unwrap();
    assert_eq!((rec.chunks.len(), rec.before.len(), rec.exceptions.len()), (1, 0, 0));
    // and it never goes on: no other status, no chunk (the same status again is no change)
    assert_eq!(refusal(c.apply(status(A, ImportStatus::Running))), ImportRefusal::ImportEnded);
    assert_eq!(refusal(c.apply(status(A, ImportStatus::Forgotten))), ImportRefusal::ImportEnded);
    assert_eq!(refusal(c.apply(op(chunk(A, false, 20, 1)))), ImportRefusal::ImportEnded);
    c.apply(status(A, ImportStatus::Complete)).unwrap();
}

#[test]
fn forgetting_and_dropping_have_no_inverse_and_the_drop_removes_the_record() {
    let mut c = Catalog::new();
    c.apply(op(chunk(A, true, 10, 3))).unwrap();
    c.apply(op(chunk(B, true, 10, 3))).unwrap();
    assert_eq!(c.apply(status(A, ImportStatus::Forgotten)).unwrap(), Op::Batch { ops: vec![] });
    assert_eq!(c.import(A).unwrap().header.status, ImportStatus::Forgotten);
    assert_eq!(c.apply(Op::ImportDrop { import: B }).unwrap(), Op::Batch { ops: vec![] });
    assert!(c.import(B).is_none() && c.import(A).is_some());
    assert_eq!(refusal(c.apply(Op::ImportDrop { import: B })), ImportRefusal::NoSuchImport);
}

#[test]
fn ending_an_import_is_refused_in_a_batch_however_deep_and_the_batch_is_not_started() {
    let mut c = Catalog::new();
    c.apply(op(chunk(A, true, 10, 3))).unwrap();
    let before = c.imports().clone();
    let rating = Op::SetRating { id: PhotoId(1), rating: 1 };
    for ender in [status(A, ImportStatus::Complete), status(A, ImportStatus::Forgotten), Op::ImportDrop { import: A }] {
        for batch in [
            Op::Batch { ops: vec![ender.clone()] },
            Op::Batch { ops: vec![status(A, ImportStatus::Cancelled), ender.clone()] },
            Op::Batch { ops: vec![rating.clone(), Op::Batch { ops: vec![Op::Batch { ops: vec![ender.clone()] }] }] },
        ] {
            assert_eq!(refusal(c.apply(batch)), ImportRefusal::EndInBatch);
            assert_eq!(c.imports(), &before, "nothing of it was applied, the ops before the ender included");
        }
    }
    // a status that ends nothing is allowed in a batch
    c.apply(Op::Batch { ops: vec![status(A, ImportStatus::Cancelled)] }).unwrap();
}

#[test]
fn what_may_be_logged_or_made_an_undo_step_is_told_by_one_function() {
    let ender = [status(A, ImportStatus::Complete), status(A, ImportStatus::Forgotten), Op::ImportDrop { import: A }];
    let chunky = [op(chunk(A, true, 1, 1)), Op::ImportUnchunk { import: A, header: None, chunk: None }];
    for o in &chunky {
        assert!(matches!(o.check_recordable(), Err(CatalogError::Import(ImportRefusal::ChunkNotRecordable))), "{o:?}");
        assert!(matches!(Op::Batch { ops: vec![o.clone()] }.check_recordable(), Err(CatalogError::Import(ImportRefusal::ChunkNotRecordable))));
    }
    for o in &ender {
        assert!(matches!(o.check_recordable(), Err(CatalogError::Import(ImportRefusal::EndNotRecordable))), "{o:?}");
        assert!(matches!(Op::Batch { ops: vec![o.clone()] }.check_recordable(), Err(CatalogError::Import(ImportRefusal::EndNotRecordable))));
    }
    for ok in [
        status(A, ImportStatus::Running),
        status(A, ImportStatus::Cancelled),
        status(A, ImportStatus::Failed(FailKind::Internal)),
        Op::SetRating { id: PhotoId(1), rating: 1 },
    ] {
        assert_eq!(ok.check_recordable(), Ok(()), "{ok:?}");
    }
}

#[test]
fn the_log_takes_a_status_that_ends_nothing_and_refuses_the_rest() {
    let s = Scratch::new("imports-log");
    let (mut j, mut c, _) = open(s.path());
    c.apply(op(chunk(A, true, 10, 3))).unwrap();
    j.snapshot_with_unlogged(&c, 1).unwrap();
    let seq = j.seq();
    for refused in [
        op(chunk(A, false, 20, 1)),
        Op::ImportUnchunk { import: A, header: None, chunk: None },
        status(A, ImportStatus::Complete),
        status(A, ImportStatus::Forgotten),
        Op::ImportDrop { import: A },
        Op::Batch { ops: vec![Op::SetRating { id: PhotoId(1), rating: 2 }, op(chunk(A, false, 20, 1))] },
    ] {
        let e = j.append(&c, std::slice::from_ref(&refused)).expect_err("never logged");
        assert!(matches!(e, CatalogError::Import(_)), "{e:?}");
    }
    assert_eq!(j.seq(), seq, "nothing of it reached the log");
    let running = status(A, ImportStatus::Cancelled);
    c.apply(running.clone()).unwrap();
    j.append(&c, &[running]).unwrap();
    drop(j);
    // (logged and replayed: the status is back after a reopen that never saw a checkpoint of it)
    let (_, back, _) = open(s.path());
    assert_eq!(back.import(A).unwrap().header.status, ImportStatus::Cancelled);
}

// ---- a batch that fails after a chunk

#[test]
fn a_batch_that_fails_after_a_chunk_leaves_every_record_as_it_was() {
    let mut c = Catalog::new();
    for i in 0..3 {
        let p = photo(&mut c, i);
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    c.apply(op(chunk(A, true, 1, 2))).unwrap();
    let before = c.clone();
    let counters = (before.next_photo, before.next_album, before.next_stack);
    // (the rows name photos that exist, so no counter moves)
    for batch in [
        // the first chunk of another import, then a failure
        Op::Batch { ops: vec![op(chunk(B, true, 1, 2)), Op::SetRating { id: PhotoId(1), rating: 5 }, Op::SetRating { id: PhotoId(999), rating: 1 }] },
        // a later chunk of the same one: its header and chunk are taken back
        Op::Batch { ops: vec![op(chunk(A, false, 2, 1)), Op::RemovePhoto { id: PhotoId(1) }, Op::RemovePhoto { id: PhotoId(999) }] },
        // a status and a chunk
        Op::Batch { ops: vec![status(A, ImportStatus::Cancelled), op(chunk(A, false, 2, 1)), Op::SetFlag { id: PhotoId(998), flag: Flag::Pick }] },
    ] {
        assert!(c.apply(batch).is_err());
        assert_eq!(c, before);
        assert_eq!(c.to_snapshot(), before.to_snapshot());
        assert!(!c.is_suspect(), "a rollback that worked leaves a catalog that may be saved");
    }
    assert_eq!((c.next_photo, c.next_album, c.next_stack), counters);
}

#[test]
fn a_failed_batch_does_not_lower_the_counters_a_chunk_raised() {
    let mut c = Catalog::new();
    let mut ck = chunk(A, true, 10, 1);
    ck.rows.photos[0].photo = Some(PhotoId(900));
    assert!(c.apply(Op::Batch { ops: vec![op(ck), Op::SetRating { id: PhotoId(999), rating: 1 }] }).is_err());
    assert!(c.import(A).is_none(), "the record is gone with the batch");
    assert_eq!(c.alloc_photo_id(), PhotoId(901), "an id is only ever handed out once");
}

// ---- the tables

#[test]
fn every_table_round_trips_through_checkpoint_reopen_optimise_backup_and_restore() {
    let (s, _) = library("imports-round");
    let (mut j, mut c, _) = open(s.path());
    c.apply(op(chunk(B, true, 40, 2))).unwrap();
    c.apply(status(B, ImportStatus::Failed(FailKind::RecordRejected))).unwrap();
    j.snapshot_with_unlogged(&c, 2).unwrap();
    let want = c.imports().clone();
    assert_eq!(want.len(), 2);
    drop(j);

    // reopen
    let (mut j, c, r) = open(s.path());
    assert_eq!((r.unreadable, c.imports()), (0, &want));
    // Optimise
    j.optimize(&c).unwrap();
    drop(j);
    let (mut j, c, r) = open(s.path());
    assert_eq!((r.unreadable, c.imports()), (0, &want), "Optimise rebuilds the store from the catalog: the journal is in it");
    // backup, a change after it, and a restore
    let root = s.path().join("backups");
    let made = j.backup(&c, &root, 0).unwrap();
    let mut c = c;
    c.apply(op(chunk(A, false, 99, 1))).unwrap();
    j.snapshot_with_unlogged(&c, 1).unwrap();
    assert_ne!(c.imports(), &want);
    drop(j);
    let (_, in_backup, r) = open(&made);
    assert_eq!((r.unreadable, in_backup.imports()), (0, &want), "the backup carries the journal");
    let lock = LibraryLock::acquire(s.path(), "test").unwrap();
    let plan = plan_and_stage(s.path(), &made, Some(lock), &CopyControl::NONE).unwrap();
    apply(plan).unwrap();
    let (_, restored, r) = open(s.path());
    assert_eq!((r.unreadable, restored.imports()), (0, &want), "a restore brings the journal of the backup");
}

#[test]
fn the_journal_is_not_part_of_the_json_form_of_a_catalog() {
    let (_, c) = library("imports-json");
    let mut bare = c.clone();
    for id in bare.imports().keys().copied().collect::<Vec<_>>() {
        bare.apply(Op::ImportDrop { import: id }).unwrap();
    }
    assert!(!c.imports().is_empty());
    assert_eq!(c.to_snapshot(), bare.to_snapshot());
}

#[test]
fn a_checkpoint_of_a_chunk_writes_only_that_imports_new_values() {
    let (s, _) = library("imports-delta");
    let path = s.path().join(DB_FILE);
    let mut db = CatalogDb::open(&path).unwrap();
    let (loaded, seq, _) = db.load().unwrap();
    let mut c = loaded;
    // another import, already stored: it must not be written again
    c.apply(op(chunk(B, true, 40, 2))).unwrap();
    let seq = seq + 1;
    let stats = db.checkpoint(&c, seq).unwrap();
    assert_eq!(stats.import_values_written, 4, "B's header, rows, before-images and exceptions");
    // one more chunk of A: its new header, and its three new values
    c.apply(op(chunk(A, false, 50, 2))).unwrap();
    let stats = db.checkpoint(&c, seq + 1).unwrap();
    assert_eq!(
        stats.import_values_written, 4,
        "A's changed header and the chunk's rows, before-images and exceptions: not the chunks before it, not B"
    );
    // only the cursor moved: the header alone
    let advance = ImportChunk {
        import: A,
        begin: None,
        kind: ImportKind::Import,
        cursor: Cursor::Albums { after: None },
        rows: ChunkRows::default(),
        before: BeforeChunk::default(),
        exceptions: ExceptionChunk::default(),
    };
    c.apply(op(advance)).unwrap();
    assert_eq!(db.checkpoint(&c, seq + 2).unwrap().import_values_written, 1);
    // a status that ends the import: its header, and the rows it dropped are deleted, not written
    c.apply(status(A, ImportStatus::Complete)).unwrap();
    assert_eq!(db.checkpoint(&c, seq + 3).unwrap().import_values_written, 1);
    // nothing changed: nothing written
    assert_eq!(db.checkpoint(&c, seq + 3).unwrap().import_values_written, 0);
    drop(db);
    assert_eq!(stored_keys(s.path(), BEFORE), [(B.0, 0)], "A's before-images went with its end");
    assert_eq!(stored_keys(s.path(), EXCEPTIONS), [(B.0, 0)]);
    assert_eq!(stored_keys(s.path(), CHUNK).len(), 5, "A's four chunks (the zero-row one made none) and B's one");
}

// ---- damage

fn open_damaged(s: &Scratch) -> (Journal, Catalog, LoadReport) {
    open(s.path())
}

#[test]
fn a_damaged_chunk_loses_only_itself() {
    let (s, _) = library("imports-damaged-chunk");
    put(s.path(), CHUNK, (A.0, 1), DAMAGED);
    let (_j, c, r) = open_damaged(&s);
    assert_eq!(r.unreadable, 1);
    let rec = c.import(A).unwrap();
    assert_eq!(rec.chunks.keys().copied().collect::<Vec<_>>(), [0, 2], "the chunks after the damaged one are kept");
    assert_eq!((rec.before.len(), rec.exceptions.len()), (3, 3));
    assert!(c.import_is_damaged(A), "a chunk is gone, and the numbers have a gap");
}

#[test]
fn one_damaged_value_in_each_of_the_four_tables() {
    for (table, damages) in [("header", true), ("chunk", true), ("before", true), ("exceptions", false)] {
        for sealed_but_nonsense in [false, true] {
            let (s, _) = library("imports-damaged-each");
            let junk = if sealed_but_nonsense { crate::sealed::seal(&format!("import_{table}"), b"", DAMAGED) } else { DAMAGED.to_vec() };
            match table {
                "header" => {
                    let db = redb::Database::open(s.path().join(DB_FILE)).unwrap();
                    let w = db.begin_write().unwrap();
                    w.open_table(HEADER).unwrap().insert(A.0, junk.as_slice()).unwrap();
                    w.commit().unwrap();
                }
                "chunk" => put(s.path(), CHUNK, (A.0, 2), &junk),
                "before" => put(s.path(), BEFORE, (A.0, 0), &junk),
                _ => put(s.path(), EXCEPTIONS, (A.0, 1), &junk),
            }
            let (_j, c, r) = open_damaged(&s);
            assert!(r.unreadable >= 1, "{table}: counted, so Optimise is refused");
            if table == "header" {
                let rec = c.import(A).unwrap();
                assert_eq!((rec.chunks.len(), rec.before.len(), rec.exceptions.len()), (3, 3, 3), "the header costs only itself");
            }
            assert!(c.import(A).is_some(), "{table}");
            assert_eq!(c.import_is_damaged(A), damages, "{table}: only the exceptions do not make an import damaged");
            assert_eq!(r.unreadable, 1, "{table}");
        }
    }
}

/// Before-images that are intact as bytes and as JSON but say something impossible must not pass as "nothing to put back".
#[test]
fn before_images_that_are_not_well_formed_make_the_import_damaged() {
    let sealed = |b: &BeforeChunk| {
        let key = (A.0, 1u64);
        crate::sealed::seal_json("import_before", <(u128, u64) as redb::Value>::as_bytes(&key).as_ref(), b).unwrap()
    };
    for (n, well_formed) in [(0, false), (1, true), (GROUP_MAX, true), (GROUP_MAX + 1, false)] {
        let (s, _) = library("imports-malformed-before");
        put(s.path(), BEFORE, (A.0, 1), &sealed(&BeforeChunk { groups: vec![group(1, n)], albums: vec![], labels: vec![] }));
        let (_j, c, r) = open_damaged(&s);
        assert_eq!(c.import_is_damaged(A), !well_formed, "{n} photos in a group");
        assert_eq!((r.unreadable, c.import(A).unwrap().before.contains_key(&1)), (usize::from(!well_formed), well_formed), "{n}");
    }
}

#[test]
fn a_damaged_import_takes_no_chunk_so_an_unreadable_last_chunk_is_not_written_over() {
    let (s, _) = library("imports-damaged-last");
    // (the last one: its number is the one after the largest that could be read)
    put(s.path(), CHUNK, (A.0, 2), DAMAGED);
    let (_j, mut c, r) = open_damaged(&s);
    assert_eq!((r.unreadable, c.import(A).unwrap().next_chunk()), (1, Some(2)));
    let before = c.clone();
    let more = chunk(A, false, 20, 2);
    // (nor one that only moves the header: a start over begins with one)
    let turn = ImportChunk {
        kind: ImportKind::StartOver,
        cursor: Cursor::RemoveAlbums,
        rows: ChunkRows::default(),
        before: BeforeChunk::default(),
        exceptions: ExceptionChunk::default(),
        ..more.clone()
    };
    for c_ in [more, turn] {
        assert_eq!(refusal(c.apply(op(c_))), ImportRefusal::ImportDamaged);
    }
    assert!(c == before, "a refused chunk changes nothing");
    c.apply(status(A, ImportStatus::Forgotten)).unwrap();
}

#[test]
fn a_gap_in_the_chunk_numbers_is_damage_and_a_missing_last_chunk_cannot_be_told() {
    let (s, _) = library("imports-gap");
    delete(s.path(), CHUNK, (A.0, 2));
    let (_j, c, r) = open_damaged(&s);
    assert_eq!((r.unreadable, c.import(A).unwrap().chunks.len()), (0, 2));
    assert!(!c.import_is_damaged(A), "nothing stored says a third chunk was ever made: accepted");
    drop(_j);
    delete(s.path(), CHUNK, (A.0, 0));
    let (_j, c, r) = open_damaged(&s);
    assert_eq!(r.unreadable, 0, "a value that is not there is not one that could not be read");
    assert!(c.import_is_damaged(A), "chunk 1 is left with no chunk 0 before it");
    drop(_j);
    // a hole in the middle
    let (s, _) = library("imports-gap-middle");
    delete(s.path(), CHUNK, (A.0, 1));
    let (_j, c, _) = open_damaged(&s);
    assert!(c.import_is_damaged(A));
}

#[test]
fn a_complete_or_forgotten_import_is_not_damaged_whatever_of_its_rows_is_missing() {
    for end in [ImportStatus::Complete, ImportStatus::Forgotten] {
        let (s, _) = library("imports-ended-damaged");
        let (mut j, mut c, _) = open(s.path());
        c.apply(status(A, end)).unwrap();
        j.snapshot_with_unlogged(&c, 1).unwrap();
        drop(j);
        delete(s.path(), CHUNK, (A.0, 0));
        put(s.path(), CHUNK, (A.0, 1), DAMAGED);
        let (_j, c, r) = open_damaged(&s);
        assert_eq!(r.unreadable, 1, "the unreadable value is still told, as any damaged record is");
        assert!(!c.import_is_damaged(A), "{end:?} wins over the damage: its way out stays open");
        assert_eq!(c.import(A).unwrap().chunks.len(), 1, "fewer rows to match by");
    }
    // the same store with the import still running is damaged
    let (s, _) = library("imports-running-damaged");
    delete(s.path(), CHUNK, (A.0, 0));
    let (_j, c, _) = open_damaged(&s);
    assert!(c.import_is_damaged(A));
}

#[test]
fn forgetting_deletes_what_could_not_be_read_and_the_library_is_clean_and_optimises_at_once() {
    for end in [Some(ImportStatus::Forgotten), Some(ImportStatus::Complete), None] {
        let (s, _) = library("imports-forget");
        put(s.path(), CHUNK, (A.0, 1), DAMAGED);
        put(s.path(), BEFORE, (A.0, 0), DAMAGED);
        put(s.path(), EXCEPTIONS, (A.0, 2), &crate::sealed::seal("import_exceptions", b"", DAMAGED));
        let (mut j, mut c, r) = open(s.path());
        assert_eq!(r.unreadable, 3);
        assert!(c.import_is_damaged(A));
        assert!(j.optimize(&c).is_err(), "refused while the store holds what the load could not read");
        match end {
            Some(end) => c.apply(status(A, end)).unwrap(),
            None => c.apply(Op::ImportDrop { import: A }).unwrap(),
        };
        j.snapshot_with_unlogged(&c, 1).unwrap();
        j.optimize(&c).unwrap_or_else(|e| panic!("{end:?}: Optimise works without a reopen: {e}"));
        drop(j);
        let (mut j, c, r) = open(s.path());
        assert_eq!(r.unreadable, 0, "{end:?}: no notice at the next open");
        match end {
            Some(_) => {
                assert!(!c.import_is_damaged(A));
                assert_eq!(c.import(A).unwrap().chunks.keys().copied().collect::<Vec<_>>(), [0, 2], "the rows of the other chunks still match");
            }
            None => assert!(c.import(A).is_none()),
        }
        j.optimize(&c).unwrap();
    }
}

/// Every way a header can be missing: failing its checksum, not parsing, parsing into nonsense, not there at all, and with
/// nothing else of the import readable. The import is there and damaged, nothing but Forget changes the store, and after
/// that the library is clean.
#[test]
fn an_import_without_a_readable_header_can_be_forgotten() {
    let of_two_kinds = br#"{"source":"s","sourceStamp":{"len":0,"head":""},"updateExisting":false,"started":"t","ordinal":0,"kind":"startOver","status":"running","cursor":{"phase":"masters","after":null}}"#;
    let sealed = |json: &[u8]| crate::sealed::seal("import_header", &A.0.to_le_bytes(), json);
    for (what, header, others_too) in [
        ("checksum", Some(DAMAGED.to_vec()), false),
        ("no JSON", Some(sealed(DAMAGED)), false),
        ("inconsistent", Some(sealed(of_two_kinds)), false),
        ("not there", None, false),
        ("nothing readable", Some(DAMAGED.to_vec()), true),
    ] {
        for end in [status(A, ImportStatus::Forgotten), Op::ImportDrop { import: A }] {
            let (s, _) = library("imports-no-header");
            {
                let db = redb::Database::open(s.path().join(DB_FILE)).unwrap();
                let w = db.begin_write().unwrap();
                {
                    let mut t = w.open_table(HEADER).unwrap();
                    t.remove(A.0).unwrap();
                    if let Some(h) = &header {
                        t.insert(A.0, h.as_slice()).unwrap();
                    }
                }
                w.commit().unwrap();
            }
            if others_too {
                for no in 0..3 {
                    [CHUNK, BEFORE, EXCEPTIONS].into_iter().for_each(|t| put(s.path(), t, (A.0, no), DAMAGED));
                }
            }
            let bad = usize::from(header.is_some()) + if others_too { 9 } else { 0 };
            let (mut j, mut c, r) = open(s.path());
            assert_eq!(r.unreadable, bad, "{what}");
            assert!(c.import_is_damaged(A), "{what}");
            assert_eq!(refusal(c.apply(op(chunk(A, false, 90, 1)))), ImportRefusal::ImportDamaged, "{what}");
            // (a status that ends nothing, as a log can hold one: the stand-in is not written over the header)
            c.apply(status(A, ImportStatus::Cancelled)).unwrap();
            j.snapshot_with_unlogged(&c, 1).unwrap();
            drop(j);
            let (mut j, mut c, r) = open(s.path());
            assert_eq!((r.unreadable, c.import_is_damaged(A)), (bad, true), "{what}: as damaged as it was");
            c.apply(end.clone()).unwrap();
            j.snapshot_with_unlogged(&c, 2).unwrap();
            j.optimize(&c).unwrap_or_else(|e| panic!("{what}: Optimise works without a reopen: {e}"));
            drop(j);
            let (_j, c, r) = open(s.path());
            assert_eq!((r.unreadable, c.import_is_damaged(A)), (0, false), "{what}");
            assert_eq!(c.import(A).is_some(), !matches!(end, Op::ImportDrop { .. }), "{what}");
        }
    }
}

#[test]
fn the_deletion_at_an_imports_end_takes_the_unreadable_values_off_the_store_without_a_reopen() {
    let (s, _) = library("imports-forget-store");
    put(s.path(), CHUNK, (A.0, 1), DAMAGED);
    put(s.path(), BEFORE, (A.0, 1), DAMAGED);
    // a value of another import, damaged: it stays, and stays counted
    let (mut j, mut c, _) = open(s.path());
    c.apply(op(chunk(B, true, 40, 2))).unwrap();
    j.snapshot_with_unlogged(&c, 1).unwrap();
    drop(j);
    put(s.path(), BEFORE, (B.0, 0), DAMAGED);
    let (mut j, mut c, r) = open(s.path());
    assert_eq!(r.unreadable, 3);
    c.apply(status(A, ImportStatus::Forgotten)).unwrap();
    j.snapshot_with_unlogged(&c, 1).unwrap();
    assert!(j.optimize(&c).is_err(), "B's damaged value is still there, and still counted");
    drop(j);
    assert_eq!(stored_keys(s.path(), BEFORE), [(B.0, 0)]);
    assert_eq!(stored_keys(s.path(), CHUNK), [(A.0, 0), (A.0, 2), (B.0, 0)]);
    assert_eq!(stored_keys(s.path(), EXCEPTIONS), [(B.0, 0)]);
}

#[test]
fn the_integrity_check_counts_an_unreadable_journal_value_without_failing_the_store() {
    let (s, _) = library("imports-integrity");
    put(s.path(), CHUNK, (A.0, 1), DAMAGED);
    let (mut j, c, _) = open(s.path());
    let report = j.check_integrity(&c).unwrap();
    assert!(report.ok() && report.unreadable_records == 1, "{report:?}");
}

#[test]
fn hostile_bytes_in_each_table_give_a_notice_never_a_panic() {
    let deep = format!("{}{}", "[".repeat(5000), "]".repeat(5000));
    let big_group = format!(r#"{{"groups":[{{"photos":[{}],"packed":""}}]}}"#, (0..60).map(|i| i.to_string()).collect::<Vec<_>>().join(","));
    let payloads: Vec<Vec<u8>> = vec![
        vec![],
        vec![0xC5],
        vec![0xC5, 0, 0, 0, 0],
        vec![0xFF; 64],
        b"null".to_vec(),
        b"[]".to_vec(),
        b"{}".to_vec(),
        b"\"x\"".to_vec(),
        br#"{"photos":"no"}"#.to_vec(),
        br#"{"groups":[{"photos":[1],"packed":"!!not base64!!"}]}"#.to_vec(),
        br#"{"groups":[{"photos":[-1],"packed":""}]}"#.to_vec(),
        big_group.into_bytes(),
        br#"{"source":"s","started":"t","ordinal":18446744073709551616,"kind":"import","status":"running","cursor":{"phase":"masters"}}"#.to_vec(),
        br#"{"source":"s","started":"t","ordinal":0,"kind":"import","status":"running","cursor":{"phase":"restorePhotos","chunk":0,"index":0}}"#
            .to_vec(),
        br#"{"lines":[{"kind":"nope","sourceId":1,"name":"","reason":""}]}"#.to_vec(),
        deep.into_bytes(),
    ];
    for payload in &payloads {
        for sealed in [false, true] {
            let (s, _) = library("imports-hostile");
            let bytes = |name: &str| if sealed { crate::sealed::seal(name, b"", payload) } else { payload.clone() };
            put(s.path(), CHUNK, (A.0, 0), &bytes("import_chunk"));
            put(s.path(), BEFORE, (A.0, 1), &bytes("import_before"));
            put(s.path(), EXCEPTIONS, (A.0, 2), &bytes("import_exceptions"));
            put(s.path(), CHUNK, (0xDEAD, 0), &bytes("import_chunk"));
            {
                let db = redb::Database::open(s.path().join(DB_FILE)).unwrap();
                let w = db.begin_write().unwrap();
                w.open_table(HEADER).unwrap().insert(B.0, bytes("import_header").as_slice()).unwrap();
                w.commit().unwrap();
            }
            let (mut j, c, r) = open_damaged(&s);
            assert!(r.unreadable >= 3, "{payload:?}");
            // (whatever was readable is kept, and the library can still be written to)
            assert!(c.import(A).is_some());
            let mut c = c;
            c.apply(op(chunk(A, false, 70, 1))).ok();
            assert!(j.snapshot_with_unlogged(&c, 1).is_ok(), "{payload:?}: the library can be saved");
        }
    }
}

// ---- hostile numbers

#[test]
fn numbers_at_the_end_of_their_range_are_refused_not_wrapped() {
    let (s, _) = library("imports-numbers");
    // an import whose ordinal is the largest there is, and one whose last chunk number is
    let header = |ordinal: u64| ImportHeader {
        source: "s".into(),
        source_stamp: stamp(),
        update_existing: false,
        started: "t".into(),
        labels: None,
        ordinal,
        kind: ImportKind::Import,
        status: ImportStatus::Running,
        cursor: Cursor::Masters { after: None },
    };
    let db = redb::Database::open(s.path().join(DB_FILE)).unwrap();
    let w = db.begin_write().unwrap();
    {
        let json = |name: &str, key: &[u8], v: &dyn erased::Json| crate::sealed::seal(name, key, v.json().as_slice());
        w.open_table(HEADER).unwrap().insert(B.0, json("import_header", &B.0.to_le_bytes(), &header(u64::MAX)).as_slice()).unwrap();
        let key = (A.0, u64::MAX);
        let kb = <(u128, u64) as redb::Value>::as_bytes(&key);
        w.open_table(CHUNK).unwrap().insert(key, crate::sealed::seal("import_chunk", kb.as_ref(), b"{}").as_slice()).unwrap();
    }
    w.commit().unwrap();
    drop(db);
    let (_j, mut c, r) = open(s.path());
    assert_eq!(r.unreadable, 0);
    assert_eq!(refusal(c.apply(op(chunk(ImportId(0xC), true, 1, 1)))), ImportRefusal::NumbersUsedUp, "the next ordinal would wrap");
    assert_eq!(refusal(c.apply(op(chunk(A, false, 1, 1)))), ImportRefusal::ImportDamaged, "from the store such a number is a gap");
    // the number is checked for itself too
    c.set_damaged_imports(Default::default());
    assert_eq!(refusal(c.apply(op(chunk(A, false, 1, 1)))), ImportRefusal::NumbersUsedUp, "the next chunk number would wrap");
    // but a chunk that stores nothing needs no number
    let advance =
        ImportChunk { rows: ChunkRows::default(), before: BeforeChunk::default(), exceptions: ExceptionChunk::default(), ..chunk(A, false, 1, 1) };
    c.apply(op(advance)).unwrap();
}

mod erased {
    pub trait Json {
        fn json(&self) -> Vec<u8>;
    }
    impl<T: serde::Serialize> Json for T {
        fn json(&self) -> Vec<u8> {
            serde_json::to_vec(self).unwrap()
        }
    }
}

#[test]
fn an_import_id_is_exactly_thirty_two_hex_digits() {
    let id = ImportId(0x0123_4567_89ab_cdef_0123_4567_89ab_cdef);
    assert_eq!(id.to_string(), "0123456789abcdef0123456789abcdef");
    assert_eq!(ImportId::from_hex(&id.to_string()), Some(id));
    assert_eq!(ImportId::from_hex("0123456789ABCDEF0123456789ABCDEF"), Some(id), "either case");
    for bad in [
        "",
        "0",
        "0123456789abcdef0123456789abcde",
        "0123456789abcdef0123456789abcdef0",
        "+123456789abcdef0123456789abcdef",
        "-123456789abcdef0123456789abcdef",
        "0x23456789abcdef0123456789abcdef",
        "0123456789abcdef0123456789abcdeg",
        " 123456789abcdef0123456789abcdef",
        "é123456789abcdef0123456789abcde",
    ] {
        assert_eq!(ImportId::from_hex(bad), None, "{bad:?}");
    }
    assert_eq!(serde_json::from_str::<ImportId>(&serde_json::to_string(&id).unwrap()).unwrap(), id);
    assert!(serde_json::from_str::<ImportId>("\"+123456789abcdef0123456789abcdef\"").is_err());
    assert_ne!(ImportId::random().unwrap(), ImportId::random().unwrap());
}

#[test]
fn a_header_must_hold_a_kind_and_a_phase_that_belong_together() {
    let cursors = [
        Cursor::Masters { after: None },
        Cursor::Copies { after: None },
        Cursor::Albums { after: None },
        Cursor::Stacks { after: None },
        Cursor::RemoveAlbums,
        Cursor::StripAlbums { after: None },
        Cursor::RemovePhotos { chunk: 0, row: 0 },
        Cursor::RestorePhotos { chunk: 0, index: 0 },
    ];
    for (n, cursor) in cursors.into_iter().enumerate() {
        for kind in [ImportKind::Import, ImportKind::StartOver] {
            let want = (n < 4) == (kind == ImportKind::Import);
            let h = ImportHeader {
                source: String::new(),
                source_stamp: stamp(),
                update_existing: false,
                started: String::new(),
                labels: None,
                ordinal: 0,
                kind,
                status: ImportStatus::Running,
                cursor,
            };
            assert_eq!(h.is_consistent(), want, "{kind:?} {:?}", cursor.phase());
            assert_eq!(cursor.phase().kind() == kind, want);
        }
    }
}

// ---- the group lookup

#[test]
fn a_photo_index_finds_its_group_by_adding_up_the_lengths() {
    let before = BeforeChunk { groups: vec![group(1000, 50), group(2000, 49), group(3000, 50), group(4000, 1)], albums: vec![], labels: vec![] };
    assert_eq!(before.photo_count(), 150);
    // (the first and last of each group, and the one past the last)
    for (index, want) in [
        (0, Some((0, 0))),
        (49, Some((0, 49))),
        (50, Some((1, 0))),
        (98, Some((1, 48))),
        (99, Some((2, 0))),
        (148, Some((2, 49))),
        (149, Some((3, 0))),
        (150, None),
        (151, None),
        (u64::MAX, None),
    ] {
        assert_eq!(before.locate(index), want, "index {index}");
    }
    assert_eq!(before.photo_at(98), Some(PhotoId(2048)));
    assert_eq!(before.photo_at(149), Some(PhotoId(4000)));
    assert_eq!(before.photo_at(150), None);
    // (dividing by 50 would have said group 1, place 49 for index 99, which does not exist in a group of 49)
    assert_ne!(before.locate(99), Some((1, 49)));
    assert_eq!(BeforeChunk::default().locate(0), None);
}

#[test]
fn a_group_holds_between_one_and_fifty_photos() {
    for (n, ok) in [(0, false), (1, true), (49, true), (50, true), (51, false)] {
        let chunk = BeforeChunk { groups: vec![group(1, n)], albums: vec![], labels: vec![] };
        assert_eq!(chunk.is_well_formed(), ok, "{n}");
    }
}

// ---- the rest of the workspace's handling of an op

#[test]
fn a_chunk_keeps_the_keyword_and_reference_indexes() {
    let mut c = Catalog::new();
    let p = photo(&mut c, 1);
    c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let _ = c.keyword_index();
    let kept = |c: &Catalog| format!("{:?}", c.index).contains("keywords: true");
    assert!(kept(&c));
    let undo = c.apply(op(chunk(A, true, 1, 1))).unwrap();
    for o in [undo, op(chunk(A, true, 1, 1)), status(A, ImportStatus::Cancelled), Op::ImportDrop { import: A }] {
        c.apply(o).unwrap();
        assert!(kept(&c), "the keyword index survived");
    }
}

// ---- the previous format

#[test]
fn a_library_of_the_previous_format_opens_and_upgrades_and_then_holds_a_journal() {
    let s = Scratch::new("imports-upgrade");
    let (mut j, mut c, _) = open(s.path());
    fill(&mut j, &mut c, 6);
    j.snapshot(&c).unwrap();
    drop(j);
    // (what a build of format 32 left: no journal tables, and its version)
    {
        let db = redb::Database::open(s.path().join(DB_FILE)).unwrap();
        let w = db.begin_write().unwrap();
        w.delete_table(HEADER).unwrap();
        for t in [CHUNK, BEFORE, EXCEPTIONS] {
            w.delete_table(t).unwrap();
        }
        w.commit().unwrap();
    }
    mark_older(s.path(), Some("32"));
    let (mut j, mut c, r) = open(s.path());
    assert_eq!((r.upgraded_from, r.unreadable), (Some(32), 0));
    assert!(r.upgrade_backup.as_ref().is_some_and(|b| b.exists()), "the copy before the upgrade is made, as for every bump");
    assert!(c.imports().is_empty());
    c.apply(op(chunk(A, true, 1, 2))).unwrap();
    j.snapshot_with_unlogged(&c, 1).unwrap();
    let want = c.imports().clone();
    drop(j);
    let (_j, back, r) = open(s.path());
    assert_eq!((r.upgraded_from, r.unreadable, back.imports()), (None, 0, &want));
}

#[test]
fn a_library_of_a_newer_format_is_refused_untouched() {
    let (s, _) = library("imports-newer");
    mark_older(s.path(), Some(&(crate::journal::VERSION + 1).to_string()));
    let before = std::fs::read(s.path().join(DB_FILE)).unwrap();
    let e = Journal::open(Box::new(FsStore::open(s.path()).unwrap())).err().expect("refused");
    assert!(matches!(e, CatalogError::Newer(_)), "{e:?}");
    assert_eq!(std::fs::read(s.path().join(DB_FILE)).unwrap(), before);
}

#[test]
fn a_change_noted_as_not_saved_is_written_by_the_next_snapshot_and_no_append_goes_past_it() {
    let s = Scratch::new("imports-note-unsaved");
    let (mut j, mut c, _) = open(s.path());
    fill(&mut j, &mut c, 4);
    j.snapshot(&c).unwrap();
    // a chunk applied whose checkpoint did not land
    c.apply(op(chunk(A, true, 1, 2))).unwrap();
    j.note_unsaved(1);
    assert_eq!((j.lost(), j.wants_snapshot()), (1, true));
    // an edit after it cannot be appended: the log would hold it without the chunk the edit may be about
    let rating = Op::SetRating { id: PhotoId(1), rating: 3 };
    c.apply(rating.clone()).unwrap();
    assert!(j.append(&c, std::slice::from_ref(&rating)).is_err());
    assert_eq!(j.log_records(), 0);
    // the snapshot that every save then makes counts it, and writes the chunk, its rows and the edit together
    j.snapshot_with_unlogged(&c, 1).unwrap();
    assert_eq!((j.lost(), j.log_records()), (0, 0));
    let want = (c.imports().clone(), c.photo(PhotoId(1)).map(|p| p.rating));
    drop(j);
    let (_j, back, _) = open(s.path());
    assert_eq!((back.imports().clone(), back.photo(PhotoId(1)).map(|p| p.rating)), want);
}

#[test]
fn the_checkpoint_lists_the_points_it_passed_and_a_point_armed_stops_it_there_with_nothing_half_written() {
    use crate::fault::{self, Action};
    let s = Scratch::new("imports-fault-points");
    let (mut j, mut c, _) = open(s.path());
    fill(&mut j, &mut c, 4);
    j.snapshot(&c).unwrap();
    c.apply(op(chunk(A, true, 1, 2))).unwrap();
    fault::start_listing();
    j.snapshot_with_unlogged(&c, 1).unwrap();
    let passed = fault::take_passed();
    let order = ["checkpoint.begin", "checkpoint.encoded", "checkpoint.half", "checkpoint.before-commit", "checkpoint.landed"];
    let at: Vec<usize> = order.iter().map(|p| passed.iter().position(|q| q == p).unwrap_or_else(|| panic!("{p} not passed: {passed:?}"))).collect();
    assert!(at.windows(2).all(|w| w[0] < w[1]), "in the order of the steps: {passed:?}");
    // (nothing is listed unless asked)
    j.snapshot(&c).unwrap();
    assert!(fault::take_passed().is_empty());

    // a fault in the middle of the transaction leaves the store as it was
    c.apply(op(chunk(A, false, 3, 2))).unwrap();
    for point in ["checkpoint.encoded", "checkpoint.half", "checkpoint.before-commit"] {
        fault::arm_point(point, 0, Action::Fail);
        assert!(j.snapshot_with_unlogged(&c, 1).is_err(), "{point}");
        fault::disarm_points();
        let (_j2, back, _) = open(s.path());
        assert_eq!(back.import(A).map(|r| r.chunks.len()), Some(1), "{point}: the store holds the chunk before it, and none of the later one");
    }
    // full drive: typed
    fault::arm_point("checkpoint.half", 0, Action::Full);
    assert!(matches!(j.snapshot_with_unlogged(&c, 1), Err(CatalogError::StorageFull(_))));
    fault::disarm_points();
    // the nth pass
    fault::arm_point("checkpoint.begin", 1, Action::Fail);
    j.snapshot_with_unlogged(&c, 1).expect("the first pass goes by");
    fault::disarm_points();
}

/// An exceptions value that is intact as bytes and as JSON but past its caps is not taken in; it costs only lines of a report.
#[test]
fn an_exceptions_value_that_is_not_well_formed_is_left_out_and_counted() {
    let (s, _) = library("imports-bad-exceptions");
    let examples = vec!["x".into(); COUNTER_EXAMPLES_MAX + 1];
    let bad = ExceptionChunk {
        counters: vec![ExceptionCounter { kind: ExceptionKind::ApplyRejected, field: "f".into(), count: 1, examples }],
        ..Default::default()
    };
    assert!(!bad.is_well_formed());
    let key = (A.0, 1u64);
    let sealed = crate::sealed::seal_json("import_exceptions", <(u128, u64) as redb::Value>::as_bytes(&key).as_ref(), &bad).unwrap();
    put(s.path(), EXCEPTIONS, key, &sealed);
    let (_j, c, r) = open_damaged(&s);
    assert_eq!(r.unreadable, 1);
    let rec = c.import(A).unwrap();
    assert_eq!(rec.exceptions.keys().copied().collect::<Vec<_>>(), [0, 2]);
    assert!(!c.import_is_damaged(A));
}
