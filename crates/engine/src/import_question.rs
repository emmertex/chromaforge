//! What a command asks before it goes on, as data.
//!
//! [`crate::EngineError::NeedsConfirmation`] carries a [`Question`]: nothing ran, and the same command goes on when it is run
//! again with the parameter the question is answered with. A frontend decides on the variant and shows its figures; the
//! message ([`ImportQuestion::message`]) is for whoever has no dialog of its own: the command line, an agent, a played action.
//!
//! **On the wire** (`errorData`) a print question is the review itself, as it always was, and an import question is told from
//! it by the field `question`, which a review does not have. [`Question::from_wire`] is the one place that reads that.

use lcc_catalog::ColorLabel;
use lcc_catalog::imports::{FailKind, ImportId, ImportKind};
use lcc_print::review::Review;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What waits for a yes.
#[derive(Clone, Debug, PartialEq)]
pub enum Question {
    /// A large print, `print.render` or contact sheet. Answered with `confirmReview` (the whole review).
    Print(Review),
    Import(Box<ImportQuestion>),
}

/// The field an import question has and a print review has not.
const TAG: &str = "question";

impl Question {
    /// The payload of an error reply. `None` if it cannot be written as JSON.
    pub fn wire(&self) -> Option<Value> {
        match self {
            Question::Print(review) => serde_json::to_value(review).ok(),
            Question::Import(q) => serde_json::to_value(q).ok(),
        }
    }

    /// The question a reply's payload holds: what [`Question::wire`] wrote. `None`: it is neither kind.
    pub fn from_wire(data: &Value) -> Option<Question> {
        if data.get(TAG).is_some() {
            serde_json::from_value(data.clone()).ok().map(|q| Question::Import(Box::new(q)))
        } else {
            serde_json::from_value(data.clone()).ok().map(Question::Print)
        }
    }
}

/// How an import that is not over stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UnfinishedState {
    /// It was stopped by a crash, a closed library or an internal error.
    Interrupted,
    Cancelled,
    /// [`UnfinishedImport::failure`] says why.
    Failed,
    /// One of its stored values cannot be read: it can only be forgotten.
    Damaged,
}

/// An import of the library that is not over.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnfinishedImport {
    /// What `library.startOverImport` and `library.forgetImport` take.
    pub import: ImportId,
    /// The path of the catalog it imports.
    pub source: String,
    /// An import, or the taking back of one.
    pub kind: ImportKind,
    pub state: UnfinishedState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<FailKind>,
}

/// What a Start over would do from here, in numbers. Each count says what it counts; the ones named `gone` are of records that
/// are not in the library any more.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartOverCounts {
    /// Photos the import added that are in the library, still to be removed.
    pub photos_to_remove: u64,
    /// Of those, the ones that have changed since the import (compared with the import's newest `fp` of each; a culling badge set by hand counts too): they go, and
    /// what was changed goes with them.
    pub photos_to_remove_changed_since: u64,
    /// Photos the import added that are not in the library any more.
    pub photos_to_remove_gone: u64,
    /// Of the photos to remove, the ones linked to a publish service or a server: those links are dropped with them
    /// (nothing is removed on the other side).
    pub photos_to_remove_linked: u64,
    /// Updated photos that are in the library and have not changed since: their version from before the import is put back.
    pub photos_to_restore: u64,
    /// Updated photos that have changed since: they keep their current version.
    pub photos_kept_changed_since: u64,
    /// Updated photos that are not in the library any more.
    pub photos_to_restore_gone: u64,
    /// Albums the import added that go (a set or an album with nothing live inside it that stays).
    pub albums_to_remove: u64,
    /// Of those, the ones that hold a photo that no record of the import is about: the selection and its order go with the album.
    pub albums_to_remove_with_other_photos: u64,
    /// Albums the import added that are kept, because a live album inside them stays (and the folders above those).
    pub albums_kept: u64,
    /// Albums the import added that are not in the library any more.
    pub albums_gone: u64,
    /// Stacks the import added that go.
    pub stacks_to_remove: u64,
    /// Stacks the import added that are not in the library any more.
    pub stacks_gone: u64,
    /// Albums that the import did not add (the user's own, or an older import's) that lose photos: ones that go, and ones
    /// that the import put into them.
    pub other_albums_holding_removed: u64,
    /// Virtual copies that the import did not add, made from photos that go.
    pub other_copies_of_removed: u64,
    /// Stacks that the import did not add that lose photos.
    pub other_stacks_holding_removed: u64,
}

