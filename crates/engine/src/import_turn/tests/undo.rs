//! Undo and redo around chunks that touch records that were there and chunks that do not.

use lcc_catalog::{Op, PhotoId};

use super::*;

fn edit(s: &mut Session, id: u64, rating: u8) {
    s.commit("rate", Op::SetRating { id: PhotoId(id), rating }).unwrap();
}

#[test]
fn a_chunk_that_only_adds_leaves_undo_as_it_was_and_drains_redo() {
    let (_d, mut s) = env("undo-adds");
    let run = s.begin_import_run().unwrap();
    edit(&mut s, 1, 3);
    edit(&mut s, 2, 4);
    s.undo_step().unwrap(); // photo 2 back to 0, redo holds one
    assert_eq!((s.undo.len(), s.redo.len()), (1, 1));
    let c = Chunk { first: true, after: 5, adds: vec![101, 102], ..Default::default() };
    assert_eq!(run_chunk(&mut s, &run, TurnHost::Frame, &c), TurnOutcome::Landed);
    assert_eq!((s.undo.len(), s.redo.len()), (1, 0), "the step before it is still good; what was undone cannot be redone");
    // the older step still undoes, and the chunk's photos stay
    s.undo_step().unwrap();
    assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().rating, 0);
    assert!(s.catalog.photo(PhotoId(101)).is_some());
    // an edit after the chunk undoes as usual
    edit(&mut s, 101, 5);
    s.undo_step().unwrap();
    assert_eq!(s.catalog.photo(PhotoId(101)).unwrap().rating, 0);
}

#[test]
fn a_chunk_that_changes_a_photo_that_was_there_clears_undo() {
    let (_d, mut s) = env("undo-update");
    let run = s.begin_import_run().unwrap();
    edit(&mut s, 3, 3);
    let c = Chunk { first: true, after: 5, updates: vec![3], ..Default::default() };
    assert_eq!(run_chunk(&mut s, &run, TurnHost::Frame, &c), TurnOutcome::Landed);
    assert!(s.undo.is_empty(), "undoing the older rating would put back a record without what the import did to the photo");
    assert_eq!(s.catalog.photo(PhotoId(3)).unwrap().rating, 4);
}

#[test]
fn a_chunk_that_appends_to_an_album_that_was_there_clears_undo_and_one_that_fills_its_own_does_not() {
    let (_d, mut s) = env("undo-album");
    let run = s.begin_import_run().unwrap();
    s.commit("album", Op::SetAlbumPhotos { id: AlbumId(1), photos: vec![PhotoId(1)] }).unwrap();
    assert_eq!(s.undo.len(), 1);
    // an album the chunk makes and fills: nothing there was touched
    let c = Chunk { first: true, after: 5, adds: vec![101], new_album: true, ..Default::default() };
    assert_eq!(run_chunk(&mut s, &run, TurnHost::Frame, &c), TurnOutcome::Landed);
    assert_eq!(s.undo.len(), 1);
    // undoing the older `SetAlbumPhotos` after a chunk that appended members would drop them: so undo is cleared
    let c = Chunk { first: false, after: 9, members: vec![4], ..Default::default() };
    assert_eq!(run_chunk(&mut s, &run, TurnHost::Frame, &c), TurnOutcome::Landed);
    assert!(s.undo.is_empty());
    assert_eq!(s.catalog.album(AlbumId(1)).unwrap().photos, vec![PhotoId(1), PhotoId(4)]);
}

#[test]
fn a_chunk_that_is_applied_and_then_fails_has_cleared_undo_too() {
    for (point, action) in [("turn.applied", Action::Panic), ("turn.applied", Action::Fail), ("checkpoint.before-commit", Action::Fail)] {
        let (_d, mut s) = env("undo-not-durable");
        let run = s.begin_import_run().unwrap();
        s.commit("album", Op::SetAlbumPhotos { id: AlbumId(1), photos: vec![PhotoId(1)] }).unwrap();
        edit(&mut s, 2, 4);
        s.undo_step().unwrap();
        assert_eq!((s.undo.len(), s.redo.len()), (1, 1));
        let c = Chunk { first: true, after: 9, members: vec![4], ..Default::default() };
        fault::arm_point(point, 0, action);
        let out = run_chunk(&mut s, &run, TurnHost::Frame, &c);
        fault::disarm_points();
        assert!(matches!(out, TurnOutcome::NotDurable(_)), "{out:?}");
        // the rescue will save the chunk: an older step that takes its member out of the album again must be gone
        assert_eq!((s.undo.len(), s.redo.len()), (0, 0), "{point} {action:?}");
        assert_eq!(s.catalog.album(AlbumId(1)).unwrap().photos, vec![PhotoId(1), PhotoId(4)]);
    }
}

