//! A damaged or hand-edited snapshot that still parses is made to hold together on load
//! ([`Catalog::repair`]): found by fuzzing snapshots of a real library.

use crate::journal::SNAPSHOT;
use crate::*;

fn album(id: u64, parent: Option<u64>, folder: bool, photos: Vec<PhotoId>) -> Album {
    Album {
        id: AlbumId(id),
        name: format!("A{id}"),
        parent: parent.map(AlbumId),
        folder,
        photos,
        cover: None,
        smart: None,
        quick: false,
        order: None,
        creation: None,
        photo_order: Vec::new(),
    }
}

/// A catalog of four photos, a stack of two, a folder with an album in it.
fn sound() -> (Catalog, Vec<PhotoId>) {
    let mut c = Catalog::new();
    let mut ids = Vec::new();
    for i in 0..4 {
        let id = c.alloc_photo_id();
        c.apply(Op::AddPhoto {
            photo: Box::new(Photo::new(id, Source::File { path: format!("/p/{i}.jpg") }, &format!("{i}.jpg"), "JPEG", 60, 40, "2026-01-01")),
        })
        .unwrap();
        ids.push(id);
    }
    let sid = c.alloc_stack_id();
    c.apply(Op::AddStack { stack: Stack { id: sid, photos: vec![ids[0], ids[1]], collapsed: true } }).unwrap();
    let (f, a) = (c.alloc_album_id(), c.alloc_album_id());
    c.apply(Op::AddAlbum { album: album(f.0, None, true, vec![]) }).unwrap();
    c.apply(Op::AddAlbum { album: album(a.0, Some(f.0), false, vec![ids[2]]) }).unwrap();
    (c, ids)
}

/// The snapshot file of `c` with `edit` applied to its JSON, loaded through the journal.
fn load_edited(c: &Catalog, edit: impl FnOnce(&mut serde_json::Value)) -> (Catalog, LoadReport) {
    let m = MemStore::new();
    let (mut j, _, _) = Journal::open(Box::new(m.clone())).unwrap();
    j.snapshot(c).unwrap();
    let mut v: serde_json::Value = serde_json::from_slice(&m.get(SNAPSHOT).unwrap()).unwrap();
    edit(&mut v["catalog"]);
    m.set(SNAPSHOT, serde_json::to_vec(&v).unwrap());
    drop(j);
    let (_, c, report) = Journal::open(Box::new(m)).unwrap();
    (c, report)
}

/// A stack whose `id` differs from the key it is filed under made `arrange_stacks` index the map
/// with an id it doesn't hold, which panics: the grid of any library with such a stack.
#[test]
fn a_stack_filed_under_another_id_is_arranged() {
    let (c, ids) = sound();
    let (c, report) = load_edited(&c, |v| {
        let key = v["stacks"].as_object().unwrap().keys().next().unwrap().clone();
        v["stacks"][&key]["id"] = 77.into();
    });
    assert!(report.repaired.iter().any(|r| r.contains("stack 77 was filed as")), "{:?}", report.repaired);
    assert_eq!(c.arrange_stacks(&ids), vec![ids[0], ids[2], ids[3]], "the collapsed stack shows its top");
    assert!(c.stacks().all(|s| c.stack_of(s.photos[0]).is_some_and(|t| t.id == s.id)));
}

/// Stacks of missing, repeated or too few photos (or one photo in two stacks) are put right: a
/// stack of none had no top (`photos[0]`).
#[test]
fn stacks_keep_only_photos_in_the_catalog() {
    let (c, ids) = sound();
    let (c, report) = load_edited(&c, |v| {
        let key = v["stacks"].as_object().unwrap().keys().next().unwrap().clone();
        v["stacks"][&key]["photos"] = serde_json::json!([ids[0].0, 999, ids[0].0, ids[1].0]);
        v["stacks"]["8"] = serde_json::json!({"id": 8, "photos": []});
        v["stacks"]["9"] = serde_json::json!({"id": 9, "photos": [ids[1].0, ids[3].0, ids[2].0]});
    });
    let stacks: Vec<(StackId, Vec<PhotoId>)> = c.stacks().map(|s| (s.id, s.photos.clone())).collect();
    assert_eq!(stacks.len(), 2, "{stacks:?} {:?}", report.repaired);
    assert_eq!(stacks[0].1, vec![ids[0], ids[1]], "missing and repeated photos left out");
    assert_eq!(stacks[1].1, vec![ids[3], ids[2]], "a photo already in a stack stays in the first");
    assert!(!c.arrange_stacks(&ids).is_empty());
}

