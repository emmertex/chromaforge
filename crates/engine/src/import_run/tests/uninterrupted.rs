//! A whole import with nothing in the way: the library it leaves, the chunks it makes, and its before-images.

use lcc_catalog::record::fp;

use super::*;
use crate::before_group::{PackLimits, unpack_group};

#[test]
fn an_uninterrupted_import_is_the_library_the_model_says_in_every_configuration() {
    let (src, mixed_before) = mixed();
    let empty = Before::default();
    for (name, before) in [("empty", &empty), ("mixed", &mixed_before)] {
        for update in [false, true] {
            for rows in [2usize, 5, 2500] {
                let w = whole(&format!("model-{name}-{update}-{rows}"), &src, before, update, rows, RunOptions::default());
                assert_eq!(w.ended.end, End::Complete, "{name} {update} {rows}: {:?}", w.ended);
                assert_eq!(canonical(&w.s.catalog), expected(&src, before, update, &no_left_out()), "{name} update={update} rows={rows}");
                let rec = w.s.catalog.import(w.ended.import).unwrap();
                assert_eq!(rec.header.status, ImportStatus::Complete);
                assert!(rec.before.is_empty() && rec.exceptions.is_empty(), "dropped at Complete");
                assert!(!w.s.import_active(), "the run let go of the library when it ended");
            }
        }
    }
}

#[test]
fn what_landed_is_in_the_store_and_a_reopen_holds_the_same_library() {
    let (src, before) = mixed();
    let w = whole("reopen", &src, &before, true, 4, RunOptions::default());
    let live = (canonical(&w.s.catalog), rows(&w.s.catalog));
    let Whole { dir, s, .. } = w;
    drop(s);
    let s = reopen(&dir);
    assert_eq!((canonical(&s.catalog), rows(&s.catalog)), live);
}

#[test]
fn a_second_import_of_the_same_source_adds_nothing_and_binds_every_row() {
    let (src, before) = mixed();
    let mut w = whole("twice", &src, &before, true, 5, RunOptions::default());
    let first = canonical(&w.s.catalog);
    let mut run = w.s.begin_import(begin_source(false), RunOptions::default()).expect("the first is over, so another may begin");
    let ended = finish(&mut w.s, &mut run, &mut Synth::new(src.clone()));
    assert_eq!(ended.end, End::Complete, "{ended:?}");
    assert_eq!(canonical(&w.s.catalog), first, "nothing was added or changed");
    let rec = w.s.catalog.import(ended.import).unwrap();
    assert!(
        rec.chunks.values().flat_map(|c| c.photos.iter()).all(|r| !r.added && !r.skipped && r.fp.is_none() && r.photo.is_some()),
        "bound rows only"
    );
    assert!(rec.chunks.values().flat_map(|c| c.albums.iter()).all(|a| !a.added));
}

/// The sizes of the chunks that carry rows.
fn chunk_sizes(w: &Whole) -> Vec<usize> {
    w.s.catalog.import(w.ended.import).unwrap().chunks.values().map(|c| c.len()).collect()
}

#[test]
fn a_chunk_closes_at_2500_rows_and_at_the_end_of_a_phase() {
    // (0 rows: the first chunk makes the record and carries none; 2499 and 2500: one chunk; 2501: two)
    for (n, want) in [(0usize, vec![]), (1, vec![1]), (2499, vec![2499]), (2500, vec![2500]), (2501, vec![2500, 1])] {
        let w = whole(&format!("size-{n}"), &Src::masters(n, 0), &Before::default(), false, CHUNK_ROWS, RunOptions::default());
        assert_eq!(w.ended.end, End::Complete, "{n}: {:?}", w.ended);
        assert_eq!(chunk_sizes(&w), want, "{n} masters");
        assert_eq!(w.s.catalog.len(), n + 1, "{n}: and the user's own photo");
        let rec = w.s.catalog.import(w.ended.import).unwrap();
        assert_eq!(rec.header.status, ImportStatus::Complete);
        assert_eq!(w.ended.counts.units, n as u64);
    }
}

