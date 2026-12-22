//! An op that adds a photo, a collection or a stack under an id already in use is refused, whatever else it holds: the
//! one that is there keeps its edits, its photos and its history, an undo never deletes it, a batch with one is
//! all-or-nothing, and a log that carries one skips it. An id that was freed by a removal can be used again.

use crate::*;

fn photo(id: u64, name: &str) -> Photo {
    Photo::new(PhotoId(id), Source::File { path: format!("/pics/{name}") }, name, "JPEG", 60, 40, "2026-05-01T10:00:00")
}

/// A library of five photos, an album holding the first and a stack of the first two, with what a photo carries that a
/// replacement would lose (a rating, a keyword).
fn library() -> Catalog {
    let mut c = Catalog::new();
    for (i, name) in ["a.jpg", "b.jpg", "c.jpg", "d.jpg", "e.jpg"].into_iter().enumerate() {
        c.apply(Op::AddPhoto { photo: Box::new(photo(i as u64 + 1, name)) }).unwrap();
    }
    c.apply(Op::SetRating { id: PhotoId(1), rating: 4 }).unwrap();
    let mut meta = c.photo(PhotoId(1)).unwrap().meta.clone();
    meta.keywords = vec!["travel".into()];
    c.apply(Op::SetMeta { id: PhotoId(1), meta: Box::new(meta) }).unwrap();
    c.apply(Op::AddAlbum { album: Album::new(AlbumId(1), "Trip") }).unwrap();
    c.apply(Op::SetAlbumPhotos { id: AlbumId(1), photos: vec![PhotoId(1)] }).unwrap();
    c.apply(Op::AddStack { stack: Stack { id: StackId(1), photos: vec![PhotoId(1), PhotoId(2)], collapsed: false } }).unwrap();
    // a photo in Recently Deleted still holds its id (the likeliest clash: it is hidden, not gone)
    c.apply(Op::SetDeleted { id: PhotoId(5), deleted: true }).unwrap();
    c
}

/// The refused adds: each reuses an id and is otherwise acceptable (the stack's photos are free, the album's parent is
/// none), so only the id says no.
fn reused_ids() -> Vec<(&'static str, Op)> {
    vec![
        ("photo", Op::AddPhoto { photo: Box::new(photo(1, "another.jpg")) }),
        ("deleted photo", Op::AddPhoto { photo: Box::new(photo(5, "another.jpg")) }),
        ("collection", Op::AddAlbum { album: Album::new(AlbumId(1), "Another trip") }),
        ("stack", Op::AddStack { stack: Stack { id: StackId(1), photos: vec![PhotoId(3), PhotoId(4)], collapsed: false } }),
    ]
}

#[test]
fn an_add_under_an_id_in_use_is_refused_and_changes_nothing() {
    for (what, add) in reused_ids() {
        let mut c = library();
        let (snapshot, revision) = (c.to_snapshot(), c.revision);
        assert!(c.apply(add.clone()).is_err(), "{what}: refused");
        assert_eq!(c.to_snapshot(), snapshot, "{what}: nothing changed");
        assert_eq!(c.revision, revision, "{what}: no revision made");
        assert_eq!(c.photo(PhotoId(1)).unwrap().rating, 4, "{what}: the photo kept its rating");
        assert_eq!(c.photo(PhotoId(1)).unwrap().meta.keywords, ["travel"], "{what}: and its keyword");
        assert_eq!(c.album(AlbumId(1)).unwrap().name, "Trip");
        assert_eq!(c.stack(StackId(1)).unwrap().photos, [PhotoId(1), PhotoId(2)]);
        // inside a batch it takes the whole batch with it, the adds before it included
        let fresh = Op::AddPhoto { photo: Box::new(photo(9, "fresh.jpg")) };
        assert!(c.apply(Op::Batch { ops: vec![fresh, add] }).is_err(), "{what}: a batch with it is refused");
        // (the counters that hand out ids don't go back, which is why the snapshots are not compared here)
        assert!(c.photo(PhotoId(9)).is_none(), "{what}: the photo before it in the batch is not left behind");
        assert_eq!((c.photos().count(), c.albums().count()), (5, 1), "{what}: nothing else came or went");
        assert_eq!(c.photo(PhotoId(1)).unwrap().file_name, "a.jpg");
        assert!(c.photo(PhotoId(5)).is_some_and(|p| p.deleted && p.file_name == "e.jpg"), "{what}: the trashed photo is still there");
        assert_eq!(c.album(AlbumId(1)).unwrap().name, "Trip");
        assert_eq!(c.stack(StackId(1)).unwrap().photos, [PhotoId(1), PhotoId(2)]);
    }
}

