//! The run of an import ([`super`]): see each module for what it pins.

use std::collections::BTreeSet;

use lcc_catalog::imports::{FailKind, ImportId, ImportStatus};

use super::testkit::*;
use super::*;
use crate::Session;

/// Step until the run is over, with the maker; nothing here waits.
fn finish(s: &mut Session, run: &mut Run, synth: &mut Synth) -> Ended {
    for _ in 0..10_000 {
        if let Step::Ended(e) = run.step(s, TurnHost::Frame, synth) {
            return e;
        }
    }
    panic!("the run did not end");
}

#[test]
fn an_import_of_the_small_source_is_the_library_the_model_says() {
    let src = Src::small();
    let before = Before { masters: [(10, Was::Same), (20, Was::Different)].into(), existing_album: Some(("Existing".into(), vec![30])) };
    let (_dir, mut s) = library("small", &src, &before);
    let mut run = s.begin_import(begin_source(true), RunOptions::default()).unwrap();
    run.set_chunk_rows(5);
    let mut synth = Synth::new(src.clone());
    let ended = finish(&mut s, &mut run, &mut synth);
    assert_eq!(ended.end, End::Complete, "{ended:?}");
    assert_eq!(canonical(&s.catalog), expected(&src, &before, true, &BTreeSet::new()));
    let rec = s.catalog.import(ended.import).unwrap();
    assert_eq!(rec.header.status, ImportStatus::Complete);
    assert!(rec.before.is_empty() && rec.exceptions.is_empty(), "dropped at Complete");
    let _ = (ImportId(0), FailKind::Internal);
}