/// Bytes an import may add to the library for a photo that could be an update of one that is there (its record from before
/// the import is kept until the import is over).
const BYTES_AN_UPDATE: u64 = 10 * 1024;
/// Bytes it may add for each further photo.
const BYTES_A_NEW_PHOTO: u64 = 5 * 1024;

/// How much room the library may need for an import, and how much its drive has.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Space {
    /// A rough estimate, on the high side: every photo that could be one of the library's is counted as an update.
    pub needed_bytes: u64,
    /// `None`: the system does not say (some network drives).
    pub free_bytes: Option<u64>,
    /// The drive has less than the estimate. Never set when the free space is not known.
    pub short: bool,
}

impl Space {
    /// For an import of `source_photos` into a library of `library_photos` on a drive with `free_bytes` free.
    pub fn of(source_photos: u64, library_photos: u64, free_bytes: Option<u64>) -> Space {
        let updates = source_photos.min(library_photos);
        let new = source_photos.saturating_sub(updates);
        let needed_bytes = updates.saturating_mul(BYTES_AN_UPDATE).saturating_add(new.saturating_mul(BYTES_A_NEW_PHOTO));
        // (as much as the estimate is enough)
        Space { needed_bytes, free_bytes, short: free_bytes.is_some_and(|free| free < needed_bytes) }
    }
}

/// A name of a colour label in the catalog that is imported.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FoundLabel {
    /// In the spelling most photos have (case is not told apart).
    pub name: String,
    pub photos: u64,
    /// What it means here. `None`: nothing, and its photos get no label.
    pub color: Option<ColorLabel>,
}

/// What an import asks before it goes on. A closed list; each names the parameter that answers it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "question", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ImportQuestion {
    /// Imports of this library are not over, oldest first: none can begin before they are. `onInterrupted` answers it for
    /// `source`; `library.startOverImport` and `library.forgetImport` end any of them.
    Unfinished { source: String, imports: Vec<UnfinishedImport> },
    /// The catalog is not what it was when the import began. `confirmSourceChanged`.
    SourceChanged { import: ImportId, source: String },
    /// The import is about to be taken back out of the library. `confirmDiscard`.
    Discard { import: ImportId, source: String, counts: StartOverCounts },
    /// The import updates photos that are in the library, or may not fit on its drive. `confirmImport`.
    Import { source: String, update_existing: bool, source_photos: u64, library_photos: u64, space: Space },
    /// Photos have colour labels by names that mean nothing here. Asked only with `reviewLabels`. `labelColors`, and with it what
    /// becomes of the names.
    Labels {
        source: String,
        /// The most used first.
        names: Vec<FoundLabel>,
        /// Names that are not listed, since there are too many or they are too long, and their photos.
        more_names: u64,
        more_photos: u64,
        /// The library takes on the names unless it is told not to.
        use_names: bool,
        /// What to call a label set of them.
        set_name: String,
    },
    /// The library is on a drive that cannot lock it, so another computer may be using it. `confirmNotLive`.
    NotLive { library: String },
}

/// How many imports a message names; the data has all.
const NAMED_IN_MESSAGE: usize = 5;

fn megabytes(bytes: u64) -> String {
    if bytes >= 1 << 30 { format!("{:.1} GB", bytes as f64 / f64::from(1u32 << 30)) } else { format!("{} MB", bytes.div_ceil(1 << 20)) }
}

impl UnfinishedImport {
    /// It can be gone on with: the import, or the taking back.
    pub fn can_go_on(&self) -> bool {
        self.state != UnfinishedState::Damaged
    }

    /// It can be taken back (one that is being taken back goes on instead).
    pub fn can_be_taken_back(&self) -> bool {
        self.kind == ImportKind::Import && self.state != UnfinishedState::Damaged
    }

    /// It can be given up and kept as it is. Not one whose taking back can still be finished.
    pub fn can_be_forgotten(&self) -> bool {
        self.kind == ImportKind::Import || matches!(self.state, UnfinishedState::Failed | UnfinishedState::Damaged)
    }

