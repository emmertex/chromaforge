//! What an import, a start over and a Forget return, as data. All of it is worked out when the run is over; nothing is stored.

use std::path::PathBuf;

use lcc_catalog::imports::{FailKind, ImportId, ImportStatus, Phase};
use lcc_catalog::{Catalog, ColorLabel};
use serde::Serialize;

use crate::Session;
use crate::import::ImportWarning;
use crate::import_question::StoppedHow;
use crate::import_run::{Counts, End, Ended, FileOutcome, Forgotten, OverCounts, OverEnded, OverFinal, StartOverLeft, exceptions_path};

/// The most warnings a result lists, of each kind; the rest are counted. The exceptions file has them all.
pub const LISTED: usize = 1_000;

/// How the run ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Status {
    Complete,
    Cancelled,
    Failed,
    /// The library was closed or opened again under it, or let go after an internal error.
    Interrupted,
}

impl Status {
    fn of(end: &End) -> (Status, Option<FailKind>) {
        match end {
            End::Complete => (Status::Complete, None),
            End::Cancelled => (Status::Cancelled, None),
            End::Failed(kind) => (Status::Failed, Some(*kind)),
            End::Torn(_) | End::Interrupted => (Status::Interrupted, None),
        }
    }

    /// `None`: it came to its end.
    pub fn stopped(self) -> Option<StoppedHow> {
        match self {
            Status::Complete => None,
            Status::Cancelled => Some(StoppedHow::Cancelled),
            Status::Failed => Some(StoppedHow::Failed),
            Status::Interrupted => Some(StoppedHow::Interrupted),
        }
    }
}

/// The record the import stopped at. `phase` and `sourceId` are what `skipRecord` takes.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RejectedRecord {
    pub phase: Phase,
    pub source_id: i64,
    /// The file or the collection.
    pub name: String,
    /// For the reader.
    pub reason: String,
}

/// What an import has done, by its rows in the library: the whole of it, however often it was continued.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Totals {
    pub added: u64,
    pub updated: u64,
    /// Images left out, or whose original was, and photos whose update was: each has a line in the exceptions file.
    pub skipped: u64,
    /// Albums added (the folders among them are in `albumFolders`).
    pub albums: u64,
    pub album_folders: u64,
    pub smart_albums: u64,
    pub stacks: u64,
    /// A photo to show: the first one added that is in the library, else the first one updated.
    pub first_photo: Option<u64>,
}

impl Totals {
    pub fn of(cat: &Catalog, import: ImportId) -> Totals {
        let mut t = Totals::default();
        let Some(rec) = cat.import(import) else { return t };
        let add = |n: &mut u64| *n = n.saturating_add(1);
        let live = |id| cat.photo(id).is_some_and(|p| !p.deleted);
        let mut first_updated = None;
        for rows in rec.chunks.values() {
            for row in &rows.photos {
                if row.skipped {
                    add(&mut t.skipped);
                } else if row.added {
                    add(&mut t.added);
                    t.first_photo = t.first_photo.or_else(|| row.photo.filter(|id| live(*id)).map(|id| id.0));
                } else if row.fp.is_some() {
                    add(&mut t.updated);
                    first_updated = first_updated.or_else(|| row.photo.filter(|id| live(*id)).map(|id| id.0));
                }
            }
            for album in rows.albums.iter().filter(|row| row.added).filter_map(|row| cat.album(row.album?)) {
                add(if album.folder {
                    &mut t.album_folders
                } else if album.is_smart() {
                    &mut t.smart_albums
                } else {
                    &mut t.albums
                });
            }
            t.stacks = t.stacks.saturating_add(rows.stacks.iter().filter(|row| row.added).count() as u64);
        }
        t.first_photo = t.first_photo.or(first_updated);
        t
    }
}

/// What the run that has just ended did. After a Continue, less than the import.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThisRun {
    /// Records of the catalog that were written, or noted.
    pub records: u64,
    /// Records left out because the library refused them (`onRejected`, `skipRecord`).
    pub rejected: u64,
    /// Photos not updated because their record is too large to be kept from before the import.
    pub too_large: u64,
    /// Members left out of an album because the photo has gone from the library.
    pub members_gone: u64,
    /// Albums that had gone when their members were to be added.
    pub albums_gone: u64,
}

impl ThisRun {
    fn of(c: &Counts) -> ThisRun {
        ThisRun { records: c.units, rejected: c.skipped, too_large: c.too_large, members_gone: c.members_gone, albums_gone: c.albums_gone }
    }
}

