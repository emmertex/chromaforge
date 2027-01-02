//! The run of an import ([`super`]). Each file pins one part: the whole import, what happens when it is stopped, a record
//! that the catalog refuses, the refusals, cancel and what a user does between two turns, the exceptions file, and every
//! outcome of a turn.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::AtomicBool;

use lcc_catalog::fault::{self, Action};
use lcc_catalog::imports::{Cursor, FailKind, ImportId, ImportStatus, Phase};
use lcc_catalog::{Catalog, Op, PhotoId};
use serde_json::Value;

use super::testkit::*;
use super::*;
use crate::Session;

/// Step until the run is over (the maker never says "not yet" here unless a test makes it).
pub(super) fn finish(s: &mut Session, run: &mut Run, synth: &mut dyn UnitSource) -> Ended {
    for _ in 0..100_000 {
        if let Step::Ended(e) = run.step(s, TurnHost::Frame, synth) {
            return e;
        }
    }
    panic!("the run did not end");
}

/// A run to its end in a library of its own.
pub(super) struct Whole {
    pub dir: lcc_testkit::TempDir,
    pub s: Session,
    pub ended: Ended,
}

/// A whole import of `src` into the library `before` describes, in chunks of `rows`.
pub(super) fn whole(tag: &str, src: &Src, before: &Before, update_existing: bool, rows: usize, options: RunOptions) -> Whole {
    let (dir, mut s) = library(tag, src, before);
    let mut run = s.begin_import(begin_source(update_existing), options).expect("an import begins");
    run.set_chunk_rows(rows);
    let ended = finish(&mut s, &mut run, &mut Synth::new(src.clone()));
    Whole { dir, s, ended }
}

pub(super) fn the_import(s: &Session) -> ImportId {
    let ids: Vec<ImportId> = s.catalog.imports().keys().copied().collect();
    assert_eq!(ids.len(), 1, "one import in the library: {ids:?}");
    ids[0]
}

/// Every record of a catalog, to compare (not its counters, revision or notes).
#[derive(Debug, PartialEq)]
pub(super) struct Dump {
    photos: Vec<lcc_catalog::Photo>,
    albums: String,
    stacks: String,
}

pub(super) fn dump(cat: &Catalog) -> Dump {
    Dump {
        photos: cat.photos().map(|p| (**p).clone()).collect(),
        albums: format!("{:?}", cat.albums().collect::<Vec<_>>()),
        stacks: format!("{:?}", cat.stacks().collect::<Vec<_>>()),
    }
}

/// A source with a bit of everything, and a library in which some of it already is.
pub(super) fn mixed() -> (Src, Before) {
    let src = Src::small();
    let before = Before {
        masters: [(10, Was::Same), (20, Was::Different), (50, Was::Different), (110, Was::Same)].into(),
        existing_album: Some(("Existing".into(), vec![50])),
    };
    (src, before)
}

/// The library a whole, undisturbed import leaves, and its rows: what every interrupted run must come to.
pub(super) fn uninterrupted(src: &Src, before: &Before, update_existing: bool, rows: usize) -> (Value, Value) {
    let w = whole("ref", src, before, update_existing, rows, RunOptions::default());
    assert_eq!(w.ended.end, End::Complete, "{:?}", w.ended);
    (canonical(&w.s.catalog), self::rows(&w.s.catalog))
}

pub(super) fn no_left_out() -> BTreeSet<(char, i64)> {
    BTreeSet::new()
}

// ---- the passes of the fault points

/// Which passes a sweep takes. A sweep of every pass is some hundred libraries, each saved many times: minutes. The everyday
/// tests take the first, the middle and the last pass of each point; the sweeps of all of them are run by hand (`--ignored`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Sweep {
    Every,
    Some,
}

/// Every pass of every point that was listed, in order, with how often each was passed before.
pub(super) fn numbered(passed: Vec<&'static str>) -> Vec<(&'static str, usize)> {
    let mut seen: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut number = |p| {
        let n = seen.entry(p).or_default();
        *n += 1;
        *n - 1
    };
    passed.into_iter().map(|p| (p, number(p))).collect()
}

