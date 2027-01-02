//! The import journal's ops that are never logged or undone are refused where the session records an op.

use lcc_catalog::{
    BeforeChunk, CatalogError, ChunkRows, Cursor, ExceptionChunk, FailKind, ImportBegin, ImportChunk, ImportId, ImportKind, ImportRefusal,
    ImportStatus, Op, Packed, SourceStamp,
};

use crate::{EngineError, Session};

const ID: ImportId = ImportId(7);

pub(crate) fn chunk() -> Op {
    Op::ImportChunk {
        chunk: Box::new(ImportChunk {
            import: ID,
            begin: Some(ImportBegin {
                source: "s".into(),
                source_stamp: SourceStamp { len: 1, head: Packed(vec![1]), wal: None },
                update_existing: false,
                started: "t".into(),
                labels: None,
            }),
            kind: ImportKind::Import,
            cursor: Cursor::Masters { after: None },
            rows: ChunkRows::default(),
            before: BeforeChunk::default(),
            exceptions: ExceptionChunk::default(),
        }),
    }
}

fn status(status: ImportStatus) -> Op {
    Op::ImportStatus { import: ID, status }
}

fn why(e: EngineError) -> ImportRefusal {
    match e {
        EngineError::Catalog(CatalogError::Import(why)) => why,
        other => panic!("expected an import refusal, got {other:?}"),
    }
}

#[test]
fn a_chunk_and_an_ending_are_refused_by_commit_apply_unrecorded_and_apply_system() {
    let refused = [
        (chunk(), ImportRefusal::ChunkNotRecordable),
        (Op::ImportUnchunk { import: ID, header: None, chunk: None }, ImportRefusal::ChunkNotRecordable),
        (Op::Batch { ops: vec![chunk()] }, ImportRefusal::ChunkNotRecordable),
        (status(ImportStatus::Complete), ImportRefusal::EndNotRecordable),
        (status(ImportStatus::Forgotten), ImportRefusal::EndNotRecordable),
        (Op::ImportDrop { import: ID }, ImportRefusal::EndNotRecordable),
        (Op::Batch { ops: vec![Op::Batch { ops: vec![Op::ImportDrop { import: ID }] }] }, ImportRefusal::EndNotRecordable),
    ];
    for (op, want) in refused {
        let mut s = Session::new();
        let before = (s.undo.len(), s.pending_log.len(), s.catalog.revision);
        assert_eq!(why(s.commit("import", op.clone()).unwrap_err()), want, "commit {op:?}");
        assert_eq!(why(s.apply_unrecorded(op.clone()).unwrap_err()), want, "apply_unrecorded {op:?}");
        assert_eq!(why(s.apply_system(op.clone()).unwrap_err()), want, "apply_system {op:?}");
        assert_eq!((s.undo.len(), s.pending_log.len(), s.catalog.revision), before, "nothing was applied, queued or made an undo step: {op:?}");
        assert!(s.catalog.imports().is_empty());
    }
}

#[test]
fn a_status_that_ends_nothing_is_recorded_as_any_op_is() {
    let mut s = Session::new();
    // (the record is made by its chunk's own turn, which is not part of this change)
    s.catalog.apply(chunk()).unwrap();
    s.apply_unrecorded(status(ImportStatus::Running)).unwrap();
    s.apply_unrecorded(status(ImportStatus::Failed(FailKind::DiskFull))).unwrap();
    assert_eq!(s.pending_log.len(), 2);
}
