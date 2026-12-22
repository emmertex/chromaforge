//! What a user did after an import, and what a start over does about it: "changed since" for each kind of field, the user's own
//! albums, stacks and copies, and a user who deletes things before or between turns.
//!
//! The wording to the user is "changed since", never "edited by you": the record says only that it differs from what the import
//! left, not who made it so (an automatic job that rewrites a compared field reads the same way, and is kept: the safe side).

use std::sync::Arc;

use lcc_catalog::{Album, ColorLabel, Flag, HistoryStep, Photo, Source, Stack};

use super::*;

type Change = fn(&Photo) -> Op;

fn meta(p: &Photo, f: impl FnOnce(&mut lcc_catalog::Meta)) -> Op {
    let mut m = p.meta.clone();
    f(&mut m);
    Op::SetMeta { id: p.id, meta: Box::new(m) }
}

/// One change for each kind of compared field.
fn changes() -> Vec<(&'static str, Change)> {
    vec![
        ("rating", |p| Op::SetRating { id: p.id, rating: (p.rating + 1) % 6 }),
        ("flag", |p| Op::SetFlag { id: p.id, flag: Flag::Pick }),
        ("label", |p| Op::SetLabel { id: p.id, label: Some(ColorLabel::Blue) }),
        ("title", |p| meta(p, |m| m.title = "Changed".into())),
        ("keywords", |p| meta(p, |m| m.keywords.push("k".into()))),
        ("caption", |p| meta(p, |m| m.caption = "a caption".into())),
        ("gps", |p| meta(p, |m| m.gps = Some((10.0, 20.0)))),
        ("trash", |p| Op::SetDeleted { id: p.id, deleted: true }),
        ("edit", |p| {
            let mut d = (*p.develop).clone();
            d.light.exposure += 1.0;
            Op::SetDevelop { id: p.id, settings: Arc::new(d), label: "Exposure".into(), edited: Some("2026-12-23T10:00:00".into()) }
        }),
        ("history", |p| Op::PushHistory { id: p.id, step: HistoryStep { label: "A step".into(), settings: p.develop.clone(), batch: None } }),
    ]
}

fn live(s: &Session, id: PhotoId) -> Photo {
    (**s.catalog.photo(id).expect("the photo is there")).clone()
}

#[test]
fn a_user_change_of_each_kind_of_field_makes_an_updated_photo_keep_its_version_and_an_added_one_count_as_changed_and_still_go() {
    let (src, before) = mixed();
    for (name, change) in changes() {
        let mut i = imported(&format!("changed-{name}"), &src, &before, true, 4);
        let updated = master(&i.s, &src, 20);
        let other_updated = master(&i.s, &src, 50);
        let added = master(&i.s, &src, 70);
        for id in [updated, added] {
            let op = change(&live(&i.s, id));
            i.s.commit("user", op).unwrap();
        }
        let mine = live(&i.s, updated);
        let c = start_over_counts(&i.s.catalog, i.id, &AtomicBool::new(false)).unwrap().unwrap();
        assert_eq!((c.photos_kept_changed_since, c.photos_to_restore), (1, 1), "{name}: one kept, one put back");
        assert_eq!(c.photos_to_remove_changed_since, 1, "{name}: the added photo changed since, and still goes");
        let ended = start_over(&mut i.s, i.id, 3);
        assert_eq!(ended.end, End::Complete, "{name}");
        assert_eq!(live(&i.s, updated), mine, "{name}: the photo that changed keeps its current version");
        let was = i.was.photos.iter().find(|p| p.id == other_updated).unwrap();
        assert_eq!(&live(&i.s, other_updated), was, "{name}: the one that did not is back as it was");
        assert!(i.s.catalog.photo(added).is_none(), "{name}: the added photo went");
        let r = ended.result.unwrap();
        assert_eq!((r.restored, r.kept_changed_since), (1, 1), "{name}");
        assert_eq!(ended.counts.photos_kept_changed_since, 1, "{name}");
    }
}

