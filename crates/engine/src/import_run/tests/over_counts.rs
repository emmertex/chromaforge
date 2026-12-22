//! The counts before a start over: cancelled, from where an interrupted one stands, linear, and the refusals.

use lcc_catalog::imports::{ChunkRows, ImportBegin, ImportChunk, ImportKind, PhotoRow};
use lcc_catalog::{Album, Source};

use super::*;
use crate::import_run::plan::{CHECK_EVERY, Ticker};
use crate::import_run::{CountsRefusal, counts};

/// A library with `photos` photos that an import added and `albums` albums of the import, each holding `members` of them, made
/// by hand (an import of that size through the test maker would be slow for the maker's own sake).
fn craft_big(s: &mut Session, photos: usize, albums: usize, members: usize) -> ImportId {
    let mut ops = Vec::new();
    let mut rows = ChunkRows::default();
    let mut ids = Vec::new();
    for k in 0..photos {
        let id = s.catalog.alloc_photo_id();
        let p = Photo::new(id, Source::File { path: format!("/big/{k}.cr3") }, &format!("{k}.cr3"), "CR3", 10, 10, "2026-01-01T00:00:00");
        rows.photos.push(PhotoRow {
            identity: format!("m:{k}"),
            source_id: k as i64,
            photo: Some(id),
            added: true,
            skipped: false,
            fp: Some(lcc_catalog::record::fp_when_added(&p).unwrap()),
        });
        ids.push(id);
        ops.push(Op::AddPhoto { photo: Box::new(p) });
    }
    for a in 0..albums {
        let id = s.catalog.alloc_album_id();
        let mut album = Album::new(id, format!("album {a}"));
        album.photos = ids.iter().copied().take(members).collect();
        rows.albums.push(lcc_catalog::imports::AlbumRow { source_id: a as i64, album: Some(id), added: true, skipped: false });
        ops.push(Op::AddAlbum { album });
    }
    s.commit("big", Op::Batch { ops }).unwrap();
    let import = ImportId(0xB16);
    let chunk = ImportChunk {
        import,
        begin: Some(ImportBegin {
            source: "/lr/big.lrcat".into(),
            source_stamp: stamp(1),
            update_existing: false,
            started: "2026-12-22T10:00:00".into(),
        }),
        kind: ImportKind::Import,
        cursor: Cursor::Masters { after: Some(1_000_000) },
        rows,
        before: Default::default(),
        exceptions: Default::default(),
    };
    s.catalog.apply(Op::ImportChunk { chunk: Box::new(chunk) }).unwrap();
    s.checkpoint_now();
    import
}

use lcc_catalog::Photo;