/// Folders inside each other (a loop), or under an album or a missing folder, move to the top
/// level: walking up from them never ends otherwise, and moving any folder there hung.
#[test]
fn folder_loops_and_missing_parents_move_to_the_top() {
    let (c, _) = sound();
    let (mut c, report) = load_edited(&c, |v| {
        v["albums"]["10"] = serde_json::to_value(album(10, Some(11), true, vec![])).unwrap();
        v["albums"]["11"] = serde_json::to_value(album(11, Some(10), true, vec![])).unwrap();
        v["albums"]["12"] = serde_json::to_value(album(12, Some(12), true, vec![])).unwrap();
        v["albums"]["13"] = serde_json::to_value(album(13, Some(404), false, vec![])).unwrap();
    });
    assert!(!report.repaired.is_empty());
    for id in [10, 11, 12, 13] {
        let a = c.album(AlbumId(id)).unwrap();
        assert!(
            a.parent.is_none() || a.parent.is_some_and(|p| c.album(p).is_some_and(|f| f.folder && f.parent.is_none())),
            "album {id}: {:?}",
            a.parent
        );
    }
    // moving a folder around terminates either way
    let _ = c.apply(Op::MoveAlbum { id: AlbumId(10), parent: Some(AlbumId(11)) });
    let _ = c.apply(Op::MoveAlbum { id: AlbumId(11), parent: Some(AlbumId(10)) });
}

/// Id counters left at the top (or behind the ids in use) by a damaged file: allocating no longer
/// overflows (a panic in debug builds) and never hands out an id already in use.
#[test]
fn id_counters_are_moved_past_the_ids_in_use() {
    let (c, ids) = sound();
    let (mut c, report) = load_edited(&c, |v| {
        v["next_photo"] = 1.into();
        v["next_album"] = 1.into();
        v["next_stack"] = 1.into();
    });
    assert!(report.repaired.iter().any(|r| r.contains("id counters")), "{:?}", report.repaired);
    assert!(c.alloc_photo_id().0 > ids[3].0);
    let (mut c, _) = load_edited(&c, |v| v["next_photo"] = u64::MAX.into());
    assert_eq!((c.alloc_photo_id().0, c.alloc_photo_id().0), (u64::MAX, u64::MAX), "saturates");
    let p = Photo::new(PhotoId(u64::MAX), Source::Demo { scene: 1 }, "a", "JPEG", 1, 1, "t");
    // (this catalog refuses the largest id outright: it would leave no next one)
    assert!(c.apply(Op::AddPhoto { photo: Box::new(p) }).is_err(), "refused, not overflowed");
}

/// History was bounded only where an edit adds a step, so a snapshot holding more steps kept
/// every one in memory on each load (#2579). The newest are kept and the cursor stays on its step.
#[test]
fn history_beyond_the_limit_is_trimmed_on_load() {
    let (mut c, ids) = sound();
    let extra = HISTORY_LIMIT * 5;
    let step = HistoryStep { label: "s0".into(), settings: std::sync::Arc::new(lcc_develop::DevelopSettings::default()), batch: None };
    c.apply(Op::PushHistory { id: ids[0], step }).unwrap();
    c.apply(Op::SetHistoryCursor { id: ids[0], cursor: Some(extra - 3) }).unwrap();
    let (loaded, report) = load_edited(&c, |v| {
        let history = &mut v["photos"][ids[0].0.to_string()]["history"];
        let one = history[0].clone();
        *history = (0..extra)
            .map(|i| {
                let mut s = one.clone();
                s["label"] = format!("s{i}").into();
                s
            })
            .collect();
    });
    let p = loaded.photo(ids[0]).unwrap();
    assert_eq!(p.history.len(), HISTORY_LIMIT);
    assert_eq!(p.history[0].label, format!("s{}", extra - HISTORY_LIMIT));
    assert_eq!(p.history_index().map(|i| p.history[i].label.clone()), Some(format!("s{}", extra - 3)));
    assert_eq!(report.repaired.len(), 1, "{:?}", report.repaired);
}

