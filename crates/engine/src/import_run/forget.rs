//! Forget: keep what was imported, give up taking it back.
//!
//! [`Session::forget_import`] marks the import `Forgotten`: its rows stay (a later import of the same source matches the photos,
//! albums and stacks through them, instead of adding them again), its before-images and exceptions are dropped, and so are the
//! values of it that could not be read (the checkpoint of the ending deletes by the import's whole key range, so the library
//! gives no notice at its next open and Optimise works at once).
//!
//! **Allowed** for an import that is interrupted (stored as running, and no run works on it), cancelled, failed or damaged; for a
//! start over that is `Failed`; and for a start over that is damaged (it cannot be continued, so this is its only way out).
//! **Refused**, typed ([`ForgetRefusal`]): an import that is unknown or over, a run that is active (or no library folder), and a
//! start over that is unfinished (`Running`, `Interrupted`, `Cancelled`: Continue can still finish it).
//!
//! **Order**: whether the library is held (a backup, an interaction, another command), before anything is written. Then the
//! exceptions file ([`Session::write_import_exceptions`]); if that fails nothing else happens and the outcome
//! says so ([`ForgetOutcome::ExceptionsFailed`]). Then [`Session::terminal_turn`] with `ImportStatus(Forgotten)`, whose
//! [`TurnOutcome`] is every one answered: a wait is returned ([`ForgetOutcome::Waits`]), not looped. Forget holds the run guard
//! while it works and lets go at the end, so nothing else begins in between.
//!
//! For a start over that failed, the outcome says what was left ([`StartOverLeft`]), by the cursor.

use lcc_catalog::imports::{FailKind, ImportId, ImportKind, ImportStatus};
use lcc_catalog::{Op, PhotoId};

use super::begin::Cannot;
use super::counts::left;
use super::ending::Core;
use super::exceptions_file::warnings_of_file;
use super::plan::{Ticker, added_photos, before_from, removable_from};
use super::{End, FileOutcome};
use crate::Session;
use crate::import_turn::{Refusal, Torn, TurnHost, TurnOutcome, Wait};

/// Why an import cannot be forgotten.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ForgetRefusal {
    Cannot(Cannot),
    /// There is no such import in the library.
    Unknown,
    /// It is over already: `Complete` or `Forgotten`.
    Ended(ImportStatus),
    /// It is a start over that can still be finished (`Running`, interrupted, or `Cancelled`): Continue it.
    UnfinishedStartOver,
}

/// What a start over that failed had done, by its cursor: a photo behind the cursor of a phase was passed by that phase.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartOverLeft {
    /// Added photos behind the cursor of `RemovePhotos` that are not in the library.
    pub photos_removed: u64,
    /// Added photos from the cursor on that are in the library: they stay.
    pub photos_not_removed: u64,
    /// Before-images behind the cursor of `RestorePhotos`: their photos were restored, or kept because they changed since (the
    /// cursor cannot tell the two apart), or were gone.
    pub photos_restore_passed: u64,
    /// Before-images from the cursor on whose photos are in the library: they keep their current version.
    pub photos_not_restored: u64,
}

/// What Forget did.
#[derive(Clone, Debug, PartialEq)]
pub struct Forgotten {
    /// The exceptions file that was made first.
    pub file: FileOutcome,
    /// For a start over: what it had done.
    pub left: Option<StartOverLeft>,
}

/// How a Forget ended: every case says what is true of the library.
#[derive(Clone, Debug, PartialEq)]
#[must_use = "a Forget that did not land leaves the import as it was"]
pub enum ForgetOutcome {
    Forgotten(Forgotten),
    Refused(ForgetRefusal),
    /// The exceptions file could not be written: nothing else was done.
    ExceptionsFailed(FailKind),
    /// A backup, an interaction or another command holds the library: nothing was done. Try again at the next frame.
    Waits(Wait),
    /// Nothing was applied.
    NotDone(FailKind),
    /// Applied in memory, and the store may not have it: the rescue snapshot saves it, and the import is forgotten.
    NotDurable(FailKind),
    /// The catalog tore: the reopen has taken over, and the import reads as interrupted.
    Torn(Torn),
    /// The library was closed or opened again under it.
    Interrupted,
}

