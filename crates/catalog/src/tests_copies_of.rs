//! [`Catalog::copies_of`] (`crate::index`) answers what a scan of every photo for `copy_of` does, however photos came and
//! went after the lookup was built.

use super::*;

fn photo(id: u64, copy_of: Option<u64>) -> Photo {
    let mut p = Photo::new(PhotoId(id), Source::Demo { scene: 1 }, &format!("IMG_{id}.jpg"), "JPEG", 60, 40, "2026-01-01T00:00:00");
    p.copy_of = copy_of.map(PhotoId);
    p
}

fn add(c: &mut Catalog, id: u64, copy_of: Option<u64>) {
    c.apply(Op::AddPhoto { photo: Box::new(photo(id, copy_of)) }).unwrap();
}

/// What the lookup replaces: every photo asked, in id order.
fn scanned(c: &Catalog, root: u64) -> Vec<PhotoId> {
    c.photos().filter(|p| p.copy_of == Some(PhotoId(root))).map(|p| p.id).collect()
}

fn ids(v: &[u64]) -> Vec<PhotoId> {
    v.iter().map(|i| PhotoId(*i)).collect()
}

#[test]
fn copies_are_listed_by_id_under_their_original_and_nothing_else_has_any() {
    let mut c = Catalog::new();
    add(&mut c, 1, None);
    add(&mut c, 2, None);
    // (added out of id order: the list is by id all the same)
    add(&mut c, 9, Some(1));
    add(&mut c, 5, Some(1));
    add(&mut c, 6, Some(2));
    assert_eq!(c.copies_of(PhotoId(1)), ids(&[5, 9]));
    assert_eq!(c.copies_of(PhotoId(2)), ids(&[6]));
    assert!(c.copies_of(PhotoId(5)).is_empty(), "a copy has none of its own here");
    assert!(c.copies_of(PhotoId(3)).is_empty(), "no such photo");
    assert!(c.copies_of(PhotoId(u64::MAX)).is_empty(), "the largest id there is");
    assert!(Catalog::new().copies_of(PhotoId(0)).is_empty(), "an empty library");
}

#[test]
fn a_lookup_built_first_follows_photos_added_and_removed_after_it() {
    let mut c = Catalog::new();
    add(&mut c, 1, None);
    add(&mut c, 2, Some(1));
    assert_eq!(c.copies_of(PhotoId(1)), ids(&[2]), "built here");
    // an add after the build, between and past the ones there
    add(&mut c, 7, Some(1));
    add(&mut c, 4, Some(1));
    assert_eq!(c.copies_of(PhotoId(1)), ids(&[2, 4, 7]));
    // an add of a photo that is no copy changes nothing
    add(&mut c, 8, None);
    assert_eq!(c.copies_of(PhotoId(1)), ids(&[2, 4, 7]));
    // removals: one of several, the last one, and an original with its copies still there
    c.apply(Op::RemovePhoto { id: PhotoId(4) }).unwrap();
    assert_eq!(c.copies_of(PhotoId(1)), ids(&[2, 7]));
    c.apply(Op::RemovePhoto { id: PhotoId(2) }).unwrap();
    c.apply(Op::RemovePhoto { id: PhotoId(7) }).unwrap();
    assert!(c.copies_of(PhotoId(1)).is_empty(), "the last copy went");
    add(&mut c, 3, Some(1));
    c.apply(Op::RemovePhoto { id: PhotoId(1) }).unwrap();
    assert_eq!(c.copies_of(PhotoId(1)), scanned(&c, 1), "a copy whose original is gone is still listed, as a scan lists it");
    assert_eq!(c.copies_of(PhotoId(1)), ids(&[3]));
}

#[test]
fn an_undone_add_or_remove_and_a_batch_keep_the_lookup_current() {
    let mut c = Catalog::new();
    add(&mut c, 1, None);
    add(&mut c, 2, Some(1));
    assert_eq!(c.copies_of(PhotoId(1)), ids(&[2]));
    // (the inverse of an add is a remove, and of a remove an add: applied like any op)
    let undo_add = c.apply(Op::AddPhoto { photo: Box::new(photo(3, Some(1))) }).unwrap();
    assert_eq!(c.copies_of(PhotoId(1)), ids(&[2, 3]));
    let undo_remove = c.apply(undo_add).unwrap();
    assert_eq!(c.copies_of(PhotoId(1)), ids(&[2]), "the add undone");
    c.apply(undo_remove).unwrap();
    assert_eq!(c.copies_of(PhotoId(1)), ids(&[2, 3]), "the undo undone");
    c.apply(Op::Batch { ops: vec![Op::RemovePhoto { id: PhotoId(2) }, Op::AddPhoto { photo: Box::new(photo(4, Some(1))) }] }).unwrap();
    assert_eq!(c.copies_of(PhotoId(1)), ids(&[3, 4]));
}

#[test]
fn an_add_over_an_id_in_use_is_refused_and_leaves_the_lookup_as_it_was() {
    let mut c = Catalog::new();
    add(&mut c, 1, None);
    add(&mut c, 2, None);
    add(&mut c, 3, Some(1));
    assert_eq!(c.copies_of(PhotoId(1)), ids(&[3]), "built here");
    // (a replay or a hostile log can add an id twice: the catalog refuses it, so the photo keeps its original)
    for copy_of in [Some(2), None, Some(1)] {
        let refused = c.apply(Op::AddPhoto { photo: Box::new(photo(3, copy_of)) });
        assert!(refused.is_err(), "{copy_of:?}");
        assert_eq!(c.copies_of(PhotoId(1)), ids(&[3]));
        assert!(c.copies_of(PhotoId(2)).is_empty());
    }
    for root in 1..=3 {
        assert_eq!(c.copies_of(PhotoId(root)), scanned(&c, root), "root {root}");
    }
}

#[test]
fn a_photo_that_is_its_own_original_is_listed_once_and_costs_nothing() {
    // (a hostile log: the engine adds the original itself and dedups)
    let mut c = Catalog::new();
    add(&mut c, 5, Some(5));
    assert_eq!(c.copies_of(PhotoId(5)), ids(&[5]));
    c.apply(Op::RemovePhoto { id: PhotoId(5) }).unwrap();
    assert!(c.copies_of(PhotoId(5)).is_empty());
}

#[test]
fn a_clone_asks_afresh() {
    let mut c = Catalog::new();
    add(&mut c, 1, None);
    add(&mut c, 2, Some(1));
    assert_eq!(c.copies_of(PhotoId(1)), ids(&[2]));
    let mut d = c.clone();
    d.apply(Op::RemovePhoto { id: PhotoId(2) }).unwrap();
    assert!(d.copies_of(PhotoId(1)).is_empty());
    assert_eq!(c.copies_of(PhotoId(1)), ids(&[2]), "the original catalog's lookup is its own");
}
