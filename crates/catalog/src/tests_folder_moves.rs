//! A collection set can't be moved into itself or anything inside it: the move is refused whatever the depth, nothing
//! changes, and a log that carries one skips it, so no set ever sits on a loop of parents.

use crate::*;

fn folder(c: &mut Catalog, name: &str, parent: Option<AlbumId>) -> AlbumId {
    let id = c.alloc_album_id();
    c.apply(Op::AddAlbum { album: Album { folder: true, parent, ..Album::new(id, name) } }).unwrap();
    id
}

/// top ⊃ a ⊃ b ⊃ c, and a separate set `other`; `leaf` is a collection in `c`.
fn tree() -> (Catalog, [AlbumId; 5], AlbumId) {
    let mut cat = Catalog::new();
    let top = folder(&mut cat, "top", None);
    let a = folder(&mut cat, "a", Some(top));
    let b = folder(&mut cat, "b", Some(a));
    let c = folder(&mut cat, "c", Some(b));
    let other = folder(&mut cat, "other", None);
    let leaf = cat.alloc_album_id();
    cat.apply(Op::AddAlbum { album: Album { parent: Some(c), ..Album::new(leaf, "leaf") } }).unwrap();
    (cat, [top, a, b, c, other], leaf)
}

#[test]
fn a_set_cannot_be_moved_into_itself_or_anything_inside_it() {
    let (mut cat, [top, a, b, c, other], leaf) = tree();
    let before = cat.to_snapshot();
    // into itself, a child, a grandchild, and further down: each of the four sets, into each of the sets below it
    let refused = [(top, top), (top, a), (top, b), (top, c), (a, b), (a, c), (b, c), (a, a), (c, c)];
    for (set, into) in refused {
        assert!(cat.apply(Op::MoveAlbum { id: set, parent: Some(into) }).is_err(), "{set:?} into {into:?}");
        assert_eq!(cat.to_snapshot(), before, "{set:?} into {into:?}: nothing changed");
    }
    // a collection is no place to move a set to
    assert!(cat.apply(Op::MoveAlbum { id: other, parent: Some(leaf) }).is_err());
    // the moves that do not loop still work: up, sideways, to the top level, a collection into a set
    for (set, into) in [(c, Some(a)), (b, Some(other)), (a, Some(other)), (other, Some(top)), (top, None), (leaf, Some(b))] {
        cat.apply(Op::MoveAlbum { id: set, parent: into }).unwrap_or_else(|e| panic!("{set:?} into {into:?}: {e}"));
    }
    // and no set is on a loop of parents after all of it
    for album in cat.albums() {
        let (mut cur, mut steps) = (album.parent, 0);
        while let Some(p) = cur {
            steps += 1;
            assert!(steps <= 8, "{:?} sits on a loop", album.id);
            cur = cat.album(p).and_then(|a| a.parent);
        }
    }
}

/// A log that holds such a move (written by a build without the guard, or by another writer) skips it, counted, and the
/// sets stay where they were: the library opens without a loop, and `repair` has nothing to do.
#[test]
fn a_replayed_move_of_a_set_into_its_own_descendant_is_skipped() {
    let m = MemStore::new();
    let (mut j, mut cat, _) = Journal::open(Box::new(m.clone())).unwrap();
    let mut ids = Vec::new();
    let mut parent = None;
    for name in ["top", "a", "b"] {
        let id = cat.alloc_album_id();
        let add = Op::AddAlbum { album: Album { folder: true, parent, ..Album::new(id, name) } };
        cat.apply(add.clone()).unwrap();
        j.append(&cat, &[add]).unwrap();
        ids.push(id);
        parent = Some(id);
    }
    j.append(&cat, &[Op::MoveAlbum { id: ids[0], parent: Some(ids[2]) }]).unwrap();
    j.flush().unwrap();
    drop(j);
    let (_, loaded, report) = Journal::open(Box::new(m)).unwrap();
    assert_eq!(report.failed, 1, "the move is skipped and counted");
    assert!(report.repaired.is_empty(), "no loop to repair: {:?}", report.repaired);
    assert_eq!(loaded.to_snapshot(), cat.to_snapshot());
    assert_eq!(loaded.album(ids[0]).unwrap().parent, None);
}

/// In a library whose saved folders already hold a loop of parents (a damaged file read without repair), a move walks
/// the loop for a bounded number of steps and is refused, instead of walking it for ever.
#[test]
fn a_move_walking_a_loop_of_parents_ends() {
    let (cat, [top, a, b, _, other], _) = tree();
    let mut v: serde_json::Value = serde_json::from_str(&cat.to_snapshot()).unwrap();
    // top ⊃ a ⊃ b becomes top → b → a → b …: a and b are on a loop that never reaches the top level
    v["albums"][top.0.to_string()]["parent"] = b.0.into();
    v["albums"][a.0.to_string()]["parent"] = b.0.into();
    v["albums"][b.0.to_string()]["parent"] = a.0.into();
    let mut damaged: Catalog = serde_json::from_value(v).unwrap();
    assert!(damaged.apply(Op::MoveAlbum { id: other, parent: Some(a) }).is_err(), "the walk up from a never finds `other`: refused when it gives up");
    assert!(damaged.album(other).unwrap().parent.is_none());
}
