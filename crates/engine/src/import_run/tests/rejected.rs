//! A record that the catalog refuses: found, and stopped at or left out.

use std::cell::RefCell;
use std::rc::Rc;

use super::*;
use crate::import_run::exceptions_file::exceptions_path;

/// How many tries the search makes for a chunk of `n` units whose first bad one is at `bad` (from 0): the first is all of
/// them, then the range between "accepted" and "refused" is halved until they are next to each other.
fn tries_for(n: usize, bad: usize) -> u64 {
    let (mut good, mut refused, mut tries) = (0usize, n, 1u64);
    while refused - good > 1 {
        let mid = good + (refused - good) / 2;
        if mid > bad {
            refused = mid
        } else {
            good = mid
        }
        tries += 1;
    }
    tries
}

/// The lines of an exceptions file, parsed.
fn file_lines(s: &Session, import: ImportId) -> Vec<Value> {
    let path = exceptions_path(s.catalog_dir().unwrap(), import);
    std::fs::read_to_string(&path).unwrap_or_default().lines().map(|l| serde_json::from_str(l).expect("a line is JSON")).collect()
}

fn poisoned(n: usize, at: &[usize]) -> Src {
    let mut src = Src::masters(n, 0);
    for i in at {
        src.masters[*i].poison = true;
    }
    src
}

fn left_out_masters(src: &Src, at: &[usize]) -> BTreeSet<(char, i64)> {
    at.iter().map(|i| ('m', src.masters[*i].id)).collect()
}

fn stop_then(src: &Src, rows: usize, continue_with: RunOptions, update: bool) -> (lcc_testkit::TempDir, Session, Ended, Ended) {
    let (dir, mut s) = library("stop", src, &Before::default());
    let mut run = s.begin_import(begin_source(update), RunOptions::default()).unwrap();
    run.set_chunk_rows(rows);
    let first = finish(&mut s, &mut run, &mut Synth::new(src.clone()));
    let id = the_import(&s);
    let mut run = s.continue_import(id, continue_source(update), continue_with).unwrap();
    run.set_chunk_rows(rows);
    let second = finish(&mut s, &mut run, &mut Synth::new(src.clone()));
    (dir, s, first, second)
}

#[test]
fn a_rejected_add_first_middle_or_last_of_a_chunk_stops_the_import_after_the_shorter_chunk() {
    for at in [0usize, 4, 9] {
        let src = poisoned(10, &[at]);
        let (_dir, mut s) = library(&format!("stop-{at}"), &src, &Before::default());
        let mut run = s.begin_import(begin_source(false), RunOptions::default()).unwrap();
        run.set_chunk_rows(10);
        let ended = finish(&mut s, &mut run, &mut Synth::new(src.clone()));
        let bad = src.masters[at].clone();
        assert_eq!(ended.end, End::Failed(FailKind::RecordRejected), "{at}");
        let r = ended.rejected.clone().expect("the record is named");
        assert_eq!((r.phase, r.source_id, r.name.as_str()), (Phase::Masters, bad.id, &*format!("m{:04}.cr3", bad.id / 10)));
        assert!(!r.reason.is_empty());
        assert_eq!(ended.status, StatusWritten::Written);
        assert_eq!(ended.counts.tries, tries_for(10, at), "{at}: the number of tries");
        let id = the_import(&s);
        let rec = s.catalog.import(id).unwrap();
        assert_eq!(rec.header.status, ImportStatus::Failed(FailKind::RecordRejected));
        // the rows before the record are a chunk of their own; the record and what follows are not in the library
        assert_eq!(s.catalog.len(), 1 + at, "{at}");
        let want_cursor = if at == 0 { Cursor::Masters { after: None } } else { Cursor::Masters { after: Some(src.masters[at - 1].id) } };
        assert_eq!(rec.header.cursor, want_cursor, "the next Continue starts at the record");
        assert_eq!(rec.chunks.values().map(|c| c.len()).sum::<usize>(), at);
        assert!(s.catalog.photos().all(|p| p.file_name != format!("m{:04}.cr3", bad.id / 10)));
    }
}