/// The result of `library.importLightroom` (a Lightroom catalog into a library in a folder).
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportReport {
    pub import: ImportId,
    pub source: String,
    pub status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<FailKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rejected: Option<RejectedRecord>,
    /// The library has a record of it, so it can be continued, taken back or forgotten unless it is complete (or `unsaved`).
    pub recorded: bool,
    /// It stopped at the very end: all of it is imported, and only the save of that is missing. The library is saved as soon as
    /// it can be; until then there is nothing to continue.
    pub unsaved: bool,
    #[serde(flatten)]
    pub totals: Totals,
    /// Images that were in the library and are as the catalog has them, or that the import leaves as they are. Known only once
    /// all were gone through: absent when the import is not complete.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unchanged: Option<u64>,
    /// Originals the catalog names that are not files here now.
    pub missing_count: u64,
    /// Photos of the library whose originals are still to be read (`library.readOriginals`).
    pub originals_to_read: u64,
    /// Photos whose saved settings could not all be read, of those this run has gone through; at most [`LISTED`].
    pub settings_warnings: Vec<ImportWarning>,
    pub settings_warnings_more: u64,
    /// About the catalog as a whole; at most [`LISTED`]. What is about one photo or collection is in the exceptions file.
    pub warnings: Vec<String>,
    pub warnings_more: u64,
    /// The names of colour labels the library took on, which had no photos and no such names. Absent: none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub label_names: Vec<LabelName>,
    /// The label set that the names were saved as. Absent: none was.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label_set: Option<String>,
    /// What was left out or changed on the way, one line for each. Absent: none was written.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exceptions_file: Option<PathBuf>,
    /// How many lines that file has. 0: there is nothing to look up in it.
    pub exceptions: u64,
    pub this_run: ThisRun,
}

/// A colour label's name in the library.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LabelName {
    /// `red`, `yellow`, `green`, `blue` or `purple`.
    pub label: ColorLabel,
    pub name: String,
}

/// What the run was told of the catalog, for its report.
pub struct Source {
    pub path: String,
    pub images: u64,
    pub missing: u64,
    pub warnings: Vec<String>,
    pub settings_warnings: Vec<ImportWarning>,
    /// The names of colour labels the import has set.
    pub label_names: Vec<(ColorLabel, String)>,
    /// The label set that was saved.
    pub label_set: Option<String>,
}

/// The first [`LISTED`] of `all`, and how many more there are.
fn listed<T>(mut all: Vec<T>) -> (Vec<T>, u64) {
    let more = all.len().saturating_sub(LISTED);
    all.truncate(LISTED);
    (all, more as u64)
}

fn file_of(s: &Session, import: ImportId, file: &FileOutcome) -> Option<PathBuf> {
    match (file, s.catalog_dir()) {
        (FileOutcome::Written(_), Some(dir)) => Some(exceptions_path(dir, import)),
        _ => None,
    }
}

/// What is true after an ending that could not be saved.
const ALL_DONE: &str = "All of it was done already, and that is saved as soon as the library can be written: there is nothing to continue. If the \
                        app is closed before, the library opens with it unfinished";

impl ImportReport {
    pub fn of(s: &Session, ended: Ended, source: Source) -> ImportReport {
        let (status, failure) = Status::of(&ended.end);
        let totals = Totals::of(&s.catalog, ended.import);
        let changed = totals.added.saturating_add(totals.updated).saturating_add(totals.skipped);
        let (settings_warnings, settings_warnings_more) = listed(source.settings_warnings);
        let (warnings, warnings_more) = listed(source.warnings);
        ImportReport {
            import: ended.import,
            source: source.path,
            status,
            failure,
            rejected: ended.rejected.map(|r| RejectedRecord { phase: r.phase, source_id: r.source_id, name: r.name, reason: r.reason }),
            recorded: s.catalog.import(ended.import).is_some(),
            unsaved: status == Status::Failed && s.catalog.import(ended.import).is_some_and(|rec| rec.header.status == ImportStatus::Complete),
            unchanged: (status == Status::Complete).then(|| source.images.saturating_sub(changed)),
            totals,
            missing_count: source.missing,
            originals_to_read: crate::cmd::read_originals::count_unread(&s.catalog) as u64,
            settings_warnings,
            settings_warnings_more,
            warnings,
            warnings_more,
            label_names: source.label_names.into_iter().map(|(label, name)| LabelName { label, name }).collect(),
            label_set: source.label_set,
            exceptions_file: file_of(s, ended.import, &ended.file),
            exceptions: if let FileOutcome::Written(written) = &ended.file { written.lines() } else { 0 },
            this_run: ThisRun::of(&ended.counts),
        }
    }

