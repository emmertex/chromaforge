//! Commands whose meaning depends on the source shown, for each kind of source and for several shown together
//! (`source_rules`).
//!
//! Scenarios:
//! - Given each kind of source shown alone, Remove from Collection without an `id` does what it did before the rule
//!   was written down (removes from a plain collection, refuses elsewhere with the same reason).
//! - Given a union with one source that refuses, the command is refused with that source's reason, named, and
//!   nothing changes; the first refusing source in the order chosen speaks.
//! - Given three collections, Remove from Collection takes each selected photo out of every one that holds it, in one
//!   undo step, with the count per collection.
//! - Given a union, Delete Photo and Remove from Catalog list the sources that held the photos; browsed photos are
//!   refused as before.
//! - The Delete key deletes on a union of no collection, removes on a union of collections, refuses on a mix.
//! - Given each of the 14 kinds of source alone, Delete Photo and Remove from Catalog run or refuse as its row says
//!   (the command and its menu item), the Delete key decides as its row says, and Add to Collection and Rename act
//!   on the collection named whatever is shown.
//! - `library.sourceRules` lists the table, and `docs/source-rules.md` holds the same table.
use lcc_catalog::{AlbumId, Op, Photo, PhotoId, Source};
use serde_json::{Value, json};

use crate::source_rules::{Decision, Rule, SourceAction, SourceKind, decide, kind_of, rule};
use crate::{LibrarySource, Session};

fn add(s: &mut Session, path: &str) -> PhotoId {
    let id = s.catalog.alloc_photo_id();
    let name = path.rsplit('/').next().unwrap_or(path).to_string();
    let p = Photo::new(id, Source::File { path: path.into() }, &name, "JPEG", 60, 40, "2026-01-01T10:00:00");
    s.commit("Add Photo", Op::AddPhoto { photo: Box::new(p) }).unwrap();
    id
}

fn run(s: &mut Session, cmd: &str, params: Value) -> Value {
    s.execute(cmd, &params).unwrap()
}

fn collection(s: &mut Session, name: &str, ids: &[PhotoId]) -> u64 {
    let id = run(s, "album.create", json!({"name": name}))["id"].as_u64().unwrap();
    if !ids.is_empty() {
        run(s, "album.addPhotos", json!({"id": id, "ids": ids.iter().map(|p| p.0).collect::<Vec<_>>()}));
    }
    id
}

fn album(id: u64) -> Value {
    json!({"kind": "album", "id": id})
}

fn folder(path: &str) -> Value {
    json!({"kind": "libraryFolder", "path": path})
}

fn photos_of(s: &Session, id: u64) -> Vec<PhotoId> {
    let mut v = s.catalog.album(AlbumId(id)).unwrap().photos.clone();
    v.sort();
    v
}

fn can(s: &Session, id: &str) -> Result<(), String> {
    let c = s.commands().into_iter().find(|c| c.id == id).unwrap();
    if c.enabled { Ok(()) } else { Err(c.disabled_reason.unwrap_or_default()) }
}

/// Four photos in two folders (`/lib/x`: 0, 1; `/lib/y`: 2, 3); collections A (0, 1), B (1, 2) and C (1, 3), a
/// smart collection of 5-star photos (3), and a set holding a collection of 2.
struct Lib {
    s: Session,
    p: Vec<PhotoId>,
    a: u64,
    b: u64,
    c: u64,
    smart: u64,
    set: u64,
}

fn lib() -> Lib {
    let mut s = Session::new();
    let p = vec![add(&mut s, "/lib/x/a.jpg"), add(&mut s, "/lib/x/b.jpg"), add(&mut s, "/lib/y/c.jpg"), add(&mut s, "/lib/y/d.jpg")];
    let a = collection(&mut s, "A", &[p[0], p[1]]);
    let b = collection(&mut s, "B", &[p[1], p[2]]);
    let c = collection(&mut s, "C", &[p[1], p[3]]);
    s.commit("Rate", Op::SetRating { id: p[3], rating: 5 }).unwrap();
    let smart = run(&mut s, "album.createSmart", json!({"name": "Five", "rules": {"rating": 5}}))["id"].as_u64().unwrap();
    let set = run(&mut s, "album.create", json!({"name": "Trips", "folder": true}))["id"].as_u64().unwrap();
    let inside = collection(&mut s, "Inside", &[p[2]]);
    run(&mut s, "album.move", json!({"id": inside, "parent": set}));
    Lib { s, p, a, b, c, smart, set }
}