#[test]
fn skip_record_with_the_right_record_skips_it_and_the_import_completes() {
    let at = [4usize];
    let src = poisoned(10, &at);
    let skip = RunOptions { on_rejected: OnRejected::Stop, skip_record: Some(SkipRecord { phase: Phase::Masters, source_id: src.masters[4].id }) };
    let (_dir, s, first, second) = stop_then(&src, 10, skip, false);
    assert_eq!(first.end, End::Failed(FailKind::RecordRejected));
    assert_eq!(second.end, End::Complete, "{second:?}");
    assert_eq!(second.counts.skipped, 1);
    assert_eq!(canonical(&s.catalog), expected(&src, &Before::default(), false, &left_out_masters(&src, &at)));
    let rec = s.catalog.import(second.import).unwrap();
    let row = rec.chunks.values().flat_map(|c| c.photos.iter()).find(|r| r.source_id == src.masters[4].id).unwrap();
    assert_eq!((row.skipped, row.added, row.photo, row.fp), (true, false, None, None), "a skipped row");
    // and the exceptions file, written before Complete, says why
    let lines = file_lines(&s, second.import);
    let l = lines.iter().find(|l| l["type"] == "exception").expect("a line");
    assert_eq!((l["kind"].as_str(), l["sourceId"].as_i64()), (Some("applyRejected"), Some(src.masters[4].id)));
    assert!(l["reason"].as_str().is_some_and(|r| !r.is_empty()));
}

#[test]
fn skip_record_with_another_record_stops_again_at_the_same_one() {
    let src = poisoned(10, &[4]);
    let other = RunOptions { on_rejected: OnRejected::Stop, skip_record: Some(SkipRecord { phase: Phase::Masters, source_id: src.masters[2].id }) };
    let (_dir, s, first, second) = stop_then(&src, 10, other, false);
    assert_eq!(second.end, End::Failed(FailKind::RecordRejected));
    assert_eq!(first.rejected, second.rejected, "named again, as after a restart");
    assert_eq!(s.catalog.len(), 1 + 4, "nothing was skipped, and the rows before it are there once");
}

#[test]
fn skip_record_for_a_record_that_is_no_longer_refused_imports_it() {
    let mut src = poisoned(10, &[4]);
    let (dir, mut s) = library("fixed", &src, &Before::default());
    let mut run = s.begin_import(begin_source(false), RunOptions::default()).unwrap();
    run.set_chunk_rows(10);
    let first = finish(&mut s, &mut run, &mut Synth::new(src.clone()));
    assert_eq!(first.end, End::Failed(FailKind::RecordRejected));
    // the source is as it was, now without the fault
    src.masters[4].poison = false;
    let id = the_import(&s);
    let opt = RunOptions { on_rejected: OnRejected::Stop, skip_record: Some(SkipRecord { phase: Phase::Masters, source_id: src.masters[4].id }) };
    let mut run = s.continue_import(id, continue_source(false), opt).unwrap();
    run.set_chunk_rows(10);
    let second = finish(&mut s, &mut run, &mut Synth::new(src.clone()));
    assert_eq!(second.end, End::Complete);
    assert_eq!(second.counts.skipped, 0, "it was tried again, and went in");
    assert_eq!(canonical(&s.catalog), expected(&src, &Before::default(), false, &no_left_out()));
    drop(dir);
}

