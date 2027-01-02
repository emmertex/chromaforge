//! A whole start over: the library it leaves (the oracle), phase by phase, at the edges of its sizes, and what it never touches.
//!
//! The oracle: after a whole import and a whole start over with nobody touching anything, the library is the library from before
//! the import, record for record. An import that completes drops its before-images and cannot be started over (nothing is
//! undone after Complete), so the imports here are stopped just before they would complete ([`imported`]).

use std::collections::BTreeMap;

use super::*;

/// (the sources here are smaller than a group of 50: the sizes around one have a test of their own)
const SIZES: [usize; 4] = [1, 3, 4, 10_000];

fn cases() -> Vec<(&'static str, Src, Before)> {
    let (small, mixed_before) = mixed();
    vec![("empty", Src::small(), Before::default()), ("mixed", small, mixed_before), ("copies", Src::masters(9, 3), Before::default())]
}

/// `n` masters, all of them in the library already with another rating and title.
fn all_different(n: usize) -> (Src, Before) {
    let src = Src::masters(n, 0);
    let before = Before { masters: src.masters.iter().map(|m| (m.id, Was::Different)).collect(), existing_album: None };
    (src, before)
}

#[test]
fn a_whole_import_and_a_whole_start_over_leave_the_library_as_it_was() {
    for (name, src, before) in cases() {
        for update in [false, true] {
            for n in SIZES {
                let tag = format!("oracle-{name}-{update}-{n}");
                let mut i = imported(&tag, &src, &before, update, n);
                assert_ne!(canonical(&i.s.catalog), i.canon_was, "{tag}: the import changed the library");
                let ended = start_over(&mut i.s, i.id, n);
                assert_eq!((ended.end.clone(), ended.status), (End::Complete, StatusWritten::Written), "{tag}: {ended:?}");
                assert_eq!(dump(&i.s.catalog), i.was, "{tag}: every whole record is what it was");
                // (nobody touched anything: a photo that was put back is never read as changed since, by a later turn or the end)
                assert_eq!(ended.counts.photos_kept_changed_since, 0, "{tag}: {ended:?}");
                assert_eq!(ended.result.as_ref().map(|r| r.kept_changed_since), Some(0), "{tag}: {ended:?}");
                assert_eq!(canonical(&i.s.catalog), i.canon_was, "{tag}");
                assert!(i.s.catalog.imports().is_empty(), "{tag}: the record is dropped");
                assert!(!i.s.import_active(), "{tag}: the run let go of the library");
                // and what is on disk is the same
                i.s.persist().unwrap();
                drop(i.s);
                let s = reopen(&i.dir);
                assert_eq!(dump(&s.catalog), i.was, "{tag}: opened again");
                assert!(s.catalog.imports().is_empty(), "{tag}: opened again");
            }
        }
    }
}

#[test]
fn updates_in_groups_come_back_whatever_the_size_of_the_import_chunk_and_of_the_turn() {
    // (130 updated photos in a chunk are groups of 50, 50 and 30; a chunk of 51 is 50 and 1)
    let (src, before) = all_different(130);
    for (chunk, turn) in [(51, 7), (130, 50), (130, 51), (130, 1000), (1000, 49), (130, 30)] {
        let tag = format!("groups-{chunk}-{turn}");
        let mut i = imported(&tag, &src, &before, true, chunk);
        let ended = start_over(&mut i.s, i.id, turn);
        assert_eq!(ended.end, End::Complete, "{tag}");
        assert_eq!(dump(&i.s.catalog), i.was, "{tag}");
        assert_eq!(ended.result.as_ref().map(|r| (r.restored, r.kept_changed_since)), Some((130, 0)), "{tag}");
        assert_eq!(ended.counts.photos_kept_changed_since, 0, "{tag}");
    }
}

