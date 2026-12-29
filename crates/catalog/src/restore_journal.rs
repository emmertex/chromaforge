//! `restore.journal`: the record of a restore that is under way, which says what is to move, where each file is going, and
//! which way the restore is going.
//!
//! A restore moves files in the library's own folder: the files it replaces go into `before-restore <stamp>/`, and the
//! files it brought from a backup go in from `.restore-<stamp>.staged/`. Between the first move and the last the library
//! is neither the old one nor the new one, so the journal is written first (atomically, and made durable), and a restore
//! that stops for any reason, a crash included, is finished or rolled back from it ([`crate::restore`]).
//!
//! The journal names each **target** by its path in the library, relative and with `/` between the parts, and the place
//! it is staged and the place it is set aside are worked out from that path and the stamp: there is no `from` and `to` in
//! the file to be wrong, or to point out of the folder. A journal is read as the hostile input it can be (a library folder
//! can come from anywhere): capped, no link followed, every path checked ([`RestoreJournal::validate`]), and one that
//! doesn't pass is never acted on.
//!
//! The journal's **direction** says what may be done with it: `forward` (finish, or roll back), `rolling-back` (only
//! continue rolling back), `committed` (the library is the restored one; the file stays so the restore can be undone while
//! the library has not moved past it) and `rolled-back` (nothing to do; the file is retired). The state of each target is
//! read from where its files are, never from a status in the journal, so a move that was done and not recorded is
//! handled.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::library_files::{Class, class_of};

pub const JOURNAL_FILE: &str = "restore.journal";
/// The journal format this build writes and reads.
pub const FORMAT: u32 = 1;
/// The most a journal is read as.
const MAX_BYTES: u64 = 16 << 20;
/// The most targets a journal lists (a restore has a few dozen, and up to 50,000 more for files added to content-named
/// folders).
pub const MAX_TARGETS: usize = 100_000;
/// How deep a target's path may go (`Immich/link/<account>.json` is three).
const MAX_DEPTH: usize = 8;
const MAX_PATH_BYTES: usize = 1_024;
const MAX_COMPONENT_BYTES: usize = 255;
/// The most a path to a backup is read as.
const MAX_BACKUP_PATH_BYTES: usize = 4_096;

/// The folder the files a restore replaced are set aside in: `before-restore <stamp>`.
pub const SET_ASIDE_PREFIX: &str = "before-restore ";
/// The folder a rolled-back restore leaves what it had put in place: `restore-abandoned-<stamp>`.
pub const ABANDONED_PREFIX: &str = "restore-abandoned-";
/// The staging folder of a restore: `.restore-<stamp>.staged` (`.restore-<stamp>.partial` while it is being filled).
pub const STAGING_PREFIX: &str = ".restore-";
pub const STAGED_SUFFIX: &str = ".staged";
pub const PARTIAL_SUFFIX: &str = ".partial";

/// Which way a restore is going.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Direction {
    /// The files are being moved: it may be finished, or rolled back.
    Forward,
    /// It is being undone: only more of the undoing is offered.
    RollingBack,
    /// Done: the library is the restored one (the journal is kept for an undo).
    Committed,
    /// Undone: nothing is left to do but to retire the file.
    RolledBack,
}

impl Direction {
    /// The word the journal and the reports use.
    pub const fn key(self) -> &'static str {
        match self {
            Direction::Forward => "forward",
            Direction::RollingBack => "rolling-back",
            Direction::Committed => "committed",
            Direction::RolledBack => "rolled-back",
        }
    }

    /// The library may not be opened: files are half moved.
    pub const fn blocks_open(self) -> bool {
        matches!(self, Direction::Forward | Direction::RollingBack)
    }
}

/// What is done with a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    /// The file the backup holds goes in; what was there is set aside.
    Replace,
    /// A store rewritten from the library's own and the backup's (a restore that trims): installed like `replace`, and
    /// the original is set aside.
    Trim,
    /// Only moved out of the way: the backup has no counterpart, and what is there cannot be kept.
    SetAside,
}

