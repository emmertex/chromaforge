//! Custom Order: a regular album's photos in an order set by hand (`Album.photo_order`,
//! `Op::SetAlbumPhotoOrder`, `SortKey::Custom`), and the same for the photos of one folder of the
//! library (`FolderRecord.photo_order`, issue #1583).

use crate::*;

fn photo(c: &mut Catalog, captured: &str) -> PhotoId {
    let id = c.alloc_photo_id();
    let mut p = Photo::new(id, Source::File { path: format!("/p/{}.jpg", id.0) }, &format!("{}.jpg", id.0), "JPEG", 4, 3, "2026-01-01");
    p.captured = Some(captured.into());
    c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    id
}

fn setup() -> (Catalog, AlbumId, Vec<PhotoId>) {
    let mut c = Catalog::new();
    let ids: Vec<PhotoId> = (0..4).map(|i| photo(&mut c, &format!("2026-01-0{}T10:00:00", i + 1))).collect();
    let a = c.alloc_album_id();
    c.apply(Op::AddAlbum { album: Album { photos: ids.clone(), ..Album::new(a, "Story") } }).unwrap();
    (c, a, ids)
}

fn custom() -> Sort {
    Sort { key: SortKey::Custom, ascending: true, ..Default::default() }
}

#[test]
fn custom_order_sorts_the_album_and_undoes_as_one_step() {
    let (mut c, a, ids) = setup();
    let f = Filter { album: Some(a), ..Default::default() };
    assert_eq!(c.query(&f, &custom()), ids, "no order yet: the order photos were added");
    // repeats and non-members are dropped; the unlisted member follows
    let inv = c.apply(Op::SetAlbumPhotoOrder { id: a, order: vec![ids[2], ids[0], ids[2], PhotoId(999), ids[1]] }).unwrap();
    assert_eq!(c.album(a).unwrap().photo_order, vec![ids[2], ids[0], ids[1]]);
    assert_eq!(c.query(&f, &custom()), vec![ids[2], ids[0], ids[1], ids[3]]);
    assert_eq!(c.query(&f, &Sort { ascending: false, ..custom() }), vec![ids[3], ids[1], ids[0], ids[2]]);
    c.apply(inv).unwrap();
    assert!(c.album(a).unwrap().photo_order.is_empty());
}

#[test]
fn custom_falls_back_to_capture_date_outside_a_regular_album() {
    let (mut c, a, ids) = setup();
    c.apply(Op::SetAlbumPhotoOrder { id: a, order: vec![ids[3], ids[1]] }).unwrap();
    let all = c.query(&Filter::default(), &custom());
    assert_eq!(all, c.query(&Filter::default(), &Sort { key: SortKey::CaptureDate, ascending: true, ..Default::default() }));
    let s = c.alloc_album_id();
    c.apply(Op::AddAlbum { album: Album { smart: Some(Box::new(Filter::default())), ..Album::new(s, "Smart") } }).unwrap();
    assert!(c.apply(Op::SetAlbumPhotoOrder { id: s, order: vec![ids[0]] }).is_err(), "smart albums have no custom order");
    assert!(c.album_photo_order(s).is_empty());
    assert!(c.apply(Op::SetAlbumPhotoOrder { id: AlbumId(77), order: vec![] }).is_err(), "no such album");
}

#[test]
fn removed_photos_leave_the_order_and_come_back_at_the_end() {
    let (mut c, a, ids) = setup();
    c.apply(Op::SetAlbumPhotoOrder { id: a, order: vec![ids[3], ids[2], ids[1], ids[0]] }).unwrap();
    let without: Vec<PhotoId> = ids.iter().copied().filter(|p| *p != ids[2]).collect();
    let inv = c.apply(Op::SetAlbumPhotos { id: a, photos: without.clone() }).unwrap();
    assert_eq!(c.album(a).unwrap().photo_order, vec![ids[3], ids[1], ids[0]]);
    // undo puts the photo back in its place
    let redo = c.apply(inv).unwrap();
    assert_eq!(c.album_photo_order(a), vec![ids[3], ids[2], ids[1], ids[0]]);
    c.apply(redo).unwrap();
    c.apply(Op::SetAlbumPhotos { id: a, photos: ids.clone() }).unwrap();
    assert_eq!(c.album_photo_order(a), vec![ids[3], ids[1], ids[0], ids[2]], "added again: at the end");
}