#[test]
fn a_group_that_is_not_fifty_long_is_restored_by_its_place_not_by_dividing() {
    // groups of 50, 49 and 21 (a photo that left the middle one), and turns whose border is inside the second
    let (src, before) = all_different(120);
    for turn in [30, 49, 50, 51, 99, 100, 120] {
        let tag = format!("uneven-{turn}");
        let (_dir, mut s) = library(&tag, &src, &before);
        let c = craft_updates(&mut s, &src, &[50, 49, 21], None);
        assert_ne!(dump(&s.catalog), c.was);
        let ended = start_over(&mut s, c.id, turn);
        assert_eq!(ended.end, End::Complete, "{tag}: {ended:?}");
        assert_eq!(dump(&s.catalog), c.was, "{tag}");
        assert_eq!(ended.result.as_ref().map(|r| r.restored), Some(120), "{tag}");
        assert_eq!(ended.counts.photos_restored, 120, "{tag}");
    }
}

#[test]
fn a_start_over_of_an_import_that_was_cancelled_or_failed_in_any_phase_leaves_the_library_as_it_was() {
    let (src, before) = mixed();
    for update in [false, true] {
        for phase in [Phase::Masters, Phase::Copies, Phase::Albums, Phase::Stacks] {
            for how in ["cancelled", "failed"] {
                for extra in [0usize, 1] {
                    let tag = format!("phase-{update}-{phase:?}-{how}-{extra}");
                    let (dir, mut s) = library(&tag, &src, &before);
                    let (was, canon_was) = (dump(&s.catalog), canonical(&s.catalog));
                    let mut run = s.begin_import(begin_source(update), RunOptions::default()).unwrap();
                    run.set_chunk_rows(4);
                    let mut synth = Synth::new(src.clone());
                    to_phase(&mut s, &mut run, &mut synth, phase);
                    for _ in 0..extra {
                        if matches!(run.step(&mut s, TurnHost::Frame, &mut synth), Step::Ended(_)) {
                            break;
                        }
                    }
                    if how == "cancelled" {
                        run.cancel();
                    } else {
                        synth.fail = Some(FailKind::DiskFull);
                    }
                    let ended = finish(&mut s, &mut run, &mut synth);
                    assert!(matches!(ended.end, End::Cancelled | End::Failed(_) | End::Complete), "{tag}: {ended:?}");
                    if ended.end == End::Complete {
                        continue;
                    }
                    drop(run);
                    let first = start_over(&mut s, ended.import, 3);
                    assert_eq!(first.end, End::Complete, "{tag}: {first:?}");
                    assert_eq!(dump(&s.catalog), was, "{tag}");
                    assert_eq!(canonical(&s.catalog), canon_was, "{tag}");
                    drop(s);
                    let s = reopen(&dir);
                    assert_eq!(dump(&s.catalog), was, "{tag}: opened again");
                }
            }
        }
    }
}

/// Step until the stored cursor stands at the start of `phase` of an import.
fn to_phase(s: &mut Session, run: &mut Run, synth: &mut Synth, phase: Phase) {
    while s.catalog.import(run.import()).is_none_or(|r| r.header.cursor.phase() != phase) {
        assert!(!matches!(run.step(s, TurnHost::Frame, synth), Step::Ended(_)));
    }
}

#[test]
fn the_counts_before_a_start_over_are_what_it_then_does() {
    for (name, src, before) in cases() {
        for update in [false, true] {
            let tag = format!("counts-equal-{name}-{update}");
            let mut i = imported(&tag, &src, &before, update, 4);
            let cancel = AtomicBool::new(false);
            let c = start_over_counts(&i.s.catalog, i.id, &cancel).unwrap().unwrap();
            let ended = start_over(&mut i.s, i.id, 3);
            let (o, r) = (&ended.counts, ended.result.clone().unwrap());
            assert_eq!(
                (c.photos_to_remove, c.photos_to_remove_gone, c.albums_to_remove, c.stacks_to_remove),
                (o.photos_removed, o.photos_already_gone, o.albums_removed, o.stacks_removed),
                "{tag}"
            );
            assert_eq!(
                (c.photos_to_restore, c.photos_kept_changed_since, c.photos_to_restore_gone),
                (r.restored, r.kept_changed_since, r.passed_over_gone),
                "{tag}"
            );
            assert_eq!(c.albums_kept, r.albums_kept, "{tag}");
            assert_eq!((c.photos_to_remove_changed_since, c.albums_to_remove_with_other_photos), (0, c.albums_to_remove_with_other_photos), "{tag}");
            assert_eq!(c.photos_to_remove_changed_since, 0, "{tag}: nobody touched anything");
            assert_eq!(c.photos_kept_changed_since, 0, "{tag}: nobody touched anything");
        }
    }
}