/// The undo of the first add removes that one: a refused second add made no undo that could remove it too.
#[test]
fn undoing_the_add_does_not_depend_on_a_refused_one() {
    let mut c = Catalog::new();
    let inv = c.apply(Op::AddPhoto { photo: Box::new(photo(1, "a.jpg")) }).unwrap();
    c.apply(Op::SetRating { id: PhotoId(1), rating: 3 }).unwrap();
    assert!(c.apply(Op::AddPhoto { photo: Box::new(photo(1, "other.jpg")) }).is_err());
    assert_eq!(c.photo(PhotoId(1)).unwrap().file_name, "a.jpg");
    assert_eq!(c.photo(PhotoId(1)).unwrap().rating, 3);
    // (the rating's own undo came first in a session; here the add is undone as it is)
    c.apply(inv).unwrap();
    assert!(c.photo(PhotoId(1)).is_none());
}

/// An id is free again once what held it is removed, and an undo brings the old one back under it.
#[test]
fn an_id_freed_by_a_removal_can_be_used_again() {
    let mut c = library();
    let undo_stack = c.apply(Op::RemoveStack { id: StackId(1) }).unwrap();
    c.apply(Op::AddStack { stack: Stack { id: StackId(1), photos: vec![PhotoId(3), PhotoId(4)], collapsed: false } }).unwrap();
    assert!(c.apply(undo_stack).is_err(), "the old stack can't come back over the new one");
    let undo_album = c.apply(Op::RemoveAlbum { id: AlbumId(1) }).unwrap();
    c.apply(Op::AddAlbum { album: Album::new(AlbumId(1), "Second trip") }).unwrap();
    assert!(c.apply(undo_album).is_err());
    assert_eq!(c.album(AlbumId(1)).unwrap().name, "Second trip");
    let delete = c.delete_photos_permanently_ops(&[PhotoId(2)]);
    c.apply(delete).unwrap();
    c.apply(Op::AddPhoto { photo: Box::new(photo(2, "reused.jpg")) }).unwrap();
    assert_eq!(c.photo(PhotoId(2)).unwrap().file_name, "reused.jpg");
}

/// A log that carries an add under an id in use (another writer, a damaged or merged log) replays as the live apply
/// would have: the record is skipped and counted, and the photo, collection and stack there keep everything.
#[test]
fn a_replayed_add_under_an_id_in_use_is_skipped_and_counted() {
    let m = MemStore::new();
    let (mut j, mut c, _) = Journal::open(Box::new(m.clone())).unwrap();
    // the library's ops, as they were applied, then the three refusals
    let mut live = |op: Op, c: &mut Catalog| {
        c.apply(op.clone()).unwrap();
        j.append(&c, &[op]).unwrap();
    };
    for (i, name) in ["a.jpg", "b.jpg", "c.jpg", "d.jpg", "e.jpg"].into_iter().enumerate() {
        live(Op::AddPhoto { photo: Box::new(photo(i as u64 + 1, name)) }, &mut c);
    }
    live(Op::SetRating { id: PhotoId(1), rating: 4 }, &mut c);
    live(Op::SetDeleted { id: PhotoId(5), deleted: true }, &mut c);
    live(Op::AddAlbum { album: Album::new(AlbumId(1), "Trip") }, &mut c);
    live(Op::AddStack { stack: Stack { id: StackId(1), photos: vec![PhotoId(1), PhotoId(2)], collapsed: false } }, &mut c);
    let refused: Vec<Op> = reused_ids().into_iter().map(|(_, op)| op).collect();
    j.append(&c, &refused).unwrap();
    j.flush().unwrap();
    drop(j);
    let (_, loaded, report) = Journal::open(Box::new(m)).unwrap();
    assert_eq!(report.failed, refused.len(), "each is counted, none replayed");
    assert_eq!(loaded.to_snapshot(), c.to_snapshot(), "replay equals what the live apply made");
    assert_eq!(loaded.photo(PhotoId(1)).unwrap().rating, 4);
    assert_eq!(loaded.photo(PhotoId(1)).unwrap().file_name, "a.jpg");
}
