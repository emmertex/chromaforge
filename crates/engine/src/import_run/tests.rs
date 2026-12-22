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
pub(super) fn finish(s: &mut Session, run: &mut Run, synth: &mut Synth) -> Ended {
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

// ---- a start over

/// Step a start over until it is over.
pub(super) fn over_finish(s: &mut Session, run: &mut StartOverRun) -> OverEnded {
    for _ in 0..100_000 {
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
    pub src: Src,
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
    let (was, canon_was) = (dump(&s.catalog), canonical(&s.catalog));
    let mut run = s.begin_import(begin_source(update_existing), options).unwrap();
    run.set_chunk_rows(rows);
    let mut synth = Synth::new(src.clone());
    for _ in 0..steps - 1 {
        assert!(!matches!(run.step(&mut s, TurnHost::Frame, &mut synth), Step::Ended(_)));
    }
    run.cancel();
    let ended = finish(&mut s, &mut run, &mut synth);
    assert_eq!(ended.end, End::Cancelled, "{ended:?}");
    Imported { dir, s, id: ended.import, was, canon_was, src: src.clone() }
}

/// The photo of source master `id` in the library (the copies of it are not).
pub(super) fn master(s: &Session, src: &Src, id: i64) -> PhotoId {
    let path = &src.masters.iter().find(|m| m.id == id).expect("a master of the source").path;
    s.catalog.photos().find(|p| p.copy_of.is_none() && matches!(&p.source, lcc_catalog::Source::File { path: q } if q == path)).expect("it is in the library").id
}

mod cancel;
mod counters;
mod exceptions;
mod held;
mod interrupted;
mod outcomes;
mod over_counts;
mod over_interrupted;
mod over_refusals;
mod over_run;
mod over_users;
mod forget;
mod refusals;
mod rejected;
mod uninterrupted;
mod users;