#[test]
fn a_phase_advance_is_a_zero_row_chunk_in_a_turn_of_its_own_and_a_step_does_one_turn() {
    let src = Src::masters(6, 3);
    let (_dir, mut s) = library("advance", &src, &Before::default());
    let mut run = s.begin_import(begin_source(false), RunOptions::default()).unwrap();
    run.set_chunk_rows(4);
    let mut synth = Synth::new(src);
    let mut log = Vec::new();
    loop {
        fault::start_listing();
        let step = run.step(&mut s, TurnHost::Frame, &mut synth);
        let turns = fault::take_passed().iter().filter(|p| **p == "turn.before-persist").count();
        assert!(turns <= 1, "{step:?}: a step does at most one turn");
        match step {
            Step::Ended(e) => {
                assert_eq!(e.end, End::Complete);
                break;
            }
            Step::Progress(p) => log.push(p),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(
        log,
        [
            Progress::Chunk { phase: Phase::Masters, units: 4 },
            Progress::Chunk { phase: Phase::Masters, units: 2 },
            Progress::Advanced { to: Phase::Copies },
            Progress::Chunk { phase: Phase::Copies, units: 2 },
            Progress::Advanced { to: Phase::Albums },
            // (no collection: nothing to do in the phase, and so no turn, until the advance that is a turn of its own)
            Progress::Read,
            Progress::Advanced { to: Phase::Stacks },
            Progress::Read,
        ]
    );
}

#[test]
fn the_steps_wait_for_an_interaction_a_backup_and_another_command_and_lose_nothing() {
    let src = Src::masters(3, 0);
    let (dir, mut s) = library("waits", &src, &Before::default());
    let mut run = s.begin_import(begin_source(false), RunOptions::default()).unwrap();
    let mut synth = Synth::new(src);
    let before = dump(&s.catalog);
    s.selection = crate::Selection::single(PhotoId(1));
    s.begin_interaction("drag").unwrap();
    assert_eq!(run.step(&mut s, TurnHost::Frame, &mut synth), Step::Waits(Wait::Interaction));
    s.end_interaction().unwrap();
    let root = dir.join("bk");
    s.hold_backup_start(true);
    s.start_backup(Some(&root), lcc_catalog::manifest::Reason::Manual).unwrap();
    assert_eq!(run.step(&mut s, TurnHost::Frame, &mut synth), Step::Waits(Wait::Backup));
    s.hold_backup_start(false);
    s.cancel_backup();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while s.poll_backup().is_none() {
        assert!(std::time::Instant::now() < until);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let mut out = None;
    s.execute_fn("test.other", |s| {
        out = Some(run.step(s, TurnHost::Frame, &mut synth));
        Ok(serde_json::json!(null))
    })
    .unwrap();
    assert_eq!(out, Some(Step::Waits(Wait::OtherCommand)));
    assert_eq!(dump(&s.catalog), before, "the waits did nothing");
    assert!(synth.seen.asks.is_empty(), "and no units were made: they would be old by the time a turn can run");
    // inside the import's own command (the command line, MCP) the same machine, looped, goes on
    let mut out = None;
    s.execute_fn("test.import", |s| {
        out = Some(run.drive(s, TurnHost::OwnCommand, &mut synth));
        Ok(serde_json::json!(null))
    })
    .unwrap();
    let ended = out.unwrap().unwrap();
    assert_eq!(ended.end, End::Complete);
}

#[test]
fn a_source_that_is_not_ready_is_waited_for_and_one_that_cannot_be_read_ends_the_import() {
    let src = Src::masters(3, 0);
    let (_dir, mut s) = library("notyet", &src, &Before::default());
    let mut run = s.begin_import(begin_source(false), RunOptions::default()).unwrap();
    let mut synth = Synth::new(src.clone());
    synth.not_yet = 2;
    assert_eq!(run.step(&mut s, TurnHost::Frame, &mut synth), Step::NeedsUnits);
    assert_eq!(run.step(&mut s, TurnHost::Frame, &mut synth), Step::NeedsUnits);
    assert!(matches!(run.step(&mut s, TurnHost::Frame, &mut synth), Step::Progress(Progress::Chunk { .. })));
    assert_eq!(finish(&mut s, &mut run, &mut synth).end, End::Complete);

    let (_dir, mut s) = library("unreadable", &src, &Before::default());
    let mut run = s.begin_import(begin_source(false), RunOptions::default()).unwrap();
    let mut synth = Synth::new(src);
    synth.fail = Some(FailKind::Internal);
    let ended = finish(&mut s, &mut run, &mut synth);
    assert_eq!(
        (ended.end, ended.status),
        (End::Failed(FailKind::Internal), StatusWritten::NoRecord),
        "it ended before its first chunk: there is no record to say it in"
    );
    assert!(s.catalog.imports().is_empty());
}

// ---- before-images

/// A library where every master is in it, with other settings, and a source that updates them all.
fn updating(n: usize, tag: &str) -> (lcc_testkit::TempDir, Session, Src) {
    let src = Src::masters(n, 0);
    let before = Before { masters: src.masters.iter().map(|m| (m.id, Was::Different)).collect(), existing_album: None };
    let (dir, s) = library(tag, &src, &before);
    (dir, s, src)
}

#[test]
fn a_chunk_of_1_49_50_and_51_updates_keeps_the_records_as_they_were_in_groups_of_at_most_fifty() {
    for (n, want) in [(1usize, vec![1usize]), (49, vec![49]), (50, vec![50]), (51, vec![50, 1])] {
        let (_dir, mut s, src) = updating(n, &format!("groups-{n}"));
        let old = dump(&s.catalog);
        let mut run = s.begin_import(begin_source(true), RunOptions::default()).unwrap();
        let mut synth = Synth::new(src);
        // the Masters chunk
        assert!(
            matches!(run.step(&mut s, TurnHost::Frame, &mut synth), Step::Progress(Progress::Chunk { phase: Phase::Masters, units }) if units == n)
        );
        let rec = s.catalog.import(run.import()).unwrap().clone();
        let b = &rec.before[&0];
        assert_eq!(b.groups.iter().map(|g| g.photos.len()).collect::<Vec<_>>(), want, "{n} updates");
        assert!(b.is_well_formed() && b.albums.is_empty());
        // the records as they were: every photo's record from before the import, nothing else
        let mut kept: Vec<lcc_catalog::Photo> = b.groups.iter().flat_map(|g| unpack_group(g).unwrap()).collect();
        kept.sort_by_key(|p| p.id);
        let was: Vec<lcc_catalog::Photo> = old.photos.iter().filter(|p| p.copy_of.is_none() && kept.iter().any(|k| k.id == p.id)).cloned().collect();
        assert_eq!(kept, was, "{n}");
        // the rows say what was done: updated, with the hash of the record that replaced it
        let row_photos: Vec<_> = rec.chunks[&0].photos.iter().collect();
        assert_eq!(row_photos.len(), n);
        for r in row_photos {
            assert!(!r.added && !r.skipped);
            assert_eq!(r.fp, Some(fp(s.catalog.photo(r.photo.unwrap()).unwrap()).unwrap()), "fp is of the record that replaced the live one");
        }
    }
}

#[test]
fn a_photo_touched_in_two_chunks_has_the_first_before_image_only_and_its_newest_hash() {
    let mut src = Src::masters(2, 0);
    // two source masters that are one library photo
    src.masters[1].path = src.masters[0].path.clone();
    src.masters[1].rating = 5;
    src.masters[1].title = "Second".into();
    let before = Before { masters: [(10, Was::Different)].into(), existing_album: None };
    let (_dir, mut s) = library("twice-touched", &src, &before);
    let old = dump(&s.catalog);
    let mut run = s.begin_import(begin_source(true), RunOptions::default()).unwrap();
    run.set_chunk_rows(1);
    let ended = finish(&mut s, &mut run, &mut Synth::new(src.clone()));
    assert_eq!(ended.end, End::Complete);
    // (both chunks landed: look at them in a library that stops before Complete)
    let (_dir2, mut s2) = library("twice-touched-2", &src, &before);
    let mut run = s2.begin_import(begin_source(true), RunOptions::default()).unwrap();
    run.set_chunk_rows(1);
    let mut synth = Synth::new(src);
    for _ in 0..2 {
        assert!(matches!(run.step(&mut s2, TurnHost::Frame, &mut synth), Step::Progress(Progress::Chunk { .. })));
    }
    let rec = s2.catalog.import(run.import()).unwrap().clone();
    assert_eq!(rec.before.keys().copied().collect::<Vec<_>>(), [0], "the second touch has none");
    let kept = unpack_group(&rec.before[&0].groups[0]).unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!(Some(&kept[0]), old.photos.iter().find(|p| p.id == kept[0].id), "the record as it was before the import");
    let live = s2.catalog.photo(kept[0].id).unwrap();
    let newest = rec.chunks[&1].photos[0].clone();
    assert_eq!(newest.fp, Some(fp(live).unwrap()), "compared with its newest hash");
    assert_eq!(live.rating, 5);
}

#[test]
fn a_photo_whose_record_is_too_large_to_keep_is_left_out_like_a_rejected_update_and_the_import_goes_on() {
    let src = Src::masters(4, 0);
    let before = Before { masters: src.masters.iter().map(|m| (m.id, Was::Different)).collect(), existing_album: None };
    let (_dir, mut s) = library("toolarge", &src, &before);
    // photo 2's record is far bigger than the others
    let big = src.masters[1].path.clone();
    let id = s.catalog.photos().find(|p| matches!(&p.source, lcc_catalog::Source::File { path } if *path == big)).unwrap().id;
    let mut p = (**s.catalog.photo(id).unwrap()).clone();
    p.meta.keywords = (0..4000).map(|k| format!("keyword number {k}")).collect();
    s.commit("big", Op::RemovePhoto { id }).unwrap();
    s.commit("big", Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let small = s.catalog.photo(PhotoId(1)).map(|p| serde_json::to_vec(&**p).unwrap().len()).unwrap();
    let large = serde_json::to_vec(&**s.catalog.photo(id).unwrap()).unwrap().len();
    assert!(large > 10 * small, "{large} {small}");
    let mut run = s.begin_import(begin_source(true), RunOptions::default()).unwrap();
    run.set_pack_limits(PackLimits { closes_at: 4 * small, unpacked_max: 4 * small });
    let ended = finish(&mut s, &mut run, &mut Synth::new(src));
    assert_eq!(ended.end, End::Complete, "{ended:?}");
    assert_eq!(ended.counts.too_large, 1);
    let rec = s.catalog.import(ended.import).unwrap();
    let row = rec.chunks.values().flat_map(|c| c.photos.iter()).find(|r| r.photo == Some(id)).unwrap();
    assert_eq!((row.added, row.skipped, row.fp), (false, true, None), "left out, and the library's photo named");
    let live = s.catalog.photo(id).unwrap();
    assert_eq!(live.meta.keywords.len(), 4000, "the photo was left as it was");
    assert_eq!(live.rating, (src_rating(&s, 2) + 1) % 6, "not updated");
    assert_eq!(s.catalog.photo(PhotoId(1)).map(|_| ()), Some(()));
    let others_updated = s.catalog.photos().filter(|p| p.meta.keywords.len() == 1 && p.meta.title.starts_with("Title")).count();
    assert_eq!(others_updated, 3, "the other three were updated");
}

/// The rating the source gives master `k` (its position from 1).
fn src_rating(_s: &Session, k: i64) -> u8 {
    (k % 6) as u8
}

#[test]
fn a_maker_that_hands_over_more_than_the_limit_has_the_chunk_cut_and_is_asked_again_from_the_last_unit_taken() {
    let src = Src::masters(2501, 0);
    let (_dir, mut s) = library("cut", &src, &Before::default());
    let mut run = s.begin_import(begin_source(false), RunOptions::default()).unwrap();
    let mut synth = Synth::new(src);
    synth.ignore_limit = true;
    let ended = finish(&mut s, &mut run, &mut synth);
    assert_eq!(ended.end, End::Complete);
    let sizes: Vec<usize> = s.catalog.import(ended.import).unwrap().chunks.values().map(|c| c.len()).collect();
    assert_eq!(sizes, [CHUNK_ROWS, 1], "cut at 2,500, and the 2,501st is in the next chunk, not lost");
    assert_eq!(s.catalog.len(), 2501 + 1);
}

#[test]
fn the_chunk_that_creates_the_albums_is_exempt_from_the_limit() {
    let (src, before) = mixed();
    let (_dir, mut s) = library("exempt", &src, &before);
    let mut run = s.begin_import(begin_source(true), RunOptions::default()).unwrap();
    run.set_chunk_rows(2);
    let mut synth = Synth::new(src.clone());
    let mut creation = None;
    loop {
        match run.step(&mut s, TurnHost::Frame, &mut synth) {
            Step::Progress(Progress::Chunk { phase: Phase::Albums, units }) if creation.is_none() => creation = Some(units),
            Step::Ended(e) => {
                assert_eq!(e.end, End::Complete);
                break;
            }
            _ => {}
        }
    }
    assert_eq!(creation, Some(src.colls.len()), "all four collections in one chunk, with the limit at 2");
}