#[test]
fn a_moved_or_renamed_file_keeps_its_new_path_and_is_restored() {
    let (src, before) = mixed();
    let mut i = imported("moved", &src, &before, true, 4);
    let id = master(&i.s, &src, 20);
    let was = i.was.photos.iter().find(|p| p.id == id).unwrap().clone();
    i.s.commit("user", Op::Relink { id, file_name: "renamed.cr3".into(), source: Source::File { path: "/moved/renamed.cr3".into() }, format: None })
        .unwrap();
    let c = start_over_counts(&i.s.catalog, i.id, &AtomicBool::new(false)).unwrap().unwrap();
    assert_eq!((c.photos_kept_changed_since, c.photos_to_restore), (0, 2), "a moved file is not a change of what the import compares");
    assert_eq!(start_over(&mut i.s, i.id, 3).end, End::Complete);
    let now = live(&i.s, id);
    assert_eq!((now.file_name.as_str(), &now.source), ("renamed.cr3", &Source::File { path: "/moved/renamed.cr3".into() }), "the new path stays");
    assert_eq!((now.rating, &now.meta.title), (was.rating, &was.meta.title), "and the rating and the title are back");
}

#[test]
fn a_change_undone_back_is_restored() {
    let (src, before) = mixed();
    let mut i = imported("undone", &src, &before, true, 4);
    let id = master(&i.s, &src, 20);
    let rating = live(&i.s, id).rating;
    i.s.commit("user", Op::SetRating { id, rating: (rating + 1) % 6 }).unwrap();
    i.s.commit("user", Op::SetRating { id, rating }).unwrap();
    let ended = start_over(&mut i.s, i.id, 3);
    assert_eq!(ended.result.map(|r| (r.restored, r.kept_changed_since)), Some((2, 0)));
    assert_eq!(dump(&i.s.catalog), i.was);
}

#[test]
fn a_photo_touched_in_two_chunks_is_compared_with_the_newest_fp() {
    use lcc_catalog::imports::{ChunkRows, ImportChunk, PhotoRow};
    let (src, before) = all_different_src(3);
    let (_dir, mut s) = library("two-chunks", &src, &before);
    let c = craft_updates(&mut s, &src, &[3], None);
    // a second touch of the first photo by the same import, in the next chunk: another record, another fp, no new before-image
    let id = c.photos[0];
    let first = live(&s, id);
    let mut second = first.clone();
    second.rating = (first.rating + 1) % 6;
    s.commit("second touch", s.catalog.replace_photo_ops(second.clone()).unwrap()).unwrap();
    let row = PhotoRow {
        identity: "m0".into(),
        source_id: 0,
        photo: Some(id),
        added: false,
        skipped: false,
        fp: Some(lcc_catalog::record::fp(&second).unwrap()),
    };
    let chunk = ImportChunk {
        import: c.id,
        begin: None,
        kind: lcc_catalog::imports::ImportKind::Import,
        cursor: Cursor::Masters { after: Some(2000) },
        rows: ChunkRows { photos: vec![row], ..Default::default() },
        before: Default::default(),
        exceptions: Default::default(),
    };
    s.catalog.apply(Op::ImportChunk { chunk: Box::new(chunk) }).unwrap();
    s.checkpoint_now();
    let counts = start_over_counts(&s.catalog, c.id, &AtomicBool::new(false)).unwrap().unwrap();
    assert_eq!((counts.photos_to_restore, counts.photos_kept_changed_since), (3, 0), "the live record is what the newest row says");
    // (the older row's fp is not what the photo is: compared with it, the photo would read as changed since)
    let ended = start_over(&mut s, c.id, 2);
    assert_eq!(ended.end, End::Complete);
    assert_eq!(dump(&s.catalog), c.was);
}

