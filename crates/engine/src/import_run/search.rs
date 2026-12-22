//! The search for a record that the catalog refuses.
//!
//! When the batch of a chunk is refused and the catalog is whole, the records are as they were. The search finds the unit that
//! did it: the shortest prefix of the chunk's units that is refused ends with it, since a prefix fails exactly when it
//! holds the first op that fails. It applies a prefix with `apply_new` (as the commit does: only that refuses a smart album
//! that would include itself) and at once applies the inverse it returned, halving the range each time: the first try is all
//! the units (without the chunk's own `ImportChunk`), and in all at most `1 + ceil(log2 n)` tries are made (13 for 2,500).
//!
//! **A try leaves no trace in the session.** It goes to the catalog directly: nothing is queued for the log, no undo step is
//! made and none is cleared, redo is not drained, no cache is told of a photo and the selection and the view are not
//! touched (a photo that was added and taken out again was never looked at). What stays is a higher revision, the id counters
//! (they are never lowered by an inverse) and the catalog's own notes of what changed, which the view and the caches rebuild
//! from.
//!
//! **`is_suspect` is asked after every try and every inverse.** A panic in a try (or between it and its inverse), an apply
//! that tore the catalog, and an inverse that returns an error are all a torn catalog ([`crate::torn`]): the catalog is
//! marked, and the reopen takes over. Nothing is written from here: a try never sets `chunk_applied`.

use lcc_catalog::{CatalogError, Op};

use super::bind::{Unfit, unit_ops};
use super::unit::Unit;
use crate::Session;
use crate::guard;
use crate::import_turn::Torn;

/// What the search found.
#[derive(Debug)]
pub(super) enum Searched {
    /// The unit at `index` is the one: the prefix that ends with it is refused, the one before it is not.
    Found { index: usize, reason: String, tries: u32 },
    /// Every prefix of the units is accepted: what the catalog refused is the chunk's own `ImportChunk`.
    ChunkItself { tries: u32 },
    /// The catalog tore, and the reopen has taken over.
    Torn(Torn),
    /// The units could not be bound again.
    Unfit(Unfit),
}

/// A hook for tests, called after each try with its inverse applied, with the number of units the try held.
#[cfg(any(test, feature = "test-support"))]
pub type TryHook = Box<dyn FnMut(&mut Session, usize)>;
#[cfg(not(any(test, feature = "test-support")))]
pub type TryHook = ();

impl Session {
    pub(super) fn search_rejected(&mut self, units: &[Unit], hook: &mut Option<TryHook>) -> Searched {
        let per_unit = match unit_ops(&self.catalog, units) {
            Ok(o) => o.per_unit,
            Err(e) => return Searched::Unfit(e),
        };
        let mut tries = 0u32;
        let mut reason = match self.try_prefix(&per_unit, units.len(), hook, &mut tries) {
            Ok(Some(e)) => e.to_string(),
            Ok(None) => return Searched::ChunkItself { tries },
            Err(t) => return Searched::Torn(t),
        };
        // refused at `bad`, accepted at `good` (nothing at all always is)
        let (mut good, mut bad) = (0usize, units.len());
        while bad.saturating_sub(good) > 1 {
            let mid = good.saturating_add(bad.saturating_sub(good) / 2);
            match self.try_prefix(&per_unit, mid, hook, &mut tries) {
                Ok(Some(e)) => {
                    bad = mid;
                    reason = e.to_string();
                }
                Ok(None) => good = mid,
                Err(t) => return Searched::Torn(t),
            }
        }
        Searched::Found { index: good, reason, tries }
    }

    /// Whether the catalog refuses the first `k` units: its error if it does. Every record is as it was afterwards.
    fn try_prefix(&mut self, per_unit: &[Vec<Op>], k: usize, hook: &mut Option<TryHook>, tries: &mut u32) -> Result<Option<CatalogError>, Torn> {
        *tries = tries.saturating_add(1);
        let ops: Vec<Op> = per_unit.iter().take(k).flatten().cloned().collect();
        let op = self.with_vignetting_maps(Op::Batch { ops });
        let applied = guard::catch("an import try", || {
            #[cfg(any(test, feature = "test-support"))]
            let _ = lcc_catalog::fault::hit("search.try");
            self.catalog.apply_new(op)
        });
        let applied = match applied {
            Ok(a) => a,
            Err(_panic) => return Err(self.torn_by_search()),
        };
        if self.catalog.is_suspect() {
            return Err(self.torn_by_search());
        }
        let refused = match applied {
            Ok(inverse) => {
                let undone = guard::catch("an import inverse", || {
                    #[cfg(any(test, feature = "test-support"))]
                    if let Some(lcc_catalog::fault::Action::Fail | lcc_catalog::fault::Action::Full) = lcc_catalog::fault::hit("search.inverse") {
                        return Err(CatalogError::Invalid("fault point: the inverse failed".into()));
                    }
                    self.catalog.apply(inverse)
                });
                match undone {
                    Ok(Ok(_)) => None,
                    // (the try stays in the catalog, or part of it: the records are not what any state was)
                    Ok(Err(_)) | Err(_) => return Err(self.torn_by_search()),
                }
            }
            Err(e) => Some(e),
        };
        if self.catalog.is_suspect() {
            return Err(self.torn_by_search());
        }
        #[cfg(any(test, feature = "test-support"))]
        if let Some(h) = hook.as_mut() {
            h(self, k);
        }
        #[cfg(not(any(test, feature = "test-support")))]
        let _ = hook;
        Ok(refused)
    }

    fn torn_by_search(&mut self) -> Torn {
        self.catalog.mark_torn();
        match self.handed_to_reopen(false) {
            crate::import_turn::TurnOutcome::Torn(t) => t,
            // (`handed_to_reopen` only ever says `Torn`)
            _ => Torn { landed: false, reopened: None },
        }
    }
}