// ---- the edges of the sizes

/// The turns of a phase that a whole start over took, and the cursors it left after them.
fn turns_of(s: &mut Session, id: ImportId, rows: usize) -> (OverEnded, BTreeMap<String, Vec<Cursor>>) {
    let mut run = s.begin_start_over(id, true).unwrap();
    run.set_turn_rows(rows);
    let mut by: BTreeMap<String, Vec<Cursor>> = BTreeMap::new();
    for _ in 0..100_000 {
        match run.step(s, TurnHost::Frame) {
            OverStep::Ended(e) => return (e, by),
            OverStep::Progress(OverProgress::Turn { phase, .. }) => {
                by.entry(format!("{phase:?}")).or_default().push(s.catalog.import(id).unwrap().header.cursor);
            }
            _ => {}
        }
    }
    panic!("the start over did not end");
}

#[test]
fn photos_at_zero_one_below_at_and_above_the_turn_size_are_removed_in_as_many_turns() {
    const LIMIT: usize = 4;
    for n in [0usize, 1, LIMIT - 1, LIMIT, LIMIT + 1, 2 * LIMIT, 2 * LIMIT + 1] {
        let src = Src::masters(n, 0);
        let mut i = imported(&format!("edge-remove-{n}"), &src, &Before::default(), false, 3);
        let (ended, by) = turns_of(&mut i.s, i.id, LIMIT);
        assert_eq!(ended.end, End::Complete, "{n}");
        assert_eq!(ended.counts.photos_removed, n as u64, "{n}");
        let turns = by.get("RemovePhotos").map_or(0, Vec::len);
        assert_eq!(turns, n.div_ceil(LIMIT), "{n}: one turn for each LIMIT photos");
        assert_eq!(dump(&i.s.catalog), i.was, "{n}");
    }
}

#[test]
fn updated_photos_at_zero_one_below_at_and_above_the_turn_size_are_restored_in_as_many_turns() {
    const LIMIT: usize = 4;
    for n in [1usize, LIMIT - 1, LIMIT, LIMIT + 1, 2 * LIMIT, 2 * LIMIT + 1] {
        let (src, before) = all_different(n);
        let mut i = imported(&format!("edge-restore-{n}"), &src, &before, true, 3);
        let (ended, by) = turns_of(&mut i.s, i.id, LIMIT);
        assert_eq!(ended.end, End::Complete, "{n}");
        assert_eq!(ended.result.as_ref().map(|r| r.restored), Some(n as u64), "{n}");
        assert_eq!(ended.counts.photos_restored, n as u64, "{n}");
        let turns = by.get("RestorePhotos").map_or(0, Vec::len);
        assert_eq!(turns, n.div_ceil(LIMIT), "{n}");
        assert_eq!(dump(&i.s.catalog), i.was, "{n}");
    }
}