#[test]
fn custom_order_survives_a_snapshot_and_journal_round_trip() {
    let (mut c, a, ids) = setup();
    c.apply(Op::SetAlbumPhotoOrder { id: a, order: vec![ids[1], ids[0]] }).unwrap();
    let back = Catalog::from_snapshot(&c.to_snapshot()).unwrap();
    assert_eq!(back.album(a).unwrap().photo_order, vec![ids[1], ids[0]]);
    let op = Op::SetAlbumPhotoOrder { id: a, order: vec![ids[3]] };
    let json = serde_json::to_string(&op).unwrap();
    assert_eq!(serde_json::from_str::<Op>(&json).unwrap(), op);
    // an album without one doesn't write the field (older builds read it unchanged)
    assert!(!Catalog::new().to_snapshot().contains("photo_order"));
}

/// A photo of the library at `path`, captured at `captured`.
fn photo_at(c: &mut Catalog, path: &str, captured: &str) -> PhotoId {
    let id = c.alloc_photo_id();
    let name = path.rsplit(['/', '\\']).next().unwrap_or("x.jpg");
    let mut p = Photo::new(id, Source::File { path: path.into() }, name, "JPEG", 4, 3, "2026-01-01");
    p.captured = Some(captured.into());
    c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    id
}

/// `/p/a` holds four photos (one spelled with a doubled separator), `/p/b` one, a folder inside
/// `/p/a` one, and one photo of `/p/a` is only browsed in Local: the first four, and `/p/b`'s.
fn folder_setup() -> (Catalog, Vec<PhotoId>, PhotoId) {
    let mut c = Catalog::new();
    let ids: Vec<PhotoId> = ["/p/a/a.jpg", "/p/a//b.jpg", "/p/a/c.jpg", "/p/a/d.jpg"]
        .iter()
        .enumerate()
        .map(|(i, path)| photo_at(&mut c, path, &format!("2026-01-0{}T10:00:00", i + 1)))
        .collect();
    let other = photo_at(&mut c, "/p/b/e.jpg", "2025-01-01T10:00:00");
    photo_at(&mut c, "/p/a/sub/f.jpg", "2024-01-01T10:00:00");
    let local = photo_at(&mut c, "/p/a/g.jpg", "2023-01-01T10:00:00");
    c.apply(Op::SetLocal { id: local, local: true }).unwrap();
    (c, ids, other)
}

/// The photos the library imported from `path`, on their own or with those of the folders inside.
fn folder(path: &str, only: bool) -> Filter {
    Filter { library_folder: Some(path.into()), library_folder_only: only, ..Default::default() }
}

fn relink(id: PhotoId, path: &str) -> Op {
    Op::Relink { id, file_name: "x.jpg".into(), source: Source::File { path: path.into() }, format: None }
}

#[test]
fn a_folder_in_custom_order_sorts_its_own_photos_and_undoes_as_one_step() {
    let (mut c, ids, _) = folder_setup();
    let f = folder("/p/a", true);
    assert_eq!(c.query(&f, &custom()), ids, "no order yet: capture date, the folder's own photos only");
    // the order is kept as given and read through folder_photo_order: a repeat and a stranger are left out
    let inv = c.apply(c.folder_photo_order_op("/p/a", vec![ids[2], ids[0], PhotoId(999), ids[2]])).unwrap();
    assert_eq!(c.folder_record("/p/a").unwrap().photo_order, vec![ids[2], ids[0], PhotoId(999), ids[2]]);
    assert_eq!(c.folder_photo_order("/p/a"), vec![ids[2], ids[0], ids[1], ids[3]], "the photos it lists, then the rest");
    assert_eq!(c.query(&f, &custom()), vec![ids[2], ids[0], ids[1], ids[3]]);
    assert_eq!(c.query(&f, &Sort { ascending: false, ..custom() }), vec![ids[3], ids[1], ids[0], ids[2]]);
    // a filter narrows the view; the order holds among the photos left
    let two = Filter { only: vec![ids[3], ids[0]], ..f.clone() };
    assert_eq!(c.query(&two, &custom()), vec![ids[0], ids[3]]);
    // a small edit is followed by asking the view whole, as it is for an album
    let was = c.query(&f, &custom());
    assert_eq!(c.follow(&was, &[ids[0]], &f, &custom(), None), was);
    c.apply(inv).unwrap();
    assert!(c.folder_record("/p/a").is_none(), "one undo step, back to no record");
    assert_eq!(c.query(&f, &custom()), ids);
}