    /// Why it stopped, in words, with what to run to go on.
    pub fn stopped_message(&self) -> String {
        let what = match (self.status, self.failure) {
            (Status::Cancelled, _) => "was cancelled".to_string(),
            (_, Some(FailKind::DiskFull)) => "stopped: the library's drive is full. Free some space".to_string(),
            (_, Some(FailKind::LogWriteFailed)) => "stopped: the library could not be written".to_string(),
            (_, Some(FailKind::RecordRejected)) => match &self.rejected {
                Some(r) => {
                    let phase = serde_json::to_string(&r.phase).unwrap_or_default();
                    format!(
                        "stopped at a record the library refuses, {} ({}). To leave it out, continue with `skipRecord`: {{\"phase\": {phase}, \
                         \"sourceId\": {}}}, or with `onRejected`: \"skip\" for it and any others",
                        r.name, r.reason, r.source_id
                    )
                }
                None => "stopped at a record the library refuses".to_string(),
            },
            (Status::Interrupted, _) => "was interrupted: the library was closed or opened again".to_string(),
            _ => "stopped at an internal error; the log has the details".to_string(),
        };
        let then = if self.unsaved {
            ALL_DONE
        } else if self.recorded {
            "What it brought in so far stays. Run library.importLightroom for the same catalog with `onInterrupted`: \"continue\" to go on"
        } else {
            "Nothing was imported"
        };
        format!("the import of {} {what}. {then}", self.source)
    }
}

/// The result of `library.startOverImport`.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartOverReport {
    pub import: ImportId,
    pub source: String,
    pub status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<FailKind>,
    /// What this run did (less than the whole when it went on with one that was interrupted).
    pub this_run: OverCounts,
    /// How the updated photos and the albums stand at the end. Absent when it is not complete.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<OverFinal>,
    /// It stopped at the very end: all of it is taken back, and only the save of that is missing (see [`ImportReport::unsaved`]).
    pub unsaved: bool,
}

impl StartOverReport {
    pub fn of(s: &Session, ended: OverEnded, source: String) -> StartOverReport {
        let (status, failure) = Status::of(&ended.end);
        // (the record goes with the last step, which was applied; a library that was closed or opened again tells nothing)
        let unsaved = status == Status::Failed && s.catalog.import(ended.import).is_none();
        StartOverReport { import: ended.import, source, status, failure, this_run: ended.counts, result: ended.result, unsaved }
    }

    pub fn stopped_message(&self) -> String {
        let what = match (self.status, self.failure) {
            (Status::Cancelled, _) => "was cancelled",
            (_, Some(FailKind::DiskFull)) => "stopped: the library's drive is full. Free some space",
            (_, Some(FailKind::LogWriteFailed)) => "stopped: the library could not be written",
            (Status::Interrupted, _) => "was interrupted: the library was closed or opened again",
            _ => "stopped at an internal error; the log has the details. library.forgetImport gives it up and keeps what is there",
        };
        if self.unsaved {
            return format!("taking back import {} of {} {what}. {ALL_DONE}", self.import, self.source);
        }
        format!(
            "taking back import {} of {} {what}. What it did so far stays done; library.startOverImport {{\"import\": \"{}\"}} goes on with it",
            self.import, self.source, self.import
        )
    }
}

/// The result of `library.forgetImport`.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ForgetReport {
    pub import: ImportId,
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exceptions_file: Option<PathBuf>,
    /// The import was being taken back when that failed: what had been done by then.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_over_left: Option<StartOverLeft>,
}

impl ForgetReport {
    pub fn of(s: &Session, import: ImportId, source: String, done: Forgotten) -> ForgetReport {
        ForgetReport { import, source, exceptions_file: file_of(s, import, &done.file), start_over_left: done.left }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_is_cut_at_its_limit_and_the_rest_counted() {
        for (n, len, more) in
            [(0, 0, 0), (LISTED - 1, LISTED - 1, 0), (LISTED, LISTED, 0), (LISTED + 1, LISTED, 1), (LISTED * 2, LISTED, LISTED as u64)]
        {
            let (kept, rest) = listed((0..n).collect::<Vec<_>>());
            assert_eq!((kept.len(), rest, kept.last().copied()), (len, more, len.checked_sub(1)), "{n}");
        }
    }

    #[test]
    fn every_end_but_a_complete_one_is_a_stop() {
        for (end, status, failure, how) in [
            (End::Complete, Status::Complete, None, None),
            (End::Cancelled, Status::Cancelled, None, Some(StoppedHow::Cancelled)),
            (End::Failed(FailKind::DiskFull), Status::Failed, Some(FailKind::DiskFull), Some(StoppedHow::Failed)),
            (End::Interrupted, Status::Interrupted, None, Some(StoppedHow::Interrupted)),
        ] {
            let got = Status::of(&end);
            assert_eq!((got, got.0.stopped()), ((status, failure), how), "{end:?}");
        }
    }
}