#[test]
fn the_cursor_of_a_removal_stands_just_after_the_last_photo_of_a_chunk_and_goes_on_into_the_next() {
    // 7 masters in chunks of 3: three chunks; turns of 3 end exactly at the end of a chunk, then at the end of the next
    let src = Src::masters(7, 0);
    let mut i = imported("cursor-remove", &src, &Before::default(), false, 3);
    let rec = i.s.catalog.import(i.id).unwrap().clone();
    let lens: Vec<usize> = rec.chunks.values().map(|c| c.photos.len()).collect();
    assert_eq!(lens, [3, 3, 1]);
    let (ended, by) = turns_of(&mut i.s, i.id, 3);
    assert_eq!(ended.end, End::Complete);
    let at: Vec<(u64, u64)> = by["RemovePhotos"]
        .iter()
        .map(|c| match c {
            Cursor::RemovePhotos { chunk, row } => (*chunk, *row),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(at, [(0, 3), (1, 3), (2, 1)]);
}

#[test]
fn chunks_without_before_images_between_chunks_that_have_them_are_passed_without_a_stop() {
    // chunks of 2: updates in chunks 0 and 2, only adds in chunk 1
    let src = Src::masters(6, 0);
    let before =
        Before { masters: [(10, Was::Different), (20, Was::Different), (50, Was::Different), (60, Was::Different)].into(), existing_album: None };
    let mut i = imported("between", &src, &before, true, 2);
    let rec = i.s.catalog.import(i.id).unwrap().clone();
    assert_eq!(rec.before.keys().copied().collect::<Vec<_>>(), [0, 2], "the middle chunk has no before-image");
    let (ended, by) = turns_of(&mut i.s, i.id, 2);
    assert_eq!(ended.end, End::Complete);
    let at: Vec<(u64, u64)> = by["RestorePhotos"]
        .iter()
        .map(|c| match c {
            Cursor::RestorePhotos { chunk, index } => (*chunk, *index),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(at, [(2, 0), (2, 2)], "from the end of chunk 0 into chunk 2, with nothing of chunk 1 in between");
    assert_eq!(dump(&i.s.catalog), i.was);
}

// ---- what a start over never does

#[test]
fn the_original_files_are_never_touched() {
    let dir = lcc_testkit::TempDir::new("originals");
    let mut src = Src::masters(6, 0);
    let mut files: Vec<(std::path::PathBuf, Vec<u8>)> = Vec::new();
    for (k, m) in src.masters.iter_mut().enumerate() {
        let p = dir.path().join(format!("m{k}.cr3"));
        let bytes = format!("original {k}").into_bytes();
        std::fs::write(&p, &bytes).unwrap();
        m.path = p.to_string_lossy().to_string();
        files.push((p, bytes));
    }
    let before = Before { masters: [(10, Was::Different), (30, Was::Same)].into(), existing_album: None };
    let listing = |d: &std::path::Path| {
        let mut v: Vec<String> = std::fs::read_dir(d).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
        v.sort();
        v
    };
    let names = listing(dir.path());
    let mut i = imported("originals-lib", &src, &before, true, 3);
    let ended = start_over(&mut i.s, i.id, 2);
    assert_eq!(ended.end, End::Complete);
    assert_eq!(ended.counts.photos_removed, 4);
    assert_eq!(listing(dir.path()), names, "no file made (no sidecar either) and none taken away");
    for (p, bytes) in &files {
        assert_eq!(&std::fs::read(p).unwrap(), bytes, "{}", p.display());
    }
}

#[test]
fn a_row_that_is_skipped_or_not_added_is_not_removed() {
    use lcc_catalog::imports::{ChunkRows, ImportBegin, ImportChunk, PhotoRow};
    let (_dir, mut s) = library("rows", &Src::masters(4, 0), &Before::default());
    let ids: Vec<PhotoId> = s.catalog.photos().map(|p| p.id).collect();
    assert_eq!(ids.len(), 1, "the user's own photo");
    // three more photos, each named by a row of a different kind
    let mut ops = Vec::new();
    let mut photos = Vec::new();
    for k in 0..3 {
        let id = s.catalog.alloc_photo_id();
        photos.push(id);
        let mut p = lcc_catalog::Photo::new(
            id,
            lcc_catalog::Source::File { path: format!("/x/{k}.jpg") },
            &format!("{k}.jpg"),
            "JPEG",
            10,
            10,
            "2026-01-01T00:00:00",
        );
        p.rating = 1;
        ops.push(Op::AddPhoto { photo: Box::new(p) });
    }
    s.commit("seed", Op::Batch { ops }).unwrap();
    let row = |i: usize, added: bool, skipped: bool| PhotoRow {
        identity: format!("i{i}"),
        source_id: i as i64,
        photo: Some(photos[i]),
        added,
        skipped,
        fp: Some(1),
    };
    let import = ImportId(0xAB);
    let chunk = ImportChunk {
        import,
        begin: Some(ImportBegin {
            source: "/lr/x.lrcat".into(),
            source_stamp: stamp(1),
            update_existing: false,
            started: "2026-12-22T10:00:00".into(),
            labels: None,
        }),
        kind: lcc_catalog::imports::ImportKind::Import,
        cursor: Cursor::Masters { after: Some(3) },
        // (0: added and not skipped; 1: skipped; 2: bound, not added)
        rows: ChunkRows { photos: vec![row(0, true, false), row(1, true, true), row(2, false, false)], ..Default::default() },
        before: Default::default(),
        exceptions: Default::default(),
    };
    s.catalog.apply(Op::ImportChunk { chunk: Box::new(chunk) }).unwrap();
    s.persist().unwrap();
    let ended = start_over(&mut s, import, 10);
    assert_eq!(ended.end, End::Complete);
    assert_eq!(ended.counts.photos_removed, 1);
    assert!(s.catalog.photo(photos[0]).is_none(), "the added one went");
    assert!(s.catalog.photo(photos[1]).is_some(), "a skipped row is not removed");
    assert!(s.catalog.photo(photos[2]).is_some(), "a row that is not added is not removed");
}

#[test]
fn a_photo_the_user_already_deleted_is_passed_over_and_counted_in_the_counts_and_in_the_run() {
    let src = Src::masters(6, 0);
    let mut i = imported("deleted", &src, &Before::default(), false, 3);
    for m in [20, 40] {
        let id = master(&i.s, &src, m);
        i.s.commit("user", i.s.catalog.delete_photos_permanently_ops(&[id])).unwrap();
    }
    let c = start_over_counts(&i.s.catalog, i.id, &AtomicBool::new(false)).unwrap().unwrap();
    assert_eq!((c.photos_to_remove, c.photos_to_remove_gone), (4, 2));
    let ended = start_over(&mut i.s, i.id, 3);
    assert_eq!((ended.end, ended.counts.photos_removed, ended.counts.photos_already_gone), (End::Complete, 4, 2));
    assert_eq!(dump(&i.s.catalog), i.was);
}

#[test]
fn a_users_virtual_copy_of_a_photo_that_goes_stays_as_it_does_when_the_app_deletes_a_photo() {
    let src = Src::masters(4, 0);
    let mut i = imported("copies-stay", &src, &Before::default(), false, 4);
    let m = master(&i.s, &src, 20);
    let mut copy = (**i.s.catalog.photo(m).unwrap()).clone();
    copy.id = i.s.catalog.alloc_photo_id();
    copy.copy_of = Some(m);
    copy.copy_name = Some("mine".into());
    let copy_id = copy.id;
    i.s.commit("user copy", Op::AddPhoto { photo: Box::new(copy) }).unwrap();
    let c = start_over_counts(&i.s.catalog, i.id, &AtomicBool::new(false)).unwrap().unwrap();
    assert_eq!(c.other_copies_of_removed, 1);
    let ended = start_over(&mut i.s, i.id, 10);
    assert_eq!(ended.end, End::Complete);
    let kept = i.s.catalog.photo(copy_id).expect("the user's copy stays");
    assert_eq!(kept.copy_of, Some(m), "its `copy_of` names a photo that is not there, as after the app's Delete Permanently");
    assert!(i.s.catalog.photo(m).is_none());
}

#[test]
fn the_counts_name_the_links_and_the_users_stacks_that_lose_photos() {
    let mut src = Src::masters(6, 0);
    src.stacks = vec![SrcStack { id: 1, members: vec![50, 60], poison: false }];
    let mut i = imported("links-and-stacks", &src, &Before::default(), false, 50);
    let counts = |s: &Session| start_over_counts(&s.catalog, i.id, &AtomicBool::new(false)).unwrap().unwrap();
    let c = counts(&i.s);
    // the import's own stack is one to remove, not one of the user's
    assert_eq!((c.photos_to_remove_linked, c.other_stacks_holding_removed, c.stacks_to_remove), (0, 0, 1));
    let [a, b, d] = [10, 20, 30].map(|m| master(&i.s, &src, m));
    let link = |photo, service: &str, remote: &str| {
        lcc_catalog::Catalog::link_remote_op(lcc_catalog::RemoteIdentity {
            photo_id: photo,
            service: service.into(),
            account_id: "me".into(),
            remote_id: remote.into(),
            remote_checksum: None,
            remote_updated_at: None,
            last_synced_at: None,
            sync_state: Default::default(),
        })
    };
    // one photo linked twice counts once
    for op in [link(a, "publish", "r1"), link(a, "immich", "r2"), link(b, "immich", "r3")] {
        i.s.commit("user link", op).unwrap();
    }
    // a stack of theirs with a photo that goes, and one with none
    let mine = mine_photo(&i.s);
    let id = i.s.catalog.alloc_stack_id();
    i.s.commit("user stack", Op::AddStack { stack: lcc_catalog::Stack { id, photos: vec![d, mine], collapsed: false } }).unwrap();
    let c = start_over_counts(&i.s.catalog, i.id, &AtomicBool::new(false)).unwrap().unwrap();
    assert_eq!((c.photos_to_remove_linked, c.other_stacks_holding_removed, c.stacks_to_remove), (2, 1, 1));
}

// ---- albums and stacks at the edges of the turn size, and what is left alone

/// A source of `n` collections that hold nothing, and a stack for each pair of its masters.
fn with_albums(n: usize) -> Src {
    let mut src = Src::masters(2 * n.max(1), 0);
    src.colls = (1..=n as i64)
        .map(|k| SrcColl { id: k, name: format!("Album {k}"), parent: None, kind: CollKind::Collection, members: vec![], poison: false })
        .collect();
    src
}

#[test]
fn albums_at_zero_one_below_at_and_above_the_turn_size_are_removed_in_as_many_turns() {
    const LIMIT: usize = 4;
    for n in [0usize, 1, LIMIT - 1, LIMIT, LIMIT + 1, 2 * LIMIT, 2 * LIMIT + 1] {
        let src = with_albums(n);
        let mut i = imported(&format!("edge-albums-{n}"), &src, &Before::default(), false, 50);
        let (ended, by) = turns_of(&mut i.s, i.id, LIMIT);
        assert_eq!(ended.end, End::Complete, "{n}");
        assert_eq!(ended.counts.albums_removed, n as u64, "{n}");
        assert_eq!(by.get("RemoveAlbums").map_or(0, Vec::len), n.div_ceil(LIMIT), "{n}");
        assert_eq!(dump(&i.s.catalog), i.was, "{n}");
    }
}

#[test]
fn a_folder_goes_in_the_turn_of_what_is_inside_it_or_a_later_one_never_before() {
    // four albums inside each other: with room for all, one turn removes them, the deepest first
    let mut src = Src::masters(3, 0);
    src.colls = vec![
        SrcColl { id: 1, name: "A".into(), parent: None, kind: CollKind::Set, members: vec![], poison: false },
        SrcColl { id: 2, name: "B".into(), parent: Some(1), kind: CollKind::Set, members: vec![], poison: false },
        SrcColl { id: 3, name: "C".into(), parent: Some(2), kind: CollKind::Set, members: vec![], poison: false },
        SrcColl { id: 4, name: "D".into(), parent: Some(3), kind: CollKind::Collection, members: vec![10, 20], poison: false },
    ];
    for (turn, turns) in [(100usize, 1usize), (2, 2), (1, 4), (3, 2)] {
        let mut i = imported(&format!("nested-{turn}"), &src, &Before::default(), false, 50);
        let (ended, by) = turns_of(&mut i.s, i.id, turn);
        assert_eq!(ended.end, End::Complete, "{turn}: {ended:?}");
        assert_eq!(by["RemoveAlbums"].len(), turns, "{turn}: the albums that are inside go in the same turn as the one they are in");
        assert_eq!(dump(&i.s.catalog), i.was, "{turn}");
    }
}

#[test]
fn albums_with_something_to_take_out_at_the_turn_size_are_stripped_one_set_of_photos_each_and_smart_albums_and_folders_are_left_alone() {
    const LIMIT: usize = 4;
    for n in [1usize, LIMIT - 1, LIMIT, LIMIT + 1, 2 * LIMIT + 1] {
        let src = Src::masters(3, 0);
        let mut i = imported(&format!("edge-strip-{n}"), &src, &Before::default(), false, 50);
        let photo = master(&i.s, &src, 10);
        let mut users = Vec::new();
        for k in 0..n {
            let id = i.s.catalog.alloc_album_id();
            let mut a = lcc_catalog::Album::new(id, format!("Mine {k}"));
            a.photos = vec![photo, mine_photo(&i.s)];
            i.s.commit("user album", Op::AddAlbum { album: a }).unwrap();
            users.push(id);
        }
        // a smart album and a folder of theirs: they hold no photos of their own
        let smart_id = i.s.catalog.alloc_album_id();
        let mut smart = lcc_catalog::Album::new(smart_id, "Smart");
        smart.smart = Some(Box::new(lcc_catalog::Filter::default()));
        i.s.commit("user smart", Op::AddAlbum { album: smart.clone() }).unwrap();
        let folder_id = i.s.catalog.alloc_album_id();
        let mut folder = lcc_catalog::Album::new(folder_id, "Folder");
        folder.folder = true;
        i.s.commit("user folder", Op::AddAlbum { album: folder.clone() }).unwrap();
        let (ended, by) = turns_of(&mut i.s, i.id, LIMIT);
        assert_eq!(ended.end, End::Complete, "{n}");
        assert_eq!(ended.counts.albums_stripped, n as u64, "{n}");
        assert_eq!(by.get("StripAlbums").map_or(0, Vec::len), n.div_ceil(LIMIT), "{n}");
        for id in &users {
            assert_eq!(i.s.catalog.album(*id).unwrap().photos, [mine_photo(&i.s)], "{n}: each album once, whole");
        }
        assert_eq!(i.s.catalog.album(smart_id), Some(&smart), "{n}");
        assert_eq!(i.s.catalog.album(folder_id), Some(&folder), "{n}");
    }
}

fn mine_photo(s: &Session) -> PhotoId {
    s.catalog.photos().find(|p| matches!(&p.source, lcc_catalog::Source::File { path } if path == "/user/mine.jpg")).unwrap().id
}

#[test]
fn a_stack_the_import_made_goes_whole_also_when_it_holds_photos_that_were_there_before() {
    // a stack of three, two of them in the library already: taking the added one out would leave a stack of the other two
    let mut src = Src::masters(4, 0);
    src.stacks = vec![SrcStack { id: 1, members: vec![10, 20, 30], poison: false }];
    let before = Before { masters: [(20, Was::Same), (30, Was::Same)].into(), existing_album: None };
    let mut i = imported("stack-whole", &src, &before, false, 50);
    assert_eq!(i.s.catalog.stacks().count(), 1);
    let c = start_over_counts(&i.s.catalog, i.id, &AtomicBool::new(false)).unwrap().unwrap();
    assert_eq!(c.stacks_to_remove, 1);
    let ended = start_over(&mut i.s, i.id, 10);
    assert_eq!((ended.end, ended.counts.stacks_removed), (End::Complete, 1));
    assert_eq!(i.s.catalog.stacks().count(), 0);
    assert_eq!(dump(&i.s.catalog), i.was);
}

// ---- one photo that two records of the source are about

/// Two masters of the source with one path, and one photo in the library with that path: each master's update is a chunk.
fn one_photo_twice() -> (Src, Before) {
    let mut src = Src::masters(2, 0);
    src.masters[1].path = src.masters[0].path.clone();
    (src, Before { masters: [(10, Was::Different)].into(), existing_album: None })
}

/// An import of [`one_photo_twice`] with both updates in the library, stopped in between (`between` is what happens there) and
/// continued by a run of its own; stopped again before it completes.
fn updated_twice(tag: &str, between: impl FnOnce(&mut Session, PhotoId)) -> (lcc_testkit::TempDir, Session, ImportId, Dump, PhotoId) {
    let (src, before) = one_photo_twice();
    let (dir, mut s) = library(tag, &src, &before);
    let was = dump(&s.catalog);
    let photo = master(&s, &src, 10);
    let mut run = s.begin_import(begin_source(true), RunOptions::default()).unwrap();
    let id = run.import();
    let one_chunk = |s: &mut Session, run: &mut Run| {
        run.set_chunk_rows(1);
        let mut synth = Synth::new(src.clone());
        while !matches!(run.step(s, TurnHost::Frame, &mut synth), Step::Progress(Progress::Chunk { units: 1, .. })) {}
        run.cancel();
        assert_eq!(finish(s, run, &mut synth).end, End::Cancelled);
    };
    one_chunk(&mut s, &mut run);
    drop(run);
    assert_eq!(s.catalog.photo(photo).unwrap().meta.title, "Title 1");
    between(&mut s, photo);
    let mut run = s.continue_import(id, continue_source(true), RunOptions::default()).unwrap();
    one_chunk(&mut s, &mut run);
    drop(run);
    assert_eq!(s.catalog.photo(photo).unwrap().meta.title, "Title 2");
    (dir, s, id, was, photo)
}

#[test]
fn a_continue_keeps_the_first_before_image_only() {
    let (_dir, mut s, id, was, _) = updated_twice("one-before", |_, _| {});
    let images: u64 = s.catalog.import(id).unwrap().before.values().map(|b| b.photo_count()).sum();
    assert_eq!(images, 1, "the record between the two updates is not one to go back to");
    let ended = start_over(&mut s, id, 10);
    assert_eq!((ended.end, ended.counts.photos_restored), (End::Complete, 1));
    assert_eq!(dump(&s.catalog), was);
}

#[test]
fn a_photo_that_the_user_changed_between_two_updates_of_it_counts_as_changed_and_stays() {
    let (_dir, mut s, id, _, photo) = updated_twice("changed-between", |s, photo| {
        s.commit("Rate", Op::SetRating { id: photo, rating: 5 }).unwrap();
    });
    let now = dump(&s.catalog);
    let counts = start_over_counts(&s.catalog, id, &AtomicBool::new(false)).unwrap().unwrap();
    assert_eq!((counts.photos_to_restore, counts.photos_kept_changed_since), (0, 1), "{counts:?}");
    let ended = start_over(&mut s, id, 10);
    assert_eq!((ended.end, ended.counts.photos_restored), (End::Complete, 0));
    assert_eq!(ended.result.unwrap().kept_changed_since, 1);
    assert_eq!(dump(&s.catalog), now, "photo {photo:?} is as it was before the import was taken back");
}

#[test]
fn what_the_result_says_was_removed_counts_every_run_of_the_start_over() {
    let src = Src::masters(6, 0);
    let mut i = imported("removed-in-all", &src, &Before::default(), false, 4);
    let mut run = i.s.begin_start_over(i.id, true).unwrap();
    run.set_turn_rows(2);
    while i.s.catalog.len() > 1 + 4 {
        assert!(!matches!(run.step(&mut i.s, TurnHost::Frame), OverStep::Ended(_)));
    }
    run.cancel();
    assert_eq!(over_finish(&mut i.s, &mut run).end, End::Cancelled);
    drop(run);
    let ended = go_on(&mut i.s, i.id, 10);
    assert_eq!((ended.end, ended.counts.photos_removed, ended.result.unwrap().removed), (End::Complete, 4, 6));
    assert_eq!(dump(&i.s.catalog), i.was);
}