#[test]
fn a_folder_order_is_about_where_the_photos_are_now() {
    let (mut c, ids, other) = folder_setup();
    c.apply(c.folder_photo_order_op("/p/a", vec![ids[3], ids[2], ids[1], ids[0]])).unwrap();
    let f = folder("/p/a", true);
    // moved to another folder: out of the order here, a newcomer there (after that folder's own photo)
    c.apply(relink(ids[1], "/p/b/b.jpg")).unwrap();
    assert_eq!(c.query(&f, &custom()), vec![ids[3], ids[2], ids[0]]);
    assert_eq!(c.folder_photo_order("/p/b"), vec![other, ids[1]]);
    // back again: where it was
    c.apply(relink(ids[1], "/p/a/b.jpg")).unwrap();
    assert_eq!(c.query(&f, &custom()), vec![ids[3], ids[2], ids[1], ids[0]]);
    // into a folder inside: not the folder's own photo any more
    c.apply(relink(ids[0], "/p/a/sub/a.jpg")).unwrap();
    assert_eq!(c.query(&f, &custom()), vec![ids[3], ids[2], ids[1]]);
    // deleted: out of the view, its place kept for when it comes back
    c.apply(Op::SetDeleted { id: ids[2], deleted: true }).unwrap();
    assert_eq!(c.query(&f, &custom()), vec![ids[3], ids[1]]);
    c.apply(Op::SetDeleted { id: ids[2], deleted: false }).unwrap();
    assert_eq!(c.query(&f, &custom()), vec![ids[3], ids[2], ids[1]]);
    // removed for good: gone
    c.apply(Op::RemovePhoto { id: ids[3] }).unwrap();
    assert_eq!(c.query(&f, &custom()), vec![ids[2], ids[1]]);
    // photos imported later follow, by capture date among themselves
    let newer = photo_at(&mut c, "/p/a/new1.jpg", "2027-01-01T10:00:00");
    let middle = photo_at(&mut c, "/p/a/new2.jpg", "2026-06-01T10:00:00");
    assert_eq!(c.query(&f, &custom()), vec![ids[2], ids[1], middle, newer]);
}

#[test]
fn a_folder_shown_with_the_folders_inside_it_has_no_custom_order() {
    let (mut c, ids, _) = folder_setup();
    c.apply(c.folder_photo_order_op("/p/a", vec![ids[3], ids[2], ids[1], ids[0]])).unwrap();
    let with_subfolders = folder("/p/a", false);
    let by_date = c.query(&with_subfolders, &Sort::default());
    assert_eq!(by_date.len(), 5, "the folder's four and the one in the folder inside it");
    assert_eq!(c.query(&with_subfolders, &custom()), by_date, "no one order for photos of several folders: by capture date");
    assert_eq!(c.query(&folder("/p/a", true), &custom()), vec![ids[3], ids[2], ids[1], ids[0]], "on its own, it has one");
    // a path that names no folder shows nothing, in Custom Order as in any other
    assert!(c.query(&folder(".", true), &custom()).is_empty());
    assert!(c.query(&folder("relative", true), &custom()).is_empty());
}

