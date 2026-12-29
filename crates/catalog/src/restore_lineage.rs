//! What a restore knows about how the library's history and the backup's are related, and the point below which the photo ids
//! of the two can be taken to mean the same photos.
//!
//! A cache keyed by photo id is right only for the catalog it was made against. The library and the backup each carry a chain of
//! epochs ([`crate::lineage`]); two chains that share an epoch were one history up to the `forkAt` that closed it. This module
//! reads two chains (and, where one is missing, the library ids) into one of three [`Outcome`]s and the trim point **T**: an id
//! below it is the same photo in both, and an id at or above it may not be. T bounds what a cache is trusted for; it is never
//! the only check (each cache entry is also checked against the restored catalog).

use crate::lineage::Lineage;

/// How the library and the backup are related.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The two chains share an epoch: no fork is recorded between them below the trim point. ("No recorded fork" is not "proven
    /// the same photos": the default is to keep what each cache entry's own check passes.)
    Consistent,
    /// One side has no chain (a backup from before chains, or a library never backed up) and nothing says they differ: the
    /// caches are kept as far as each entry's own check goes, below the backup's counter.
    Unproven,
    /// The two are histories of different libraries: two chains with no epoch in common, or no chain on one side and a
    /// different library id. The library's caches are set aside by default; the backup's own come in.
    Contradicted,
}

/// What a restore knows of one side.
#[derive(Clone, Copy, Debug)]
pub struct Side<'a> {
    /// The chain, `None` when the side has none or its file could not be used (never "no common epoch").
    pub chain: Option<&'a Lineage>,
    /// `libraryId` of its `catalog-settings.json`.
    pub library_id: Option<&'a str>,
    /// Its id counter: the backup's `next_photo` (a lower bound or exact, `None` for a v3 copy that was not read), or the
    /// library's own (`None`: not readable, so no limit).
    pub next_photo: Option<u64>,
}

/// The outcome and T.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Assessment {
    pub outcome: Outcome,
    /// The trim point: ids below it may be kept, ids at or above are not trusted. `None`: not defined (the backup's counter is
    /// not known), so every entry is validated against the catalog over the whole range, never dropped wholesale.
    pub trim_point: Option<u64>,
    /// Both ids are known and differ (shown as a warning where the chains agree).
    pub library_ids_differ: bool,
}

/// The epochs two chains share from their start: the number of leading epochs with the same id on both sides.
fn common_prefix(a: &Lineage, b: &Lineage) -> usize {
    a.epochs.iter().zip(&b.epochs).take_while(|(x, y)| x.id == y.id).count()
}

/// The matrix of the spec: two chains with a common epoch are consistent (a different library id is only a warning), two
/// chains with none are contradicted; with a chain on one side only or on neither, the library ids decide between unproven
/// (same, or one not known) and contradicted (both known and different).
pub fn assess(library: &Side, backup: &Side) -> Assessment {
    let ids_differ = matches!((library.library_id, backup.library_id), (Some(a), Some(b)) if a != b);
    let from_backup = backup.next_photo;
    match (library.chain, backup.chain) {
        (Some(mine), Some(theirs)) => {
            let shared = common_prefix(mine, theirs);
            if shared == 0 {
                return Assessment { outcome: Outcome::Contradicted, trim_point: from_backup, library_ids_differ: ids_differ };
            }
            // each side's limit: where its epoch closed if its chain goes on past the shared one, else its own counter
            let limit = |chain: &Lineage, own: Option<u64>| -> Option<u64> {
                if chain.epochs.len() > shared { chain.epochs.get(shared - 1).and_then(|e| e.fork_at) } else { own }
            };
            let (mine_limit, their_limit) = (limit(mine, library.next_photo), limit(theirs, backup.next_photo));
            // the library's counter unreadable is no limit; the backup's unknown leaves T undefined
            let trim_point = match (mine_limit, their_limit) {
                (_, None) => None,
                (None, Some(t)) => Some(t),
                (Some(a), Some(b)) => Some(a.min(b)),
            };
            Assessment { outcome: Outcome::Consistent, trim_point, library_ids_differ: ids_differ }
        }
        _ => Assessment {
            outcome: if ids_differ { Outcome::Contradicted } else { Outcome::Unproven },
            trim_point: from_backup,
            library_ids_differ: ids_differ,
        },
    }
}
