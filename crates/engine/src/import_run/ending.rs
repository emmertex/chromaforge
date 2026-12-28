//! How a run ends, in one place: an import ([`super::Run`]) and a start over ([`super::StartOverRun`]) end the same ways
//! and let go of the library the same way.
//!
//! [`Core`] is what the two share: the guard that holds the library ([`ImportRun`]) and the id of the import. Its methods
//! make a [`Closed`] (how the run ended and whether its status was written) for each way a run can end: a failure (the status
//! `Failed(kind)` is queued for the log), a cancel, a tear (the reopen of [`crate::torn`] has taken over, nothing is
//! written), the library closed or opened again under the run (nothing is written, the import reads as interrupted), a turn
//! whose ending was not durable (no status: the before-images are already dropped in memory), a panic. What each kind of
//! run adds is its own result (an import its exceptions file and its counts, a start over its tally).
//!
//! Every [`TurnOutcome`] that is not the one a step waits for or goes on from ends a run through [`Core::after_other`]:
//! the table is in the docs of [`super`].

use lcc_catalog::imports::{FailKind, ImportId, ImportStatus};

use super::{End, StatusWritten};
use crate::Session;
use crate::import_turn::{ImportRun, Refusal, Torn, TurnHost, TurnOutcome, Wait};

/// What an import and a start over do around each of their steps, in one place.
pub(super) trait Steps: Sized {
    /// For the log, when a step panics.
    const NAME: &'static str;
    type Step;

    fn core(&self) -> &Core;
    /// The step that ended the run, if it is over.
    fn over(&self) -> Option<Self::Step>;
    fn cancel_wanted(&self) -> bool;
    /// End as `closed` says.
    fn close(&mut self, s: &Session, closed: Closed) -> Self::Step;

    /// One step: `logic`, unless the run is over, has lost its library or is to be cancelled. A panic in it (a unit maker's, or the
    /// run's own) is caught and ends the run ([`Core::after_panic`]). A run that ends lets go of the library at once: another
    /// may begin while this value is still held.
    fn stepped(&mut self, s: &mut Session, host: TurnHost, logic: impl FnOnce(&mut Self, &mut Session) -> Self::Step) -> Self::Step {
        if let Some(last) = self.over() {
            return last;
        }
        let step = crate::guard::catch(Self::NAME, || {
            if !self.core().is_current(s) {
                self.close(s, Core::interrupted())
            } else if self.cancel_wanted() {
                let closed = self.core().cancelled(s, host);
                self.close(s, closed)
            } else {
                logic(self, s)
            }
        });
        let step = match step {
            Ok(step) => step,
            Err(_panic) => {
                let closed = self.core().after_panic(s);
                self.close(s, closed)
            }
        };
        if self.over().is_some() {
            self.core().release(s);
        }
        step
    }
}

/// Wait, in a caller that has no frame to come back at: a backup that runs is helped on, for a moment. `Err`: a wait that this
/// thread cannot end (an interaction, another command).
pub(crate) fn ride_out(s: &mut Session, wait: Wait) -> Result<(), Wait> {
    match wait {
        Wait::Backup => {
            let _ = s.poll_backup();
            std::thread::sleep(std::time::Duration::from_millis(1));
            Ok(())
        }
        Wait::Interaction | Wait::OtherCommand => Err(wait),
    }
}

/// How a run ended, before its own result is added to it.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Closed {
    pub end: End,
    pub status: StatusWritten,
    /// The run is one that makes the exceptions file when it ends this way (an import that failed or was cancelled with a
    /// record in the library).
    pub file_wanted: bool,
}

/// What an import and a start over share: the guard that holds the library, and the import.
pub(super) struct Core {
    pub guard: ImportRun,
    pub id: ImportId,
}

impl Core {
    /// Whether the run still holds its library (closing it, or opening another, ends the run).
    pub fn is_current(&self, s: &Session) -> bool {
        self.guard.is_current(s)
    }