fn all_different_src(n: usize) -> (Src, Before) {
    let src = Src::masters(n, 0);
    let before = Before { masters: src.masters.iter().map(|m| (m.id, Was::Different)).collect(), existing_album: None };
    (src, before)
}

// ---- the user's albums, stacks and copies

fn album(s: &mut Session, name: &str, parent: Option<lcc_catalog::AlbumId>, folder: bool, photos: Vec<PhotoId>) -> lcc_catalog::AlbumId {
    let id = s.catalog.alloc_album_id();
    let mut a = Album::new(id, name);
    a.parent = parent;
    a.folder = folder;
    a.photos = photos;
    s.commit("user album", Op::AddAlbum { album: a }).unwrap();
    id
}

fn mine(s: &Session) -> PhotoId {
    s.catalog.photos().find(|p| matches!(&p.source, Source::File { path } if path == "/user/mine.jpg")).unwrap().id
}

fn album_named(s: &Session, name: &str) -> Option<lcc_catalog::Album> {
    s.catalog.albums().find(|a| a.name == name).cloned()
}

#[test]
fn a_users_album_inside_an_added_one_keeps_the_folders_above_it_one_and_several_levels_deep() {
    let (src, before) = mixed();
    for depth in [1usize, 3] {
        let mut i = imported(&format!("user-inside-{depth}"), &src, &before, true, 4);
        let trips = album_named(&i.s, "Trips").unwrap().id;
        // (the user's own folders, then an album that holds a photo of theirs and an imported one)
        let mut parent = trips;
        for d in 1..depth {
            parent = album(&mut i.s, &format!("Mine {d}"), Some(parent), true, vec![]);
        }
        let imported_photo = master(&i.s, &src, 70);
        let user_photo = mine(&i.s);
        let user_album = album(&mut i.s, "Mine", Some(parent), false, vec![user_photo, imported_photo]);
        let c = start_over_counts(&i.s.catalog, i.id, &AtomicBool::new(false)).unwrap().unwrap();
        assert_eq!(c.albums_kept, 1, "depth {depth}: Trips stays");
        // (their album, and the one that was there before the import and that it appended imported photos to)
        assert_eq!(c.other_albums_holding_removed, 2, "depth {depth}: two albums that are not the import's hold photos that go");
        let ended = start_over(&mut i.s, i.id, 3);
        assert_eq!(ended.end, End::Complete, "depth {depth}: {ended:?}");
        assert_eq!(ended.result.as_ref().map(|r| r.albums_kept), Some(1), "depth {depth}");
        assert!(i.s.catalog.album(trips).is_some(), "depth {depth}: the folder the user put an album into stays");
        let a = i.s.catalog.album(user_album).unwrap();
        assert_eq!(a.photos, [mine(&i.s)], "depth {depth}: their photo stays, the imported one is out of it");
        assert!(album_named(&i.s, "Goa").is_none(), "depth {depth}: the album of the import that was in the folder went");
        // (the ones above the user's album are all there: the albums that were not in the way are not kept)
        assert!(album_named(&i.s, "Best").is_none(), "depth {depth}");
        assert!(i.s.catalog.photo(imported_photo).is_none(), "depth {depth}");
    }
}

#[test]
fn a_users_photo_in_an_added_album_stays_in_the_library_when_the_album_goes() {
    let (src, before) = mixed();
    let mut i = imported("user-photo-in-added", &src, &before, true, 4);
    let best = album_named(&i.s, "Best").unwrap().id;
    let user_photo = mine(&i.s);
    let mut photos = i.s.catalog.album(best).unwrap().photos.clone();
    photos.push(user_photo);
    i.s.commit("user", Op::SetAlbumPhotos { id: best, photos }).unwrap();
    let c = start_over_counts(&i.s.catalog, i.id, &AtomicBool::new(false)).unwrap().unwrap();
    assert!(c.albums_to_remove_with_other_photos >= 1, "the album holds a photo that the import did not add: {c:?}");
    let ended = start_over(&mut i.s, i.id, 3);
    assert_eq!(ended.end, End::Complete);
    assert!(i.s.catalog.album(best).is_none(), "the album goes, with its selection");
    assert!(i.s.catalog.photo(user_photo).is_some(), "their photo stays");
    assert_eq!(dump(&i.s.catalog), i.was);
}