impl Kind {
    /// There is a staged file to move in.
    pub const fn installs(self) -> bool {
        !matches!(self, Kind::SetAside)
    }
}

/// One path of the library the restore changes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Target {
    /// Relative to the library folder, `/` between the parts. Never `..`, never absolute ([`valid_path`]).
    pub path: String,
    pub kind: Kind,
    /// There was something at the path when the plan was made, and it is to be set aside (always so for `setAside`).
    pub original: bool,
    /// The staged copy is a folder, moved whole.
    pub folder: bool,
    /// What the staged copy holds: its size (the sum of its files for a folder) and the number of files, which Finish
    /// checks before the restore is called done. Zero for `setAside`.
    pub bytes: u64,
    pub files: u64,
}

/// Where the restored catalog stood, for the undo's refusal ([`crate::restore::undo`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Restored {
    pub seq: Option<u64>,
    pub next_photo: Option<u64>,
    /// `next_photo` is the counter itself, not a lower bound.
    #[serde(default)]
    pub next_photo_exact: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreJournal {
    pub format: u32,
    /// `2026-10-10 153005` with `-N` when two restores fell in one second: names the three folders of the restore.
    pub stamp: String,
    /// The backup it came from, for the reports (never read back as a path to act on).
    pub backup: String,
    pub direction: Direction,
    pub targets: Vec<Target>,
    /// Every original is set aside, and the staged files are being put in. Recorded before the first of them goes in, so
    /// that a file whose set-aside copy is missing is taken for a restored one only when it can be one.
    #[serde(default)]
    pub installing: bool,
    /// Where the restored catalog stands: recorded with the first moves, and moved up once the library has been opened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restored: Option<Restored>,
}

impl RestoreJournal {
    pub fn staged_dir(&self, library: &Path) -> PathBuf {
        staged_dir(library, &self.stamp)
    }

    pub fn aside_dir(&self, library: &Path) -> PathBuf {
        aside_dir(library, &self.stamp)
    }

    pub fn abandoned_dir(&self, library: &Path) -> PathBuf {
        abandoned_dir(library, &self.stamp)
    }

    /// Whether this journal can be acted on: every field is one a restore of this build could have written. A hostile or
    /// damaged journal (a path out of the folder, a name twice, a path inside another's, a stamp that is not one) fails
    /// here and nothing is moved by it.
    pub fn validate(&self) -> Result<(), String> {
        if self.format > FORMAT {
            return Err(format!("it is journal format {}; this version reads format {FORMAT} and older", self.format));
        }
        if !crate::library::is_stamp(&self.stamp) {
            return Err(format!("{:?} is not a restore's stamp", self.stamp));
        }
        if self.backup.len() > MAX_BACKUP_PATH_BYTES {
            return Err("the backup's path is too long".into());
        }
        if self.targets.len() > MAX_TARGETS {
            return Err(format!("it lists more than {MAX_TARGETS} paths"));
        }
        let mut seen: HashSet<&str> = HashSet::new();
        for t in &self.targets {
            valid_path(&t.path).map_err(|why| format!("{:?}: {why}", t.path))?;
            if !seen.insert(t.path.as_str()) {
                return Err(format!("{:?} is listed twice", t.path));
            }
            if t.kind == Kind::SetAside && !t.original {
                return Err(format!("{:?} is set aside and there was nothing to set aside", t.path));
            }
            if t.kind == Kind::SetAside && (t.bytes != 0 || t.files != 0 || t.folder) {
                return Err(format!("{:?} is set aside and has a staged copy", t.path));
            }
        }
        // a path inside another's would be moved twice, once inside the thing that moved
        for t in &self.targets {
            let mut up = t.path.as_str();
            while let Some((parent, _)) = up.rsplit_once('/') {
                if seen.contains(parent) {
                    return Err(format!("{:?} is inside {parent:?}, which is listed too", t.path));
                }
                up = parent;
            }
        }
        match (self.direction, &self.restored) {
            (Direction::Committed, None) => Err("it is committed and does not say where the restored catalog stood".into()),
            _ => Ok(()),
        }
    }
}