    /// It is of the catalog at `source`.
    pub fn is_of(&self, source: &str) -> bool {
        crate::lightroom_catalog::key(&self.source) == crate::lightroom_catalog::key(source)
    }

    pub(crate) fn text(&self) -> String {
        let what = match (self.kind, self.state) {
            (ImportKind::StartOver, UnfinishedState::Damaged) => "being taken back, and damaged",
            (ImportKind::StartOver, _) => "being taken back, and not finished",
            (_, UnfinishedState::Interrupted) => "interrupted",
            (_, UnfinishedState::Cancelled) => "cancelled",
            (_, UnfinishedState::Failed) => match self.failure {
                Some(FailKind::DiskFull) => "stopped because the drive was full",
                Some(FailKind::LogWriteFailed) => "stopped because the library could not be written",
                Some(FailKind::RecordRejected) => "stopped at a record the library refuses",
                Some(FailKind::Internal) | None => "stopped by an error",
            },
            (_, UnfinishedState::Damaged) => "damaged",
        };
        let source = if self.source.is_empty() { "a catalog whose name can't be read" } else { &self.source };
        format!("{} ({source}, {what})", self.import)
    }
}

/// What can be run for these imports: only what would not be refused.
fn choices(imports: &[UnfinishedImport]) -> String {
    let any = |can: fn(&UnfinishedImport) -> bool| imports.iter().any(can);
    let mut runs = Vec::new();
    let go_on = any(|i| i.kind == ImportKind::Import && i.can_go_on());
    // (a new import can begin only once nothing else is in its way)
    let again = imports.len() == 1 && any(UnfinishedImport::can_go_on);
    let importing = "Run library.importLightroom for the same catalog with `onInterrupted`: ";
    match (go_on, again) {
        (true, true) => runs.push(format!("{importing}\"continue\" to go on with it, or \"startOver\" to take it back and begin again")),
        (true, false) => runs.push(format!("{importing}\"continue\" to go on with it")),
        (false, true) => runs.push(format!("{importing}\"startOver\" to finish taking it back and begin again")),
        (false, false) => {}
    }
    if any(UnfinishedImport::can_be_taken_back) {
        runs.push("library.startOverImport {\"import\": id} takes back what it did".to_string());
    }
    if any(|i| i.kind == ImportKind::StartOver && i.can_go_on()) {
        runs.push("library.startOverImport {\"import\": id} goes on with a taking back".to_string());
    }
    if any(UnfinishedImport::can_be_forgotten) {
        runs.push("library.forgetImport {\"import\": id} keeps what it brought in".to_string());
    }
    runs.join(". ")
}