#[test]
fn two_rejected_records_in_one_chunk_are_found_one_after_the_other_and_each_costs_its_tries() {
    let at = [2usize, 6];
    let src = poisoned(10, &at);
    // leave out
    let skip = RunOptions { on_rejected: OnRejected::Skip, skip_record: None };
    let w = whole("two-skip", &src, &Before::default(), false, 10, skip);
    assert_eq!(w.ended.end, End::Complete, "{:?}", w.ended);
    assert_eq!(w.ended.counts.skipped, 2);
    assert_eq!(w.ended.counts.tries, tries_for(10, 2) + tries_for(10, 6));
    assert_eq!(canonical(&w.s.catalog), expected(&src, &Before::default(), false, &left_out_masters(&src, &at)));
    let rec = w.s.catalog.import(w.ended.import).unwrap();
    assert_eq!(rec.chunks.values().flat_map(|c| c.photos.iter()).filter(|r| r.skipped).count(), 2);
    assert_eq!(file_lines(&w.s, w.ended.import).iter().filter(|l| l["type"] == "exception").count(), 2);
    // stop: the first is named, then the second, and the first stays skipped
    let (dir, mut s) = library("two-stop", &src, &Before::default());
    let mut run = s.begin_import(begin_source(false), RunOptions::default()).unwrap();
    run.set_chunk_rows(10);
    let one = finish(&mut s, &mut run, &mut Synth::new(src.clone()));
    assert_eq!(one.rejected.as_ref().map(|r| r.source_id), Some(src.masters[2].id));
    let id = the_import(&s);
    let opt = |i: usize| RunOptions {
        on_rejected: OnRejected::Stop,
        skip_record: Some(SkipRecord { phase: Phase::Masters, source_id: src.masters[i].id }),
    };
    let mut run = s.continue_import(id, continue_source(false), opt(2)).unwrap();
    run.set_chunk_rows(10);
    let two = finish(&mut s, &mut run, &mut Synth::new(src.clone()));
    assert_eq!(two.rejected.as_ref().map(|r| r.source_id), Some(src.masters[6].id), "{two:?}");
    let mut run = s.continue_import(id, continue_source(false), opt(6)).unwrap();
    run.set_chunk_rows(10);
    let three = finish(&mut s, &mut run, &mut Synth::new(src.clone()));
    assert_eq!(three.end, End::Complete);
    assert_eq!(canonical(&s.catalog), expected(&src, &Before::default(), false, &left_out_masters(&src, &at)));
    drop(dir);
}

#[test]
fn a_full_chunk_takes_at_most_13_tries_and_every_try_leaves_every_record_as_it_was() {
    let n = CHUNK_ROWS;
    let at = [1234usize];
    let src = poisoned(n, &at);
    let (_dir, mut s) = library("tries", &src, &Before::default());
    let base: Rc<RefCell<Option<Dump>>> = Rc::default();
    let seen = Rc::new(RefCell::new(0u64));
    let mut run = s.begin_import(begin_source(false), RunOptions { on_rejected: OnRejected::Skip, skip_record: None }).unwrap();
    let (b1, b2, n2) = (base.clone(), base.clone(), seen.clone());
    run.set_try_hook(Box::new(move |s, _| {
        *n2.borrow_mut() += 1;
        assert_eq!(&dump(&s.catalog), b2.borrow().as_ref().unwrap(), "a try changed a record");
    }));
    let mut synth = Synth::new(src.clone());
    synth.on_ask = Some(Box::new(move |p| *b1.borrow_mut() = Some(dump(p.catalog()))));
    let ended = finish(&mut s, &mut run, &mut synth);
    assert_eq!(ended.end, End::Complete, "{:?}", ended.end);
    assert_eq!(ended.counts.tries, tries_for(n, at[0]));
    assert!(ended.counts.tries <= 13);
    assert_eq!(*seen.borrow(), ended.counts.tries, "the hook saw every try");
    assert_eq!(s.catalog.len(), n, "the user's photo and all but the one");
}

#[test]
fn the_search_leaves_no_trace_in_the_session() {
    let src = poisoned(10, &[7]);
    let (_dir, mut s) = library("trace", &src, &Before::default());
    s.commit("user", Op::SetRating { id: PhotoId(1), rating: 3 }).unwrap();
    s.persist().unwrap();
    let undo = s.undo.len();
    s.selection = crate::Selection::single(PhotoId(1));
    let pending = s.pending_log.len();
    let mut run = s.begin_import(begin_source(false), RunOptions::default()).unwrap();
    run.set_chunk_rows(10);
    // one step: the plan, the refusal and the search; nothing landed
    assert_eq!(
        run.step(&mut s, TurnHost::Frame, &mut Synth::new(src)),
        Step::Progress(Progress::Searched { tries: tries_for(10, 7) as u32, skipped: false })
    );
    assert_eq!(s.undo.len(), undo, "no undo step made or cleared");
    assert_eq!(s.pending_log.len(), pending, "nothing queued for the log");
    assert_eq!(s.selection.ids, vec![PhotoId(1)]);
    assert!(!s.is_torn());
}

