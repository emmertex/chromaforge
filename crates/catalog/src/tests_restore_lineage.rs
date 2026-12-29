//! The matrix of how a library's history and a backup's are related, and the trim point T it gives.

use crate::lineage::{Epoch, Lineage};
use crate::restore_lineage::{Outcome, Side, assess};

fn chain(epochs: &[(char, Option<u64>)]) -> Lineage {
    Lineage { epochs: epochs.iter().map(|(c, f)| Epoch { id: c.to_string().repeat(32), fork_at: *f }).collect(), high_water: 0 }
}

fn side<'a>(chain: Option<&'a Lineage>, id: Option<&'a str>, next: Option<u64>) -> Side<'a> {
    Side { chain, library_id: id, next_photo: next }
}

#[test]
fn two_chains_with_an_epoch_in_common_are_consistent_and_t_is_the_smaller_limit() {
    // the library and the backup are both still in epoch a: each limit is its own counter
    let (lib, bk) = (chain(&[('a', None)]), chain(&[('a', None)]));
    let a = assess(&side(Some(&lib), Some("L"), Some(1700)), &side(Some(&bk), Some("L"), Some(1500)));
    assert_eq!((a.outcome, a.trim_point, a.library_ids_differ), (Outcome::Consistent, Some(1500), false));
    // the library's counter below the backup's (it was restored older, then grew less): the library's
    let a = assess(&side(Some(&lib), Some("L"), Some(900)), &side(Some(&bk), Some("L"), Some(1500)));
    assert_eq!(a.trim_point, Some(900));

    // the worked case of the spec: B2 at 1500; the library restored B1 (1000) and imported 700 photos (1000-1699): the
    // library's chain has gone on past a, closed at 1000; the backup B2 is still in a
    let lib = chain(&[('a', Some(1000)), ('b', None)]);
    let b2 = chain(&[('a', None)]);
    let a = assess(&side(Some(&lib), Some("L"), Some(1700)), &side(Some(&b2), Some("L"), Some(1500)));
    assert_eq!((a.outcome, a.trim_point), (Outcome::Consistent, Some(1000)), "T = min(1000, 1500)");

    // the other way: the backup's chain went on, closed lower than the library's counter
    let lib = chain(&[('a', None)]);
    let bk = chain(&[('a', Some(400)), ('c', None)]);
    assert_eq!(assess(&side(Some(&lib), None, Some(900)), &side(Some(&bk), None, Some(1200))).trim_point, Some(400));
}

#[test]
fn a_backup_that_is_a_strict_prefix_of_the_library_or_the_reverse_shares_what_it_shares() {
    let long = chain(&[('a', Some(100)), ('b', Some(300)), ('c', None)]);
    let short = chain(&[('a', Some(100)), ('b', None)]);
    // common prefix is a, b; the long chain goes on past b (closed at 300), the short is in b (its counter 250)
    let a = assess(&side(Some(&long), None, Some(900)), &side(Some(&short), None, Some(250)));
    assert_eq!((a.outcome, a.trim_point), (Outcome::Consistent, Some(250)));
    let a = assess(&side(Some(&short), None, Some(250)), &side(Some(&long), None, Some(900)));
    assert_eq!((a.outcome, a.trim_point), (Outcome::Consistent, Some(250)));
}

#[test]
fn chains_with_no_epoch_in_common_are_contradicted_whatever_the_ids_say() {
    let (x, y) = (chain(&[('a', None)]), chain(&[('b', None)]));
    let a = assess(&side(Some(&x), Some("L"), Some(10)), &side(Some(&y), Some("L"), Some(20)));
    assert_eq!((a.outcome, a.trim_point), (Outcome::Contradicted, Some(20)));
    // two chains whose first epochs differ share nothing even if a later id repeats
    let (x, y) = (chain(&[('a', Some(5)), ('c', None)]), chain(&[('b', Some(5)), ('c', None)]));
    assert_eq!(assess(&side(Some(&x), None, Some(10)), &side(Some(&y), None, Some(20))).outcome, Outcome::Contradicted);
}

#[test]
fn a_missing_chain_is_none_never_no_common_epoch_and_the_library_ids_decide() {
    let bk = chain(&[('a', None)]);
    // a backup with no chain (legacy), the same library: unproven, T the backup's counter
    let a = assess(&side(Some(&bk), Some("L"), Some(900)), &side(None, Some("L"), Some(500)));
    assert_eq!((a.outcome, a.trim_point), (Outcome::Unproven, Some(500)));
    // an id on one side only is not a difference
    assert_eq!(assess(&side(Some(&bk), Some("L"), Some(900)), &side(None, None, Some(500))).outcome, Outcome::Unproven);
    // different ids, chain on one side or on neither: contradicted
    assert_eq!(assess(&side(Some(&bk), Some("L"), Some(900)), &side(None, Some("M"), Some(500))).outcome, Outcome::Contradicted);
    assert_eq!(assess(&side(None, Some("L"), Some(900)), &side(Some(&bk), Some("M"), Some(500))).outcome, Outcome::Contradicted);
    assert_eq!(assess(&side(None, Some("L"), Some(900)), &side(None, Some("M"), Some(500))).outcome, Outcome::Contradicted);
    assert_eq!(assess(&side(None, Some("L"), Some(900)), &side(None, Some("L"), Some(500))).outcome, Outcome::Unproven);
    // chains that agree and ids that differ: consistent, with the difference said
    let a = assess(&side(Some(&bk), Some("L"), Some(900)), &side(Some(&bk), Some("M"), Some(500)));
    assert_eq!((a.outcome, a.library_ids_differ), (Outcome::Consistent, true));
}

/// A counter that is not known: the library's is no limit, the backup's leaves T undefined, never 0 and never dropping all.
#[test]
fn an_unknown_counter_gives_no_limit_or_no_t_never_zero() {
    let (lib, bk) = (chain(&[('a', None)]), chain(&[('a', None)]));
    assert_eq!(assess(&side(Some(&lib), None, None), &side(Some(&bk), None, Some(500))).trim_point, Some(500), "the library's counter unreadable");
    assert_eq!(assess(&side(Some(&lib), None, Some(900)), &side(Some(&bk), None, None)).trim_point, None, "a v3 backup");
    assert_eq!(assess(&side(None, None, Some(900)), &side(None, None, None)).trim_point, None);
    // a backup chain that closed its epoch before the shared one's end gives a T without needing the counter
    let went_on = chain(&[('a', Some(400)), ('c', None)]);
    assert_eq!(assess(&side(Some(&lib), None, Some(900)), &side(Some(&went_on), None, None)).trim_point, Some(400));
}

/// T at the edges: `forkAt` equal to a counter, zero, and no photos.
#[test]
fn t_at_the_edges() {
    let (lib, bk) = (chain(&[('a', None)]), chain(&[('a', None)]));
    assert_eq!(assess(&side(Some(&lib), None, Some(500)), &side(Some(&bk), None, Some(500))).trim_point, Some(500), "equal counters");
    assert_eq!(
        assess(&side(Some(&lib), None, Some(0)), &side(Some(&bk), None, Some(500))).trim_point,
        Some(0),
        "a library with no photos trims everything"
    );
    assert_eq!(assess(&side(Some(&lib), None, Some(500)), &side(Some(&bk), None, Some(0))).trim_point, Some(0));
    let closed_at_counter = chain(&[('a', Some(500)), ('b', None)]);
    assert_eq!(
        assess(&side(Some(&closed_at_counter), None, Some(900)), &side(Some(&bk), None, Some(500))).trim_point,
        Some(500),
        "forkAt == next_photo"
    );
}