#[test]
fn a_folder_with_nothing_below_it_has_a_custom_order_however_it_is_shown() {
    let (mut c, _, other) = folder_setup();
    // `/p/a` holds a photo in the folder inside it, `/p/b` nothing below it
    assert!(!c.folder_view_has_custom_order("/p/a", true), "shown with what is below it: two folders' photos");
    assert!(c.folder_view_has_custom_order("/p/a", false), "on its own");
    assert!(c.folder_view_has_custom_order("/p/b", true) && c.folder_view_has_custom_order("/p/b", false));
    assert!(!c.folder_view_has_custom_order(".", true) && !c.folder_view_has_custom_order("", false), "not a folder");
    let x = photo_at(&mut c, "/p/b/x.jpg", "2026-01-01T10:00:00");
    let y = photo_at(&mut c, "/p/b/y.jpg", "2026-01-02T10:00:00");
    c.apply(c.folder_photo_order_op("/p/b", vec![y, x])).unwrap();
    // (`folder(path, false)` shows the photos of the folders inside it too, `folder(path, true)` the folder alone)
    // shown with the folders inside it, there is nothing to take in: the folder's own order all the same
    // (the photo the order doesn't list follows)
    assert_eq!(c.query(&folder("/p/b", false), &custom()), vec![y, x, other]);
    assert_eq!(c.query(&folder("/p/b", true), &custom()), vec![y, x, other]);
    assert_eq!(c.query(&folder("/p/a", false), &custom()), c.query(&folder("/p/a", false), &Sort::default()), "/p/a takes in the photo below it");
    // a photo below it that the view wouldn't show doesn't count: one in Recently Deleted, one only browsed
    let below = photo_at(&mut c, "/p/b/sub/z.jpg", "2026-01-03T10:00:00");
    assert!(!c.folder_view_has_custom_order("/p/b", true));
    assert_eq!(c.query(&folder("/p/b", false), &custom()), c.query(&folder("/p/b", false), &Sort::default()), "taken in: no one order");
    assert_eq!(c.query(&folder("/p/b", true), &custom()), vec![y, x, other], "the folder alone keeps its order");
    c.apply(Op::SetDeleted { id: below, deleted: true }).unwrap();
    assert!(c.folder_view_has_custom_order("/p/b", true), "in Recently Deleted: not shown with the folder");
    c.apply(Op::SetDeleted { id: below, deleted: false }).unwrap();
    assert!(!c.folder_view_has_custom_order("/p/b", true));
    c.apply(Op::SetLocal { id: below, local: true }).unwrap();
    assert!(c.folder_view_has_custom_order("/p/b", true), "only browsed in Local: not shown with the folder");
    c.apply(Op::RemovePhoto { id: below }).unwrap();
    assert!(c.folder_view_has_custom_order("/p/b", true), "gone for good");
    assert_eq!(c.query(&folder("/p/b", false), &custom()), vec![y, x, other], "the order, then the photo it doesn't list");
}

#[test]
fn a_folder_takes_its_order_along_when_it_is_moved() {
    let (mut c, ids, _) = folder_setup();
    c.apply(c.folder_photo_order_op("/p/a", vec![ids[3], ids[1], ids[0], ids[2]])).unwrap();
    c.apply(c.folder_label_op("/p/a", Some(ColorLabel::Red))).unwrap();
    // the folder moves to /p/moved: its photos relink, then its record follows them
    for (i, id) in ids.iter().enumerate() {
        c.apply(relink(*id, &format!("/p/moved/{i}.jpg"))).unwrap();
    }
    for op in c.folder_records_follow("/p/a", "/p/moved") {
        c.apply(op).unwrap();
    }
    let want = vec![ids[3], ids[1], ids[0], ids[2]];
    assert_eq!(c.query(&folder("/p/moved", true), &custom()), want);
    assert_eq!((c.folder_color_label("/p/moved"), c.folder_record("/p/a")), (Some(ColorLabel::Red), None));
    // however the new place is spelled, it is the same folder
    assert_eq!(c.folder_photo_order("/p/./moved/"), want);
}

#[test]
fn a_folder_keeps_its_label_and_its_order_in_one_record() {
    let (mut c, ids, _) = folder_setup();
    c.apply(c.folder_label_op("/p/a", Some(ColorLabel::Red))).unwrap();
    let inv = c.apply(c.folder_photo_order_op("/p/a", vec![ids[1], ids[0]])).unwrap();
    assert_eq!(
        c.folder_record("/p/a").unwrap().clone(),
        FolderRecord { label: Some(ColorLabel::Red), photo_order: vec![ids[1], ids[0]], kept: None }
    );
    // a label change leaves the order alone
    c.apply(c.folder_label_op("/p/a", Some(ColorLabel::Blue))).unwrap();
    assert_eq!(c.folder_record("/p/a").unwrap().photo_order, vec![ids[1], ids[0]]);
    c.apply(c.folder_label_op("/p/a", None)).unwrap();
    assert_eq!(c.folder_record("/p/a").unwrap().label, None, "the record stays for the order");
    // no order and no label: no record
    c.apply(c.folder_photo_order_op("/p/a", vec![])).unwrap();
    assert!(c.folder_record("/p/a").is_none());
    // undoing the order gives back the record there was before it
    c.apply(inv).unwrap();
    assert_eq!(c.folder_record("/p/a").unwrap().clone(), FolderRecord { label: Some(ColorLabel::Red), photo_order: vec![], kept: None });
}