/// A sound catalog loads unchanged.
#[test]
fn a_sound_snapshot_needs_no_repair() {
    let (c, _) = sound();
    let (loaded, report) = load_edited(&c, |_| {});
    assert!(report.repaired.is_empty(), "{:?}", report.repaired);
    assert_eq!(loaded.to_snapshot(), c.to_snapshot());
}

/// Found by fuzzing: an album filed under one id but naming another (here: the folder's) put
/// itself inside itself, and listing the folder tree overflowed the stack (an abort, which no
/// panic guard catches, every time the library opened).
#[test]
fn an_album_filed_under_another_id_gets_its_own() {
    let (c, _) = sound();
    let folder = c.albums().find(|a| a.folder).unwrap().id;
    let inner = c.albums().find(|a| !a.folder).unwrap().id;
    let (c, report) = load_edited(&c, |v| v["albums"][inner.0.to_string()]["id"] = folder.0.into());
    assert!(report.repaired.iter().any(|r| r.contains(&format!("collection {} was filed as {}", folder.0, inner.0))), "{:?}", report.repaired);
    let a = c.album(inner).unwrap();
    assert_eq!((a.id, a.parent), (inner, Some(folder)));
    assert_eq!(c.album_children(Some(folder)).iter().map(|a| a.id).collect::<Vec<_>>(), vec![inner]);
}

/// Every ordering of `items`.
fn permutations<T: Clone>(items: &[T]) -> Vec<Vec<T>> {
    if items.len() <= 1 {
        return vec![items.to_vec()];
    }
    let mut out = Vec::new();
    for i in 0..items.len() {
        let mut rest = items.to_vec();
        let first = rest.remove(i);
        for mut p in permutations(&rest) {
            p.insert(0, first.clone());
            out.push(p);
        }
    }
    out
}