// ---- every phase

/// A whole import of `src` that leaves out what the catalog refuses; the file's lines name each.
fn skipping(tag: &str, src: &Src, before: &Before, update: bool) -> Whole {
    whole(tag, src, before, update, 50, RunOptions { on_rejected: OnRejected::Skip, skip_record: None })
}

#[test]
fn a_rejected_copy_collection_set_member_list_stack_and_update_is_left_out_in_each_phase() {
    let (base, before) = mixed();
    let stop_here = |tag: &str, f: &dyn Fn(&mut Src), left_out: &[(char, i64)], phase: Phase| {
        let mut src = base.clone();
        f(&mut src);
        let want = expected(&src, &before, true, &left_out.iter().copied().collect());
        let w = skipping(tag, &src, &before, true);
        assert_eq!(w.ended.end, End::Complete, "{tag}: {:?}", w.ended);
        assert_eq!(canonical(&w.s.catalog), want, "{tag}");
        assert_eq!(w.ended.counts.skipped, 1, "{tag}");
        let lines = file_lines(&w.s, w.ended.import);
        assert_eq!(lines.iter().filter(|l| l["type"] == "exception" && l["kind"] == "applyRejected").count(), 1, "{tag}: {lines:?}");
        // and in stop mode the record is named with its phase
        let stopped = whole(&format!("{tag}-stop"), &src, &before, true, 50, RunOptions::default());
        assert_eq!(stopped.ended.end, End::Failed(FailKind::RecordRejected), "{tag}");
        assert_eq!(stopped.ended.rejected.as_ref().map(|r| r.phase), Some(phase), "{tag}");
        w
    };
    // a new master whose add is refused: its copy goes with it (and nothing else changes)
    let w = stop_here("add", &|s| s.master_mut(40).poison = true, &[('m', 40), ('c', 4001)], Phase::Masters);
    assert!(w.ended.counts.chunks > 0);
    // an update that is refused: the user's record stays, and its row is bound, with no before-image
    let w = stop_here("update", &|s| s.master_mut(20).poison = true, &[('m', 20)], Phase::Masters);
    let rec = w.s.catalog.import(w.ended.import).unwrap();
    let row = rec.chunks.values().flat_map(|c| c.photos.iter()).find(|r| r.source_id == 20).unwrap();
    assert_eq!((row.skipped, row.added, row.fp.is_none(), row.photo.is_some()), (false, false, true, true));
    stop_here("copy", &|s| s.copies[0].poison = true, &[('c', 4001)], Phase::Copies);
    stop_here("collection", &|s| s.colls[2].poison = true, &[('a', 3)], Phase::Albums);
    // a set that is refused: its collection is made with no parent
    stop_here("set", &|s| s.colls[0].poison = true, &[('a', 1)], Phase::Albums);
    // members given to a set: the catalog refuses the list
    stop_here("members", &|s| s.colls[0].members = vec![10, 20], &[], Phase::Albums);
    stop_here("stack", &|s| s.stacks[1].poison = true, &[('s', 2)], Phase::Stacks);
}

#[test]
fn what_hangs_on_a_skipped_master_is_the_makers_to_leave_out_and_it_is_told_by_the_rows() {
    // a master that is left out takes its copy with it: a skipped row of its own and a line of its own kind
    let mut src = Src::masters(8, 4);
    src.master_mut(40).poison = true;
    let w = skipping("master-copy", &src, &Before::default(), false);
    assert_eq!(w.ended.end, End::Complete);
    let rec = w.s.catalog.import(w.ended.import).unwrap();
    let copy = rec.chunks.values().flat_map(|c| c.photos.iter()).find(|r| r.source_id == 4001).unwrap();
    assert_eq!((copy.skipped, copy.photo), (true, None));
    assert_eq!(file_lines(&w.s, w.ended.import).iter().filter(|l| l["kind"] == "masterSkipped").count(), 1);
}

