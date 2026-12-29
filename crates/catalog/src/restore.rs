//! Restore a library from a backup, in place: [`plan_and_stage`] reads the backup and builds the plan, [`apply`] moves the
//! files (steps 5 and 6 of the restore), and [`finish`], [`roll_back`] and [`undo`] bring a restore that stopped, or one
//! that was done, to one end or the other. Nothing here knows of a session or of any store but the catalog: quiescing and
//! forgetting the stores of a running app, closing the library and reopening it are the engine's (it holds the lock the
//! plan travels with, and hands it to [`apply`]).
//!
//! **What a restore does with a name.** Each name in the backup that the library's table keeps
//! ([`crate::library_files`]) replaces the library's own, whose original is set aside in `before-restore <stamp>/` (never
//! deleted). A name the backup lacks stays, except the catalog's files, which move as one set (a v3 copy has no
//! `catalog.redb`: the library's would be replayed against the copy's log), and what a restore cannot keep without
//! checking it against the restored catalog: the caches tied to a photo id, which are set aside here (or, by default, cut
//! down to the photos the restored catalog holds and filled from the backup: the engine's `restore_caches`). The settings are merged, not copied: this machine's backup folder,
//! preview settings, window layout and last backup stay, the backup's other settings come. The lineage records the fork.
//!
//! **Staging.** The files come from the backup into `.restore-<stamp>.partial/` through a copier that follows no link and
//! checks every byte it wrote; the catalog is checked on a throwaway copy (the check opens the store for writing); then
//! the folder is renamed `.restore-<stamp>.staged/`. Until [`apply`] writes the journal, the library has not been touched
//! and the [`Plan`] removes its staging when dropped.
//!
//! **Moves.** [`apply`] writes `restore.journal` (atomically, durably) and then renames: every original that is replaced
//! or set aside goes into `before-restore <stamp>/` at the same relative path, then every staged file goes into place,
//! then the sizes are checked and the journal is rewritten `committed`. Nothing is deleted. The state of each path is read
//! from where its files are (library, staged, aside), never from the journal's say, so a rename that was done and not
//! recorded, or a restore stopped at any point, is finished or rolled back the same way ([`finish`], [`roll_back`]).

use serde::Deserialize as _;
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::library::{CatalogSettings, now_secs};
use crate::library_files::{CATALOG_TIED, Class, DB_FILE, LIBRARY_FILES, LibraryEntry, SETTINGS_FILE, Tie, library_entry, name_matches};
use crate::lineage::{self, Epoch, Lineage, MAX_EPOCHS};
use crate::lock::LibraryLock;
use crate::manifest::{self, MANIFEST_FILE, Manifest};
use crate::restore_apply::killed;
use crate::restore_journal::{Kind, Restored, STAGING_PREFIX, Target, abandoned_dir, aside_dir, partial_dir, staged_dir};
use crate::restore_lineage::{self, Assessment, Outcome};
use crate::upgrade_backup::{
    CopyControl, CopyPhase, Folders, MAX_TREE_DEPTH, copy_verified_no_follow, folders_of, is_cancelled, is_full, keep_modified, max_tree_entries,
    sync_tree,
};

/// The most entries a backup folder is read as, and a folder store of a backup holds.
pub(crate) const MAX_ENTRIES: usize = 100_000;

/// Names [`MAX_ENTRIES`] where a test lowers it.
#[cfg(test)]
pub(crate) const ENTRIES_LIMIT: &str = "restore entries";

#[cfg(not(test))]
fn max_entries() -> usize {
    MAX_ENTRIES
}

#[cfg(test)]
fn max_entries() -> usize {
    lcc_testkit::limit::or(ENTRIES_LIMIT, MAX_ENTRIES)
}
/// The most a settings file of a backup is read as.
const MAX_SETTINGS_BYTES: u64 = 16 << 20;
/// How much room beyond the staged files a restore asks the library's drive for.
pub(crate) const SPACE_MARGIN: u64 = 64 << 20;
const THROWAWAY: &str = ".check";

/// Why a restore did not happen, or did not finish.
#[derive(Debug, thiserror::Error)]
pub enum RestoreError {
    /// Nothing in the library was touched.
    #[error("{0}")]
    Refused(String),
    /// The backup was written by a newer version of the app.
    #[error("This backup was written by a newer version of the app ({0}). Update the app to restore it. The library was left unchanged.")]
    Newer(String),
    /// The user stopped it while the library was still untouched.
    #[error("The restore was cancelled. The library was left unchanged.")]
    Cancelled,
    /// Files were being moved when it stopped: the journal says where things are, and it can be finished or rolled back.
    #[error("The restore did not finish: {why}. Finish it or roll it back (the record is {}).", .journal.display())]
    Incomplete { journal: PathBuf, why: String },
}

pub(crate) fn refused(why: impl Into<String>) -> RestoreError {
    RestoreError::Refused(why.into())
}

fn io_refused(what: &str, e: &io::Error) -> RestoreError {
    RestoreError::Refused(format!("{what}: {e}"))
}

/// A path is there (a link counts, and is not followed).
pub(crate) fn exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

// ---- reading a backup -----------------------------------------------------------------------------------------------

/// One thing the backup holds that the restore takes.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Source {
    /// Relative to the backup folder and to the library's, `/` between the parts.
    path: String,
    folder: bool,
    /// A folder taken whole, at any depth.
    tree: bool,
}

/// What the table says a kept name is: a file, a folder of files, or a tree.
fn shape_of(name: &str) -> (bool, bool) {
    if name == SETTINGS_FILE {
        return (false, false);
    }
    crate::library_files::entry_for(name).map_or((false, false), |f| (f.folder, f.tree))
}

/// The most files a restore adds one by one to content-named folders the library already has (each is a path of the
/// restore's journal, which holds [`crate::restore_journal::MAX_TARGETS`]); the rest are left to be made again.
const MAX_ADDED: usize = 50_000;

/// One thing a restore stages: the path it goes to, and its files as `(path inside it, the backup's file, length)`.
type Listed = (Source, Vec<(String, PathBuf, u64)>);

/// The longest name a file added one by one may have: the app's own are under 60, and longer ones would let 50,000
/// paths outgrow the journal.
const MAX_ADDED_NAME: usize = 100;

/// Whether `path` is of a cache the app makes again ([`crate::library_files::LibraryFile::remade`]).
pub(crate) fn remade(path: &str) -> bool {
    crate::library_files::entry_for(top_of(path)).is_some_and(|f| f.remade)
}

/// What the room on the library's drive allows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Room {
    All,
    /// The catalog and the user's files, without the caches.
    NoCaches,
    Refused,
}

/// Whether a restore that needs `need` bytes, `caches` of them for caches, goes on a drive with `free`.
fn room_for(free: u64, need: u64, caches: u64) -> Room {
    if free >= need {
        Room::All
    } else if caches > 0 && free >= need.saturating_sub(caches) {
        Room::NoCaches
    } else {
        Room::Refused
    }
}

/// The extension of the files of the content-named folder `path` ([`crate::library_files::LibraryFile::content_named`]).
pub(crate) fn content_named(path: &str) -> Option<&'static str> {
    crate::library_files::content_named_extension(path)
}

/// What a restore takes of the backup's content-named folder `s`: the whole of it when the library has none, else each
/// file the library lacks (what it has of the same name was made from the same things, so it stays). Nothing where the
/// library's folder can't be added to, a link or another drive, or where the backup holds none: `notes` says why.
fn content_named_sources(
    dir: &Path,
    backup: &Path,
    s: &Source,
    extension: &str,
    room: &mut usize,
    notes: &mut Vec<String>,
    skipped: &mut u64,
) -> Result<Vec<Listed>, RestoreError> {
    let mut leave = |why: String, notes: &mut Vec<String>| {
        notes.push(why);
        *skipped += 1;
        Ok(Vec::new())
    };
    let mut files = match list_no_follow(&backup.join(&s.path), !s.tree) {
        Ok(files) => files,
        Err(e) => return leave(format!("{} in the backup can't be read, so nothing is put back from it: {e}", s.path), notes),
    };
    files.retain(|(rel, _, _)| Path::new(rel).extension().is_some_and(|x| x == extension));
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let here = dir.join(&s.path);
    match fs::symlink_metadata(&here) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![(s.clone(), files)]),
        Err(e) => return leave(format!("{} can't be read, so nothing is put back into it: {e}", s.path), notes),
        Ok(m) if m.is_dir() && same_drive(dir, &here) => {}
        Ok(_) => {
            return leave(
                format!(
                    "{} in the library is a link, a file or on another drive, so nothing is put back into it; what is missing there is made again.",
                    s.path
                ),
                notes,
            );
        }
    }
    let mut out = Vec::new();
    let (mut left, mut unusable) = (0u64, 0u64);
    for (rel, from, bytes) in files {
        let path = format!("{}/{rel}", s.path);
        // (the app's names are short, flat and plain: another would not go into the restore's record)
        if rel.len() > MAX_ADDED_NAME || rel.contains('/') || crate::restore_journal::valid_path(&path).is_err() {
            unusable += 1;
            continue;
        }
        match exists(&dir.join(&path)) {
            Ok(true) => continue,
            Ok(false) => {}
            Err(_) => {
                unusable += 1;
                continue;
            }
        }
        if *room == 0 {
            left += 1;
            continue;
        }
        *room -= 1;
        out.push((Source { path, folder: false, tree: false }, vec![(String::new(), from, bytes)]));
    }
    if left > 0 {
        notes.push(format!("{left} files of {} in the backup are not put back (more than a restore adds at once); they are made again.", s.path));
    }
    if unusable > 0 {
        notes.push(format!("{unusable} files of {} in the backup can't be put back under their names; they are made again.", s.path));
    }
    *skipped += left + unusable;
    Ok(out)
}

/// What a backup holds that a restore takes, and what it ignores (with why).
struct Contents {
    sources: Vec<Source>,
    ignored: Vec<String>,
}

