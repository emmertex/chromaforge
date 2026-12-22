//! The run of an import ([`super`]). Each file pins one part: the whole import, what happens when it is stopped, a record
//! that the catalog refuses, the refusals, cancel and what a user does between two turns, the exceptions file, and every
//! outcome of a turn.

use std::collections::{BTreeMap, BTreeSet};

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
    let before = Before { masters: [(10, Was::Same), (20, Was::Different), (50, Was::Different), (110, Was::Same)].into(), existing_album: Some(("Existing".into(), vec![50])) };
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

pub(super) fn phase_cursor(s: &Session, import: ImportId) -> Cursor {
    s.catalog.import(import).expect("the import").header.cursor
}

mod cancel;
mod exceptions;
mod interrupted;
mod outcomes;
mod refusals;
mod rejected;
mod uninterrupted;
mod users;