// ---- a tear, and a fault in the chunk's own record

#[test]
fn a_tear_in_a_try_or_between_a_try_and_its_inverse_is_a_torn_catalog_nothing_is_written_and_a_continue_finishes() {
    for (point, action) in [("search.try", Action::Panic), ("search.inverse", Action::Panic), ("search.inverse", Action::Fail)] {
        let src = poisoned(10, &[7]);
        let (dir, mut s) = library(&format!("tear-{point}-{action:?}"), &src, &Before::default());
        let mut run = s.begin_import(begin_source(false), RunOptions::default()).unwrap();
        run.set_chunk_rows(5);
        let mut synth = Synth::new(src.clone());
        // the first chunk lands; the second is refused and searched
        assert!(matches!(run.step(&mut s, TurnHost::Frame, &mut synth), Step::Progress(Progress::Chunk { .. })));
        let landed = dump(&s.catalog);
        fault::arm_point(point, 0, action);
        let ended = finish(&mut s, &mut run, &mut synth);
        fault::disarm_points();
        let End::Torn(t) = &ended.end else { panic!("{point} {action:?}: {ended:?}") };
        assert_eq!(
            (ended.status, t.landed, t.reopened),
            (StatusWritten::NotWritten, false, Some(crate::torn::TornEnd::Reopened)),
            "{point} {action:?}"
        );
        assert_eq!(dump(&s.catalog), landed, "{point} {action:?}: the library was opened again, with what landed");
        assert_eq!(s.unfinished_imports().iter().map(|b| b.state).collect::<Vec<_>>(), [ImportState::Interrupted]);
        assert_eq!(the_import(&s), ended.import);
        let id = the_import(&s);
        let opt = RunOptions { on_rejected: OnRejected::Skip, skip_record: None };
        let mut run = s.continue_import(id, continue_source(false), opt).unwrap();
        run.set_chunk_rows(5);
        let again = finish(&mut s, &mut run, &mut Synth::new(src.clone()));
        assert_eq!(again.end, End::Complete, "{point} {action:?}: {again:?}");
        assert_eq!(canonical(&s.catalog), expected(&src, &Before::default(), false, &left_out_masters(&src, &[7])));
        drop(dir);
    }
}

#[test]
fn a_batch_that_cannot_be_taken_back_is_a_torn_catalog_and_the_search_does_not_run() {
    let src = poisoned(10, &[7]);
    let (_dir, mut s) = library("rollback", &src, &Before::default());
    let mut run = s.begin_import(begin_source(false), RunOptions::default()).unwrap();
    run.set_chunk_rows(10);
    fault::arm(fault::Fault::RollbackFails);
    let ended = finish(&mut s, &mut run, &mut Synth::new(src));
    fault::disarm();
    assert!(matches!(ended.end, End::Torn(_)), "{ended:?}");
    assert_eq!((ended.status, ended.counts.tries), (StatusWritten::NotWritten, 0));
    assert!(s.catalog.imports().is_empty(), "nothing of it was written");
}

#[test]
fn a_chunk_that_fails_while_every_prefix_of_its_units_passes_is_an_internal_failure() {
    let src = Src::masters(6, 0);
    let (_dir, mut s) = library("itself", &src, &Before::default());
    let mut run = s.begin_import(begin_source(false), RunOptions { on_rejected: OnRejected::Skip, skip_record: None }).unwrap();
    let mut synth = Synth::new(src);
    synth.corrupt_cursor = true;
    let ended = finish(&mut s, &mut run, &mut synth);
    assert_eq!(ended.end, End::Failed(FailKind::Internal), "{ended:?}");
    assert_eq!((ended.counts.tries, ended.counts.skipped), (1, 0), "all the units are tried once, and nothing is left out");
    assert_eq!(s.catalog.len(), 1, "nothing landed");
}

