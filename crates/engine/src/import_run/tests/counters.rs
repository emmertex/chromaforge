//! The counters of a chunk's exceptions, under the caps of the journal: nothing is lost without being said.

use lcc_catalog::imports::{COUNTER_EXAMPLE_BYTES_MAX, COUNTER_EXAMPLES_MAX, COUNTER_KEYS_MAX, ExceptionKind};

use super::*;
use crate::import_run::bind::{cut_at, exceptions_of};
use crate::import_run::unit::{Count, Unit};

fn unit(counts: Vec<Count>) -> Unit {
    Unit {
        source_id: 1,
        name: "u".into(),
        record: Record::SkippedPhoto { identity: "i".into(), photo: None },
        lines: vec![],
        counts,
        after: Cursor::Masters { after: Some(1) },
    }
}

fn count(field: &str, example: &str) -> Count {
    Count { kind: ExceptionKind::ApplyRejected, field: field.to_string(), example: Some(example.to_string()) }
}

#[test]
fn counts_fold_by_kind_and_field_with_five_examples_cut_at_256_bytes() {
    let long = "é".repeat(200); // 400 bytes: cut at a character boundary, never in the middle of one
    let counts: Vec<Count> = (0..8).map(|k| count("title", &format!("example {k}"))).chain([count("title", &long)]).collect();
    let x = exceptions_of(&[unit(counts)]);
    assert_eq!(x.counters.len(), 1);
    assert_eq!((x.counters[0].count, x.counters[0].examples.len(), x.overflow), (9, COUNTER_EXAMPLES_MAX, 0), "all nine counted, five kept");
    let x = exceptions_of(&[unit(vec![count("a", &long)])]);
    let e = &x.counters[0].examples[0];
    assert!(e.len() <= COUNTER_EXAMPLE_BYTES_MAX && e.len() == 256 && e.chars().all(|c| c == 'é'), "{}", e.len());
    assert!(x.is_well_formed());
    // the cut at every offset of a multi-byte string stays on a boundary
    for max in 0..=12 {
        assert!(cut_at("aé€\u{1F4F7}z", max).len() <= max);
    }
    assert_eq!(cut_at("abc", 10), "abc");
}

#[test]
fn keys_past_the_cap_are_counted_in_the_overflow_and_a_key_that_is_there_still_counts() {
    let counts: Vec<Count> = (0..COUNTER_KEYS_MAX + 5).map(|k| count(&format!("field {k}"), "e")).collect();
    let mut all = counts.clone();
    all.push(count("field 0", "again"));
    all.push(count("field 1004", "past the cap, again"));
    let x = exceptions_of(&[unit(all)]);
    assert_eq!(x.counters.len(), COUNTER_KEYS_MAX, "no key past the cap");
    assert_eq!(x.overflow, 5 + 1, "the five new keys, and the second count of one of them, are in the overflow");
    assert_eq!(x.counters[0].count, 2, "a key that is there counts on");
    assert!(x.is_well_formed());
}