impl Session {
    /// Forget `import` (see the module docs for what is allowed, and in what order it is done).
    pub fn forget_import(&mut self, import: ImportId, host: TurnHost) -> ForgetOutcome {
        if self.import_active() {
            return ForgetOutcome::Refused(ForgetRefusal::Cannot(Cannot::RunActive));
        }
        if self.catalog_dir().is_none() {
            return ForgetOutcome::Refused(ForgetRefusal::Cannot(Cannot::NotOnDisk));
        }
        let Some(rec) = self.catalog.import(import).cloned() else { return ForgetOutcome::Refused(ForgetRefusal::Unknown) };
        let h = &rec.header;
        if h.status.is_terminal() {
            return ForgetOutcome::Refused(ForgetRefusal::Ended(h.status));
        }
        let damaged = self.catalog.import_is_damaged(import);
        if !damaged && h.kind == ImportKind::StartOver && matches!(h.status, ImportStatus::Running | ImportStatus::Cancelled) {
            return ForgetOutcome::Refused(ForgetRefusal::UnfinishedStartOver);
        }
        // (asked again every frame while it waits: the exceptions file is not written each time)
        if let Some(w) = self.turn_waits(host) {
            return ForgetOutcome::Waits(w);
        }
        let core = match self.begin_import_run() {
            Ok(guard) => Core { guard, id: import },
            Err(_) => return ForgetOutcome::Refused(ForgetRefusal::Cannot(Cannot::RunActive)),
        };
        let done = crate::guard::catch("Forget", || self.forget_held(&core, host));
        let done = done.unwrap_or_else(|_panic| match core.after_panic(self).end {
            End::Torn(t) => ForgetOutcome::Torn(t),
            _ => ForgetOutcome::NotDone(FailKind::Internal),
        });
        // (let go: whatever happened, nothing else was held)
        core.release(self);
        done
    }

    fn forget_held(&mut self, core: &Core, host: TurnHost) -> ForgetOutcome {
        let import = core.id;
        let left = self.start_over_left(import);
        let warnings = self.catalog_dir().map(|dir| warnings_of_file(dir, import)).unwrap_or_default();
        let file = self.write_import_exceptions(import, &warnings);
        if let FileOutcome::Failed(kind) = file {
            return ForgetOutcome::ExceptionsFailed(kind);
        }
        match self.terminal_turn(&core.guard, host, Op::ImportStatus { import, status: ImportStatus::Forgotten }) {
            TurnOutcome::Landed => ForgetOutcome::Forgotten(Forgotten { file, left }),
            TurnOutcome::Wait(w) => ForgetOutcome::Waits(w),
            TurnOutcome::Refused(Refusal::NotRunning) => ForgetOutcome::Interrupted,
            TurnOutcome::Refused(Refusal::NotReady(kind)) => ForgetOutcome::NotDone(kind),
            TurnOutcome::Refused(Refusal::NotAnEnding | Refusal::Rejected(_)) | TurnOutcome::Queued => ForgetOutcome::NotDone(FailKind::Internal),
            TurnOutcome::NotDurable(kind) => ForgetOutcome::NotDurable(kind),
            TurnOutcome::Torn(t) => ForgetOutcome::Torn(t),
        }
    }

    /// What a start over had done, by its cursor (`None` for an import that is not one).
    fn start_over_left(&self, import: ImportId) -> Option<StartOverLeft> {
        let rec = self.catalog.import(import)?;
        if rec.header.kind != ImportKind::StartOver {
            return None;
        }
        let todo = left(rec.header.kind, rec.header.cursor);
        let mut out = StartOverLeft::default();
        for (no, row, _, live) in removable_from(rec, &self.catalog, 0, 0) {
            let behind = todo.remove_from.is_none_or(|from| (no, row as u64) < from);
            match (behind, live) {
                (true, false) => out.photos_removed = out.photos_removed.saturating_add(1),
                (false, true) => out.photos_not_removed = out.photos_not_removed.saturating_add(1),
                _ => {}
            }
        }
        let (chunk, index) = todo.restore_from;
        // (nothing is put back on a photo the import added: it is counted above, as removed or not)
        let added = added_photos(rec, &mut Ticker::new(None))?;
        let updated = |p: &PhotoId| !added.contains(p);
        let from: Vec<_> = before_from(rec, chunk, index).filter(updated).collect();
        out.photos_restore_passed = (before_from(rec, 0, 0).filter(updated).count() as u64).saturating_sub(from.len() as u64);
        out.photos_not_restored = from.iter().filter(|p| self.catalog.photo(**p).is_some()).count() as u64;
        Some(out)
    }
}