pub fn staged_dir(library: &Path, stamp: &str) -> PathBuf {
    library.join(format!("{STAGING_PREFIX}{stamp}{STAGED_SUFFIX}"))
}

pub fn partial_dir(library: &Path, stamp: &str) -> PathBuf {
    library.join(format!("{STAGING_PREFIX}{stamp}{PARTIAL_SUFFIX}"))
}

pub fn aside_dir(library: &Path, stamp: &str) -> PathBuf {
    library.join(format!("{SET_ASIDE_PREFIX}{stamp}"))
}

pub fn abandoned_dir(library: &Path, stamp: &str) -> PathBuf {
    library.join(format!("{ABANDONED_PREFIX}{stamp}"))
}

/// The names a restore owns in the library's folder: no target may be one of them.
fn is_restore_name(first: &str) -> bool {
    first == JOURNAL_FILE
        || first.starts_with(STAGING_PREFIX)
        || first.starts_with(SET_ASIDE_PREFIX)
        || first.starts_with(ABANDONED_PREFIX)
        || first.starts_with(crate::lock::LOCK)
}

/// Whether `path` is one a restore may change: relative, `/` between the parts, no part empty, `.` or `..`, nothing a
/// file system reads as more than a name (a backslash, a drive or stream colon, a control character), not deeper than a
/// library goes, and in the library's own table: the first part is a name the app classified, never the photos
/// (`Originals`, `Synced`), the backups, a secret, or a working file, and never a whole folder of what other programs
/// hold (`Immich`, `Interop`: only a file inside one).
pub fn valid_path(path: &str) -> Result<(), String> {
    if path.is_empty() || path.len() > MAX_PATH_BYTES {
        return Err("not a usable length".into());
    }
    let parts: Vec<&str> = path.split('/').collect();
    if parts.len() > MAX_DEPTH {
        return Err("nested deeper than a library goes".into());
    }
    for part in &parts {
        if part.is_empty() || *part == "." || *part == ".." {
            return Err("has an empty part, `.` or `..`".into());
        }
        if part.len() > MAX_COMPONENT_BYTES {
            return Err("has a part that is too long for a name".into());
        }
        if part.chars().any(|c| c.is_control() || c == '\\' || c == ':') {
            return Err("has a character that is not part of a name".into());
        }
    }
    let Some(first) = parts.first() else { return Err("is empty".into()) };
    if is_restore_name(first) {
        return Err("is a name a restore owns".into());
    }
    match class_of(first) {
        None => Err("is not a name of the library's table".into()),
        // (every class is named: a new one is not movable until someone decides that it is)
        Some(Class::BackupRoot | Class::Secret | Class::Transient | Class::SetAside | Class::Evidence) => {
            Err("is not something a restore moves".into())
        }
        // what other programs hold is never moved but for the files of it named here: the app's own records of them
        Some(Class::Foreign) => {
            let path = parts.join("/");
            if path == crate::library_files::LIGHTROOM_INDEX || crate::library_files::is_catalog_tied(&path) {
                Ok(())
            } else {
                Err("holds files that belong to other programs".into())
            }
        }
        Some(Class::Catalog | Class::UserMade | Class::Paired | Class::Bulky | Class::SessionState | Class::Undecided) => Ok(()),
    }
}

/// What the library's folder holds of a restore journal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JournalState {
    /// No `restore.journal`.
    Absent,
    /// A journal that can be acted on, going this way.
    Present(Direction),
    /// A `restore.journal` that can't be used (too large, a link, not a journal, one that [`RestoreJournal::validate`]
    /// refuses): not acted on; the folder is a half-restored library nobody can say more about.
    Unreadable(String),
}