fn read_contents(backup: &Path) -> Result<Contents, RestoreError> {
    let meta = fs::symlink_metadata(backup).map_err(|e| io_refused(&format!("{} can't be read", backup.display()), &e))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(refused(format!("{} is not a backup folder", backup.display())));
    }
    let mut sources = Vec::new();
    let mut ignored = Vec::new();
    let mut seen = 0usize;
    for item in fs::read_dir(backup).map_err(|e| io_refused(&format!("{} can't be read", backup.display()), &e))? {
        seen += 1;
        if seen > max_entries() {
            return Err(refused(format!("{} holds more than {} entries", backup.display(), max_entries())));
        }
        let item = item.map_err(|e| io_refused(&format!("{} can't be read", backup.display()), &e))?;
        let Some(name) = item.file_name().to_str().map(str::to_string) else {
            ignored.push(format!("{}: a name that is not text", item.file_name().to_string_lossy()));
            continue;
        };
        if name == MANIFEST_FILE || name == manifest::NOTE_FILE || name == crate::lock::LOCK || name == crate::lock::OWNER {
            continue;
        }
        let kind = item.file_type().map_err(|e| io_refused(&format!("{name} can't be read"), &e))?;
        match library_entry(&name) {
            // the entry file is a stub the library writes itself when it is missing
            LibraryEntry::Kept if name != SETTINGS_FILE && crate::library_files::is_entry_file(&name) => {
                ignored.push(format!("{name}: the entry file is the library's own"))
            }
            LibraryEntry::Kept => {
                if remade(&name) && (kind.is_symlink() || shape_of(&name).0 != kind.is_dir()) {
                    ignored.push(format!("{name}: not a file or folder a backup makes, so its cache is not restored"));
                    continue;
                }
                if kind.is_symlink() {
                    return Err(refused(format!("{name} in the backup is a link; a backup does not hold one, and a restore follows none")));
                }
                let (folder, tree) = shape_of(&name);
                if folder != kind.is_dir() || !(kind.is_dir() || kind.is_file()) {
                    return Err(refused(format!("{name} in the backup is not what the library keeps under that name")));
                }
                sources.push(Source { path: name, folder, tree });
            }
            LibraryEntry::NotKept(_) => ignored.push(format!("{name}: a backup does not hold this")),
            LibraryEntry::Unknown => ignored.push(format!("{name}: not a name this version knows")),
        }
    }
    // a kept name inside a folder the backup does not take whole (`Interop/lightroom-index.json`)
    for f in LIBRARY_FILES.iter().filter(|f| f.fate == crate::library_files::Fate::Kept && f.name.contains('/')) {
        let at = backup.join(f.name);
        match folders_of(backup, f.name).map_err(|e| io_refused(&format!("{} can't be read", f.name), &e))? {
            Folders::Real => {}
            Folders::Missing => continue,
            Folders::Elsewhere => {
                if at.try_exists().map_err(|e| io_refused(&format!("{} can't be read", f.name), &e))? {
                    return Err(refused(format!(
                        "{} in the backup is behind a link; a backup does not hold one, and a restore follows none",
                        f.name
                    )));
                }
                continue;
            }
        }
        match fs::symlink_metadata(&at) {
            Ok(m) if m.is_file() => sources.push(Source { path: f.name.to_string(), folder: false, tree: false }),
            Ok(m) if m.file_type().is_symlink() => {
                return Err(refused(format!("{} in the backup is a link; a backup does not hold one, and a restore follows none", f.name)));
            }
            Ok(_) => return Err(refused(format!("{} in the backup is not a file", f.name))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(io_refused(&format!("{} can't be read", f.name), &e)),
        }
    }
    sources.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(Contents { sources, ignored })
}

/// The regular files under `root` as `(relative path, path, length)`, sorted. A link anywhere is an error, as is a
/// special file, a tree with more than [`crate::upgrade_backup::MAX_TREE_ENTRIES`] entries or deeper than [`MAX_TREE_DEPTH`]; `flat` takes only
/// the files directly inside (a folder of a library's own state).
fn list_no_follow(root: &Path, flat: bool) -> io::Result<Vec<(String, PathBuf, u64)>> {
    list_no_follow_capped(root, flat, max_tree_entries())
}

fn list_no_follow_capped(root: &Path, flat: bool, cap: usize) -> io::Result<Vec<(String, PathBuf, u64)>> {
    let mut found = Vec::new();
    let mut seen = 0usize;
    let mut pending = vec![(root.to_path_buf(), String::new(), 0usize)];
    while let Some((folder, prefix, depth)) = pending.pop() {
        for entry in fs::read_dir(&folder)? {
            seen += 1;
            if seen > cap {
                return Err(io::Error::other(format!("{} holds more than {cap} entries", root.display())));
            }
            let entry = entry?;
            let meta = fs::symlink_metadata(entry.path())?;
            let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
            if meta.file_type().is_symlink() {
                return Err(io::Error::other(format!("{name} is a link; a backup does not hold one, and a restore follows none")));
            } else if meta.is_dir() {
                if flat {
                    continue;
                }
                if depth + 1 > MAX_TREE_DEPTH {
                    return Err(io::Error::other(format!("{} is nested deeper than {MAX_TREE_DEPTH} folders", root.display())));
                }
                pending.push((entry.path(), format!("{name}/"), depth + 1));
            } else if meta.is_file() {
                found.push((name, entry.path(), meta.len()));
            } else {
                return Err(io::Error::other(format!("{name} is not a file or a folder")));
            }
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(found)
}

/// What a staged or restored path holds: its size and its number of files (1 for a file), links not followed.
pub(crate) fn weigh(path: &Path, folder: bool) -> io::Result<(u64, u64)> {
    let meta = fs::symlink_metadata(path)?;
    if folder {
        if !meta.is_dir() {
            return Err(io::Error::other(format!("{} is not a folder", path.display())));
        }
        let files = list_no_follow(path, false)?;
        let bytes = files.iter().fold(0u64, |a, (_, _, n)| a.saturating_add(*n));
        Ok((bytes, files.len() as u64))
    } else {
        if !meta.is_file() {
            return Err(io::Error::other(format!("{} is not a file", path.display())));
        }
        Ok((meta.len(), 1))
    }
}

// ---- the plan -------------------------------------------------------------------------------------------------------

/// What the plan does with one path, for the report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// The backup's file replaces the library's, which is set aside.
    Replace,
    /// The backup's file is added: the library has none.
    Add,
    /// Moved out of the way: the backup has no counterpart and the library's cannot be kept.
    SetAside,
    /// The library's own store, cut down to what the restored catalog backs, replaces it (the original is set aside).
    Trim,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub path: String,
    pub action: Action,
    pub class: Option<Class>,
    pub why: &'static str,
}

/// What a plan will do, and what it leaves.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// What of the backup's caches the restore does not bring back.
    pub caches_not_restored: CachesNotRestored,
    /// The caches tied to photo ids were set aside whole, not cut down to what the restored catalog backs.
    pub caches_set_aside: bool,
    pub items: Vec<Item>,
    /// Names in the backup that a restore does not take, each with why.
    pub ignored: Vec<String>,
    /// What the plan could not do exactly, said plainly.
    pub notes: Vec<String>,
    /// The bytes staged.
    pub staged_bytes: u64,
    /// What reworking the caches did, store by store ([`Plan::rework_caches`]); empty before it is run.
    pub caches: Vec<crate::restore_caches::CacheChange>,
    /// How many photos will be searched for faces again, from what the reworked scanned set drops (`None`: not known).
    pub rescan_photos: Option<u64>,
}

/// What of a backup's caches ([`crate::library_files::LibraryFile::remade`]) a restore does not bring back. The
/// catalog and the user's files are never among them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CachesNotRestored {
    /// The backup itself was made without all of them.
    pub backup_incomplete: bool,
    /// There was no room for them on the library's drive.
    pub no_room: bool,
    /// Files or folders left out: unreadable, damaged, or with nowhere in the library to go.
    pub skipped: u64,
}

/// The note both a plan and a preview give of a backup that was made without all of its caches.
const INCOMPLETE_BACKUP: &str = "This backup was made without all of the caches, so those are not restored from it.";

/// The staging folder: removed when dropped, unless the journal has taken it over.
pub(crate) struct Staging {
    pub(crate) dir: PathBuf,
    library: PathBuf,
    pub(crate) armed: bool,
}

