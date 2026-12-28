//! Units are made in the step that applies them, so nothing the user does comes between the two; and a maker that hands over
//! something odd (the same record twice, a chunk without the record that was left out) neither loops nor loses its place.

use super::*;
use crate::before_group::PackLimits;

/// A maker that changes what [`Synth`] hands over.
struct Changed<F: FnMut(&Ask<'_>, &mut Planned)> {
    synth: Synth,
    change: F,
}

impl<F: FnMut(&Ask<'_>, &mut Planned)> UnitSource for Changed<F> {
    fn units(&mut self, ask: &Ask<'_>, ids: &mut Planner<'_>) -> Supply {
        let mut supply = self.synth.units(ask, ids);
        if let Supply::Ready(p) = &mut supply {
            (self.change)(ask, p);
        }
        supply
    }
}

fn finish_any(s: &mut Session, run: &mut Run, source: &mut dyn UnitSource) -> Ended {
    for _ in 0..10_000 {
        if let Step::Ended(e) = run.step(s, TurnHost::Frame, source) {
            return e;
        }
    }
    panic!("the run did not end");
}

fn poisoned(n: usize, at: &[usize]) -> Src {
    let mut src = Src::masters(n, 0);
    for i in at {
        src.masters[*i].poison = true;
    }
    src
}

fn photo_of(s: &Session, src: &Src, master: i64) -> PhotoId {
    let path = &src.masters.iter().find(|m| m.id == master).unwrap().path;
    s.catalog.photos().find(|p| matches!(&p.source, lcc_catalog::Source::File { path: q } if q == path)).unwrap().id
}

/// Step until the import stands at the start of `phase`.
fn to_phase(s: &mut Session, run: &mut Run, synth: &mut Synth, phase: Phase) {
    while s.catalog.import(run.import()).is_none_or(|r| r.header.cursor.phase() != phase) {
        assert!(!matches!(run.step(s, TurnHost::Frame, synth), Step::Ended(_)));
    }
}

#[test]
fn a_photo_of_a_stack_deleted_while_the_import_waits_is_no_rejected_record() {
    let src = Src::small();
    let (_dir, mut s) = library("held-stack", &src, &Before::default());
    let mut run = s.begin_import(begin_source(false), RunOptions::default()).unwrap();
    let mut synth = Synth::new(src.clone());
    to_phase(&mut s, &mut run, &mut synth, Phase::Stacks);
    s.selection = crate::Selection::single(PhotoId(1));
    s.begin_interaction("drag").unwrap();
    assert_eq!(run.step(&mut s, TurnHost::Frame, &mut synth), Step::Waits(Wait::Interaction));
    s.end_interaction().unwrap();
    // (a photo of the stack of 40, 50 and 60, which still is one without it)
    let gone = photo_of(&s, &src, 60);
    s.commit("user", s.catalog.delete_photos_permanently_ops(&[gone])).unwrap();
    let ended = finish(&mut s, &mut run, &mut synth);
    assert_eq!((ended.end, ended.rejected), (End::Complete, None));
    let mut sizes: Vec<usize> = s.catalog.stacks().map(|k| k.photos.len()).collect();
    sizes.sort_unstable();
    assert_eq!(sizes, [2, 2]);
}

#[test]
fn a_user_who_edits_a_photo_of_the_chunk_after_every_wait_does_not_fail_the_import() {
    let src = Src::masters(6, 0);
    let before = Before { masters: src.masters.iter().map(|m| (m.id, Was::Different)).collect(), existing_album: None };
    let (_dir, mut s) = library("held-edits", &src, &before);
    let victim = photo_of(&s, &src, 30);
    let mut run = s.begin_import(begin_source(true), RunOptions::default()).unwrap();
    let mut synth = Synth::new(src.clone());
    s.selection = crate::Selection::single(victim);
    for n in 0..=MAX_REPLANS + 1 {
        s.begin_interaction("drag").unwrap();
        for _ in 0..2 {
            assert!(!matches!(run.step(&mut s, TurnHost::Frame, &mut synth), Step::Ended(_)), "edit {n}");
        }
        s.end_interaction().unwrap();
        s.commit("edit", Op::SetRating { id: victim, rating: (n % 6) as u8 }).unwrap();
    }
    assert!(synth.seen.asks.is_empty(), "nothing is planned while the turn could not run");
    assert_eq!(finish(&mut s, &mut run, &mut synth).end, End::Complete);
    assert_eq!(canonical(&s.catalog), expected(&src, &before, true, &no_left_out()));
}

#[test]
fn a_maker_that_hands_over_a_refused_record_twice_ends_the_import_and_does_not_loop() {
    let src = poisoned(4, &[2]);
    let (_dir, mut s) = library("twice", &src, &Before::default());
    let mut run = s.begin_import(begin_source(false), RunOptions { on_rejected: OnRejected::Skip, skip_record: None }).unwrap();
    let mut maker = Changed {
        synth: Synth::new(src),
        change: |_: &Ask<'_>, p: &mut Planned| {
            if let Some(i) = p.units.iter().position(|u| u.source_id == 30) {
                let again = p.units[i].clone();
                p.units.insert(i, again);
            }
        },
    };
    assert_eq!(finish_any(&mut s, &mut run, &mut maker).end, End::Failed(FailKind::Internal));
}