impl ImportQuestion {
    /// The question in words, with what to run to go on.
    pub fn message(&self) -> String {
        match self {
            Self::Unfinished { imports, .. } => {
                let named: Vec<String> = imports.iter().take(NAMED_IN_MESSAGE).map(UnfinishedImport::text).collect();
                let more = imports.len().saturating_sub(named.len());
                let more = if more > 0 { format!(" and {more} more") } else { String::new() };
                format!("an import into this library is not finished: {}{more}. {}", named.join("; "), choices(imports))
            }
            Self::SourceChanged { import, source } => format!(
                "{source} has changed since import {import} of it began. Continuing does not pick up changes made there to photos \
                 that are imported already, and may miss photos added there since; a new import after this one brings both. Run it \
                 again with `confirmSourceChanged`: true to continue"
            ),
            Self::Discard { import, source, counts: c } => format!(
                "this takes back import {import} of {source}: {} photos are removed, of which {} have changed since the import and \
                 those changes are lost; {} photos go back to what they were, {} that have changed since keep their current \
                 version; {} albums and {} stacks are removed, {} of the albums with photos that stay; {} other albums and {} other \
                 stacks lose photos, and {} other virtual copies come from photos that go; {} of the removed photos lose their \
                 links to a publish service or server. Albums that are removed take later changes to their names and rules with \
                 them, which are not counted. Run it again with `confirmDiscard`: true to go on",
                c.photos_to_remove,
                c.photos_to_remove_changed_since,
                c.photos_to_restore,
                c.photos_kept_changed_since,
                c.albums_to_remove,
                c.stacks_to_remove,
                c.albums_to_remove_with_other_photos,
                c.other_albums_holding_removed,
                c.other_stacks_holding_removed,
                c.other_copies_of_removed,
                c.photos_to_remove_linked,
            ),
            Self::Import { source, update_existing, source_photos, library_photos, space } => {
                let need = megabytes(space.needed_bytes);
                let updates = format!(
                    "importing {source} ({source_photos} photos) with `updateExisting` replaces the settings and metadata of the \
                     photos that are already in this library ({library_photos} photos)"
                );
                let room = match space.free_bytes {
                    Some(free) if space.short => format!(
                        "importing {source_photos} photos may need about {need}, and the library's drive has {} free. A drive that \
                         fills up stops the import and loses nothing: it can be continued. Optimize Catalog gives part of the space \
                         back afterwards",
                        megabytes(free)
                    ),
                    Some(free) => format!("the library may grow by about {need} ({} free)", megabytes(free)),
                    None => format!("the library may grow by about {need} (how much is free is not known)"),
                };
                let what = match (space.short, update_existing) {
                    (true, true) => format!("{room}. Also, {updates}"),
                    (true, false) => room,
                    (false, _) => format!("{updates}; {room}"),
                };
                format!("{what}. Run it again with `confirmImport`: true to go on")
            }
            Self::Labels { source, names, more_names, .. } => {
                let unknown = || names.iter().filter(|n| n.color.is_none());
                let named: Vec<String> =
                    unknown().take(NAMED_IN_MESSAGE).map(|n| format!("\u{201c}{}\u{201d} ({} photos)", n.name, n.photos)).collect();
                let more = (unknown().count().saturating_sub(named.len()) as u64).saturating_add(*more_names);
                let more = if more > 0 { format!(" and {more} more") } else { String::new() };
                format!(
                    "{source} has color labels by names that mean no color here: {}{more}. Run it again with `labelColors`: {{name: red | \
                     yellow | green | blue | purple | null}}; a name that is left out gives its photos no label",
                    named.join(", ")
                )
            }
            Self::NotLive { library } => format!(
                "the drive of {library} can't lock the library, so the app can't tell whether it is open somewhere else. Make sure \
                 no other app or computer has it open, then run it again with `confirmNotLive`: true"
            ),
        }
    }

    /// The parameter that says yes, to run the same command again with. `None`: it takes more than a yes.
    pub fn yes(&self) -> Option<&'static str> {
        match self {
            Self::Unfinished { .. } | Self::Labels { .. } => None,
            Self::SourceChanged { .. } => Some("confirmSourceChanged"),
            Self::Discard { .. } => Some("confirmDiscard"),
            Self::Import { .. } => Some("confirmImport"),
            Self::NotLive { .. } => Some("confirmNotLive"),
        }
    }

    /// The error that asks it.
    pub fn ask(self) -> crate::EngineError {
        let msg = self.message();
        crate::EngineError::NeedsConfirmation { question: Question::Import(Box::new(self)), msg }
    }
}