#[test]
fn updates_before_a_rejected_record_are_committed_with_their_before_images_in_the_shorter_chunk() {
    // (a batch that is refused and taken back leaves every photo it replaced as a new `Arc`: the units are pointed at them again)
    let mut src = Src::masters(6, 0);
    src.master_mut(40).poison = true;
    let before =
        Before { masters: [(10, Was::Different), (20, Was::Different), (30, Was::Different), (50, Was::Different)].into(), existing_album: None };
    let (_dir, mut s) = library("updates-then-bad", &src, &before);
    let old = dump(&s.catalog);
    let mut run = s.begin_import(begin_source(true), RunOptions::default()).unwrap();
    let ended = finish(&mut s, &mut run, &mut Synth::new(src.clone()));
    assert_eq!(ended.end, End::Failed(FailKind::RecordRejected), "{ended:?}");
    assert_eq!(ended.counts.replans, 0, "not stale: the same records, in new Arcs");
    let rec = s.catalog.import(ended.import).unwrap();
    assert_eq!(rec.chunks.values().map(|c| c.len()).sum::<usize>(), 3, "masters 10, 20 and 30");
    let kept: Vec<_> = rec.before.values().flat_map(|b| b.groups.iter()).flat_map(|g| crate::before_group::unpack_group(g).unwrap()).collect();
    assert_eq!(kept.len(), 3);
    for p in &kept {
        assert_eq!(Some(p), old.photos.iter().find(|o| o.id == p.id), "the record as it was");
    }
    // the update of master 50, after the rejected record, was not made
    let fifty = s.catalog.photos().find(|p| p.file_name == "m0005.cr3").unwrap();
    assert_eq!(fifty.meta.title, "User's title");
}

#[test]
fn a_photo_dropped_from_a_middle_group_leaves_its_group_packed_again_and_the_chunk_findable_by_index() {
    // 120 updates: groups of 50, 50 and 20; the record at position 70 is refused
    let mut src = Src::masters(120, 0);
    src.masters[70].poison = true;
    let before = Before { masters: src.masters.iter().map(|m| (m.id, Was::Different)).collect(), existing_album: None };
    // stop: the 70 before it are a chunk of their own; the second group loses 30 photos and is packed again, the third goes
    let (_dir, mut s) = library("dropped-stop", &src, &before);
    let old = dump(&s.catalog);
    let mut run = s.begin_import(begin_source(true), RunOptions::default()).unwrap();
    let ended = finish(&mut s, &mut run, &mut Synth::new(src.clone()));
    assert_eq!(ended.end, End::Failed(FailKind::RecordRejected));
    let b = s.catalog.import(ended.import).unwrap().before[&0].clone();
    assert_eq!(b.groups.iter().map(|g| g.photos.len()).collect::<Vec<_>>(), [50, 20]);
    assert_eq!((b.photo_count(), b.is_well_formed()), (70, true));
    // by index, adding up the lengths of the groups: the 60th is the 61st photo, whatever the groups hold
    for index in [0u64, 49, 50, 60, 69] {
        let (g, at) = b.locate(index).unwrap();
        let rec = crate::before_group::unpack_group(&b.groups[g]).unwrap().remove(at);
        let want = s.catalog.import(ended.import).unwrap().chunks[&0].photos[index as usize].photo.unwrap();
        assert_eq!(rec.id, want, "index {index}");
        assert_eq!(Some(&rec), old.photos.iter().find(|p| p.id == want), "the record as it was");
    }
    assert_eq!(b.locate(70), None);
    // skip: the record is replaced by a bound row and the groups are made again from what is left
    let (_dir, mut s) = library("dropped-skip", &src, &before);
    let mut run = s.begin_import(begin_source(true), RunOptions { on_rejected: OnRejected::Skip, skip_record: None }).unwrap();
    let mut synth = Synth::new(src);
    assert_eq!(run.step(&mut s, TurnHost::Frame, &mut synth), Step::Progress(Progress::Searched { tries: tries_for(120, 70) as u32, skipped: true }));
    assert!(matches!(run.step(&mut s, TurnHost::Frame, &mut synth), Step::Progress(Progress::Chunk { units: 120, .. })));
    let b = s.catalog.import(run.import()).unwrap().before[&0].clone();
    assert_eq!((b.photo_count(), b.is_well_formed()), (119, true));
    assert!(b.groups.iter().all(|g| g.photos.len() <= 50));
}