impl Staging {
    fn is_ours(&self) -> bool {
        self.dir.parent() == Some(self.library.as_path())
            && self.dir.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(STAGING_PREFIX))
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        // (a simulated crash leaves it as a real one would)
        if self.armed && self.is_ours() && !killed() {
            // (a folder this restore made and that no journal names: removing it is the cleanup, and if it fails the next
            // restore and Library Settings offer to remove it)
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

/// The libraries of this process that have a plan staged (one staged plan exists per library at a time).
static LIVE: std::sync::Mutex<Vec<(PathBuf, String)>> = std::sync::Mutex::new(Vec::new());

/// A library's place in [`LIVE`], given up when the plan is dropped.
struct Live {
    key: PathBuf,
}

impl Live {
    fn claim(dir: &Path) -> Result<Live, RestoreError> {
        let key = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        let mut live = LIVE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((_, stamp)) = live.iter().find(|(d, _)| *d == key) {
            return Err(refused(format!("A restore of this library is already staged (made at {stamp}). Apply it or cancel it first.")));
        }
        live.push((key.clone(), String::new()));
        Ok(Live { key })
    }

    fn stamped(&self, stamp: &str) {
        let mut live = LIVE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = live.iter_mut().find(|(d, _)| *d == self.key) {
            entry.1 = stamp.to_string();
        }
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        LIVE.lock().unwrap_or_else(std::sync::PoisonError::into_inner).retain(|(d, _)| *d != self.key);
    }
}

/// A restore that is planned and staged: nothing in the library has been touched. Dropping it removes the staging.
pub struct Plan {
    pub(crate) dir: PathBuf,
    pub(crate) backup: PathBuf,
    pub(crate) stamp: String,
    pub(crate) staging: Staging,
    pub(crate) targets: Vec<Target>,
    pub(crate) report: Report,
    pub(crate) restored: Restored,
    pub(crate) lock: Option<LibraryLock>,
    /// The user confirmed going on where the lock can't be held (a file system without `flock`).
    pub(crate) unlocked_ok: bool,
    /// What was staged from the backup, by path (what [`Plan::recompute`] plans the library's side against).
    pub(crate) staged: Vec<Staged>,
    /// Which catalog files the backup holds, to say which of the library's are set aside.
    backup_has: BTreeSet<String>,
    /// This plan is the one staged for its library in this process.
    _live: Live,
    /// What the library's history and the backup's say of each other, and what it was made from (so that the trim point can be
    /// worked out again with the library's counter once it is known exactly).
    pub(crate) assessment: Assessment,
    pub(crate) relation: Relation,
    /// [`Plan::rework_caches`] has run: the targets are no longer what [`Plan::recompute`] would make from what was staged.
    pub(crate) reworked: bool,
}

/// The two histories a restore relates ([`restore_lineage`]), kept by the plan.
#[derive(Clone, Debug, Default)]
pub struct Relation {
    pub(crate) library_chain: Option<Lineage>,
    pub(crate) backup_chain: Option<Lineage>,
    pub(crate) library_id: Option<String>,
    pub(crate) backup_id: Option<String>,
    pub(crate) backup_next: Option<u64>,
    /// The library's counter as far as the plan could read it without opening the store for writing: the head record's, a lower
    /// bound (`None`: not readable).
    pub(crate) library_next: Option<u64>,
}

impl Relation {
    /// The library's last recorded fork, where the backup has no chain to be compared with it ([`CacheJob::reissued_from`]).
    pub(crate) fn reissued_from(&self) -> Option<u64> {
        if self.backup_chain.is_some() {
            return None;
        }
        self.library_chain.as_ref().and_then(|c| c.epochs.iter().rev().find_map(|e| e.fork_at))
    }

    /// The assessment of the two histories, with `library_next` as the library's counter.
    pub fn assess(&self, library_next: Option<u64>) -> Assessment {
        let library = restore_lineage::Side { chain: self.library_chain.as_ref(), library_id: self.library_id.as_deref(), next_photo: library_next };
        let backup = restore_lineage::Side { chain: self.backup_chain.as_ref(), library_id: self.backup_id.as_deref(), next_photo: self.backup_next };
        restore_lineage::assess(&library, &backup)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Staged {
    pub(crate) path: String,
    pub(crate) folder: bool,
    pub(crate) bytes: u64,
    pub(crate) files: u64,
}

impl Plan {
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn backup(&self) -> &Path {
        &self.backup
    }

    pub fn stamp(&self) -> &str {
        &self.stamp
    }

    pub fn targets(&self) -> &[Target] {
        &self.targets
    }

    pub fn report(&self) -> &Report {
        &self.report
    }

    /// How the library and the backup are related, and the trim point from what the plan could read of the library's counter.
    pub fn assessment(&self) -> Assessment {
        self.assessment
    }

    /// The trim point with the library's counter given exactly (an open library's, from the session).
    pub fn trim_point(&self, library_next: Option<u64>) -> Option<u64> {
        self.relation.assess(library_next).trim_point
    }

    /// Where the restored catalog stands (what an undo is refused against).
    pub fn restored(&self) -> Restored {
        self.restored
    }

    /// The lock of the library this plan was made against, if it holds one (a closed library's: it travels with the plan;
    /// an open library's is the session's, handed over at the close with [`Plan::hold_lock`]).
    pub fn lock_held(&self) -> bool {
        self.lock.as_ref().is_some_and(LibraryLock::held)
    }

    /// The plan has the library's lock and the file system could not lock it (some network shares).
    pub fn lock_unsupported(&self) -> bool {
        self.lock.as_ref().is_some_and(|l| !l.held())
    }

    /// Record that the user confirmed going on without a lock that can be held (the library is on a file system that does
    /// not lock). Where it does not, the report says so: a restore that was confirmed without being previewed shows it too.
    pub fn allow_unlocked(&mut self) {
        if self.lock_unsupported() && !self.unlocked_ok {
            self.report.notes.push(RESTORED_UNLOCKED.into());
        }
        self.unlocked_ok = true;
    }

    /// Give the plan the lock of the library, taken out of the session that closed it.
    pub fn hold_lock(&mut self, lock: LibraryLock) {
        self.lock = Some(lock);
    }

    /// Take the lock back without applying (the restore was cancelled, or refused after the close): the library reopens with
    /// it in hand.
    pub fn take_lock(&mut self) -> Option<LibraryLock> {
        self.lock.take()
    }

    /// Plan the library's side again now that its writers are stopped: what is in place (what is set aside, what is a
    /// replacement and what an addition) and the merged settings, which the interface saves as it runs. `true` when the
    /// plan's paths or kinds changed, which the caller shows again before going on; a settings file that changed only
    /// re-merges.
    pub fn recompute(&mut self) -> Result<bool, RestoreError> {
        if self.reworked {
            return Err(refused("the caches were already reworked against the staged catalog; plan again before the library is closed"));
        }
        let before = self.targets.clone();
        if let Some(bytes) = merge_settings(&self.dir, &self.backup, &self.staging.dir, self.assessment.outcome == Outcome::Contradicted)? {
            // (the staged settings file is the one the plan wrote: replaced whole, never appended to)
            if let Some(entry) = self.staged.iter_mut().find(|s| s.path == SETTINGS_FILE) {
                entry.bytes = bytes;
            }
        }
        self.targets = plan_targets(&self.dir, &self.staged, &self.backup_has, self.relation.backup_next, true)?;
        self.report = report_of(&self.targets, &self.report);
        Ok(self.targets.iter().map(|t| (&t.path, t.kind, t.original)).ne(before.iter().map(|t| (&t.path, t.kind, t.original))))
    }
}

/// Merge the library's settings into the backup's and stage the result: its size, or `None` when the backup has no settings
/// that can be used.
fn merge_settings(dir: &Path, backup: &Path, staging: &Path, adopt_backup_id: bool) -> Result<Option<u64>, RestoreError> {
    let Some(settings) = backup_settings(backup) else { return Ok(None) };
    let merged = merged_settings(dir, settings, adopt_backup_id);
    let json = serde_json::to_vec_pretty(&merged).map_err(|e| refused(e.to_string()))?;
    crate::safe_file::write_atomic(&staging.join(SETTINGS_FILE), &json).map_err(|e| io_refused("the merged settings can't be staged", &e))?;
    Ok(Some(json.len() as u64))
}

/// The backup's `catalog-settings.json` as the settings it holds: `None` when it has none or it can't be used (the library's
/// own then stay).
fn backup_settings(backup: &Path) -> Option<CatalogSettings> {
    let bytes = crate::safe_file::read_no_follow_max(&backup.join(SETTINGS_FILE), MAX_SETTINGS_BYTES).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// What the restored library's settings are: the backup's, but for what belongs to this machine and this moment. The
/// backup folder, the preview settings, the window layout and the last backup stay as they are in place (a restore is not
/// a backup); the library's id stays (the library is the same one); the exit mark is cleared, so that the next exit sees a
/// library changed since its last backup. A settings file in place that can't be read leaves those at their defaults.
fn merged_settings(dir: &Path, mut backup: CatalogSettings, adopt_backup_id: bool) -> CatalogSettings {
    let inplace = crate::library::settings_in(dir).ok().flatten();
    match inplace {
        Some(here) => {
            backup.backup_dir = here.backup_dir;
            backup.previews = here.previews;
            backup.windows = here.windows;
            backup.panels = here.panels;
            backup.last_backup = here.last_backup;
            // (the library stays the same one, unless the backup is another library's: then the id is the backup's)
            if !adopt_backup_id {
                backup.library_id = here.library_id.or(backup.library_id);
            }
        }
        None => {
            backup.backup_dir = None;
            backup.previews = None;
            backup.windows = None;
            backup.panels = None;
            backup.last_backup = None;
        }
    }
    backup.backup_mark = None;
    backup
}

/// The chain the restored library carries: the backup's with its current epoch closed at the backup's `next_photo`, and a
/// fresh epoch after it; a backup with no chain closes the library's own current epoch instead; with neither it is two
/// fresh epochs, the first closed. `forkAt` never goes down along the chain, so where the backup's `next_photo` is below
/// an earlier one, the earlier ones come down to it: the restored library issues those ids again, and no epoch may say they
/// are shared. A backup whose `next_photo` is not known closes at the lowest value the chain allows.
pub(crate) fn restored_lineage(backup: Option<&Lineage>, inplace: Option<&Lineage>, backup_next: Option<u64>) -> Result<Lineage, String> {
    let mut chain = match (backup, inplace) {
        (Some(b), _) => b.clone(),
        (None, Some(i)) => i.clone(),
        (None, None) => Lineage { epochs: Vec::new(), high_water: 0 },
    };
    if chain.epochs.len() >= MAX_EPOCHS {
        return Err("the chain is as long as a chain may be".into());
    }
    let fork = match backup_next {
        // (the restored library issues its ids from `at` again: no epoch before it may say it shares more than that)
        Some(at) => {
            for epoch in &mut chain.epochs {
                epoch.fork_at = epoch.fork_at.map(|f| f.min(at));
            }
            at
        }
        None => chain.epochs.iter().rev().find_map(|e| e.fork_at).unwrap_or(0),
    };
    let at = backup_next.unwrap_or(0);
    match chain.epochs.last_mut() {
        Some(last) => last.fork_at = Some(fork),
        None => {
            let first = fresh_epoch()?;
            chain.epochs.push(Epoch { fork_at: Some(fork), ..first });
        }
    }
    chain.epochs.push(fresh_epoch()?);
    chain.high_water = at;
    chain.check()?;
    Ok(chain)
}

fn fresh_epoch() -> Result<Epoch, String> {
    Lineage::minted(0)?.epochs.into_iter().next().ok_or_else(|| "no epoch was made".to_string())
}

/// The targets of the library's side, from what was staged and what is in place. `probe` tries each rename beforehand
/// (Windows): only for a restore of a closed library, never for a preview, which writes nothing.
fn plan_targets(
    dir: &Path,
    staged: &[Staged],
    backup_has: &BTreeSet<String>,
    backup_next: Option<u64>,
    probe: bool,
) -> Result<Vec<Target>, RestoreError> {
    let mut targets: Vec<Target> = Vec::new();
    for s in staged {
        parents_are_real_folders(dir, &s.path)?;
    }
    let here = |path: &str| -> Result<bool, RestoreError> { exists(&dir.join(path)).map_err(|e| io_refused(&format!("{path} can't be read"), &e)) };
    for s in staged {
        let original = here(&s.path)?;
        if original {
            check_replaceable(dir, &s.path, probe)?;
        }
        targets.push(Target { path: s.path.clone(), kind: Kind::Replace, original, folder: s.folder, bytes: s.bytes, files: s.files });
    }
    let taken: BTreeSet<&str> = staged.iter().map(|s| s.path.as_str()).collect();
    let mut aside: Vec<String> = Vec::new();
    // the catalog's files move as one set: one the backup lacks is set aside, never kept beside the others
    for name in LIBRARY_FILES.iter().filter(|f| f.class == Class::Catalog).map(|f| f.name) {
        if !backup_has.contains(name) && !taken.contains(name) && here(name)? {
            aside.push(name.to_string());
        }
    }
    // the caches tied to a photo id, which nothing checks against the restored catalog yet
    for name in names_in(dir, "the library's folder")? {
        let paired = crate::library_files::class_of(&name) == Some(Class::Paired);
        if paired && !taken.contains(name.as_str()) {
            aside.push(name);
        }
    }
    // what holds the current catalog's ids, or what it said (`CATALOG_TIED`)
    for (name, tie) in CATALOG_TIED {
        match tie {
            Tie::Whole => {
                if !taken.contains(name) && there(dir, name)? {
                    aside.push((*name).to_string());
                }
            }
            Tie::Each(pattern) => aside.extend(tied_inside(dir, name, |n| name_matches(pattern, n))?),
        }
    }
    // (generated fills are kept by photo id: with none in the backup, those of ids the restored catalog gives out again
    // would show on other photos. Where the backup's counter isn't known, they stay, and the plan says so)
    let genfill = crate::library_files::GENFILL_DIR;
    if let Some(next) = backup_next
        && !backup_has.contains(genfill)
    {
        aside.extend(tied_inside(dir, genfill, |n| n.parse::<u64>().is_ok_and(|id| id >= next))?);
    }
    aside.sort();
    aside.dedup();
    for path in aside {
        crate::restore_journal::valid_path(&path).map_err(|why| refused(format!("{path}: {why}")))?;
        parents_are_real_folders(dir, &path)?;
        check_replaceable(dir, &path, probe)?;
        targets.push(Target { path, kind: Kind::SetAside, original: true, folder: false, bytes: 0, files: 0 });
    }
    targets.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(targets)
}

/// The names in `folder`; one that can't be read, or holds more than a restore reads, refuses the restore: what was
/// not seen could not be set aside.
fn names_in(folder: &Path, what: &str) -> Result<Vec<String>, RestoreError> {
    let unread = |e: io::Error| io_refused(&format!("{what} can't be read"), &e);
    let mut names = Vec::new();
    for (n, item) in fs::read_dir(folder).map_err(unread)?.enumerate() {
        if n >= max_entries() {
            return Err(refused(format!("{what} holds more than {} entries, more than a restore reads", max_entries())));
        }
        // (a name that is not text is none of the app's)
        if let Some(name) = item.map_err(unread)?.file_name().to_str() {
            names.push(name.to_string());
        }
    }
    Ok(names)
}

fn behind_a_link(path: &str) -> RestoreError {
    refused(format!(
        "{path} in the library is reached through a link, and it belongs to the catalog that would be replaced, so it has to be \
         set aside; a restore moves nothing through a link. Move the real folder into the library, then try again."
    ))
}

/// Whether the library holds `path`. One that is there only behind a link refuses the restore: it can't be set aside,
/// and left in place it would be read beside the restored catalog.
fn there(dir: &Path, path: &str) -> Result<bool, RestoreError> {
    let unread = |e: io::Error| io_refused(&format!("{path} can't be read"), &e);
    match folders_of(dir, path).map_err(unread)? {
        Folders::Missing => Ok(false),
        Folders::Real => exists(&dir.join(path)).map_err(unread),
        Folders::Elsewhere if dir.join(path).try_exists().map_err(unread)? => Err(behind_a_link(path)),
        Folders::Elsewhere => Ok(false),
    }
}

/// The paths `folder/<name>` of the entries of the library's `folder` that `wanted` picks. A folder that is a link is
/// looked into, and refuses the restore when it holds any of them.
fn tied_inside(dir: &Path, folder: &str, wanted: impl Fn(&str) -> bool) -> Result<Vec<String>, RestoreError> {
    if !there(dir, folder)? {
        return Ok(Vec::new());
    }
    let unread = |e: io::Error| io_refused(&format!("{folder} can't be read"), &e);
    let at = dir.join(folder);
    let link = fs::symlink_metadata(&at).map_err(unread)?.file_type().is_symlink();
    match fs::metadata(&at) {
        Ok(m) if m.is_dir() => {}
        // (a file where the folder belongs, or a link to nothing: nothing of the app's is in it)
        Ok(_) => return Ok(Vec::new()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(unread(e)),
    }
    let found: Vec<String> = names_in(&at, folder)?.into_iter().filter(|n| wanted(n)).map(|n| format!("{folder}/{n}")).collect();
    if link && !found.is_empty() {
        return Err(behind_a_link(folder));
    }
    Ok(found)
}

/// Put back what a probe ([`probe_rename`]) that was stopped between its two renames left under its probe name, in the
/// folders a restore probes in. A failure refuses the restore: a file it needs would be taken for missing.
fn recover_probes(dir: &Path) -> Result<(), RestoreError> {
    for folder in probed_folders() {
        let at = if folder.is_empty() { dir.to_path_buf() } else { dir.join(folder) };
        if !folder.is_empty() && !fs::symlink_metadata(&at).is_ok_and(|m| m.is_dir()) {
            continue;
        }
        let mut names = names_in(&at, "the library's folder")?;
        // the highest numbered first: [`probe_rename`] takes the first free name, so that is normally the newest
        names.sort_unstable_by(|a, b| b.cmp(a));
        for name in names {
            let Some(original) = probed_name(&name) else { continue };
            let original = at.join(original);
            let unread = |e: io::Error| io_refused(&format!("{} can't be put back", original.display()), &e);
            if !exists(&original).map_err(unread)? {
                #[cfg(test)]
                lcc_testkit::crash::step(&original);
                fs::rename(at.join(&name), &original).map_err(unread)?;
            }
        }
    }
    Ok(())
}

/// `<name>.probe.tmp`, then `<name>.probe2.tmp` to `<name>.probe9.tmp` where the earlier ones are taken.
fn probe_file_name(name: &str, number: u8) -> String {
    if number < 2 { format!("{name}.probe.tmp") } else { format!("{name}.probe{number}.tmp") }
}

/// The name a probe's leftover was probed from, when `file` is one.
fn probed_name(file: &str) -> Option<&str> {
    let (name, number) = file.strip_suffix(".tmp")?.rsplit_once(".probe")?;
    let numbered = matches!(number.as_bytes(), [] | [b'2'..=b'9']);
    (numbered && !name.is_empty()).then_some(name)
}

/// The folders a restore renames something in to probe it (`""` is the library's own): those of the kept and tied
/// names that have a folder in them, read from the tables, and those whose entries are tied one by one.
fn probed_folders() -> BTreeSet<&'static str> {
    let parent = |name: &'static str| name.rsplit_once('/').map(|(folder, _)| folder);
    let kept = LIBRARY_FILES.iter().filter(|f| f.fate == crate::library_files::Fate::Kept).filter_map(|f| parent(f.name));
    let tied = CATALOG_TIED.iter().filter_map(|(name, tie)| match tie {
        Tie::Whole => parent(name),
        Tie::Each(_) => Some(*name),
    });
    ["", crate::library_files::GENFILL_DIR].into_iter().chain(kept).chain(tied).collect()
}

/// Each folder above `path` that is there is a real folder of the library, not a link to somewhere else (a rename through a link
/// would move files in and out of whatever it names).
pub(crate) fn parents_are_real_folders(dir: &Path, path: &str) -> Result<(), RestoreError> {
    let mut at = dir.to_path_buf();
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            break;
        }
        at.push(part);
        match fs::symlink_metadata(&at) {
            Ok(m) if m.file_type().is_symlink() || !m.is_dir() => {
                return Err(refused(format!(
                    "{} in the library is a link or not a folder, and a restore moves nothing through one.",
                    at.strip_prefix(dir).unwrap_or(&at).display()
                )));
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => break,
            Err(e) => return Err(io_refused(&format!("{} can't be read", at.display()), &e)),
        }
    }
    Ok(())
}

/// A path that is to be moved is the library's own file or folder: not a link (a link is moved as a link, and a rename
/// would take whatever it names out of the library's sight), and on the library's own drive (a rename across drives fails
/// half way).
fn check_replaceable(dir: &Path, path: &str, probe: bool) -> Result<(), RestoreError> {
    let at = dir.join(path);
    let meta = fs::symlink_metadata(&at).map_err(|e| io_refused(&format!("{path} can't be read"), &e))?;
    if meta.file_type().is_symlink() {
        return Err(refused(format!(
            "{path} in the library is a link, and a restore does not move one. Replace it with the real file or folder, then try again."
        )));
    }
    if !same_drive(dir, &at) {
        return Err(refused(format!(
            "{path} is on another drive than the library, so it can't be moved aside by a rename. Move it into the library folder, then try again."
        )));
    }
    if probe && cfg!(windows) {
        probe_rename(&at).map_err(|e| {
            refused(match e.kind() {
                io::ErrorKind::AlreadyExists => format!("{path} can't be checked: {e}, then try again."),
                _ => format!("{path} can't be moved (is another program holding it open?): {e}. Close it there, then try again."),
            })
        })?;
    }
    Ok(())
}

#[cfg(unix)]
fn same_drive(dir: &Path, path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (fs::symlink_metadata(dir), fs::symlink_metadata(path)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev(),
        _ => false,
    }
}

#[cfg(not(unix))]
fn same_drive(_dir: &Path, _path: &Path) -> bool {
    true
}

/// A rename to another name and back, to find out before anything moves whether `path` can be renamed at all: Windows
/// does not rename a file another program holds open without delete sharing. The other name is one nothing has, since a
/// rename replaces a file. (A leftover is named `*.tmp`, which the table knows for a working file, and is put back by the
/// next restore: [`recover_probes`].)
pub(crate) fn probe_rename(path: &Path) -> io::Result<()> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut free = None;
    for number in 1..=9 {
        let at = path.with_file_name(probe_file_name(&name, number));
        if !exists(&at)? {
            free = Some(at);
            break;
        }
    }
    let probe = free.ok_or_else(|| io::Error::new(io::ErrorKind::AlreadyExists, format!("delete the leftover {name}.probe*.tmp files")))?;
    fs::rename(path, &probe)?;
    fs::rename(&probe, path)
}

pub(crate) fn report_of(targets: &[Target], before: &Report) -> Report {
    // (the files added one by one to a content-named folder are one item, the folder's)
    let inside = |path: &str| path.split_once('/').map(|(top, _)| top.to_string()).filter(|top| content_named(top).is_some());
    let mut folders: BTreeSet<String> = BTreeSet::new();
    let mut items: Vec<Item> = targets
        .iter()
        .filter(|t| match inside(&t.path) {
            Some(folder) => {
                folders.insert(folder);
                false
            }
            None => true,
        })
        .map(|t| {
            let class = path_class(&t.path);
            let (action, why) = match (t.kind, t.original) {
                (Kind::SetAside, _) => (Action::SetAside, "tied to the catalog it was made with, which is being replaced"),
                (Kind::Trim, _) => (Action::Trim, "cut down to what the restored catalog backs"),
                (_, true) => (Action::Replace, "the backup's copy replaces it"),
                (_, false) => (Action::Add, "the library has none"),
            };
            Item { path: t.path.clone(), action, class, why }
        })
        .collect();
    items.extend(folders.into_iter().map(|path| {
        let class = path_class(&path);
        Item { path, action: Action::Add, class, why: "the backup's files the library lacks are added" }
    }));
    Report {
        items,
        ignored: before.ignored.clone(),
        notes: before.notes.clone(),
        staged_bytes: before.staged_bytes,
        caches: before.caches.clone(),
        rescan_photos: before.rescan_photos,
        caches_set_aside: before.caches_set_aside,
        caches_not_restored: before.caches_not_restored,
    }
}

fn path_class(path: &str) -> Option<Class> {
    crate::library_files::class_of(path.split('/').next().unwrap_or(path))
}

fn new_stamp(dir: &Path) -> Result<String, RestoreError> {
    stamp_at(dir, &crate::library::stamp(now_secs()))
}

/// The first of `base`, `base-2` … `base-999` that no restore of `dir` has a folder under.
fn stamp_at(dir: &Path, base: &str) -> Result<String, RestoreError> {
    for n in 1..1_000u32 {
        let stamp = if n == 1 { base.to_string() } else { format!("{base}-{n}") };
        let taken = [staged_dir(dir, &stamp), partial_dir(dir, &stamp), aside_dir(dir, &stamp), abandoned_dir(dir, &stamp)];
        let mut free = true;
        for p in &taken {
            if exists(p).map_err(|e| io_refused("the library can't be read", &e))? {
                free = false;
            }
        }
        if free {
            return Ok(stamp);
        }
    }
    Err(refused("too many restores were made in one second"))
}

fn megabytes(n: u64) -> String {
    format!("{:.1} MB", n as f64 / 1_000_000.0)
}

/// A library whose earlier restore still needs finishing or rolling back takes no other.
pub(crate) fn refuse_unfinished(dir: &Path) -> Result<(), RestoreError> {
    match crate::restore_journal::state(dir) {
        crate::restore_journal::JournalState::Absent => Ok(()),
        crate::restore_journal::JournalState::Present(d) if !d.blocks_open() => Ok(()),
        crate::restore_journal::JournalState::Present(_) => {
            Err(refused("An earlier restore of this library did not finish. Finish it or roll it back first."))
        }
        // (it can't be finished or rolled back while it can't be read, so the reason is what helps)
        crate::restore_journal::JournalState::Unreadable(why) => {
            Err(refused(format!("The library holds the record of an earlier restore that can't be used, so it is not restored over: {why}")))
        }
    }
}

/// Read the backup in `backup`, check it, and stage what a restore of the library in `dir` takes from it, then plan what is
/// done with the library's own files. `lock` is the lock of the closed library, taken before this call, which travels with
/// the plan; `None` when the library is open and the session holds it (the plan is given it at the close, [`Plan::hold_lock`]).
///
/// Nothing in the library changes but a staging folder inside it, which the returned [`Plan`] removes when it is dropped.
/// `ctl` stops it (a stopped plan is [`RestoreError::Cancelled`]) and says how far it has got.
pub fn plan_and_stage(dir: &Path, backup: &Path, lock: Option<LibraryLock>, ctl: &CopyControl) -> Result<Plan, RestoreError> {
    let mut lent = lock;
    plan_and_stage_lent(dir, backup, &mut lent, ctl)
}

/// [`plan_and_stage`], where the lock is lent: it moves into the plan when the plan is made, and stays in `lock` when it is
/// not (refused or cancelled), so that the caller opens the library again with the lock still in hand.
pub fn plan_and_stage_lent(dir: &Path, backup: &Path, lock: &mut Option<LibraryLock>, ctl: &CopyControl) -> Result<Plan, RestoreError> {
    if let Some(l) = lock.as_ref()
        && l.dir() != dir
    {
        return Err(refused("the lock is of another folder than the library"));
    }
    refuse_unfinished(dir)?;
    if same_path(dir, backup) {
        return Err(refused("a library can't be restored from itself"));
    }
    // one plan is staged per library at a time
    let live = Live::claim(dir)?;
    // a staging folder no plan owns (a crash between its rename and the journal leaves one) is removed under the lock: this
    // plan is the only one of the process, and the lock keeps every other program out
    if let Some(l) = lock.as_ref().filter(|l| l.held())
        && let Err(e) = crate::restore_apply::remove_stale_staging(dir, l, None)
    {
        log::warn!("restore: stale staging in {} was not removed: {e}", dir.display());
    }
    let manifest = manifest::read_typed(backup).map_err(|e| match e {
        manifest::ReadError::Newer(why) => RestoreError::Newer(why),
        manifest::ReadError::Unusable(why) => refused(format!("This backup can't be used: {why}")),
    })?;
    let contents = read_contents(backup)?;
    let has = |name: &str| contents.sources.iter().any(|s| s.path == name);
    if !has(DB_FILE) && !has(crate::journal::SNAPSHOT) {
        return Err(refused(format!("{} holds no catalog, so it is not a backup of a library.", backup.display())));
    }
    let mut notes = Vec::new();
    let mut not_restored = CachesNotRestored::default();
    if let Some(m) = &manifest {
        check_listed(backup, m, &contents, &mut notes, &mut not_restored.skipped)?;
    }
    recover_probes(dir)?;
    let stamp = new_stamp(dir)?;
    live.stamped(&stamp);
    let partial = partial_dir(dir, &stamp);
    #[cfg(test)]
    lcc_testkit::crash::step(&partial);
    fs::create_dir(&partial).map_err(|e| io_refused("the staging folder can't be made", &e))?;
    // the one owner of the staging folder until the plan is built: dropped on any refusal below, the folder goes with it
    let staging = Staging { dir: partial.clone(), library: dir.to_path_buf(), armed: true };

    // what is to be copied, and the room it takes on the library's drive (with the catalog's throwaway copy)
    let mut listed: Vec<Listed> = Vec::new();
    let mut need = SPACE_MARGIN;
    let mut catalog_bytes = 0u64;
    if manifest.as_ref().is_some_and(|m| m.caches_left_out.is_some()) {
        not_restored.backup_incomplete = true;
        notes.push(INCOMPLETE_BACKUP.into());
    }
    let mut room = MAX_ADDED;
    for s in &contents.sources {
        if s.path == SETTINGS_FILE || s.path == lineage::LINEAGE_FILE {
            continue;
        }
        if let Some(extension) = content_named(&s.path) {
            for (source, files) in content_named_sources(dir, backup, s, extension, &mut room, &mut notes, &mut not_restored.skipped)? {
                need = files.iter().fold(need, |a, (_, _, n)| a.saturating_add(*n));
                listed.push((source, files));
            }
            continue;
        }
        let files = if s.folder {
            list_no_follow(&backup.join(&s.path), !s.tree).map_err(|e| refused(format!("{} in the backup can't be used: {e}", s.path)))?
        } else {
            let meta = fs::symlink_metadata(backup.join(&s.path)).map_err(|e| io_refused(&format!("{} can't be read", s.path), &e))?;
            vec![(String::new(), backup.join(&s.path), meta.len())]
        };
        let bytes = files.iter().fold(0u64, |a, (_, _, n)| a.saturating_add(*n));
        if s.path == DB_FILE {
            catalog_bytes = bytes;
        }
        need = need.saturating_add(bytes);
        listed.push((s.clone(), files));
    }
    need = need.saturating_add(catalog_bytes);
    if let Some(free) = crate::upgrade_backup::free_space(dir) {
        let caches =
            listed.iter().filter(|(s, _)| remade(&s.path)).flat_map(|(_, files)| files.iter()).fold(0u64, |a, (_, _, n)| a.saturating_add(*n));
        match room_for(free, need, caches) {
            Room::All => {}
            Room::NoCaches => {
                listed.retain(|(s, _)| !remade(&s.path));
                not_restored.no_room = true;
                notes.push("The backup's caches are not restored: there is not room for them on the library's drive.".into());
            }
            Room::Refused => {
                return Err(refused(format!(
                    "There isn't room on the library's drive: the restore needs about {} and {} is free. Free some space, then try again.",
                    megabytes(need.saturating_sub(caches)),
                    megabytes(free)
                )));
            }
        }
    }

    // stage: each file copied without following a link, and read back
    let total = listed.iter().fold(0u64, |a, (_, files)| files.iter().fold(a, |a, (_, _, n)| a.saturating_add(*n)));
    let mut written = 0u64;
    let mut staged: Vec<Staged> = Vec::new();
    let mut unreadable = 0u64;
    // (the caches last: a drive they fill must not be one the catalog no longer fits on)
    listed.sort_by_key(|(s, _)| remade(&s.path));
    'sources: for (s, files) in &listed {
        // (a file made from the photos again is not worth refusing the restore for; a full disk still is)
        let remade = remade(&s.path);
        if remade && not_restored.no_room {
            continue;
        }
        let to = partial.join(&s.path);
        #[cfg(test)]
        lcc_testkit::crash::step(&to);
        if let Some(parent) = to.parent()
            && parent != partial
        {
            match fs::create_dir_all(parent) {
                Ok(()) => {}
                Err(_) if remade => {
                    unreadable += 1;
                    continue 'sources;
                }
                Err(e) => return Err(io_refused(&format!("{} can't be staged", s.path), &e)),
            }
        }
        #[cfg(test)]
        lcc_testkit::crash::step(&to);
        if s.folder {
            match fs::create_dir(&to) {
                Ok(()) => {}
                Err(_) if remade => {
                    unreadable += 1;
                    continue 'sources;
                }
                Err(e) => return Err(io_refused(&format!("{} can't be staged", s.path), &e)),
            }
        }
        for (rel, from, _) in files {
            let dest = if s.folder { to.join(rel) } else { to.clone() };
            if s.folder
                && let Some(parent) = dest.parent()
            {
                fs::create_dir_all(parent).map_err(|e| io_refused(&format!("{} can't be staged", s.path), &e))?;
            }
            match copy_verified_no_follow(from, &dest, Some((total, &mut written)), ctl) {
                // (the app lets go of its oldest cache files first)
                Ok(()) if content_named(top_of(&s.path)).is_some() => keep_modified(from, &dest),
                Ok(()) => {}
                Err(e) if is_cancelled(&e) => return Err(RestoreError::Cancelled),
                Err(e) if remade && is_full(&e) => {
                    log::warn!("restore: no room for the caches: {e}");
                    not_restored.no_room = true;
                    notes.push("The backup's caches are not restored: there is not room for them on the library's drive.".into());
                    // (what of this one did go in gives its room back)
                    let removed = if to.is_dir() { fs::remove_dir_all(&to) } else { fs::remove_file(&to) };
                    if let Err(e) = removed
                        && e.kind() != io::ErrorKind::NotFound
                    {
                        return Err(io_refused(&format!("{} can't be left out", s.path), &e));
                    }
                    continue 'sources;
                }
                Err(e) if remade => {
                    log::warn!("restore: {} is left out: {e}", from.display());
                    unreadable += 1;
                    // (a half-written copy does not go in)
                    if let Err(e) = fs::remove_file(&dest)
                        && e.kind() != io::ErrorKind::NotFound
                    {
                        return Err(io_refused(&format!("{} can't be staged", s.path), &e));
                    }
                }
                Err(e) => return Err(refused(format!("{} can't be copied from the backup: {e}", s.path))),
            }
        }
        // (the one file of a path that could not be read: there is nothing to put in place)
        if remade && !s.folder && !exists(&to).map_err(|e| io_refused(&format!("{} can't be staged", s.path), &e))? {
            continue;
        }
        let (bytes, count) = weigh(&to, s.folder).map_err(|e| refused(format!("{} was not staged whole: {e}", s.path)))?;
        staged.push(Staged { path: s.path.clone(), folder: s.folder, bytes, files: count });
    }
    ctl.report(CopyPhase::Checking, total, total);
    ctl.check().map_err(|_| RestoreError::Cancelled)?;
    // (the drive filled part way: what of the caches had gone in gives its room back too, as the note says they all did)
    if not_restored.no_room {
        for s in staged.iter().filter(|s| self::remade(&s.path)) {
            let at = partial.join(&s.path);
            let removed = if s.folder { fs::remove_dir_all(&at) } else { fs::remove_file(&at) };
            removed.map_err(|e| io_refused(&format!("{} can't be left out", s.path), &e))?;
        }
        staged.retain(|s| !self::remade(&s.path));
    }

    // what was staged is what the manifest says the backup held (a name inside a folder was checked above)
    if let Some(m) = &manifest {
        // (not the content-named folders, of which only part may be staged: a denoised picture carries its own
        // checksums, and a selection is checked for its shape as the library's own are)
        let mut damaged: Vec<String> = Vec::new();
        for s in staged.iter().filter(|s| !s.path.contains('/') && content_named(&s.path).is_none()) {
            match check_against_manifest(&partial, m, &s.path) {
                Ok(()) => {}
                Err(e) if remade(&s.path) => {
                    log::warn!("restore: {} is left out: {e}", s.path);
                    damaged.push(s.path.clone());
                }
                Err(e) => return Err(e),
            }
        }
        for path in &damaged {
            fs::remove_file(partial.join(path)).map_err(|e| io_refused(&format!("{path} can't be left out"), &e))?;
            unreadable += 1;
        }
        staged.retain(|s| !damaged.contains(&s.path));
    }

    // the catalog is sound, in a format this build reads
    let restored = check_catalog(&partial, manifest.as_ref(), has(DB_FILE))?;

    #[cfg(test)]
    lcc_testkit::crash::step(&partial);
    // the settings and the lineage are made, not copied
    if unreadable > 0 {
        notes.push(format!("{unreadable} of the backup's cached files are damaged or could not be read, and are left out."));
        not_restored.skipped += unreadable;
    }
    // (the closed library's store, read without writing: its head record's counter, a lower bound)
    let library_next = match exists(&dir.join(DB_FILE)) {
        Ok(false) => None,
        _ => store_next(&dir.join(DB_FILE)).unwrap_or_else(|why| {
            notes.push(format!("The library's catalog can't be read to see how far it got: {why}"));
            None
        }),
    };
    if crate::library::settings_in(dir).is_err() {
        notes.push(SETTINGS_LOST.into());
    }
    let mut relation = relation_of(dir, backup, manifest.as_ref(), library_next, &mut notes);
    // (a backup with no manifest: its counter is the staged store's, a lower bound, which only ever trims more. A v3 copy has
    // no store to ask, and stays unknown)
    relation.backup_next = relation.backup_next.or(restored.next_photo);
    let assessment = relation.assess(relation.library_next);
    if has(SETTINGS_FILE) {
        match merge_settings(dir, backup, &partial, assessment.outcome == Outcome::Contradicted)? {
            Some(bytes) => staged.push(Staged { path: SETTINGS_FILE.to_string(), folder: false, bytes, files: 1 }),
            None => notes.push(backup_settings_unusable()),
        }
    }
    #[cfg(test)]
    lcc_testkit::crash::step(&partial);
    let chain = restored_lineage(relation.backup_chain.as_ref(), relation.library_chain.as_ref(), relation.backup_next)
        .map_err(|why| refused(format!("the lineage of the restored library can't be made: {why}")))?;
    lineage::write(&partial, &chain).map_err(refused)?;
    let meta = fs::symlink_metadata(partial.join(lineage::LINEAGE_FILE)).map_err(|e| io_refused("the staged lineage can't be read", &e))?;
    staged.push(Staged { path: lineage::LINEAGE_FILE.to_string(), folder: false, bytes: meta.len(), files: 1 });

    #[cfg(test)]
    lcc_testkit::crash::step(&partial);
    let backup_has: BTreeSet<String> = contents.sources.iter().map(|s| s.path.clone()).collect();
    if relation.backup_next.is_none() {
        note_unknown_counter(dir, &backup_has, &mut notes);
    }
    // the names of the staged folders are as durable as their files before anything is moved on their strength
    sync_tree(&partial).map_err(|e| io_refused("the staging folder can't be flushed", &e))?;
    let targets = plan_targets(dir, &staged, &backup_has, relation.backup_next, true)?;
    let report = report_of(
        &targets,
        &Report { ignored: contents.ignored, notes, staged_bytes: total, caches_not_restored: not_restored, ..Default::default() },
    );

    // the folder is renamed once it is whole, so that a cleaner never takes a staged folder for a stale partial one
    #[cfg(test)]
    lcc_testkit::crash::step(&partial);
    let staged_path = staged_dir(dir, &stamp);
    fs::rename(&partial, &staged_path).map_err(|e| io_refused("the staging folder can't be finished", &e))?;
    let mut staging = staging;
    staging.dir = staged_path;
    #[cfg(test)]
    lcc_testkit::crash::step(dir);
    crate::safe_file::try_sync_dir(dir).map_err(|e| io_refused("the library's folder can't be flushed", &e))?;
    Ok(Plan {
        dir: dir.to_path_buf(),
        backup: backup.to_path_buf(),
        stamp,
        staging,
        targets,
        report,
        restored,
        lock: lock.take(),
        unlocked_ok: false,
        staged,
        backup_has,
        _live: live,
        assessment,
        relation,
        reworked: false,
    })
}

/// How the library and the backup are related, read from their chains, ids and counters (what could not be read is said in `notes`).
fn relation_of(dir: &Path, backup: &Path, manifest: Option<&Manifest>, library_next: Option<u64>, notes: &mut Vec<String>) -> Relation {
    let backup_chain = lineage::read(backup).unwrap_or_else(|why| {
        notes.push(format!("the backup's lineage is not used: {why}"));
        None
    });
    let library_chain = lineage::read(dir).unwrap_or_else(|why| {
        notes.push(format!("the library's lineage is not used: {why}"));
        None
    });
    Relation {
        library_chain,
        backup_chain,
        library_id: crate::library::settings_in(dir).ok().flatten().and_then(|s| s.library_id).filter(|id| !id.is_empty()),
        backup_id: backup_settings(backup).and_then(|s| s.library_id).filter(|id| !id.is_empty()),
        backup_next: manifest.and_then(|m| m.next_photo),
        library_next,
    }
}

/// What a restore from a backup would do, worked out without staging anything: from the manifest, the names the backup holds and
/// the library's own files. The sizes are the backup's, the cache rework (which needs the staged catalog) is not in it, and
/// `digest` names the plan so that a caller who showed it to the user can say it is the one they saw ([`Preview::digest`]).
#[derive(Clone, Debug)]
pub struct Preview {
    /// What of the backup's caches is already known not to come back (the room is only measured by the restore).
    pub caches_not_restored: CachesNotRestored,
    pub backup: PathBuf,
    pub assessment: Assessment,
    pub items: Vec<Item>,
    pub ignored: Vec<String>,
    pub notes: Vec<String>,
    /// The bytes the restore would copy from the backup.
    pub bytes: u64,
    /// The backup holds a manifest: what it holds is checksummed.
    pub verified: bool,
    /// The restore can be undone afterwards: the backup says where its catalog stood (a copy of a catalog from before the
    /// store, with no manifest or one that records no position, does not).
    pub undoable: bool,
    pub digest: String,
}

/// [`Preview`] of restoring the library in `dir` from `backup`. Reads the backup's manifest and names, the library's chain and its
/// files; writes nothing, and does not open the library's store (it may be open: `library_next` is its id counter, from whoever
/// has it open, `None` when not known).
pub fn preview(dir: &Path, backup: &Path, library_next: Option<u64>) -> Result<Preview, RestoreError> {
    use sha2::{Digest, Sha256};
    refuse_unfinished(dir)?;
    if same_path(dir, backup) {
        return Err(refused("a library can't be restored from itself"));
    }
    let manifest = manifest::read_typed(backup).map_err(|e| match e {
        manifest::ReadError::Newer(why) => RestoreError::Newer(why),
        manifest::ReadError::Unusable(why) => refused(format!("This backup can't be used: {why}")),
    })?;
    let contents = read_contents(backup)?;
    if !contents.sources.iter().any(|s| s.path == DB_FILE || s.path == crate::journal::SNAPSHOT) {
        return Err(refused(format!("{} holds no catalog, so it is not a backup of a library.", backup.display())));
    }
    let mut notes = Vec::new();
    let mut not_restored = CachesNotRestored::default();
    if let Some(m) = &manifest {
        check_listed(backup, m, &contents, &mut notes, &mut not_restored.skipped)?;
    }
    let mut relation = relation_of(dir, backup, manifest.as_ref(), library_next, &mut notes);
    // (as the restore does for a backup with no manifest: the counter of its store, read without writing)
    if relation.backup_next.is_none() && contents.sources.iter().any(|s| s.path == DB_FILE) {
        relation.backup_next = store_next(&backup.join(DB_FILE)).unwrap_or(None);
    }
    let assessment = relation.assess(relation.library_next);
    if crate::library::settings_in(dir).is_err() {
        notes.push(SETTINGS_LOST.into());
    }
    if manifest.as_ref().is_some_and(|m| m.caches_left_out.is_some()) {
        not_restored.backup_incomplete = true;
        notes.push(INCOMPLETE_BACKUP.into());
    }
    let mut bytes = 0u64;
    let mut staged: Vec<Staged> = Vec::new();
    let mut room = MAX_ADDED;
    for s in &contents.sources {
        if let Some(extension) = content_named(&s.path) {
            for (source, files) in content_named_sources(dir, backup, s, extension, &mut room, &mut notes, &mut not_restored.skipped)? {
                let size = files.iter().fold(0u64, |a, (_, _, n)| a.saturating_add(*n));
                bytes = bytes.saturating_add(size);
                staged.push(Staged { path: source.path, folder: source.folder, bytes: size, files: files.len() as u64 });
            }
            continue;
        }
        if s.path == SETTINGS_FILE && backup_settings(backup).is_none() {
            notes.push(backup_settings_unusable());
            continue;
        }
        let (size, files) = if s.path == lineage::LINEAGE_FILE {
            (0, 1)
        } else {
            let unusable = |e: io::Error| refused(format!("{} in the backup can't be used: {e}", s.path));
            if s.folder {
                let listed = list_no_follow(&backup.join(&s.path), !s.tree).map_err(unusable)?;
                (listed.iter().fold(0u64, |a, (_, _, n)| a.saturating_add(*n)), listed.len() as u64)
            } else {
                weigh(&backup.join(&s.path), false).map_err(unusable)?
            }
        };
        // (a file or tree cut short shows without reading it; the restore itself reads every byte)
        if (!s.folder || s.tree)
            && s.path != lineage::LINEAGE_FILE
            && !remade(&s.path)
            && let Some(want) = manifest.as_ref().and_then(|m| m.files.iter().find(|f| f.name == s.path))
            && (want.bytes != size || want.files.is_some_and(|n| n != files))
        {
            return Err(damaged(&s.path));
        }
        bytes = bytes.saturating_add(size);
        staged.push(Staged { path: s.path.clone(), folder: s.folder, bytes: size, files });
    }
    if !staged.iter().any(|s| s.path == lineage::LINEAGE_FILE) {
        staged.push(Staged { path: lineage::LINEAGE_FILE.to_string(), folder: false, bytes: 0, files: 1 });
    }
    let backup_has: BTreeSet<String> = contents.sources.iter().map(|s| s.path.clone()).collect();
    if relation.backup_next.is_none() {
        note_unknown_counter(dir, &backup_has, &mut notes);
    }
    let targets = plan_targets(dir, &staged, &backup_has, relation.backup_next, false)?;
    let report = report_of(
        &targets,
        &Report { ignored: contents.ignored, notes, staged_bytes: bytes, caches_not_restored: not_restored, ..Default::default() },
    );
    let mut hash = Sha256::new();
    hash.update(
        format!(
            "{}\n{:?}\n{:?}\n{bytes}\n",
            fs::canonicalize(backup).unwrap_or_else(|_| backup.to_path_buf()).display(),
            manifest.as_ref().map(|m| m.created),
            assessment.outcome
        )
        .as_bytes(),
    );
    for i in &report.items {
        hash.update(format!("{}|{:?}\n", i.path, i.action).as_bytes());
    }
    let digest: String = hash.finalize().iter().take(8).map(|b| format!("{b:02x}")).collect();
    Ok(Preview {
        backup: backup.to_path_buf(),
        assessment,
        items: report.items,
        ignored: report.ignored,
        notes: report.notes,
        bytes,
        verified: manifest.is_some(),
        // (as `check_catalog` will say of it: a store has a position, a v3 copy only the one its manifest records)
        undoable: contents.sources.iter().any(|s| s.path == DB_FILE) || manifest.as_ref().is_some_and(|m| m.seq.is_some()),
        digest,
        caches_not_restored: report.caches_not_restored,
    })
}

fn top_of(path: &str) -> &str {
    path.split('/').next().unwrap_or(path)
}

pub(crate) fn same_path(a: &Path, b: &Path) -> bool {
    // (a bind mount or firmlink gives one folder two canonical paths)
    if crate::safe_file::same_file(a, b) {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// What the manifest says the file or folder `name` is, against `folder`'s own `name`.
fn check_against_manifest(folder: &Path, manifest: &Manifest, name: &str) -> Result<(), RestoreError> {
    let Some(want) = manifest.files.iter().find(|f| f.name == name) else {
        return Err(refused(format!("{name} is not in the backup's manifest.")));
    };
    let have = manifest::entry_of(folder, name, &CopyControl::NONE).map_err(|e| io_refused(&format!("{name} can't be checked"), &e))?;
    if have.folder != want.folder || have.bytes != want.bytes || have.files != want.files || have.sha256 != want.sha256 {
        return Err(damaged(name));
    }
    Ok(())
}

fn damaged(name: &str) -> RestoreError {
    refused(format!("{name} is not what the backup's manifest says it was (its size or checksum differs): the backup is damaged."))
}

/// The backup against its manifest, both ways, before anything is staged: what a restore would take is listed, and what
/// is listed and the restore would take is there. A missing cache is only said (`skipped` counts it): it is made again.
/// The files a restore does not stage (the settings and the lineage are read; a name inside a folder the backup does not
/// take whole is checked as the folder it is in) are checked against their checksums where they are.
fn check_listed(backup: &Path, manifest: &Manifest, contents: &Contents, notes: &mut Vec<String>, skipped: &mut u64) -> Result<(), RestoreError> {
    for s in &contents.sources {
        if !manifest.files.iter().any(|f| f.name == top_of(&s.path)) {
            return Err(refused(format!("{} is in the backup but not in its manifest, so it was not part of the backup as it was made.", s.path)));
        }
    }
    let taken = |name: &str| contents.sources.iter().any(|s| s.path == name);
    let missing = |name: &str| {
        refused(format!(
            "{name} is listed in the backup's manifest and is not in the backup: the backup was copied incompletely or changed since, \
             so it was not restored."
        ))
    };
    for f in &manifest.files {
        let kept = library_entry(&f.name) == LibraryEntry::Kept && (f.name == SETTINGS_FILE || !crate::library_files::is_entry_file(&f.name));
        if !kept || taken(&f.name) {
            continue;
        }
        if !remade(&f.name) {
            // (a copy tool drops an empty folder: one listed with no files holds nothing to lose, and the library's own
            // folder is left as it is)
            if f.files == Some(0) && !exists(&backup.join(&f.name)).map_err(|e| io_refused(&format!("{} can't be read", f.name), &e))? {
                continue;
            }
            return Err(missing(&f.name));
        }
        // (one that is there under the wrong shape is already said)
        if !exists(&backup.join(&f.name)).map_err(|e| io_refused(&format!("{} can't be read", f.name), &e))? {
            notes.push(format!("{} is listed in the backup and is not there, so it is not restored.", f.name));
            *skipped = skipped.saturating_add(1);
        }
    }
    // (a name inside a folder: the copy makes the folder only for it, so a listed folder without the name lost it)
    for f in LIBRARY_FILES.iter().filter(|f| f.fate == crate::library_files::Fate::Kept) {
        if let Some((folder, _)) = f.name.split_once('/')
            && manifest.files.iter().any(|e| e.name == folder && e.files.is_some_and(|n| n > 0))
            && !taken(f.name)
        {
            return Err(missing(f.name));
        }
    }
    let mut checked: BTreeSet<&str> = BTreeSet::new();
    for s in &contents.sources {
        let top = top_of(&s.path);
        if (s.path == SETTINGS_FILE || s.path == lineage::LINEAGE_FILE || top != s.path) && checked.insert(top) {
            check_against_manifest(backup, manifest, top)?;
        }
    }
    Ok(())
}

/// The counter of the store at `path`, read without writing: a lower bound of the next photo id.
fn store_next(path: &Path) -> Result<Option<u64>, String> {
    crate::db::CatalogDb::open(path).and_then(|db| db.standing()).map(|s| s.head_next_photo).map_err(|e| e.to_string())
}

const RESTORED_UNLOCKED: &str = "This drive can't lock the catalog, so it was restored without the lock: a second program or computer that \
had it open could have changed it meanwhile.";

const SETTINGS_LOST: &str = "The library's catalog settings can't be read, so its backup folder, preview settings and window layout go back to \
their defaults. The file as it is now is kept with what the restore sets aside.";

fn backup_settings_unusable() -> String {
    format!("{SETTINGS_FILE} in the backup can't be used, so the library's own settings stay.")
}

/// With no counter for the backup, the generative fills of ids it will give out again can't be told apart.
fn note_unknown_counter(dir: &Path, backup_has: &BTreeSet<String>, notes: &mut Vec<String>) {
    let genfill = crate::library_files::GENFILL_DIR;
    if !backup_has.contains(genfill) && dir.join(genfill).is_dir() {
        notes.push("This backup does not say how far its catalog got, so the generative fills of photos added since may show on new photos.".into());
    }
}

/// The log staged beside the store at `store`, if there is one with anything in it (`None` for none; a log that can't be
/// read is an error, not an empty one).
pub(crate) fn staged_log(store: &Path) -> io::Result<Option<Vec<u8>>> {
    staged_log_capped(store, MAX_STAGED_LOG)
}

fn staged_log_capped(store: &Path, cap: u64) -> io::Result<Option<Vec<u8>>> {
    let path = store.with_file_name(crate::journal::LOG);
    let Some(mut file) = crate::safe_file::open_regular(&path, fs::OpenOptions::new().read(true))? else { return Ok(None) };
    let mut log = Vec::new();
    io::Read::read_to_end(&mut io::Read::take(&mut file, cap.saturating_add(1)), &mut log)?;
    // (a log cut short would be read as where the catalog stands)
    if log.len() as u64 > cap {
        return Err(io::Error::other(format!("{} is longer than {cap} bytes", path.display())));
    }
    Ok((!log.is_empty()).then_some(log))
}

/// More than any log an app leaves beside its store (it is folded in at 16 MiB).
const MAX_STAGED_LOG: u64 = 512 << 20;

#[cfg(test)]
thread_local! {
    /// (tests) The store's own check finds pages that don't match.
    pub(crate) static FAIL_THE_CHECK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The staged catalog is a v4 store this build reads and that passes redb's own check (on a throwaway copy: the check opens
/// the store for writing), or a v3 one. Where the catalog stands, for the journal: the staged store read without writing.
fn check_catalog(staged: &Path, manifest: Option<&Manifest>, has_redb: bool) -> Result<Restored, RestoreError> {
    let from_manifest = manifest.map(|m| Restored { seq: m.seq, next_photo: m.next_photo, next_photo_exact: m.next_photo_exact });
    if !has_redb {
        check_v3(staged)?;
        return Ok(from_manifest.unwrap_or_default());
    }
    let store = staged.join(DB_FILE);
    let db = crate::db::CatalogDb::open(&store).map_err(catalog_refusal)?;
    let standing = db.standing().map_err(catalog_refusal)?;
    drop(db);
    if standing.version > crate::journal::VERSION {
        return Err(RestoreError::Newer(format!("catalog format v{}", standing.version)));
    }
    let scratch = staged.join(THROWAWAY);
    fs::create_dir(&scratch).map_err(|e| io_refused("the check can't be made", &e))?;
    let copy = scratch.join(DB_FILE);
    let mut replayed = None;
    let checked = copy_verified_no_follow(&store, &copy, None, &CopyControl::NONE)
        .map_err(|e| io_refused("the catalog can't be copied to be checked", &e))
        .and_then(|()| {
            let mut db = crate::db::CatalogDb::open(&copy).map_err(catalog_refusal)?;
            let sound = db.check_integrity();
            #[cfg(test)]
            let sound = if FAIL_THE_CHECK.with(std::cell::Cell::get) { Ok(false) } else { sound };
            match sound {
                // (a copy with no manifest may have changes only in its log: where it stands is where they leave it)
                Ok(true) if manifest.is_none() => match staged_log(&store).map_err(|e| io_refused("the log in the backup can't be read", &e))? {
                    Some(log) => {
                        let (catalog, seq) = db.load_with_log(&log).map_err(catalog_refusal)?;
                        replayed = Some((seq, catalog.next_photo_id()));
                        Ok(())
                    }
                    None => Ok(()),
                },
                Ok(true) => Ok(()),
                Ok(false) => {
                    Err(refused("The catalog in the backup is damaged (its own check found pages that don't match), so it was not restored."))
                }
                Err(e) => Err(catalog_refusal(e)),
            }
        });
    // (the throwaway is ours: a failure to remove it leaves a folder that the staging's own removal takes with it)
    let _ = fs::remove_dir_all(&scratch);
    checked?;
    Ok(Restored {
        seq: from_manifest.and_then(|r| r.seq).or(replayed.map(|r| r.0)).or(Some(standing.seq)),
        next_photo: from_manifest.and_then(|r| r.next_photo).or(replayed.map(|r| r.1)).or(standing.head_next_photo),
        next_photo_exact: from_manifest.is_some_and(|r| r.next_photo_exact),
    })
}

/// A v3 copy (no store): its snapshot is a catalog this version migrates, not the stub of a v4 library with no store, not another
/// app's, not a file that is no catalog.
fn check_v3(staged: &Path) -> Result<(), RestoreError> {
    use std::io::Read;
    let snap = crate::safe_file::open_regular(&staged.join(crate::journal::SNAPSHOT), fs::OpenOptions::new().read(true))
        .map_err(|e| io_refused("the snapshot in the backup can't be read", &e))?;
    let Some(file) = snap else {
        return Err(refused("The backup holds no catalog store and no snapshot, so it was not restored."));
    };
    let mut head = Vec::new();
    file.take(512).read_to_end(&mut head).map_err(|e| io_refused("the snapshot in the backup can't be read", &e))?;
    let text = String::from_utf8_lossy(&head);
    if let Some(other) = crate::library::foreign_format(staged) {
        return Err(refused(format!("The backup's catalog was made by another app ({other}), so it was not restored.")));
    }
    if text.trim_end().starts_with(crate::library::STUB.trim_end()) || !(text.starts_with('{') && text.contains("\"version\"")) {
        return Err(refused("The backup holds a snapshot that is not a catalog this version can read and no catalog store, so it was not restored."));
    }
    // (whole, not only its start: one cut short would replace the store and then not open)
    let whole = crate::safe_file::open_regular(&staged.join(crate::journal::SNAPSHOT), fs::OpenOptions::new().read(true))
        .map_err(|e| io_refused("the snapshot in the backup can't be read", &e))?
        .ok_or_else(|| refused("The backup holds no catalog store and no snapshot, so it was not restored."))?;
    let mut json = serde_json::Deserializer::from_reader(io::BufReader::new(whole));
    serde::de::IgnoredAny::deserialize(&mut json)
        .and_then(|_| json.end())
        .map_err(|e| refused(format!("The backup's snapshot is damaged or cut short ({e}), and it has no catalog store, so it was not restored.")))?;
    Ok(())
}

fn catalog_refusal(e: crate::CatalogError) -> RestoreError {
    match e {
        crate::CatalogError::Newer(m) => RestoreError::Newer(m),
        e => refused(format!("The catalog in the backup can't be read: {e}. It was not restored.")),
    }
}

/// For the tests of other modules: [`content_named_sources`] with its results as `(path, bytes)` pairs.
#[cfg(test)]
pub(crate) fn content_named_sources_for_test(
    dir: &Path,
    backup: &Path,
    folder: &str,
    extension: &str,
    room: &mut usize,
    notes: &mut Vec<String>,
    skipped: &mut u64,
) -> Vec<(String, u64)> {
    let source = Source { path: folder.to_string(), folder: true, tree: true };
    let listed = content_named_sources(dir, backup, &source, extension, room, notes, skipped).unwrap_or_default();
    listed.into_iter().map(|(s, files)| (s.path, files.iter().map(|f| f.2).sum())).collect()
}

#[cfg(test)]
mod limit_tests {
    use super::*;
    use crate::tests_v4::Scratch;

    /// A second restore in the same second never takes a folder an earlier one filled; after 999 of them none is taken.
    #[test]
    fn a_stamp_is_never_one_whose_folder_is_there() {
        let s = Scratch::new("rs-stamps");
        let base = "2026-12-24 101010";
        assert_eq!(stamp_at(s.path(), base).unwrap(), base);
        type Folder = fn(&Path, &str) -> PathBuf;
        for folder in [aside_dir as Folder, abandoned_dir, staged_dir, partial_dir] {
            fs::create_dir(folder(s.path(), base)).unwrap();
            assert_eq!(stamp_at(s.path(), base).unwrap(), format!("{base}-2"));
            fs::remove_dir(folder(s.path(), base)).unwrap();
        }
        fs::create_dir(aside_dir(s.path(), base)).unwrap();
        for n in 2..999 {
            fs::create_dir(aside_dir(s.path(), &format!("{base}-{n}"))).unwrap();
        }
        assert_eq!(stamp_at(s.path(), base).unwrap(), format!("{base}-999"), "the last one");
        fs::create_dir(aside_dir(s.path(), &format!("{base}-999"))).unwrap();
        assert!(stamp_at(s.path(), base).is_err());
        // and the one in use takes the time of now
        assert!(crate::library::is_stamp(&new_stamp(s.path()).unwrap()));
    }

    /// What the backup writer takes, the restore reads: eight folders down, and no further, in both.
    #[test]
    fn both_tree_walkers_stop_at_the_same_depth_and_count() {
        let s = Scratch::new("rs-depth");
        let root = s.path().join("tree");
        let mut at = root.clone();
        for n in 0..MAX_TREE_DEPTH {
            at = at.join(n.to_string());
        }
        fs::create_dir_all(&at).unwrap();
        fs::write(at.join("f"), b"x").unwrap();
        let walk = || (list_no_follow(&root, false).map(|f| f.len()), crate::upgrade_backup::files_in_tree(&root, 100).map(|f| f.len()));
        assert!(matches!(walk(), (Ok(1), Ok(1))), "{:?}", walk());
        fs::create_dir(at.join("deeper")).unwrap();
        assert!(matches!(walk(), (Err(_), Err(_))), "{:?}", walk());
        fs::remove_dir(at.join("deeper")).unwrap();
        // eight folders and a file are nine entries
        assert!(list_no_follow_capped(&root, false, MAX_TREE_DEPTH + 1).is_ok());
        assert!(list_no_follow_capped(&root, false, MAX_TREE_DEPTH).is_err());
    }

    #[test]
    fn a_log_longer_than_the_cap_is_not_read_as_a_shorter_one() {
        let s = Scratch::new("rs-log-cap");
        let store = s.path().join(DB_FILE);
        let log = s.path().join(crate::journal::LOG);
        for (length, ok) in [(9u64, true), (10, true), (11, false)] {
            fs::write(&log, vec![b'x'; length as usize]).unwrap();
            let read = staged_log_capped(&store, 10);
            assert_eq!(read.is_ok(), ok, "{length}");
            if ok {
                assert_eq!(read.unwrap().map(|l| l.len() as u64), Some(length));
            }
        }
    }

    /// A v3 snapshot cut short still starts like one: it is read whole before it replaces a store.
    #[test]
    fn a_v3_snapshot_that_is_cut_short_is_refused() {
        let s = Scratch::new("rs-v3-cut");
        let snap = s.path().join(crate::journal::SNAPSHOT);
        let whole = br#"{"version": 3, "photos": {"1": {"name": "a"}}}"#;
        fs::write(&snap, whole).unwrap();
        check_v3(s.path()).unwrap();
        fs::write(&snap, [whole.as_slice(), b"\n"].concat()).unwrap();
        check_v3(s.path()).unwrap();
        for cut in [whole.len() - 1, whole.len() / 2] {
            fs::write(&snap, &whole[..cut]).unwrap();
            assert!(check_v3(s.path()).is_err(), "cut at {cut}");
        }
        fs::write(&snap, [whole.as_slice(), b"{}"].concat()).unwrap();
        assert!(check_v3(s.path()).is_err(), "something after it");
    }

    /// A folder of `n` files, named apart.
    fn entries(at: &Path, n: usize) {
        let _ = fs::remove_dir_all(at);
        fs::create_dir_all(at).unwrap();
        for i in 0..n {
            fs::write(at.join(format!("f{i}")), b"x").unwrap();
        }
    }

    /// What a backup folder, and a folder of the library, are read as: as many entries as the limit, and one more refuses
    /// the restore rather than reading less.
    #[test]
    fn a_folder_with_more_entries_than_a_restore_reads_is_refused() {
        assert_eq!(MAX_ENTRIES, 100_000);
        assert_eq!(max_entries(), MAX_ENTRIES);
        let _limit = lcc_testkit::limit::lower(ENTRIES_LIMIT, 3);
        let s = Scratch::new("rs-entries");
        let at = s.path().join("folder");
        for n in [2usize, 3, 4] {
            entries(&at, n);
            let backup = read_contents(&at).map(|c| c.ignored.len());
            let names = names_in(&at, "the folder").map(|names| names.len());
            if n <= 3 {
                assert_eq!(backup.unwrap(), n, "{n} entries");
                assert_eq!(names.unwrap(), n, "{n} entries");
            } else {
                for e in [backup.unwrap_err(), names.unwrap_err()] {
                    assert!(e.to_string().contains("more than 3 entries"), "{e}");
                }
            }
        }
    }

    /// The same for a tree taken whole from a backup.
    #[test]
    fn a_tree_of_a_backup_with_more_entries_than_the_limit_is_refused() {
        use crate::upgrade_backup::{MAX_TREE_ENTRIES, TREE_ENTRIES_LIMIT, max_tree_entries};
        assert_eq!(MAX_TREE_ENTRIES, 1_000_000);
        assert_eq!(max_tree_entries(), MAX_TREE_ENTRIES);
        let _limit = lcc_testkit::limit::lower(TREE_ENTRIES_LIMIT, 3);
        let s = Scratch::new("rs-tree-entries");
        let at = s.path().join("tree");
        for n in [2usize, 3, 4] {
            entries(&at, n);
            let listed = list_no_follow(&at, false).map(|f| f.len());
            if n <= 3 {
                assert_eq!(listed.unwrap(), n, "{n} entries");
            } else {
                assert!(listed.unwrap_err().to_string().contains("more than 3 entries"));
            }
        }
    }
}

#[cfg(test)]
mod content_named_tests {
    use super::*;

    /// The room a restore has for files added one by one: at what is missing, one below and one above.
    #[test]
    fn what_does_not_fit_the_room_is_left_out_and_said() {
        let s = crate::tests_v4::Scratch::new("rs-room");
        let (library, backup) = (s.0.join("library"), s.0.join("backup"));
        for (at, name) in [(&library, "k0"), (&backup, "k0"), (&backup, "k1"), (&backup, "k2")] {
            std::fs::create_dir_all(at.join("denoise")).unwrap();
            std::fs::write(at.join(format!("denoise/{name}.lcdn")), name).unwrap();
        }
        let source = Source { path: "denoise".into(), folder: true, tree: true };
        for (room, taken, said) in [(0, 0, Some("2 files")), (1, 1, Some("1 files")), (2, 2, None), (3, 2, None)] {
            let (mut left, mut notes) = (room, Vec::new());
            let mut skipped = 0;
            let out = content_named_sources(&library, &backup, &source, "lcdn", &mut left, &mut notes, &mut skipped).unwrap();
            assert_eq!(skipped, 2 - taken as u64, "room {room}");
            assert_eq!((out.len(), left), (taken, room - taken), "room {room}");
            assert_eq!(notes.first().map(|n| n.starts_with(said.unwrap_or("-"))), said.map(|_| true), "room {room}: {notes:?}");
        }
    }
}

#[cfg(test)]
mod room_tests {
    use super::{Room, room_for};

    #[test]
    fn a_restore_without_room_for_the_caches_leaves_them_out() {
        assert_eq!(room_for(100, 100, 40), Room::All, "exactly");
        assert_eq!(room_for(99, 100, 40), Room::NoCaches, "a byte short");
        assert_eq!(room_for(60, 100, 40), Room::NoCaches, "exactly without them");
        assert_eq!(room_for(59, 100, 40), Room::Refused);
        assert_eq!(room_for(99, 100, 0), Room::Refused, "nothing to leave out");
    }
}