/// What `dir` holds of a journal, read without a lock and without writing: the one definition every lock-free predicate is
/// a test on (`is_library` is true for anything but [`JournalState::Absent`], `needs_migration` is false while the
/// direction [`blocks_open`](Direction::blocks_open)).
pub fn state(dir: &Path) -> JournalState {
    match read(dir) {
        Ok(None) => JournalState::Absent,
        Ok(Some(j)) => JournalState::Present(j.direction),
        // (a restore that says it is over left no half of anything: a record this version can't act on, one that names a
        // file it does not know among them, is no reason to keep the library shut)
        Err(why) => match over(&dir.join(JOURNAL_FILE)) {
            Some(direction) => JournalState::Present(direction),
            None => JournalState::Unreadable(why),
        },
    }
}

/// The direction of the journal at `file` when it is one of a restore that is over, read for that alone.
fn over(file: &Path) -> Option<Direction> {
    #[derive(Deserialize)]
    struct Over {
        direction: String,
    }
    let bytes = crate::safe_file::read_no_follow_max(file, MAX_BYTES).ok()?;
    let journal: Over = serde_json::from_slice(&bytes).ok()?;
    [Direction::Committed, Direction::RolledBack].into_iter().find(|d| d.key() == journal.direction)
}

/// A restore is unfinished in `dir`, or has left a record that can't be read: the folder must not be opened, migrated or
/// read as a library (the test every lock-free predicate makes; the guard after the lock is [`crate::restore_apply::guard`]).
pub fn unfinished(dir: &Path) -> bool {
    match state(dir) {
        JournalState::Absent => false,
        JournalState::Present(d) => d.blocks_open(),
        JournalState::Unreadable(_) => true,
    }
}

/// A journal is there, whatever it says: the folder is (or was) a library, so it is not a place to make a new one.
pub fn exists(dir: &Path) -> bool {
    state(dir) != JournalState::Absent
}

/// The journal's direction, or `None` for no journal or one that can't be read ([`state`] says which).
pub fn restore_journal_present(dir: &Path) -> Option<Direction> {
    match state(dir) {
        JournalState::Present(d) => Some(d),
        JournalState::Absent | JournalState::Unreadable(_) => None,
    }
}

/// The journal in `dir`: `None` when there is none, an error saying why when there is one that can't be used.
pub fn read(dir: &Path) -> Result<Option<RestoreJournal>, String> {
    read_file(&dir.join(JOURNAL_FILE))
}

/// The journal at `file`, which is read as [`read`] reads one.
pub fn read_file(file: &Path) -> Result<Option<RestoreJournal>, String> {
    let bytes = match crate::safe_file::read_no_follow_max(file, MAX_BYTES) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{JOURNAL_FILE} can't be read: {e}")),
    };
    // (the format first: a newer one may hold words this version can't parse at all)
    #[derive(Deserialize)]
    struct Head {
        format: u32,
    }
    if let Ok(head) = serde_json::from_slice::<Head>(&bytes)
        && head.format > FORMAT
    {
        return Err(format!("{JOURNAL_FILE} can't be used: it is journal format {}; this version reads format {FORMAT} and older", head.format));
    }
    let journal: RestoreJournal = serde_json::from_slice(&bytes).map_err(|e| format!("{JOURNAL_FILE} isn't a restore's journal: {e}"))?;
    journal.validate().map_err(|why| format!("{JOURNAL_FILE} can't be used: {why}"))?;
    Ok(Some(journal))
}

/// Write `journal` as `dir`'s, atomically (the file is whole or it is the one before), and make the folder durable.
pub fn write(dir: &Path, journal: &RestoreJournal) -> io::Result<()> {
    write_file(&dir.join(JOURNAL_FILE), journal)?;
    crate::safe_file::try_sync_dir(dir)
}

/// Whether `journal`, written as [`write`] writes it, can be read back (with room for the direction to change).
pub(crate) fn fits(journal: &RestoreJournal) -> bool {
    serde_json::to_vec_pretty(journal).is_ok_and(|json| (json.len() as u64) < MAX_BYTES - 1024)
}

pub(crate) fn write_file(file: &Path, journal: &RestoreJournal) -> io::Result<()> {
    let json = serde_json::to_vec_pretty(journal).map_err(io::Error::other)?;
    crate::safe_file::write_atomic(file, &json)
}