/// How a run that was to import (or take back) a catalog ended, when it is not complete.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StoppedHow {
    Cancelled,
    Failed,
    /// The library was closed or opened again under it, or let go after an internal error.
    Interrupted,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn id() -> ImportId {
        ImportId(0xAB)
    }

    fn questions() -> Vec<ImportQuestion> {
        let one = UnfinishedImport {
            import: id(),
            source: "/lr/a.lrcat".into(),
            kind: ImportKind::Import,
            state: UnfinishedState::Failed,
            failure: Some(FailKind::DiskFull),
        };
        vec![
            ImportQuestion::Unfinished { source: "/lr/a.lrcat".into(), imports: vec![one] },
            ImportQuestion::SourceChanged { import: id(), source: "/lr/a.lrcat".into() },
            ImportQuestion::Discard { import: id(), source: "/lr/a.lrcat".into(), counts: StartOverCounts::default() },
            ImportQuestion::Import {
                source: "/lr/a.lrcat".into(),
                update_existing: true,
                source_photos: 3,
                library_photos: 2,
                space: Space::of(3, 2, None),
            },
            ImportQuestion::NotLive { library: "/net/lib".into() },
            ImportQuestion::Labels {
                source: "/lr/a.lrcat".into(),
                names: vec![
                    FoundLabel { name: "To print".into(), photos: 3, color: None },
                    FoundLabel { name: "Rot".into(), photos: 1, color: Some(ColorLabel::Red) },
                ],
                more_names: 2,
                more_photos: 2,
                use_names: true,
                set_name: "a".into(),
            },
        ]
    }

    #[test]
    fn every_question_crosses_the_wire_and_names_its_answer() {
        let mut names = std::collections::BTreeSet::new();
        let answers = ["onInterrupted", "confirmSourceChanged", "confirmDiscard", "confirmImport", "confirmNotLive", "labelColors"];
        for (q, answer) in questions().into_iter().zip(answers) {
            assert!(q.message().contains(answer), "{}", q.message());
            assert_eq!(q.yes(), Some(answer).filter(|a| a.starts_with("confirm")));
            let whole = Question::Import(Box::new(q));
            let wire = whole.wire().unwrap();
            assert!(names.insert(wire["question"].as_str().unwrap().to_string()), "{wire}");
            assert_eq!(Question::from_wire(&wire), Some(whole));
        }
        assert_eq!(names.into_iter().collect::<Vec<_>>(), ["discard", "import", "labels", "notLive", "sourceChanged", "unfinished"]);
    }

    #[test]
    fn a_print_review_is_never_read_as_an_import_question_nor_the_other_way_round() {
        let review = json!({"destination": "printer", "photos": 1, "pages": 1, "sheets": 1, "paperAreaMm2": 1, "wholeLibrary": false,
            "reduced": 0, "triggers": ["sheets"]});
        assert!(matches!(Question::from_wire(&review), Some(Question::Print(_))));
        let mut both = review.clone();
        both["question"] = json!("nothing we know");
        assert_eq!(Question::from_wire(&both), None, "a question of a later version is not a print");
        for v in [json!({}), json!(null), json!([1]), json!({"question": "discard"})] {
            assert_eq!(Question::from_wire(&v), None, "{v}");
        }
    }

    #[test]
    fn the_unfinished_imports_are_listed_as_these_fields() {
        let wire = serde_json::to_value(&questions()[0]).unwrap();
        assert_eq!(
            wire,
            json!({"question": "unfinished", "source": "/lr/a.lrcat", "imports": [{"import": id().to_string(), "source": "/lr/a.lrcat",
                "kind": "import", "state": "failed", "failure": "diskFull"}]})
        );
    }

    #[test]
    fn a_message_names_five_imports_and_counts_the_rest() {
        let ImportQuestion::Unfinished { source, imports } = questions().remove(0) else { panic!() };
        for (n, more) in [(4, None), (5, None), (6, Some("and 1 more"))] {
            let imports = (0..n).map(|i| UnfinishedImport { import: ImportId(i), ..imports[0].clone() }).collect();
            let m = ImportQuestion::Unfinished { source: source.clone(), imports }.message();
            assert_eq!(m.contains(" more. "), more.is_some(), "{n}: {m}");
            assert!(more.is_none_or(|t| m.contains(t)), "{n}: {m}");
        }
    }

    fn unfinished(kind: ImportKind, state: UnfinishedState) -> UnfinishedImport {
        UnfinishedImport { import: id(), source: "/lr/a.lrcat".into(), kind, state, failure: None }
    }

    /// Kind × state: what can be done with each. (`forget_import` refuses a taking back that can still be finished.)
    #[test]
    fn what_an_unfinished_import_can_be_done_with_by_kind_and_state() {
        use UnfinishedState::{Cancelled, Damaged, Failed, Interrupted};
        for (kind, state, go_on, take_back, forget) in [
            (ImportKind::Import, Interrupted, true, true, true),
            (ImportKind::Import, Cancelled, true, true, true),
            (ImportKind::Import, Failed, true, true, true),
            (ImportKind::Import, Damaged, false, false, true),
            (ImportKind::StartOver, Interrupted, true, false, false),
            (ImportKind::StartOver, Cancelled, true, false, false),
            (ImportKind::StartOver, Failed, true, false, true),
            (ImportKind::StartOver, Damaged, false, false, true),
        ] {
            let i = unfinished(kind, state);
            assert_eq!((i.can_go_on(), i.can_be_taken_back(), i.can_be_forgotten()), (go_on, take_back, forget), "{kind:?} {state:?}");
        }
    }

    #[test]
    fn the_message_offers_only_what_would_not_be_refused() {
        let says = |imports: &[UnfinishedImport]| ImportQuestion::Unfinished { source: "a".into(), imports: imports.to_vec() }.message();
        let interrupted = unfinished(ImportKind::Import, UnfinishedState::Interrupted);
        let damaged = unfinished(ImportKind::Import, UnfinishedState::Damaged);
        let taking_back = unfinished(ImportKind::StartOver, UnfinishedState::Interrupted);
        let m = says(std::slice::from_ref(&interrupted));
        for word in ["\"continue\"", "\"startOver\"", "startOverImport", "forgetImport"] {
            assert!(m.contains(word), "{word}: {m}");
        }
        let m = says(&[interrupted.clone(), interrupted]);
        assert!(m.contains("\"continue\"") && !m.contains("\"startOver\""), "one is in the way of a new one: {m}");
        let m = says(std::slice::from_ref(&damaged));
        assert!(m.contains("forgetImport") && !m.contains("onInterrupted") && !m.contains("startOverImport"), "{m}");
        let m = says(std::slice::from_ref(&taking_back));
        assert!(m.contains("\"startOver\"") && m.contains("goes on with a taking back"), "{m}");
        assert!(!m.contains("\"continue\"") && !m.contains("forgetImport") && !m.contains("takes back what it did"), "{m}");
    }

    #[test]
    fn the_message_says_why_an_import_stopped() {
        for (failure, words) in [
            (Some(FailKind::DiskFull), "drive was full"),
            (Some(FailKind::LogWriteFailed), "could not be written"),
            (Some(FailKind::RecordRejected), "record the library refuses"),
            (Some(FailKind::Internal), "stopped by an error"),
            (None, "stopped by an error"),
        ] {
            let i = UnfinishedImport { failure, ..unfinished(ImportKind::Import, UnfinishedState::Failed) };
            assert!(i.text().contains(words), "{failure:?}: {}", i.text());
        }
    }

    #[test]
    fn the_question_about_labels_names_those_that_mean_nothing_and_counts_the_rest() {
        let m = questions().pop().unwrap().message();
        assert!(m.contains("\u{201c}To print\u{201d} (3 photos) and 2 more.") && !m.contains("Rot"), "{m}");
    }

    #[test]
    fn sizes_are_in_gigabytes_from_one_on() {
        for (bytes, words) in [(0, "0 MB"), (1, "1 MB"), ((1 << 30) - 1, "1024 MB"), (1 << 30, "1.0 GB"), (3 << 29, "1.5 GB")] {
            assert_eq!(megabytes(bytes), words, "{bytes}");
        }
    }

    #[test]
    fn the_estimate_counts_as_many_updates_as_the_library_can_have() {
        let need = |source, library| Space::of(source, library, None).needed_bytes;
        assert_eq!(need(0, 9), 0);
        assert_eq!(need(9, 0), 9 * 5 * 1024, "all are new");
        assert_eq!(need(9, 3), (3 * 10 + 6 * 5) * 1024);
        assert_eq!(need(9, 9), 9 * 10 * 1024);
        assert_eq!(need(9, 10), 9 * 10 * 1024, "never more than the source has");
        assert_eq!(need(u64::MAX, u64::MAX), u64::MAX, "no overflow");
    }

    #[test]
    fn a_drive_is_short_below_the_estimate_and_not_at_it_or_unknown() {
        let need = Space::of(9, 3, None).needed_bytes;
        for (free, short) in [(Some(need - 1), true), (Some(need), false), (Some(need + 1), false), (Some(0), true), (None, false)] {
            assert_eq!(Space::of(9, 3, free).short, short, "{free:?}");
        }
        assert!(!Space::of(0, 0, Some(0)).short, "nothing to import fits anywhere");
    }

    #[test]
    fn a_short_drive_comes_first_in_the_words() {
        let words = |update_existing, free| {
            ImportQuestion::Import { source: "a".into(), update_existing, source_photos: 9, library_photos: 3, space: Space::of(9, 3, free) }
                .message()
        };
        let short = words(true, Some(1));
        assert!(short.starts_with("importing 9 photos may need about") && short.contains("Optimize") && short.contains("replaces"), "{short}");
        assert!(!words(false, Some(1)).contains("replaces"));
        assert!(words(true, None).contains("not known"));
        assert!(words(true, Some(1 << 40)).contains("free"));
    }
}