#[test]
fn each_kind_of_source_alone_answers_remove_from_collection_as_before() {
    let Lib { mut s, p, a, smart, set, .. } = lib();
    // a plain collection: the photos come out of it, with the same result as before
    run(&mut s, "library.source", album(a));
    run(&mut s, "library.select", json!({"ids": [p[0].0]}));
    assert_eq!(run(&mut s, "album.removePhotos", json!({})), json!({"removed": 1, "album": "A"}));
    // the others refuse with the reason they always gave, from the menu item and the command alike
    let refused = [
        (album(smart), "smart collections update automatically: change their rules"),
        (album(set), "collection folders don't hold photos"),
        (folder("/lib/y"), "no album: pass `id` or show an album"),
        (json!({"kind": "all"}), "no album: pass `id` or show an album"),
        (json!({"kind": "picks"}), "no album: pass `id` or show an album"),
        (json!({"kind": "quickCollection"}), "no album: pass `id` or show an album"),
        (json!({"kind": "recentlyAdded"}), "no album: pass `id` or show an album"),
        (json!({"kind": "previousImport"}), "no album: pass `id` or show an album"),
        (json!({"kind": "missing"}), "no album: pass `id` or show an album"),
        (json!({"kind": "recentlyDeleted"}), "no album: pass `id` or show an album"),
        (json!({"kind": "memories"}), "no album: pass `id` or show an album"),
        (json!({"kind": "previousExport"}), "no album: pass `id` or show an album"),
        (Value::Null, "no album: pass `id` or show an album"),
    ];
    for (source, why) in refused {
        show(&mut s, &source);
        run(&mut s, "library.select", json!({"ids": [p[1].0]}));
        assert_eq!(can(&s, "album.removePhotos").err().as_deref(), Some(why), "the menu item for {source}");
        let e = s.execute("album.removePhotos", &json!({})).unwrap_err().to_string();
        assert!(e.contains(why), "{source}: {e}");
    }
    // every kind answers every command in the table
    let t = run(&mut s, "library.sourceRules", json!({}));
    let actions = t["actions"].as_array().unwrap();
    assert_eq!(actions.len(), SourceAction::ALL.len());
    for a in actions {
        assert_eq!(a["kinds"].as_array().unwrap().len(), SourceKind::ALL.len(), "{}", a["action"]);
        assert!(a["severalSources"].as_str().is_some_and(|x| !x.is_empty()));
    }
}

/// One source of each of the 14 kinds, in the order of [`SourceKind::ALL`]; `Null` is a folder browsed on disk.
fn every_source(l: &Lib) -> Vec<Value> {
    vec![
        album(l.a),
        album(l.smart),
        album(l.set),
        folder("/lib/y"),
        Value::Null,
        json!({"kind": "all"}),
        json!({"kind": "recentlyAdded"}),
        json!({"kind": "picks"}),
        json!({"kind": "previousImport"}),
        json!({"kind": "previousExport"}),
        json!({"kind": "quickCollection"}),
        json!({"kind": "recentlyDeleted"}),
        json!({"kind": "missing"}),
        json!({"kind": "memories"}),
    ]
}

/// Shows `source` alone; `Null` stands for a folder browsed on disk, set directly (Browse reads the disk).
fn show(s: &mut Session, source: &Value) {
    if source.is_null() {
        run(s, "library.source", json!({"kind": "all"}));
        s.source = LibrarySource::Folder;
    } else {
        run(s, "library.source", source.clone());
    }
}