#[test]
fn an_album_the_user_renamed_is_still_the_one_the_import_added() {
    let (src, before) = mixed();
    let mut i = imported("renamed-album", &src, &before, true, 4);
    let best = album_named(&i.s, "Best").unwrap().id;
    i.s.commit("user", Op::RenameAlbum { id: best, name: "My favourites".into() }).unwrap();
    assert_eq!(start_over(&mut i.s, i.id, 3).end, End::Complete);
    assert!(i.s.catalog.album(best).is_none());
    assert_eq!(dump(&i.s.catalog), i.was);
}

#[test]
fn a_photo_the_user_added_to_an_album_the_import_appended_to_stays_with_the_ones_that_were_there() {
    let (src, before) = mixed();
    let mut i = imported("appended-album", &src, &before, true, 4);
    let existing = album_named(&i.s, "Existing").unwrap();
    assert!(existing.photos.len() > 2, "the import appended members: {:?}", existing.photos);
    // the user adds one of their own to it, after the import
    let extra = i.s.catalog.alloc_photo_id();
    let p = Photo::new(extra, Source::File { path: "/user/extra.jpg".into() }, "extra.jpg", "JPEG", 10, 10, "2026-01-01T00:00:00");
    i.s.commit("user", Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let mut photos = existing.photos.clone();
    photos.insert(1, extra);
    i.s.commit("user", Op::SetAlbumPhotos { id: existing.id, photos }).unwrap();
    assert_eq!(start_over(&mut i.s, i.id, 3).end, End::Complete);
    let after = i.s.catalog.album(existing.id).unwrap();
    let was = i.was_album("Existing");
    // (what was there, in its place, and the user's new photo: no longer than that)
    assert_eq!(after.photos.len(), was.photos.len() + 1);
    assert!(after.photos.contains(&extra));
    let without: Vec<PhotoId> = after.photos.iter().copied().filter(|p| *p != extra).collect();
    assert_eq!(without, was.photos);
}

#[test]
fn a_photo_that_was_in_the_library_and_that_the_import_appended_to_an_existing_album_is_taken_out_again() {
    // master 30 is in the library already (as the source says it), and so is the user's album "Existing" without it: the import
    // appends it. It is not a photo the import added, so only what the album records of the append says it is to go.
    let src = Src::small();
    let before = Before { masters: [(30, Was::Same), (50, Was::Different)].into(), existing_album: Some(("Existing".into(), vec![50])) };
    let mut i = imported("appended-existing-photo", &src, &before, true, 4);
    let existing = album_named(&i.s, "Existing").unwrap();
    let thirty = master(&i.s, &src, 30);
    assert!(existing.photos.contains(&thirty), "the import appended it");
    let ended = start_over(&mut i.s, i.id, 3);
    assert_eq!(ended.end, End::Complete);
    assert!(ended.counts.albums_stripped >= 1, "{ended:?}");
    assert_eq!(i.s.catalog.album(existing.id).unwrap().photos, i.was_album("Existing").photos);
    assert!(i.s.catalog.photo(thirty).is_some(), "the photo itself stays: it was there before");
    assert_eq!(dump(&i.s.catalog), i.was);
}

impl Imported {
    /// The album of this name in the library before the import.
    fn was_album(&self, name: &str) -> lcc_catalog::Album {
        self.was_cat.albums().find(|a| a.name == name).expect("the album was there before").clone()
    }
}

#[test]
fn a_users_stack_holding_imported_photos_loses_them_and_goes_when_one_is_left() {
    let (src, before) = mixed();
    let mut i = imported("user-stack", &src, &before, true, 4);
    let gone = master(&i.s, &src, 70);
    let kept_photo = mine(&i.s);
    let other = master(&i.s, &src, 80);
    // two stacks: one of a photo of theirs and an imported one, one of three
    let first_stack = i.s.catalog.alloc_stack_id();
    i.s.commit("user", Op::AddStack { stack: Stack { id: first_stack, photos: vec![kept_photo, gone], collapsed: false } }).unwrap();
    let (third, fourth) = (master(&i.s, &src, 90), master(&i.s, &src, 120));
    let user_stack = i.s.catalog.alloc_stack_id();
    i.s.commit("user", Op::AddStack { stack: Stack { id: user_stack, photos: vec![other, third, fourth], collapsed: false } }).unwrap();
    assert_eq!(start_over(&mut i.s, i.id, 3).end, End::Complete);
    assert!(i.s.catalog.photo(kept_photo).is_some());
    assert!(
        i.s.catalog.stacks().all(|k| k.photos.len() >= 2 && k.photos.iter().all(|p| i.s.catalog.photo(*p).is_some())),
        "no stack holds a photo that is gone"
    );
    assert_eq!(dump(&i.s.catalog), i.was, "the user's stacks went with the photos they were made of");
}

#[test]
fn an_album_and_a_photo_deleted_before_the_start_over_or_between_its_turns_are_passed_over() {
    let (src, before) = mixed();
    let mut i = imported("deleted-between", &src, &before, true, 4);
    // before: a photo and an album
    let p = master(&i.s, &src, 70);
    i.s.commit("user", i.s.catalog.delete_photos_permanently_ops(&[p])).unwrap();
    let best = album_named(&i.s, "Best").unwrap().id;
    i.s.commit("user", Op::SetAlbumPhotos { id: best, photos: vec![] }).unwrap();
    i.s.commit("user", Op::RemoveAlbum { id: best }).unwrap();
    let c = start_over_counts(&i.s.catalog, i.id, &AtomicBool::new(false)).unwrap().unwrap();
    assert_eq!((c.photos_to_remove_gone, c.albums_gone), (1, 1));
    let mut run = i.s.begin_start_over(i.id, true).unwrap();
    run.set_turn_rows(2);
    // between: after the albums are done, more go
    let mut deleted_between = false;
    let ended = loop {
        match run.step(&mut i.s, TurnHost::Frame) {
            OverStep::Ended(e) => break e,
            OverStep::Progress(OverProgress::Advanced { to: Phase::RemovePhotos }) if !deleted_between => {
                deleted_between = true;
                for m in [30, 40] {
                    let id = master(&i.s, &src, m);
                    i.s.commit("user", i.s.catalog.delete_photos_permanently_ops(&[id])).unwrap();
                }
            }
            _ => {}
        }
    };
    assert!(deleted_between);
    assert_eq!(ended.end, End::Complete, "{ended:?}");
    assert!(ended.counts.photos_already_gone >= 2, "{ended:?}");
    assert_eq!(dump(&i.s.catalog), i.was);
}

#[test]
fn an_updated_photo_the_user_deleted_is_passed_over_and_counted_apart() {
    let (src, before) = mixed();
    let mut i = imported("restore-gone", &src, &before, true, 4);
    let id = master(&i.s, &src, 20);
    i.s.commit("user", i.s.catalog.delete_photos_permanently_ops(&[id])).unwrap();
    let c = start_over_counts(&i.s.catalog, i.id, &AtomicBool::new(false)).unwrap().unwrap();
    assert_eq!((c.photos_to_restore, c.photos_to_restore_gone), (1, 1));
    let ended = start_over(&mut i.s, i.id, 3);
    assert_eq!(ended.end, End::Complete);
    assert_eq!(ended.result.map(|r| (r.restored, r.passed_over_gone)), Some((1, 1)));
    assert!(i.s.catalog.photo(id).is_none(), "it is not brought back");
}