/// The passes of `all` that `sweep` takes, each with the ways it fails (a full drive only at the first pass of a point: the
/// same code runs at the later ones).
pub(super) fn faults(all: &[(&'static str, usize)], sweep: Sweep) -> Vec<(&'static str, usize, Action)> {
    let picked = if sweep == Sweep::Every { all.to_vec() } else { first_middle_last(all) };
    let ways = |nth: usize| [Action::Fail, Action::Panic, Action::Full].into_iter().filter(move |a| *a != Action::Full || nth == 0);
    picked.into_iter().flat_map(|(p, nth)| ways(nth).map(move |a| (p, nth, a))).collect()
}

/// The first, the middle and the last pass of each point, each once.
pub(super) fn first_middle_last(all: &[(&'static str, usize)]) -> Vec<(&'static str, usize)> {
    let mut count: BTreeMap<&'static str, usize> = BTreeMap::new();
    for (p, _) in all {
        *count.entry(p).or_default() += 1;
    }
    count.into_iter().flat_map(|(p, n)| BTreeSet::from([0, n / 2, n - 1]).into_iter().map(move |k| (p, k))).collect()
}

// ---- a start over

/// Step a start over until it is over.
pub(super) fn over_finish(s: &mut Session, run: &mut StartOverRun) -> OverEnded {
    for _ in 0..20_000 {
        if let OverStep::Ended(e) = run.step(s, TurnHost::Frame) {
            return e;
        }
    }
    panic!("the start over did not end");
}

/// A whole start over of `id`, confirmed, in turns of `rows`.
pub(super) fn start_over(s: &mut Session, id: ImportId, rows: usize) -> OverEnded {
    let mut run = s.begin_start_over(id, true).expect("a start over begins");
    run.set_turn_rows(rows);
    over_finish(s, &mut run)
}

/// A whole import (every phase), stopped just before it completes, so that its before-images are still there.
pub(super) struct Imported {
    pub dir: lcc_testkit::TempDir,
    pub s: Session,
    pub id: ImportId,
    /// The library before the import.
    pub was: Dump,
    pub canon_was: Value,
    /// The catalog before the import.
    pub was_cat: Catalog,
}

pub(super) fn imported(tag: &str, src: &Src, before: &Before, update_existing: bool, rows: usize) -> Imported {
    imported_with(tag, src, before, update_existing, rows, RunOptions::default())
}

pub(super) fn imported_with(tag: &str, src: &Src, before: &Before, update_existing: bool, rows: usize, options: RunOptions) -> Imported {
    // (how many steps a whole run takes: the last one makes the exceptions file and completes)
    let steps = {
        let (_d, mut s) = library("steps", src, before);
        let mut run = s.begin_import(begin_source(update_existing), options).unwrap();
        run.set_chunk_rows(rows);
        let mut synth = Synth::new(src.clone());
        let mut n = 1;
        while !matches!(run.step(&mut s, TurnHost::Frame, &mut synth), Step::Ended(_)) {
            n += 1;
        }
        n
    };
    let (dir, mut s) = library(tag, src, before);
    let (was, canon_was, was_cat) = (dump(&s.catalog), canonical(&s.catalog), s.catalog.clone());
    let mut run = s.begin_import(begin_source(update_existing), options).unwrap();
    run.set_chunk_rows(rows);
    let mut synth = Synth::new(src.clone());
    for _ in 0..steps - 1 {
        assert!(!matches!(run.step(&mut s, TurnHost::Frame, &mut synth), Step::Ended(_)));
    }
    run.cancel();
    let ended = finish(&mut s, &mut run, &mut synth);
    assert_eq!(ended.end, End::Cancelled, "{ended:?}");
    Imported { dir, s, id: ended.import, was, canon_was, was_cat }
}

/// The photo of source master `id` in the library (the copies of it are not).
pub(super) fn master(s: &Session, src: &Src, id: i64) -> PhotoId {
    let path = &src.masters.iter().find(|m| m.id == id).expect("a master of the source").path;
    s.catalog
        .photos()
        .find(|p| p.copy_of.is_none() && matches!(&p.source, lcc_catalog::Source::File { path: q } if q == path))
        .expect("it is in the library")
        .id
}

/// An import record made by hand over `n` photos of the library (masters 10, 20, ..., all there with another rating and title):
/// each is updated, in one chunk, with its before-image packed in groups of the lengths `sizes` (which add up to `n`). For the
/// shapes that the run itself does not make: a group of 49 in the middle, a group that does not unpack (`garbled`: its index).
pub(super) struct Crafted {
    pub id: ImportId,
    pub was: Dump,
    pub photos: Vec<PhotoId>,
}

/// How a group is made to not unpack.
#[derive(Clone, Copy)]
pub(super) enum Garble {
    /// Its packed bytes are not a compressed stream.
    Bytes,
    /// It unpacks, to the photos it names in another order.
    Ids,
}

pub(super) fn craft_updates(s: &mut Session, src: &Src, sizes: &[usize], garbled: Option<(usize, Garble)>) -> Crafted {
    use lcc_catalog::imports::{BeforeChunk, ChunkRows, ImportBegin, ImportChunk, PhotoRow};
    let photos: Vec<PhotoId> = src.masters.iter().map(|m| master(s, src, m.id)).collect();
    assert_eq!(photos.len(), sizes.iter().sum::<usize>());
    let was = dump(&s.catalog);
    let befores: Vec<lcc_catalog::Photo> = photos.iter().map(|id| (**s.catalog.photo(*id).unwrap()).clone()).collect();
    let merged: Vec<lcc_catalog::Photo> = befores
        .iter()
        .map(|b| {
            let mut m = b.clone();
            m.rating = (b.rating + 1) % 6;
            m.meta.title = "Imported".into();
            m
        })
        .collect();
    let ops: Vec<Op> = merged.iter().map(|m| s.catalog.replace_photo_ops(m.clone()).unwrap()).collect();
    s.commit("craft", Op::Batch { ops }).unwrap();
    let rows = ChunkRows {
        photos: merged
            .iter()
            .enumerate()
            .map(|(i, m)| PhotoRow {
                identity: format!("m{i}"),
                source_id: i as i64,
                photo: Some(m.id),
                added: false,
                skipped: false,
                fp: Some(lcc_catalog::record::fp(m).unwrap()),
            })
            .collect(),
        ..Default::default()
    };
    let mut groups = Vec::new();
    let mut at = 0;
    for (g, len) in sizes.iter().enumerate() {
        let slice: Vec<&lcc_catalog::Photo> = befores[at..at + len].iter().collect();
        let mut group = crate::before_group::pack_group(&slice).unwrap();
        match garbled {
            Some((at, Garble::Bytes)) if at == g => group.packed = lcc_catalog::imports::Packed(vec![1, 2, 3, 4]),
            Some((at, Garble::Ids)) if at == g => group.photos.reverse(),
            _ => {}
        }
        groups.push(group);
        at += len;
    }
    let id = ImportId(0xC0FFEE);
    let chunk = ImportChunk {
        import: id,
        begin: Some(ImportBegin {
            source: "/lr/cat.lrcat".into(),
            source_stamp: stamp(1000),
            update_existing: true,
            started: "2026-12-22T10:00:00".into(),
            labels: None,
        }),
        kind: lcc_catalog::imports::ImportKind::Import,
        cursor: Cursor::Masters { after: Some(1000) },
        rows,
        before: BeforeChunk { groups, albums: Vec::new(), labels: Vec::new() },
        exceptions: Default::default(),
    };
    s.catalog.apply(Op::ImportChunk { chunk: Box::new(chunk) }).unwrap();
    s.checkpoint_now();
    Crafted { id, was, photos }
}

impl Session {
    /// A whole checkpoint of the catalog, as a turn makes it (a chunk is never in the log).
    pub(super) fn checkpoint_now(&mut self) {
        let lib = self.library.as_mut().expect("a library");
        lib.journal.snapshot_with_unlogged(&self.catalog, 1).expect("a checkpoint");
    }
}

/// A copy of a library that is closed (a template made once, opened again for each case).
pub(super) fn copy_of(dir: &lcc_testkit::TempDir, tag: &str) -> lcc_testkit::TempDir {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    fn copy_tree(from: &std::path::Path, to: &std::path::Path) {
        std::fs::create_dir_all(to).unwrap();
        for e in std::fs::read_dir(from).unwrap() {
            let e = e.unwrap();
            let target = to.join(e.file_name());
            if e.file_type().unwrap().is_dir() {
                copy_tree(&e.path(), &target);
            } else {
                std::fs::copy(e.path(), &target).unwrap();
            }
        }
    }
    let to = lcc_testkit::TempDir::new(&format!("ir-copy-{tag}-{}", N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    copy_tree(dir.path(), to.path());
    to
}

impl Imported {
    /// Save and close it: what is left is a template for copies, with what it was before the import to compare with.
    pub(super) fn closed(mut self) -> Template {
        self.s.persist().unwrap();
        drop(self.s);
        Template { dir: self.dir, id: self.id, was: self.was, canon_was: self.canon_was }
    }
}

pub(super) struct Template {
    pub dir: lcc_testkit::TempDir,
    pub id: ImportId,
    pub was: Dump,
    pub canon_was: Value,
}

impl Template {
    /// A copy of the library, opened.
    pub(super) fn open(&self, tag: &str) -> (lcc_testkit::TempDir, Session) {
        let dir = copy_of(&self.dir, tag);
        let s = reopen(&dir);
        (dir, s)
    }
}

/// Go on with a start over that was stopped (or begin it again if the record had not become one), in turns of `rows`.
pub(super) fn go_on(s: &mut Session, id: ImportId, rows: usize) -> OverEnded {
    let over = s.catalog.import(id).expect("the import").header.kind == lcc_catalog::imports::ImportKind::StartOver;
    let mut run = if over { s.continue_start_over(id).expect("it continues") } else { s.begin_start_over(id, true).expect("it begins") };
    run.set_turn_rows(rows);
    over_finish(s, &mut run)
}

mod cancel;
mod counters;
mod exceptions;
mod forget;
mod held;
mod interrupted;
mod lightroom;
mod outcomes;
mod over_counts;
mod over_interrupted;
mod over_refusals;
mod over_run;
mod over_users;
mod refusals;
mod rejected;
mod uninterrupted;
mod users;