#[test]
fn each_kind_of_source_alone_does_what_the_table_says_for_every_command() {
    let count = every_source(&lib()).len();
    let mut seen = Vec::new();
    for i in 0..count {
        let mut l = lib();
        let source = every_source(&l)[i].clone();
        show(&mut l.s, &source);
        let kind = kind_of(&l.s, l.s.source).unwrap();
        seen.push(kind);
        let p = l.p.clone();
        // Delete Photo and Remove from Catalog run, or refuse with the row's reason, from the menu item and the command
        for (action, cmd, photo) in [(SourceAction::Delete, "photo.delete", p[0]), (SourceAction::RemoveFromCatalog, "photo.removeFromCatalog", p[1])]
        {
            run(&mut l.s, "library.select", json!({"ids": [photo.0]}));
            let enabled = can(&l.s, cmd);
            let r = l.s.execute(cmd, &json!({"ids": [photo.0]}));
            match rule(kind, action) {
                Rule::Refused(why) => {
                    assert_eq!(enabled.err().as_deref(), Some(why), "{cmd}'s menu item in {kind:?}");
                    assert!(r.is_err_and(|e| e.to_string().contains(why)), "{cmd} in {kind:?}");
                }
                _ => {
                    assert_eq!(enabled, Ok(()), "{cmd}'s menu item in {kind:?}");
                    assert!(r.is_ok(), "{cmd} in {kind:?}: {r:?}");
                }
            }
        }
        // the Delete key decides as its row says
        let key = decide(&l.s, SourceAction::DeleteKey);
        match rule(kind, SourceAction::DeleteKey) {
            Rule::DeleteFromLibrary => assert_eq!(key, Decision::Photos, "{kind:?}"),
            Rule::Nothing => assert_eq!(key, Decision::Nothing, "{kind:?}"),
            Rule::Refused(why) => assert_eq!(key, Decision::Refused(why.into()), "{kind:?}"),
            Rule::ThisSource => assert_eq!(key, Decision::Collections(vec![AlbumId(l.a)]), "{kind:?}"),
            other => panic!("the Delete key has no {other:?} answer ({kind:?})"),
        }
        // Add to Collection and the row commands act on the collection named, whatever is shown
        assert_eq!(rule(kind, SourceAction::AddToCollection), Rule::NamedCollection, "{kind:?}");
        run(&mut l.s, "album.addPhotos", json!({"id": l.c, "ids": [p[2].0]}));
        assert!(photos_of(&l.s, l.c).contains(&p[2]), "added to C from {kind:?}");
        assert_eq!(rule(kind, SourceAction::RowCommands), Rule::RowClicked, "{kind:?}");
        run(&mut l.s, "album.rename", json!({"id": l.b, "name": "B2"}));
        assert_eq!(l.s.catalog.album(AlbumId(l.b)).unwrap().name, "B2", "renamed from {kind:?}");
    }
    assert_eq!(seen, SourceKind::ALL.to_vec(), "every kind of source is shown once");
}

#[test]
fn a_union_with_a_source_that_refuses_is_refused_with_its_reason_and_nothing_changes() {
    let Lib { mut s, p, a, smart, set, .. } = lib();
    let before = photos_of(&s, a);
    run(&mut s, "library.source", json!({"sources": [album(a), album(smart)]}));
    run(&mut s, "library.selectAll", json!({}));
    let why = can(&s, "album.removePhotos").unwrap_err();
    assert_eq!(why, "“Five”: smart collections update automatically: change their rules");
    let e = s.execute("album.removePhotos", &json!({})).unwrap_err().to_string();
    assert!(e.contains("“Five”: smart collections update automatically"), "{e}");
    assert_eq!(photos_of(&s, a), before, "the collection allowed it, but nothing was taken out");
    // the first refusing source in the order chosen speaks: the set, before the folder and the smart collection
    run(&mut s, "library.source", json!({"sources": [album(set), folder("/lib/x"), album(smart)]}));
    run(&mut s, "library.select", json!({"ids": [p[0].0]}));
    assert_eq!(can(&s, "album.removePhotos").unwrap_err(), "“Trips”: collection folders don't hold photos");
    run(&mut s, "library.source", json!({"sources": [folder("/lib/x"), album(set)]}));
    run(&mut s, "library.select", json!({"ids": [p[0].0]}));
    assert_eq!(can(&s, "album.removePhotos").unwrap_err(), "“x”: no album: pass `id` or show an album");
    // naming the collection still works on any view
    assert_eq!(run(&mut s, "album.removePhotos", json!({"id": a, "ids": [p[0].0]}))["removed"], json!(1));
}

#[test]
fn remove_from_collection_on_three_collections_takes_each_photo_out_of_every_one_in_one_undo_step() {
    let Lib { mut s, p, a, b, c, .. } = lib();
    run(&mut s, "library.source", json!({"sources": [album(a), album(b), album(c)]}));
    // photo 1 is in all three, photo 2 only in B
    run(&mut s, "library.select", json!({"ids": [p[1].0, p[2].0]}));
    assert!(can(&s, "album.removePhotos").is_ok());
    let r = run(&mut s, "album.removePhotos", json!({}));
    assert_eq!(r["removed"], json!(2), "two photos came out: {r}");
    let per: Vec<(u64, u64)> = r["sources"].as_array().unwrap().iter().map(|x| (x["id"].as_u64().unwrap(), x["removed"].as_u64().unwrap())).collect();
    assert_eq!(per, vec![(a, 1), (b, 2), (c, 1)], "the count per collection: {r}");
    assert_eq!((photos_of(&s, a), photos_of(&s, b), photos_of(&s, c)), (vec![p[0]], vec![], vec![p[3]]));
    run(&mut s, "edit.undo", json!({}));
    assert_eq!(
        (photos_of(&s, a), photos_of(&s, b), photos_of(&s, c)),
        (vec![p[0], p[1]], vec![p[1], p[2]], vec![p[1], p[3]]),
        "one undo step puts all three back"
    );
    // photos none of them hold: nothing changes and no undo step is made
    let r = run(&mut s, "album.removePhotos", json!({"ids": [p[0].0 + 1000]}));
    assert_eq!(r["removed"], json!(0));
}