#[test]
fn a_folder_order_needs_a_folder_and_reads_past_strangers() {
    let (mut c, ids, _) = folder_setup();
    for not_a_folder in ["", ".", "relative/x", "a/..", "   "] {
        assert!(c.folder_photo_order(not_a_folder).is_empty(), "{not_a_folder:?}");
        assert!(!folders::folder_has_custom_order(not_a_folder), "{not_a_folder:?}");
        let before = c.to_snapshot();
        assert!(c.apply(c.folder_photo_order_op(not_a_folder, vec![ids[0]])).is_err(), "{not_a_folder:?} names no folder");
        assert_eq!(c.to_snapshot(), before, "nothing changed");
    }
    for a_folder in ["/pics", "C:\\pics", "//nas/share/pics", "/"] {
        assert!(folders::folder_has_custom_order(a_folder), "{a_folder:?}");
    }
    // a record written by hand, with repeats and ids of photos the folder doesn't hold: read, only
    // what is the folder's own counts, and nothing is repeated
    let record = FolderRecord { label: None, photo_order: vec![ids[3], PhotoId(999_999), ids[0], ids[3]], kept: None };
    c.apply(Op::SetFolderRecord { folder: "/p/a".into(), record: Some(record) }).unwrap();
    assert_eq!(c.folder_photo_order("/p/a"), vec![ids[3], ids[0], ids[1], ids[2]]);
    assert_eq!(c.query(&folder("/p/a", true), &custom()), vec![ids[3], ids[0], ids[1], ids[2]]);
}

#[test]
fn a_folder_order_survives_a_snapshot_and_an_older_record_has_none() {
    let (mut c, ids, _) = folder_setup();
    c.apply(c.folder_photo_order_op("/p/a", vec![ids[1], ids[0]])).unwrap();
    let back = Catalog::from_snapshot(&c.to_snapshot()).unwrap();
    let want = vec![ids[1], ids[0], ids[2], ids[3]];
    assert_eq!(back.folder_photo_order("/p/a"), want);
    assert_eq!(back.query(&folder("/p/a", true), &custom()), want);
    // a record from before format 23 (a label, no order) opens with no order
    let older = serde_json::to_string(&FolderRecord { label: Some(ColorLabel::Red), ..Default::default() }).unwrap();
    assert!(!older.contains("photo_order"), "{older}");
    assert!(serde_json::from_str::<FolderRecord>(&older).unwrap().photo_order.is_empty());
    // a folder without one doesn't write the field either
    let mut c = Catalog::new();
    c.apply(c.folder_label_op("/pics", Some(ColorLabel::Red))).unwrap();
    assert!(!c.to_snapshot().contains("photo_order"));
}

#[test]
fn a_folder_order_goes_across_catalogs_under_the_importing_librarys_ids() {
    use crate::transfer::{self, ConflictRule, ExportOptions};
    let (mut c, ids, _) = folder_setup();
    c.apply(c.folder_photo_order_op("/p/a", vec![ids[2], ids[0], ids[1]])).unwrap();
    // the exported catalog keeps the ids, with the order
    let all: Vec<PhotoId> = c.photos().map(|p| p.id).collect();
    let sub = transfer::subset(&c, &ExportOptions { photos: all, ..Default::default() });
    assert_eq!(sub.folder_photo_order("/p/a"), vec![ids[2], ids[0], ids[1], ids[3]]);
    // a library that numbers its own photos differently imports it: the order names its ids for the photos
    let mut here = Catalog::new();
    for i in 0..10 {
        photo_at(&mut here, &format!("/mine/{i}.jpg"), "2026-01-01T10:00:00");
    }
    let op = transfer::plan_import(&here, &sub).ops(&mut here, &sub, ConflictRule::Keep);
    here.apply(op).unwrap();
    let id_of = |name: &str| here.photos().find(|p| p.file_name == name).unwrap().id;
    let (a, b, d) = (id_of("a.jpg"), id_of("b.jpg"), id_of("d.jpg"));
    assert!(a.0 > 10 && b.0 > 10 && d.0 > 10, "the imported photos were given ids of their own");
    assert_eq!(here.folder_photo_order("/p/a"), vec![id_of("c.jpg"), a, b, d], "the folder's order, under this library's ids");
}
