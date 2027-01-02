//! The turn of a chunk ([`super`]): what lands, what does not, and what a library holds after a stop at each step.

use std::collections::BTreeMap;
use std::sync::Arc;

use lcc_catalog::fault::{self, Action};
use lcc_catalog::imports::{
    BeforeChunk, ChunkRows, Cursor, ExceptionChunk, FailKind, ImportBegin, ImportChunk, ImportId, ImportKind, ImportRecord, ImportStatus, PhotoRow,
    SourceStamp,
};
use lcc_catalog::{Album, AlbumId, Catalog, Op, Photo, PhotoId, Source};

use super::{ImportRun, Refusal, TurnHost, TurnOutcome, Wait};
use crate::Session;
use crate::before_group::pack_groups;

pub(super) const IMP: ImportId = ImportId(0x1111);

fn photo_at(id: u64) -> Photo {
    Photo::new(PhotoId(id), Source::File { path: format!("/imp/{id}.jpg") }, &format!("{id}.jpg"), "JPEG", 600, 400, "2026-01-01T00:00:00")
}

/// What a library holds, to compare: every photo, every album, the import records with their rows and before-images.
#[derive(Debug, PartialEq)]
pub(super) struct Dump {
    photos: Vec<Photo>,
    albums: String,
    imports: BTreeMap<ImportId, Arc<ImportRecord>>,
}

pub(super) fn dump(s: &Session) -> Dump {
    Dump {
        photos: s.catalog.photos().map(|p| (**p).clone()).collect(),
        albums: format!("{:?}", s.catalog.albums().collect::<Vec<_>>()),
        imports: s.catalog.imports().clone(),
    }
}

/// A library with photos 1 to 5 and an album holding 1 and 2, saved; its session.
pub(super) fn env(tag: &str) -> (lcc_testkit::TempDir, Session) {
    // (a folder of its own: tests that run side by side share a process id)
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let dir = lcc_testkit::TempDir::new(&format!("it-{tag}-{}", N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    let mut s = Session::new().with_fs();
    s.open_library(&dir, false).unwrap();
    for id in 1..=5 {
        s.commit("seed", Op::AddPhoto { photo: Box::new(photo_at(id)) }).unwrap();
    }
    let album = s.catalog.alloc_album_id();
    s.commit("seed", Op::AddAlbum { album: Album::new(album, "Mine") }).unwrap();
    s.commit("seed", Op::SetAlbumPhotos { id: album, photos: vec![PhotoId(1), PhotoId(2)] }).unwrap();
    s.persist().unwrap();
    s.undo.clear();
    s.redo.clear();
    (dir, s)
}

pub(super) fn reopen(dir: &lcc_testkit::TempDir) -> Session {
    let mut s = Session::new().with_fs();
    s.open_library(dir, false).unwrap();
    s
}

/// What a chunk does: adds the photos `adds` (new ids), rewrites the existing `updates` (a rating of 4), appends `members` to
/// the album `album` that was there, and/or makes a new album.
#[derive(Clone, Default)]
pub(super) struct Chunk {
    pub first: bool,
    pub after: i64,
    pub adds: Vec<u64>,
    pub updates: Vec<u64>,
    pub members: Vec<u64>,
    pub new_album: bool,
}

pub(super) fn begin() -> ImportBegin {
    ImportBegin {
        source: "/lr/cat.lrcat".into(),
        source_stamp: SourceStamp { len: 10, head: lcc_catalog::imports::Packed(vec![1; 10]), wal: None },
        update_existing: true,
        started: "2026-12-22T10:00:00".into(),
        labels: None,
    }
}

pub(super) fn build(cat: &Catalog, c: &Chunk) -> Op {
    let mut rows = ChunkRows::default();
    let mut ops = Vec::new();
    let mut before = BeforeChunk::default();
    for id in &c.adds {
        let p = photo_at(*id);
        rows.photos.push(PhotoRow {
            identity: format!("/src/{id}"),
            source_id: *id as i64,
            photo: Some(p.id),
            added: true,
            skipped: false,
            fp: Some(lcc_catalog::record::fp_when_added(&p).unwrap()),
        });
        ops.push(Op::AddPhoto { photo: Box::new(p) });
    }
    let mut olds = Vec::new();
    for id in &c.updates {
        let old = (**cat.photo(PhotoId(*id)).unwrap()).clone();
        let mut merged = old.clone();
        merged.rating = 4;
        rows.photos.push(PhotoRow {
            identity: format!("/src/{id}"),
            source_id: *id as i64,
            photo: Some(merged.id),
            added: false,
            skipped: false,
            fp: Some(lcc_catalog::record::fp(&merged).unwrap()),
        });
        ops.push(cat.replace_photo_ops(merged).unwrap());
        olds.push(old);
    }
    if !olds.is_empty() {
        before.groups = pack_groups(&olds.iter().collect::<Vec<_>>()).unwrap();
    }
    if !c.members.is_empty() {
        let album = cat.albums().next().unwrap();
        let mut list = album.photos.clone();
        list.extend(c.members.iter().map(|m| PhotoId(*m)));
        before.albums.push((album.id, c.members.iter().map(|m| PhotoId(*m)).collect()));
        ops.push(Op::SetAlbumPhotos { id: album.id, photos: list });
    }
    if c.new_album {
        let mut scratch = cat.clone();
        let id = scratch.alloc_album_id();
        ops.push(Op::AddAlbum { album: Album::new(id, "Imported") });
        ops.push(Op::SetAlbumPhotos { id, photos: vec![PhotoId(3)] });
        rows.albums.push(lcc_catalog::imports::AlbumRow { source_id: 9, album: Some(id), added: true, skipped: false });
    }
    let chunk = ImportChunk {
        import: IMP,
        begin: c.first.then(begin),
        kind: ImportKind::Import,
        cursor: Cursor::Masters { after: Some(c.after) },
        rows,
        before,
        exceptions: ExceptionChunk::default(),
    };
    let mut all = vec![Op::ImportChunk { chunk: Box::new(chunk) }];
    all.extend(ops);
    Op::Batch { ops: all }
}

pub(super) fn run_chunk(s: &mut Session, run: &ImportRun, host: TurnHost, c: &Chunk) -> TurnOutcome {
    let c = c.clone();
    s.chunk_turn(run, host, move |cat| Ok(build(cat, &c)))
}

/// The usual first chunk: two new photos, an update of photo 3, a member added to the user's album, a new album.
pub(super) fn first_chunk() -> Chunk {
    Chunk { first: true, after: 10, adds: vec![101, 102], updates: vec![3], members: vec![4], new_album: true }
}

pub(super) fn second_chunk() -> Chunk {
    Chunk { first: false, after: 20, adds: vec![103], ..Default::default() }
}

/// The library as an undisturbed chunk leaves it, and as it was before.
pub(super) fn before_and_after(tag: &str, chunk: &Chunk) -> (Dump, Dump) {
    let (dir, mut s) = env(tag);
    let before = dump(&s);
    let run = s.begin_import_run().unwrap();
    assert_eq!(run_chunk(&mut s, &run, TurnHost::Frame, chunk), TurnOutcome::Landed);
    let after = dump(&s);
    drop(run);
    drop(s);
    drop(dir);
    (before, after)
}

mod active;
mod faults;
mod kill;
mod outcomes;
mod undo;