#[test]
fn delete_and_remove_from_catalog_on_a_union_list_the_sources_that_held_the_photos() {
    let Lib { mut s, p, a, b, .. } = lib();
    run(&mut s, "library.source", json!({"sources": [album(a), album(b), folder("/lib/y")]}));
    // photo 1 is in A and B; photo 2 in B and the folder
    run(&mut s, "library.select", json!({"ids": [p[1].0, p[2].0]}));
    let r = run(&mut s, "photo.delete", json!({}));
    assert_eq!(r["changed"], json!(2), "each photo once: {r}");
    let held: Vec<(String, u64)> =
        r["sources"].as_array().unwrap().iter().map(|x| (x["name"].as_str().unwrap().to_string(), x["photos"].as_u64().unwrap())).collect();
    assert_eq!(held, vec![("A".into(), 1), ("B".into(), 2), ("y".into(), 1)], "{r}");
    run(&mut s, "edit.undo", json!({}));
    run(&mut s, "library.select", json!({"ids": [p[0].0]}));
    let r = run(&mut s, "photo.removeFromCatalog", json!({}));
    assert_eq!(r["deleted"], json!(1));
    assert_eq!(r["sources"], json!([{"kind": "album", "id": a, "name": "A", "photos": 1}]), "{r}");
    // one source: the result is as before
    run(&mut s, "library.source", album(b));
    run(&mut s, "library.select", json!({"ids": [p[2].0]}));
    assert_eq!(run(&mut s, "photo.delete", json!({})), json!({"changed": 1}));
    // a browsed photo the catalog doesn't hold is refused, as before
    let id = s.catalog.alloc_photo_id();
    let mut local = Photo::new(id, Source::File { path: "/elsewhere/e.jpg".into() }, "e.jpg", "JPEG", 60, 40, "2026-01-01");
    local.local = true;
    s.commit("Add", Op::AddPhoto { photo: Box::new(local) }).unwrap();
    run(&mut s, "library.source", json!({"sources": [album(a), album(b)]}));
    assert!(s.execute("photo.delete", &json!({"ids": [id.0]})).is_err());
}

#[test]
fn the_delete_key_deletes_without_collections_removes_from_collections_and_refuses_a_mix() {
    let Lib { mut s, a, b, set, .. } = lib();
    run(&mut s, "library.source", json!({"sources": [folder("/lib/x"), {"kind": "picks"}]}));
    assert_eq!(decide(&s, SourceAction::DeleteKey), Decision::Photos);
    run(&mut s, "library.source", json!({"sources": [album(a), album(b)]}));
    assert_eq!(decide(&s, SourceAction::DeleteKey), Decision::Collections(vec![AlbumId(a), AlbumId(b)]));
    run(&mut s, "library.source", json!({"sources": [album(a), folder("/lib/x")]}));
    assert!(matches!(decide(&s, SourceAction::DeleteKey), Decision::Refused(why) if why.starts_with("“x”")));
    // alone, each does what it always did
    run(&mut s, "library.source", album(set));
    assert_eq!(decide(&s, SourceAction::DeleteKey), Decision::Nothing);
    run(&mut s, "library.source", album(a));
    assert_eq!(decide(&s, SourceAction::DeleteKey), Decision::Collections(vec![AlbumId(a)]));
    run(&mut s, "library.source", folder("/lib/x"));
    assert_eq!(decide(&s, SourceAction::DeleteKey), Decision::Photos);
}

#[test]
fn the_docs_hold_the_same_table_as_the_engine() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/source-rules.md");
    // a Windows checkout may have CRLF line endings
    let doc = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display())).replace("\r\n", "\n");
    let (begin, end) = ("<!-- source-rules:begin -->\n", "<!-- source-rules:end -->");
    let at = doc.find(begin).expect("the begin marker") + begin.len();
    let to = doc[at..].find(end).expect("the end marker") + at;
    assert_eq!(
        doc[at..to].trim(),
        crate::source_rules::table_markdown().trim(),
        "docs/source-rules.md is out of date: paste source_rules::table_markdown() between its markers"
    );
}