#[test]
fn a_chunk_that_is_not_applied_leaves_undo_and_redo_alone() {
    let (_d, mut s) = env("undo-refused");
    let run = s.begin_import_run().unwrap();
    edit(&mut s, 1, 3);
    edit(&mut s, 2, 4);
    s.undo_step().unwrap();
    let bad = Chunk { first: true, after: 5, updates: vec![3], adds: vec![3], ..Default::default() };
    let out = run_chunk(&mut s, &run, TurnHost::Frame, &bad);
    assert!(matches!(out, TurnOutcome::Refused(Refusal::Rejected(_))), "{out:?}");
    assert_eq!((s.undo.len(), s.redo.len()), (1, 1));
}

fn ops(s: &mut Session, label: &str, op: Op) {
    s.commit(label, op).unwrap();
}

/// The library has photo 5 and one step to undo: photo 5 deleted for good, or added.
fn with_step(tag: &str, removed: bool) -> (lcc_testkit::TempDir, Session, crate::import_turn::ImportRun) {
    let (dir, mut s) = env(tag);
    let run = s.begin_import_run().unwrap();
    if removed {
        ops(&mut s, "Delete", Op::RemovePhoto { id: PhotoId(5) });
    } else {
        ops(&mut s, "Add", Op::AddPhoto { photo: Box::new(photo_at(6)) });
    }
    assert_eq!(s.undo.len(), 1);
    (dir, s, run)
}

/// Undoing a deletion brings the photo back, and the import may have added its file again: two records of one file.
#[test]
fn a_chunk_that_adds_photos_clears_undo_when_a_step_would_bring_a_deleted_photo_back() {
    let (_d, mut s, run) = with_step("undo-delete", true);
    let adds = Chunk { first: true, after: 5, adds: vec![101], ..Default::default() };
    assert_eq!(run_chunk(&mut s, &run, TurnHost::Frame, &adds), TurnOutcome::Landed);
    assert!(s.undo.is_empty());
    // (a chunk that adds none leaves it)
    let (_d, mut s, run) = with_step("undo-delete-none", true);
    let none = Chunk { first: true, after: 5, ..Default::default() };
    assert_eq!(run_chunk(&mut s, &run, TurnHost::Frame, &none), TurnOutcome::Landed);
    assert_eq!(s.undo.len(), 1);
}

/// Undoing an add takes the photo away again, and the import may have put it into an album.
#[test]
fn a_chunk_that_fills_albums_clears_undo_when_a_step_would_take_an_added_photo_away() {
    let (_d, mut s, run) = with_step("undo-add", false);
    let fills = Chunk { first: true, after: 5, new_album: true, ..Default::default() };
    assert_eq!(run_chunk(&mut s, &run, TurnHost::Frame, &fills), TurnOutcome::Landed);
    assert!(s.undo.is_empty());
    // (a chunk that only adds photos leaves it, and it still undoes)
    let (_d, mut s, run) = with_step("undo-add-only", false);
    let adds = Chunk { first: true, after: 5, adds: vec![101], ..Default::default() };
    assert_eq!(run_chunk(&mut s, &run, TurnHost::Frame, &adds), TurnOutcome::Landed);
    assert_eq!(s.undo.len(), 1);
    s.undo_step().unwrap();
    assert!(s.catalog.photo(PhotoId(6)).is_none() && s.catalog.photo(PhotoId(101)).is_some());
}

#[test]
fn a_step_is_at_odds_with_a_chunk_by_what_both_touch() {
    use crate::import_turn::at_odds;
    let stack = |id| lcc_catalog::Stack { id: lcc_catalog::StackId(id), photos: vec![PhotoId(1), PhotoId(2)], collapsed: false };
    let copy = {
        let mut p = photo_at(7);
        p.copy_of = Some(PhotoId(1));
        p
    };
    let filled = Album { photos: vec![PhotoId(3)], ..Album::new(AlbumId(9), "Filled") };
    let add = |p: &Photo| Op::AddPhoto { photo: Box::new(p.clone()) };
    let photo = add(&photo_at(6));
    let gone = Op::RemovePhoto { id: PhotoId(6) };
    let stacked = Op::AddStack { stack: stack(1) };
    let unstack = Op::RemoveStack { id: lcc_catalog::StackId(2) };
    let rate = Op::SetRating { id: PhotoId(1), rating: 2 };
    for (step, chunk, odds) in [
        (&photo, &photo, true),
        (&photo, &stacked, false),
        (&gone, &photo, false),
        (&gone, &add(&copy), true),
        (&gone, &stacked, true),
        (&gone, &Op::AddAlbum { album: filled }, true),
        (&gone, &Op::AddAlbum { album: Album::new(AlbumId(9), "Empty") }, false),
        (&unstack, &stacked, true),
        (&stacked, &stacked, true),
        (&unstack, &photo, false),
        (&rate, &photo, false),
        (&rate, &stacked, false),
    ] {
        assert_eq!(at_odds(step, chunk), odds, "{step:?} and {chunk:?}");
        // (inside batches it is the same)
        let batch = |o: &Op| Op::Batch { ops: vec![rate.clone(), Op::Batch { ops: vec![o.clone()] }] };
        assert_eq!(at_odds(&batch(step), &batch(chunk)), odds);
    }
}
