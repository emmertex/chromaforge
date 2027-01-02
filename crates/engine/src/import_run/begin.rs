//! Beginning an import and continuing one: the checks, with typed refusals, and the [`Run`] they hand over.
//!
//! **The refusal rule.** A new import is refused while any other import of the library is not over: `Interrupted` (a stored
//! `Running` that nothing in this session works on), `Cancelled`, `Failed` or `Damaged`. [`BeginRefusal::Unfinished`] names
//! each ([`Blocking`]: its id, its source and how it stands), so that a caller can offer the remedies (continue, start over,
//! forget). A start over that is unfinished is one too.
//!
//! **Continue** is refused, typed, when the import is unknown, is over (`Complete` or `Forgotten`), is damaged, is a start over
//! (its own entry is [`Session::continue_start_over`]), or when the caller's `update_existing` is not the stored one
//! (never silently ignored). A source whose stamp is not the stored one is [`ContinueRefusal::NeedsConfirmation`], and goes on
//! once the caller says so; the stored stamp never changes.

use std::collections::HashSet;

use lcc_catalog::imports::{Cursor, FailKind, ImportBegin, ImportId, ImportKind, ImportStatus, LabelColors, SourceStamp};

use super::ending::Core;
use super::{Counts, FileOutcome, Run, RunOptions, State};
use crate::Session;
use crate::before_group::PackLimits;

/// Why a run cannot begin in this session at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cannot {
    /// An import or start over already runs in this session.
    RunActive,
    /// The library is not kept in a folder: it cannot be reopened, which an import's checkpoints rely on.
    NotOnDisk,
    /// No id could be made (the system's random source failed).
    NoId,
}

/// How an unfinished import stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportState {
    /// Stored as running, and nothing in this session works on it: it was stopped by a crash, a closed library or a tear.
    Interrupted,
    Cancelled,
    Failed(FailKind),
    /// One of its stored values could not be read when the library was opened.
    Damaged,
}

/// An import that is not over.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Blocking {
    pub import: ImportId,
    /// The source's path.
    pub source: String,
    pub kind: ImportKind,
    pub state: ImportState,
    /// Orders the imports of the library.
    pub ordinal: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BeginRefusal {
    Cannot(Cannot),
    /// These imports are not over, oldest first.
    Unfinished(Vec<Blocking>),
}

/// What the source of a new import is, as the caller knows it.
#[derive(Clone, Debug)]
pub struct BeginSource {
    /// The source catalog's path.
    pub source: String,
    pub stamp: SourceStamp,
    pub update_existing: bool,
    /// When it begins (ISO 8601).
    pub started: String,
    /// What the names of colour labels stand for, where the user said so.
    pub labels: Option<LabelColors>,
    /// The library's names of its five colour labels from then on (`None` for a colour: its English name).
    pub label_names: Option<[Option<String>; 5]>,
}

/// The source of the import that is continued, as it is now.
#[derive(Clone, Debug)]
pub struct ContinueSource {
    pub stamp: SourceStamp,
    /// What the caller asks for. It must be the stored value.
    pub update_existing: bool,
    /// The caller was told that the source changed and goes on.
    pub confirmed_source_changed: bool,
}

/// The source is not what it was when the import began.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceChanged {
    pub stored: SourceStamp,
    pub now: SourceStamp,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContinueRefusal {
    Cannot(Cannot),
    /// There is no such import in the library.
    Unknown,
    /// It is over: `Complete` or `Forgotten`.
    Ended(ImportStatus),
    /// A stored value of it could not be read: Forget is the way out.
    Damaged,
    /// A start over: continued by the start over's own run.
    StartOver,
    /// The caller's `update_existing` is not the stored one.
    UpdateExistingDiffers {
        stored: bool,
    },
    /// The source changed since the import began: say so, and go on if the caller confirms.
    NeedsConfirmation(Box<SourceChanged>),
}

impl Session {
    /// The imports of the library that are not over, oldest first.
    pub fn unfinished_imports(&self) -> Vec<Blocking> {
        let mut out: Vec<Blocking> = self
            .catalog
            .imports()
            .iter()
            .filter_map(|(id, rec)| {
                let h = &rec.header;
                let state = match h.status {
                    ImportStatus::Complete | ImportStatus::Forgotten => return None,
                    _ if self.catalog.import_is_damaged(*id) => ImportState::Damaged,
                    ImportStatus::Running => ImportState::Interrupted,
                    ImportStatus::Cancelled => ImportState::Cancelled,
                    ImportStatus::Failed(k) => ImportState::Failed(k),
                };
                Some(Blocking { import: *id, source: h.source.clone(), kind: h.kind, state, ordinal: h.ordinal })
            })
            .collect();
        out.sort_by_key(|b| b.ordinal);
        out
    }