#[test]
fn a_raised_flag_gives_no_counts_and_a_flag_raised_later_is_seen_every_few_thousand_items() {
    let (src, before) = mixed();
    let i = imported("counts-cancel", &src, &before, true, 4);
    let up = AtomicBool::new(true);
    assert_eq!(start_over_counts(&i.s.catalog, i.id, &up), Ok(None), "a raised flag: no counts");
    let down = AtomicBool::new(false);
    assert!(matches!(start_over_counts(&i.s.catalog, i.id, &down), Ok(Some(_))));
    // the flag is looked at every CHECK_EVERY items: raised after N of them, it is seen before 2 * CHECK_EVERY more
    let flag = AtomicBool::new(false);
    let mut t = Ticker::new(Some(&flag));
    for _ in 0..CHECK_EVERY - 1 {
        assert!(!t.tick());
    }
    flag.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(t.tick(), "seen at the next look, which is the CHECK_EVERY-th item");
    assert!(t.tick(), "and it stays seen");
    // (and a counting that is stopped halfway says nothing)
    let (_dir, mut s) = library("counts-cancel-big", &Src::masters(1, 0), &Before::default());
    let big = craft_big(&mut s, 5_000, 3, 5_000);
    let flag = AtomicBool::new(false);
    let mut t = Ticker::new(Some(&flag));
    flag.store(true, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(counts::count(&s.catalog, big, &mut t), None);
}

#[test]
fn the_work_of_the_counts_is_linear_in_the_size_of_the_library() {
    // (the items the counts go through, not a clock: albums and photos both grow, a pass over all albums for each photo would
    // grow with the square)
    let work = |photos: usize| {
        let (_dir, mut s) = library(&format!("counts-linear-{photos}"), &Src::masters(1, 0), &Before::default());
        let id = craft_big(&mut s, photos, 8, photos);
        let mut t = Ticker::new(None);
        let c = counts::count(&s.catalog, id, &mut t).unwrap();
        assert_eq!((c.photos_to_remove, c.albums_to_remove), (photos as u64, 8));
        t.ticks()
    };
    let (small, big) = (work(1_500), work(6_000));
    let ratio = big as f64 / small as f64;
    assert!((3.5..=4.5).contains(&ratio), "4 times the photos, {ratio} times the work ({small} and {big})");
}

#[test]
fn counts_of_a_start_over_that_was_stopped_are_what_is_left_and_never_judge_a_restored_photo_again() {
    let (src, before) = mixed();
    let mut i = imported("counts-interrupted", &src, &before, true, 4);
    let first = start_over_counts(&i.s.catalog, i.id, &AtomicBool::new(false)).unwrap().unwrap();
    assert!(first.photos_to_remove > 4 && first.photos_to_restore == 2);
    let mut run = i.s.begin_start_over(i.id, true).unwrap();
    run.set_turn_rows(1);
    let mut seen_restore_phase = false;
    let mut last = first.clone();
    loop {
        match run.step(&mut i.s, TurnHost::Frame) {
            OverStep::Ended(e) => {
                assert_eq!(e.end, End::Complete);
                break;
            }
            OverStep::Progress(OverProgress::Counting) => break,
            _ => {}
        }
        let Some(rec) = i.s.catalog.import(i.id) else { break };
        let kind = rec.header.kind;
        let cursor = rec.header.cursor;
        let c = start_over_counts(&i.s.catalog, i.id, &AtomicBool::new(false)).unwrap().unwrap();
        // what is left never grows, and nothing that was restored is told as changed since
        assert!(c.photos_to_remove <= last.photos_to_remove && c.photos_to_restore <= last.photos_to_restore, "{cursor:?}: {c:?}");
        assert_eq!((c.photos_kept_changed_since, c.photos_to_remove_changed_since), (0, 0), "{cursor:?}: nobody touched anything");
        if kind == ImportKind::StartOver {
            let live_added =
                i.s.catalog
                    .photos()
                    .filter(|p| p.copy_of.is_some() || src.masters.iter().any(|m| matches!(&p.source, Source::File{path} if *path == m.path)))
                    .count();
            let _ = live_added;
            match cursor {
                Cursor::RemoveAlbums => assert_eq!(c.photos_to_remove, first.photos_to_remove),
                Cursor::StripAlbums { .. } => assert_eq!((c.albums_to_remove, c.stacks_to_remove), (0, 0), "the albums are done"),
                Cursor::RemovePhotos { .. } => assert_eq!((c.albums_to_remove, c.photos_to_restore), (0, 2)),
                Cursor::RestorePhotos { .. } => {
                    seen_restore_phase = true;
                    assert_eq!(c.photos_to_remove, 0, "the photos are removed");
                }
                _ => {}
            }
        }
        last = c;
    }
    assert!(seen_restore_phase);
    let ended = loop {
        if let OverStep::Ended(e) = run.step(&mut i.s, TurnHost::Frame) {
            break e;
        }
    };
    assert_eq!(ended.end, End::Complete);
}

#[test]
fn the_counts_of_an_import_with_nothing_in_it_are_all_zero() {
    let src = Src::masters(0, 0);
    let i = imported("counts-empty", &src, &Before::default(), false, 4);
    let c = start_over_counts(&i.s.catalog, i.id, &AtomicBool::new(false)).unwrap().unwrap();
    assert_eq!(c, StartOverCounts::default());
}

#[test]
fn counts_are_refused_for_an_unknown_an_ended_and_a_damaged_import() {
    let (src, before) = mixed();
    let mut i = imported("counts-refused", &src, &before, true, 4);
    let no = AtomicBool::new(false);
    assert_eq!(start_over_counts(&i.s.catalog, ImportId(5), &no), Err(CountsRefusal::NoSuchImport));
    // damaged: a chunk value that cannot be read
    let id = i.id;
    drop(std::mem::replace(&mut i.s, Session::new()));
    damage_chunk(&i.dir, id, 0);
    let s = reopen(&i.dir);
    assert_eq!(start_over_counts(&s.catalog, id, &no), Err(CountsRefusal::Damaged));
    // over
    let mut i = imported("counts-ended", &src, &before, true, 4);
    i.s.catalog.apply(Op::ImportStatus { import: i.id, status: ImportStatus::Forgotten }).unwrap();
    assert_eq!(start_over_counts(&i.s.catalog, i.id, &no), Err(CountsRefusal::Ended(ImportStatus::Forgotten)));
}

/// A chunk value of the import that cannot be read, written into the store of a library that is closed.
pub(super) fn damage_chunk(dir: &lcc_testkit::TempDir, import: ImportId, chunk: u64) {
    let table: redb::TableDefinition<(u128, u64), &[u8]> = redb::TableDefinition::new("import_chunk");
    let db = redb::Database::open(dir.join(lcc_catalog::library_files::DB_FILE)).unwrap();
    let w = db.begin_write().unwrap();
    w.open_table(table).unwrap().insert((import.0, chunk), b"{\"damaged\":".as_slice()).unwrap();
    w.commit().unwrap();
}