#[test]
fn a_record_left_out_keeps_its_place_when_the_maker_hands_over_the_chunk_without_it() {
    // the two next to each other: the first is skipped, the import stops at the second
    let src = poisoned(10, &[5, 6]);
    let (_dir, mut s) = library("place", &src, &Before::default());
    let (first, second) = (src.masters[5].id, src.masters[6].id);
    let skip = |id: i64| RunOptions { on_rejected: OnRejected::Stop, skip_record: Some(SkipRecord { phase: Phase::Masters, source_id: id }) };
    let without = |src: &Src| Changed {
        synth: Synth::new(src.clone()),
        change: |ask: &Ask<'_>, p: &mut Planned| p.units.retain(|u| !ask.skipped.iter().any(|k| k.source_id == u.source_id)),
    };
    let mut run = s.begin_import(begin_source(false), skip(first)).unwrap();
    let one = finish_any(&mut s, &mut run, &mut without(&src));
    assert_eq!(one.rejected.map(|r| r.source_id), Some(second));
    let id = the_import(&s);
    assert_eq!(s.catalog.import(id).unwrap().header.cursor, Cursor::Masters { after: Some(first) }, "past the record that was left out");
    let mut run = s.continue_import(id, continue_source(false), skip(second)).unwrap();
    let two = finish_any(&mut s, &mut run, &mut without(&src));
    assert_eq!((two.end, two.rejected), (End::Complete, None), "the first stays skipped");
    let rec = s.catalog.import(id).unwrap();
    let skipped: Vec<i64> = rec.chunks.values().flat_map(|c| c.photos.iter()).filter(|r| r.skipped).map(|r| r.source_id).collect();
    assert_eq!(skipped, [first, second], "each once");
}

#[test]
fn an_update_too_large_to_keep_is_counted_once_when_its_chunk_is_made_again() {
    let mut src = poisoned(6, &[4]);
    src.masters[4].title = "refused".into();
    let before = Before { masters: src.masters.iter().filter(|m| m.id != 50).map(|m| (m.id, Was::Different)).collect(), existing_album: None };
    let (_dir, mut s) = library("large-once", &src, &before);
    let big = photo_of(&s, &src, 20);
    let mut meta = s.catalog.photo(big).unwrap().meta.clone();
    meta.caption = "x".repeat(200_000);
    s.commit("big", Op::SetMeta { id: big, meta: Box::new(meta) }).unwrap();
    let mut run = s.begin_import(begin_source(true), RunOptions { on_rejected: OnRejected::Skip, skip_record: None }).unwrap();
    run.set_pack_limits(PackLimits { closes_at: 50_000, unpacked_max: 100_000 });
    let ended = finish(&mut s, &mut run, &mut Synth::new(src));
    assert_eq!((ended.end, ended.counts.skipped, ended.counts.too_large), (End::Complete, 1, 1));
}

#[test]
fn a_chunk_ends_where_the_maker_says_also_past_records_that_need_no_row() {
    let src = Src::masters(5, 0);
    let (_dir, mut s) = library("trailing", &src, &Before::default());
    let mut run = s.begin_import(begin_source(false), RunOptions::default()).unwrap();
    // (nothing is to be done for the last two of them)
    let mut maker = Changed { synth: Synth::new(src), change: |_: &Ask<'_>, p: &mut Planned| p.units.retain(|u| u.source_id <= 30) };
    run.set_chunk_rows(4);
    assert!(matches!(run.step(&mut s, TurnHost::Frame, &mut maker), Step::Progress(Progress::Chunk { units: 3, .. })));
    assert_eq!(s.catalog.import(run.import()).unwrap().header.cursor, Cursor::Masters { after: Some(40) });
}

/// An update that is left out is a row that says so and names the photo: the totals count it, and what hangs on it finds it.
#[test]
fn an_update_that_is_left_out_is_a_skipped_row_of_the_library_s_photo() {
    let mut src = Src::masters(4, 4);
    src.masters[3].poison = true;
    let before = Before { masters: [(40, Was::Different), (10, Was::Same)].into(), existing_album: None };
    let (_dir, mut s) = library("left-out-update", &src, &before);
    let photo = photo_of(&s, &src, 40);
    let was = s.catalog.photo(photo).unwrap().clone();
    let mut run = s.begin_import(begin_source(true), RunOptions { on_rejected: OnRejected::Skip, skip_record: None }).unwrap();
    let ended = finish(&mut s, &mut run, &mut Synth::new(src));
    assert_eq!((ended.end, ended.counts.skipped), (End::Complete, 1));
    let rec = s.catalog.import(ended.import).unwrap();
    let row = rec.chunks.values().flat_map(|c| c.photos.iter()).find(|r| r.source_id == 40).unwrap();
    assert_eq!((row.photo, row.added, row.skipped, row.fp), (Some(photo), false, true, None));
    assert_eq!(s.catalog.photo(photo), Some(&was));
    assert_eq!(s.catalog.photos().filter(|p| p.copy_of == Some(photo)).count(), 1, "its copy came in");
    let totals = crate::lightroom_import::report::Totals::of(&s.catalog, ended.import);
    assert_eq!((totals.skipped, totals.updated, totals.added), (1, 0, 3), "{totals:?}");
}