    fn can_run(&self) -> Result<(), Cannot> {
        if self.import_active() {
            return Err(Cannot::RunActive);
        }
        if self.catalog_dir().is_none() {
            return Err(Cannot::NotOnDisk);
        }
        Ok(())
    }

    fn new_run(
        &mut self,
        id: ImportId,
        begin: Option<ImportBegin>,
        update_existing: bool,
        cursor: Cursor,
        state: State,
        options: RunOptions,
    ) -> Result<Run, Cannot> {
        let guard = self.begin_import_run().map_err(|_| Cannot::RunActive)?;
        Ok(Run {
            core: Core { guard, id },
            begin,
            options,
            update_existing,
            cursor,
            state,
            has_before: HashSet::new(),
            skips: Vec::new(),
            skipped: Vec::new(),
            counts: Counts::default(),
            cancel: false,
            replans: 0,
            end: None,
            names_to_set: None,
            label_names: Vec::new(),
            file: FileOutcome::NotAttempted,
            chunk_rows: super::CHUNK_ROWS,
            pack: PackLimits::default(),
            hook: None,
            warnings: Vec::new(),
        })
    }

    /// Begin a new import. Its record is made by its first chunk (the first step that has units, or the first that advances).
    pub fn begin_import(&mut self, source: BeginSource, options: RunOptions) -> Result<Run, BeginRefusal> {
        self.can_run().map_err(BeginRefusal::Cannot)?;
        let blocking = self.unfinished_imports();
        if !blocking.is_empty() {
            return Err(BeginRefusal::Unfinished(blocking));
        }
        let id = ImportId::random().map_err(|_| BeginRefusal::Cannot(Cannot::NoId))?;
        let begin = ImportBegin {
            source: source.source,
            source_stamp: source.stamp,
            update_existing: source.update_existing,
            started: source.started,
            labels: source.labels,
        };
        let run = self.new_run(id, Some(begin), source.update_existing, Cursor::Masters { after: None }, State::Plan, options);
        let mut run = run.map_err(BeginRefusal::Cannot)?;
        run.names_to_set = source.label_names;
        Ok(run)
    }

    /// Continue an import that is not over, from its stored cursor. The run begins with a logged `ImportStatus(Running)`, a
    /// checkpoint and the follow-ups of the whole import.
    pub fn continue_import(&mut self, import: ImportId, source: ContinueSource, options: RunOptions) -> Result<Run, ContinueRefusal> {
        self.can_run().map_err(ContinueRefusal::Cannot)?;
        let Some(rec) = self.catalog.import(import).cloned() else { return Err(ContinueRefusal::Unknown) };
        let h = &rec.header;
        if h.status.is_terminal() {
            return Err(ContinueRefusal::Ended(h.status));
        }
        if self.catalog.import_is_damaged(import) {
            return Err(ContinueRefusal::Damaged);
        }
        if h.kind == ImportKind::StartOver {
            // (its four phases belong to the start over's own run: [`Session::continue_start_over`])
            return Err(ContinueRefusal::StartOver);
        }
        if source.update_existing != h.update_existing {
            return Err(ContinueRefusal::UpdateExistingDiffers { stored: h.update_existing });
        }
        if source.stamp != h.source_stamp && !source.confirmed_source_changed {
            return Err(ContinueRefusal::NeedsConfirmation(Box::new(SourceChanged { stored: h.source_stamp.clone(), now: source.stamp })));
        }
        let mut run = self.new_run(import, None, h.update_existing, h.cursor, State::Resume, options).map_err(ContinueRefusal::Cannot)?;
        run.has_before = super::plan::before_ids(&rec);
        Ok(run)
    }

    /// The exceptions file of an import, made from its stored rows now (Forget calls this before it drops them). `warnings`:
    /// what the run that is ending was told of the source as a whole.
    pub fn write_import_exceptions(&self, import: ImportId, warnings: &[String]) -> FileOutcome {
        let (Some(dir), Some(rec)) = (self.catalog_dir(), self.catalog.import(import)) else { return FileOutcome::NotAttempted };
        let unread = self.catalog.import_unread_exceptions(import);
        match crate::guard::catch("the exceptions file", || super::exceptions_file::write_exceptions_file(dir, import, rec, &unread, warnings)) {
            Ok(Ok(w)) => FileOutcome::Written(w),
            Ok(Err(e)) => {
                log::error!("import: {e}");
                FileOutcome::Failed(e.kind)
            }
            Err(_panic) => FileOutcome::Failed(FailKind::Internal),
        }
    }
}