/// Folders inside each other, or under a folder that is not there, are put right whichever id each album has: the walk up
/// a chain used to judge every folder it passed and then skip them when their own turn came, so a loop or a missing
/// folder was left in place when the walk began at an album with a lower id than its folder.
///
/// Each case names its albums by role, `(role, parent role, is a folder)`, and what each should end up under. An album
/// on a loop goes to the top level; one that only hangs below a loop or a missing folder stays under its own folder.
#[test]
fn folder_loops_and_missing_parents_are_repaired_whatever_the_ids() {
    type Case = (&'static str, Vec<(&'static str, Option<&'static str>, bool)>, Vec<(&'static str, Option<&'static str>)>);
    let cases: Vec<Case> = vec![
        (
            "a loop with an album under it",
            vec![("z", Some("a"), false), ("a", Some("b"), true), ("b", Some("a"), true)],
            vec![("z", Some("a")), ("a", None), ("b", None)],
        ),
        ("a missing folder", vec![("z", Some("f"), false), ("f", Some("gone"), true)], vec![("z", Some("f")), ("f", None)]),
        (
            "a three-folder loop with a tail, and a sound chain beside it",
            vec![
                ("tail", Some("a"), true),
                ("a", Some("b"), true),
                ("b", Some("c"), true),
                ("c", Some("a"), true),
                ("v", Some("q"), false),
                ("q", Some("r"), true),
                ("r", None, true),
            ],
            vec![("tail", Some("a")), ("a", None), ("b", None), ("c", None), ("v", Some("q")), ("q", Some("r")), ("r", None)],
        ),
        ("a folder inside itself", vec![("s", Some("s"), true), ("k", Some("s"), false)], vec![("s", None), ("k", Some("s"))]),
        ("a parent that is not a folder", vec![("x", Some("y"), false), ("y", None, false)], vec![("x", None), ("y", None)]),
        (
            "a sound chain",
            vec![("l", Some("m"), false), ("m", Some("n"), true), ("n", None, true)],
            vec![("l", Some("m")), ("m", Some("n")), ("n", None)],
        ),
    ];
    for (what, albums, want) in cases {
        let roles: Vec<&str> = albums.iter().map(|(r, _, _)| *r).collect();
        for order in permutations(&(1..=roles.len() as u64).collect::<Vec<_>>()) {
            let id_of = |role: &str| -> u64 { roles.iter().position(|r| *r == role).and_then(|i| order.get(i).copied()).unwrap_or(404) };
            let mut c: Catalog = serde_json::from_value(serde_json::json!({
                "photos": {}, "albums": albums.iter().map(|(r, p, f)| {
                    let a = album(id_of(r), p.map(id_of), *f, vec![]);
                    (id_of(r).to_string(), serde_json::to_value(a).unwrap())
                }).collect::<serde_json::Map<_, _>>(),
                "next_photo": 1, "next_album": 100,
            }))
            .unwrap();
            let changed = c.repair();
            for (role, parent) in &want {
                let got = c.album(AlbumId(id_of(role))).unwrap().parent;
                assert_eq!(got, parent.map(|p| AlbumId(id_of(p))), "{what}: {role} with ids {order:?} ({changed:?})");
            }
            assert!(c.repair().is_empty(), "{what}: repairing again changes nothing (ids {order:?})");
        }
    }
}

// ---- the v4 store is used as it is, and reports what a repair would change

pub(crate) mod v4 {
    use std::path::Path;

    use serde_json::json;

    use crate::db::{CatalogDb, DB_FILE};
    use crate::tests_v4::{Scratch, fill, photo};
    use crate::*;

    const COLLECTIONS: redb::TableDefinition<u64, &[u8]> = redb::TableDefinition::new("collections");
    const STACKS: redb::TableDefinition<u64, &[u8]> = redb::TableDefinition::new("stacks");
    const PHOTOS: redb::TableDefinition<u64, &[u8]> = redb::TableDefinition::new("photos");

    /// A v4 store holding a catalog that doesn't hold together, written as a damaged or foreign-written one would be:
    /// stack 1 has no members, stack 2 one that is gone, stack 4 shares a photo with stack 3, and a folder loop. Photo 1
    /// has 250 History steps with the cursor on step 10. Returns the photos.
    pub(crate) fn damaged_store(dir: &Path) -> Vec<PhotoId> {
        let mut c = Catalog::new();
        let mut ids = Vec::new();
        for i in 0..6 {
            let p = photo(&mut c, i);
            ids.push(p.id);
            c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        }
        let step = HistoryStep { label: "s".into(), settings: std::sync::Arc::new(lcc_develop::DevelopSettings::default()), batch: None };
        c.apply(Op::PushHistory { id: ids[0], step }).unwrap();
        let mut v: serde_json::Value = serde_json::from_str(&c.to_snapshot()).unwrap();
        let one = v["photos"][ids[0].0.to_string()]["history"][0].clone();
        v["photos"][ids[0].0.to_string()]["history"] = (0..HISTORY_LIMIT + 50).map(|_| one.clone()).collect();
        v["photos"][ids[0].0.to_string()]["history_cursor"] = json!(10);
        let stack = |id: u64, photos: Vec<u64>| json!({"id": id, "photos": photos, "collapsed": false});
        let n = |i: usize| ids[i].0;
        v["stacks"] = json!({
            "1": stack(1, vec![]),
            "2": stack(2, vec![n(2), 999]),
            "3": stack(3, vec![n(4), n(5)]),
            "4": stack(4, vec![n(5), n(0), n(1)]),
        });
        let folder = |id: u64, parent: u64| json!({"id": id, "name": format!("F{id}"), "parent": parent, "folder": true, "photos": []});
        v["albums"] = json!({"10": folder(10, 11), "11": folder(11, 10)});
        // counters behind the ids in use
        v["next_album"] = json!(1);
        v["next_stack"] = json!(1);
        // (read as it stands: no repair, as a store written by something else)
        let damaged: Catalog = serde_json::from_value(v).unwrap();
        let mut db = CatalogDb::create(&dir.join(DB_FILE)).unwrap();
        db.checkpoint(&damaged, 0).unwrap();
        ids
    }

    fn open(dir: &Path) -> (Journal, Catalog, LoadReport) {
        Journal::open(Box::new(FsStore::open(dir).unwrap())).unwrap()
    }

    fn stacks(c: &Catalog) -> Vec<(u64, Vec<u64>)> {
        c.stacks().map(|s| (s.id.0, s.photos.iter().map(|p| p.0).collect())).collect()
    }

    /// Every record of `table` as it is on disk now.
    fn dump(dir: &Path, table: redb::TableDefinition<u64, &[u8]>) -> Vec<(u64, String)> {
        use redb::{ReadableDatabase, ReadableTable};
        let db = redb::Database::open(dir.join(DB_FILE)).unwrap();
        let r = db.begin_read().unwrap();
        let t = r.open_table(table).unwrap();
        t.iter().unwrap().map(|e| e.unwrap()).map(|(k, v)| (k.value(), String::from_utf8_lossy(v.value()).into_owned())).collect()
    }

    fn kinds(report: &LoadReport) -> std::collections::BTreeSet<String> {
        report.damage_found.iter().map(|n| format!("{:?}", n.kind)).collect()
    }

    /// A store that doesn't hold together is used as it is: no stack is pruned, no folder link cut, no History trimmed, and
    /// nothing is reported as repaired. What a repair would change is found on a copy and reported by kind. (Repairing it
    /// on opening was wrong for stores a repair doesn't understand: a record the load could not read, an old log written
    /// against the unrepaired state, History a user is deep in.)
    #[test]
    fn a_damaged_v4_store_is_used_as_it_is_and_the_damage_is_reported() {
        let s = Scratch::new("v4damage");
        let ids = damaged_store(s.path());
        let (_, c, report) = open(s.path());
        assert_eq!(stacks(&c), [(1, vec![]), (2, vec![ids[2].0, 999]), (3, vec![ids[4].0, ids[5].0]), (4, vec![ids[5].0, ids[0].0, ids[1].0])]);
        assert_eq!(c.album(AlbumId(10)).unwrap().parent, Some(AlbumId(11)), "the folder loop is left as it is");
        let p = c.photo(ids[0]).unwrap();
        assert_eq!((p.history.len(), p.history_cursor), (HISTORY_LIMIT + 50, Some(10)), "History is not trimmed on opening");
        assert!(report.repaired.is_empty(), "{:?}", report.repaired);
        assert_eq!(
            kinds(&report),
            ["Counters", "FolderLink", "History", "StackMembers", "StackRemoved", "StackShared"].map(String::from).into_iter().collect(),
            "{:?}",
            report.damage_found
        );
        // the copy is not the catalog: reporting changed nothing in it, and a repair of a copy of it still finds the same
        assert_eq!(c.damage_found().len() + 1, report.damage_found.len(), "(the report adds the counters the load lifted)");
    }

    /// Opening, editing and saving writes none of what a repair would have changed: the stack and collection records are
    /// the bytes they were, and the next open reports the same.
    #[test]
    fn a_damaged_v4_store_is_not_rewritten_by_opening_and_saving() {
        let s = Scratch::new("v4damage-saved");
        let ids = damaged_store(s.path());
        let (stacks_before, collections_before, photo_before) = (dump(s.path(), STACKS), dump(s.path(), COLLECTIONS), dump(s.path(), PHOTOS));
        let (mut j, mut c, first) = open(s.path());
        let op = Op::SetRating { id: ids[3], rating: 5 };
        c.apply(op.clone()).unwrap();
        j.append(&[op]).unwrap();
        j.snapshot(&c).unwrap();
        drop(j);
        assert_eq!(dump(s.path(), STACKS), stacks_before);
        assert_eq!(dump(s.path(), COLLECTIONS), collections_before);
        let (after, before): (Vec<_>, Vec<_>) = (dump(s.path(), PHOTOS), photo_before);
        let changed: Vec<u64> = after.iter().zip(&before).filter(|(a, b)| a != b).map(|(a, _)| a.0).collect();
        assert_eq!(changed, [ids[3].0], "only the photo that was edited is written");
        let (_, _, second) = open(s.path());
        // (the counters were lifted in memory and the first save wrote the lifted head: that one is no longer reported)
        let mut first_found = first.damage_found;
        first_found.retain(|n| n.kind != RepairKind::Counters);
        assert_eq!(second.damage_found, first_found, "the same damage is found again: nothing was written for it");
    }

    /// A sound store is opened as it is: no damage is reported, and the first save writes no photo and changes no collection
    /// or stack record (the checkpoint's counts cover photos only, so the tables are compared). The library has nested
    /// folders, a smart collection and two stacks, which a change to one would show in.
    #[test]
    fn a_sound_v4_store_opens_with_nothing_to_write() {
        let s = Scratch::new("v4sound");
        {
            let (mut j, mut c, _) = open(s.path());
            fill(&mut j, &mut c, 12);
            let ids: Vec<PhotoId> = c.photos().map(|p| p.id).collect();
            let (top, inner, leaf, smart, stack) =
                (c.alloc_album_id(), c.alloc_album_id(), c.alloc_album_id(), c.alloc_album_id(), c.alloc_stack_id());
            let folder = |id: AlbumId, parent: Option<AlbumId>| Album { folder: true, parent, ..Album::new(id, format!("F{}", id.0)) };
            for album in [
                folder(top, None),
                folder(inner, Some(top)),
                Album { parent: Some(inner), photos: ids[..2].to_vec(), ..Album::new(leaf, "Leaf") },
                Album { smart: Some(Box::new(Filter { rating: 2, ..Default::default() })), ..Album::new(smart, "Smart") },
            ] {
                c.apply(Op::AddAlbum { album }).unwrap();
            }
            c.apply(Op::AddStack { stack: Stack { id: stack, photos: vec![ids[6], ids[7]], collapsed: false } }).unwrap();
            j.snapshot(&c).unwrap();
        }
        let (collections, stacks) = (dump(s.path(), COLLECTIONS), dump(s.path(), STACKS));
        assert!(collections.len() >= 5 && stacks.len() == 2, "setup: the library has what the test needs");
        let (mut j, c, report) = open(s.path());
        assert!(report.repaired.is_empty() && report.damage_found.is_empty() && report.misfiled == 0, "{report:?}");
        j.snapshot(&c).unwrap();
        let wrote = j.db().unwrap().last_checkpoint();
        assert_eq!((wrote.photos_written, wrote.photos_removed, wrote.settings_written), (0, 0, 0));
        drop(j);
        assert_eq!(dump(s.path(), COLLECTIONS), collections, "no collection record changed");
        assert_eq!(dump(s.path(), STACKS), stacks, "no stack record changed");
    }

    /// A log written by an older build against the store as it was (not repaired) applies as it did: the open changes
    /// nothing a log could name. (Repairing first made this op fail and lost the user's last grouping.)
    #[test]
    fn an_old_log_applies_to_a_damaged_v4_store_as_it_always_did() {
        let s = Scratch::new("v4damage-log");
        let ids = damaged_store(s.path());
        let log = [
            crate::journal::encode_record(1, &Op::SetStack { id: StackId(2), photos: vec![ids[2], ids[3]], collapsed: false }),
            crate::journal::encode_record(2, &Op::SetRating { id: ids[0], rating: 5 }),
        ]
        .map(|l| l + "\n")
        .concat();
        std::fs::write(s.path().join(crate::journal::LOG), log).unwrap();
        let (_, c, report) = open(s.path());
        assert_eq!((report.replayed, report.failed), (2, 0), "{report:?}");
        assert_eq!(c.stack(StackId(2)).map(|s| s.photos.clone()), Some(vec![ids[2], ids[3]]), "the user's last grouping is kept");
    }

    /// A catalog read for Import from Another Catalog is made to hold together in memory (a photo in two stacks would fail
    /// the whole import's batch), without trimming History. Nothing is written back to the store.
    #[test]
    fn a_damaged_v4_store_read_for_import_is_put_right_in_memory_only() {
        let s = Scratch::new("v4import");
        let ids = damaged_store(s.path());
        let stored = (dump(s.path(), STACKS), dump(s.path(), COLLECTIONS), dump(s.path(), PHOTOS));
        let other = transfer::load_readonly(s.path()).unwrap();
        assert_eq!(stacks(&other), [(3, vec![ids[4].0, ids[5].0]), (4, vec![ids[0].0, ids[1].0])]);
        assert_eq!(other.photo(ids[0]).unwrap().history.len(), HISTORY_LIMIT + 50, "its History is the photo's own");
        let mut here = Catalog::new();
        let plan = transfer::plan_import(&here, &other);
        let op = plan.ops(&mut here, &other, transfer::ConflictRule::Keep);
        here.apply(op).unwrap();
        assert_eq!(here.stacks().count(), 2);
        assert_eq!((dump(s.path(), STACKS), dump(s.path(), COLLECTIONS), dump(s.path(), PHOTOS)), stored, "the store is as it was");
    }

    /// A stack with no member has no top (nothing may index into it).
    #[test]
    fn the_top_of_a_stack_with_no_members_is_none() {
        let empty = Stack { id: StackId(1), photos: vec![], collapsed: false };
        assert_eq!(empty.top(), None);
        let two = Stack { id: StackId(2), photos: vec![PhotoId(7), PhotoId(8)], collapsed: false };
        assert_eq!(two.top(), Some(PhotoId(7)));
    }
}