    /// Let go of the library, now: another import may begin while the run's value is still held.
    pub fn release(&self, s: &mut Session) {
        if self.guard.is_current(s) {
            s.end_import_run();
        }
    }

    /// Apply a logged status, with no checkpoint (the next save writes it).
    pub fn queue_status(&self, s: &mut Session, host: TurnHost, status: ImportStatus) -> Result<StatusWritten, Torn> {
        if s.catalog.import(self.id).is_none() {
            return Ok(StatusWritten::NoRecord);
        }
        match s.set_import_status(&self.guard, host, self.id, status, false) {
            TurnOutcome::Queued | TurnOutcome::Landed => {
                if let Err(e) = s.persist() {
                    log::warn!("import: the status could not be saved yet: {e}");
                }
                Ok(StatusWritten::Written)
            }
            TurnOutcome::Torn(t) => Err(t),
            other => {
                log::error!("import: the status {status:?} was not applied: {other:?}");
                Ok(StatusWritten::NotWritten)
            }
        }
    }

    pub fn torn(t: Torn) -> Closed {
        Closed { end: End::Torn(t), status: StatusWritten::NotWritten, file_wanted: false }
    }

    pub fn interrupted() -> Closed {
        Closed { end: End::Interrupted, status: StatusWritten::NotWritten, file_wanted: false }
    }

    /// End `Failed(kind)`: the status is written (not after a terminal turn that was not durable).
    pub fn fail(&self, s: &mut Session, host: TurnHost, kind: FailKind) -> Closed {
        match self.queue_status(s, host, ImportStatus::Failed(kind)) {
            Ok(status) => Closed { end: End::Failed(kind), status, file_wanted: status != StatusWritten::NoRecord },
            Err(t) => Core::torn(t),
        }
    }

    /// End `Failed(kind)` after a terminal turn that was not durable: no status.
    pub fn fail_without_status(kind: FailKind) -> Closed {
        Closed { end: End::Failed(kind), status: StatusWritten::NotWritten, file_wanted: false }
    }

    pub fn cancelled(&self, s: &mut Session, host: TurnHost) -> Closed {
        match self.queue_status(s, host, ImportStatus::Cancelled) {
            Ok(status) => Closed { end: End::Cancelled, status, file_wanted: status != StatusWritten::NoRecord },
            Err(t) => Core::torn(t),
        }
    }

    /// The outcomes that every turn ends the same way for.
    pub fn after_other(&self, s: &mut Session, host: TurnHost, outcome: TurnOutcome) -> Closed {
        match outcome {
            TurnOutcome::Torn(t) => Core::torn(t),
            TurnOutcome::Refused(Refusal::NotRunning) => Core::interrupted(),
            TurnOutcome::Refused(Refusal::NotReady(kind)) | TurnOutcome::NotDurable(kind) => self.fail(s, host, kind),
            TurnOutcome::Refused(Refusal::NotAnEnding) | TurnOutcome::Refused(Refusal::Rejected(_)) => {
                log::error!("import: a turn was refused: {outcome:?}");
                self.fail(s, host, FailKind::Internal)
            }
            // (neither is what a chunk, a status with a checkpoint or an ending ends with)
            TurnOutcome::Landed | TurnOutcome::Queued | TurnOutcome::Wait(_) => self.fail(s, host, FailKind::Internal),
        }
    }

    /// A panic in a step (the maker's, or the run's own): the catalog is torn and the reopen has taken over, or the import ends
    /// `Failed(Internal)` with no status written (it reads as interrupted at the next open).
    pub fn after_panic(&self, s: &mut Session) -> Closed {
        if s.catalog.is_suspect() {
            match s.handed_to_reopen(false) {
                TurnOutcome::Torn(t) => return Core::torn(t),
                _ => return Core::fail_without_status(FailKind::Internal),
            }
        }
        Core::fail_without_status(FailKind::Internal)
    }
}
