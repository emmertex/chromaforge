//! A collection set (a folder album) holds the photos of its collections, at any depth.
//!
//! Scenarios:
//! - Given collections in nested sets, then the outer set lists their photos, each once, and
//!   contains each of them.
//! - Given a set with no photos in it, then it lists nothing.
//! - A photo's own collections never name a set.

use crate::*;

fn photo(c: &mut Catalog, i: u64) -> PhotoId {
    let id = c.alloc_photo_id();
    let p = Photo::new(id, Source::File { path: format!("/p/{i}.jpg") }, &format!("{i}.jpg"), "JPEG", 4, 3, "2026-01-01");
    c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    id
}

fn add(c: &mut Catalog, name: &str, parent: Option<AlbumId>, folder: bool, photos: Vec<PhotoId>) -> AlbumId {
    let id = c.alloc_album_id();
    c.apply(Op::AddAlbum { album: Album { parent, folder, photos, ..Album::new(id, name) } }).unwrap();
    id
}

#[test]
fn a_set_holds_the_photos_of_its_collections_at_any_depth_once() {
    let mut c = Catalog::new();
    let p: Vec<PhotoId> = (0..4).map(|i| photo(&mut c, i)).collect();
    let outer = add(&mut c, "Trips", None, true, vec![]);
    let inner = add(&mut c, "Europe", Some(outer), true, vec![]);
    let paris = add(&mut c, "Paris", Some(inner), false, vec![p[0], p[1]]);
    add(&mut c, "Best", Some(outer), false, vec![p[1], p[2]]);
    assert_eq!(c.album_photos(outer), vec![p[0], p[1], p[2]], "each photo once");
    assert_eq!(c.album_photos(inner), vec![p[0], p[1]]);
    let held = |c: &Catalog, set, i: usize| c.album_contains(set, c.photo(p[i]).unwrap());
    assert!(held(&c, outer, 0) && held(&c, outer, 2) && !held(&c, outer, 3));
    assert!(held(&c, inner, 1) && !held(&c, inner, 2));
    assert_eq!(c.albums_of(p[1]).len(), 2, "its two collections, not the sets");
    assert!(c.albums_of(p[1]).contains(&paris));
}

#[test]
fn a_set_with_no_photos_in_it_lists_nothing() {
    let mut c = Catalog::new();
    let set = add(&mut c, "Empty", None, true, vec![]);
    add(&mut c, "Nothing", Some(set), false, vec![]);
    assert!(c.album_photos(set).is_empty());
}

/// Moving a collection into or out of a set changes what the set holds at once (the answer is kept
/// between edits, so an edit must drop it), and undo brings it back.
#[test]
fn moving_a_collection_changes_what_its_set_holds() {
    let mut c = Catalog::new();
    let p = photo(&mut c, 0);
    let set = add(&mut c, "Trips", None, true, vec![]);
    let album = add(&mut c, "Paris", None, false, vec![p]);
    assert!(c.album_photos(set).is_empty());
    let undo = c.apply(Op::MoveAlbum { id: album, parent: Some(set) }).unwrap();
    assert_eq!(c.album_photos(set), vec![p]);
    c.apply(undo).unwrap();
    assert!(c.album_photos(set).is_empty(), "undone: the set is empty again");
    let inner = add(&mut c, "Inner", Some(set), true, vec![]);
    add(&mut c, "Deep", Some(inner), false, vec![p]);
    assert_eq!(c.album_photos(set), vec![p]);
}

/// Given a set that holds a smart collection whose rules name that set (a loop the rules refuse
/// to be made, but saved data may hold), then the set's photos and membership end, with no panic.
#[test]
fn a_smart_collection_testing_its_own_set_ends() {
    let mut c = Catalog::new();
    let p = photo(&mut c, 0);
    let set = add(&mut c, "Trips", None, true, vec![]);
    let smart = c.alloc_album_id();
    let rules = Filter { album: Some(set), ..Filter::default() };
    let made = c.apply(Op::AddAlbum { album: Album { parent: Some(set), smart: Some(Box::new(rules)), ..Album::new(smart, "Loop") } });
    assert!(made.is_ok(), "{made:?}");
    let _ = c.album_photos(set);
    let _ = c.album_contains(set, c.photo(p).unwrap());
}

/// Removing a collection, or a batch that fails halfway and rolls back, leaves the set holding what
/// the catalog holds now. (A kept list that still named a removed collection would resolve to no
/// photos, so this checks the results, not the invalidation; the move test checks that.)
#[test]
fn removing_or_rolling_back_leaves_the_set_in_step() {
    let mut c = Catalog::new();
    let p = photo(&mut c, 0);
    let set = add(&mut c, "Trips", None, true, vec![]);
    let kept = add(&mut c, "Kept", Some(set), false, vec![p]);
    let spare = add(&mut c, "Spare", None, false, vec![]);
    assert_eq!(c.album_photos(set), vec![p]);
    // a batch that moves a collection in, then fails: rolled back, and the set as it was
    let outcome = c.apply(Op::Batch { ops: vec![Op::MoveAlbum { id: spare, parent: Some(set) }, Op::RemoveAlbum { id: AlbumId(u64::MAX) }] });
    assert!(outcome.is_err());
    assert_eq!(c.album_photos(set), vec![p]);
    assert_eq!(c.album_children(Some(set)).len(), 1, "the move was rolled back");
    c.apply(Op::RemoveAlbum { id: kept }).unwrap();
    assert!(c.album_photos(set).is_empty(), "the collection is gone, and so are its photos from the set");
}

/// The collections of a set are worked out once and kept between queries, not per photo.
#[test]
fn a_sets_collections_are_kept_between_calls() {
    let mut c = Catalog::new();
    let set = add(&mut c, "Trips", None, true, vec![]);
    add(&mut c, "Paris", Some(set), false, vec![]);
    let first = c.folder_collections(set).as_ptr();
    assert_eq!(first, c.folder_collections(set).as_ptr(), "the same list, not a new one");
    add(&mut c, "Rome", Some(set), false, vec![]);
    assert_eq!(c.folder_collections(set).len(), 2, "an added collection drops it");
}
