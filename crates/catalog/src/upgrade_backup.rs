//! Pre-upgrade byte-verified backup to `backups/before-v<N> <time>/` via `.partial` staging dir.
//!
//! Sources: own design (after OneSlips' "upgraded copy" of an older library).

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::library::{BACKUPS_DIR, BEFORE_UPGRADE_PREFIX, SETTINGS_FILE, find_entry, now_secs};
use crate::manifest::{CachesLeftOut, Manifest, Point, Reason};
use crate::{CatalogError, Result};

pub const README: &str = "README.txt";
const CHUNK: usize = 1 << 20;
/// The most entries of the backups folder looked at when stale `.partial` folders are swept (the cap the rest of the
/// backup code scans with).
pub(crate) const MAX_SCAN: usize = 100_000;

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Fault {
    DiskFull {
        after: u64,
    },
    Crash,
    FlushFails,
    /// The copy reads back different from what was written (a failing drive).
    Spoiled,
    /// An `Interrupted` error (a real EINTR that got past the read retry, or a signal during a write) ends the copy.
    Interrupted,
    /// Every other read of the source is interrupted by a signal (`EINTR`): the copy must read on, not fail.
    InterruptedReads,
    /// The app rewrites the source (a new file renamed over its path) after the copy was made and before it is checked.
    SourceRewritten,
}

/// What a running copy is told and what it reports: a flag that stops it, and a function it tells how far it is. Both
/// are optional ([`CopyControl::NONE`]); the engine's backup task sets both and runs the copy on a thread of its own.
#[derive(Clone, Copy)]
pub struct CopyControl<'a> {
    pub cancel: Option<&'a std::sync::atomic::AtomicBool>,
    pub progress: Option<&'a (dyn Fn(CopyPhase, u64, u64) + Sync)>,
}

/// What a backup is doing: the copy reads each file and writes it, syncs it and reads it back; the check then reads the
/// copy once more to checksum it for the manifest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyPhase {
    Copying,
    Checking,
}

impl CopyControl<'_> {
    pub const NONE: CopyControl<'static> = CopyControl { cancel: None, progress: None };

    pub fn cancelled(&self) -> bool {
        self.cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed))
    }

    pub(crate) fn report(&self, phase: CopyPhase, done: u64, total: u64) {
        if let Some(f) = self.progress {
            f(phase, done, total);
        }
    }

    /// An error that says the copy was stopped ([`is_cancelled`]) if the flag is set.
    pub(crate) fn check(&self) -> io::Result<()> {
        if self.cancelled() { Err(io::Error::other(Cancelled)) } else { Ok(()) }
    }
}

/// The error of a copy that was stopped by its flag.
#[derive(Debug)]
struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the backup was cancelled")
    }
}

impl std::error::Error for Cancelled {}

/// `e` is a copy stopped by its flag, not a failure.
pub fn is_cancelled(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|inner| inner.is::<Cancelled>())
}

/// What [`Fault::Crash`] fails with: told apart by its type, never by its error kind (a real `Interrupted` is an
/// ordinary failure whose partial copy is cleaned up).
#[cfg(test)]
#[derive(Debug)]
struct SimulatedCrash;

#[cfg(test)]
impl std::fmt::Display for SimulatedCrash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("simulated crash")
    }
}

#[cfg(test)]
impl std::error::Error for SimulatedCrash {}

#[cfg(test)]
fn is_simulated_crash(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|inner| inner.is::<SimulatedCrash>())
}

// (tests) The `(bytes so far, total)` every copied chunk reported, whether or not a progress bar is listening.
#[cfg(test)]
thread_local! {
    pub(crate) static REPORTED: std::cell::RefCell<Vec<(u64, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
thread_local! {
    pub(crate) static FAULT: std::cell::Cell<Option<Fault>> = const { std::cell::Cell::new(None) };
    /// (tests) What the drive has free: `Some(None)` is a drive that can't say, `None` leaves the real answer.
    pub(crate) static FREE_SPACE: std::cell::Cell<Option<Option<u64>>> = const { std::cell::Cell::new(None) };
}

/// The bytes free on the drive of `path`, `None` when it can't be told.
pub(crate) fn free_space(path: &Path) -> Option<u64> {
    #[cfg(test)]
    if let Some(told) = FREE_SPACE.with(std::cell::Cell::get) {
        return told;
    }
    lcc_sysmem::free_disk_space(path)
}

#[cfg(test)]
thread_local! {
    static INTERRUPT_NEXT: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

#[cfg(test)]
fn fault() -> Option<Fault> {
    FAULT.with(std::cell::Cell::get)
}

pub(crate) fn keep_copy<S: AsRef<str>>(dir: &Path, from: u32, to: u32, files: &[S], point: Point) -> Result<PathBuf> {
    keep_copy_inner(dir, from, to, files, point).map_err(|e| {
        let full = is_full(&e) || e.raw_os_error() == Some(28);
        let fix = if full { "free some disk space" } else { "make sure the library's folder can be written to and has free space" };
        CatalogError::Io(format!(
            "can't keep a copy of the library before upgrading its catalog from format v{from} to v{to} ({e}). The library was left \
             unchanged and still opens in the version that made it: {fix}, then open it again"
        ))
    })
}

fn keep_copy_inner<S: AsRef<str>>(dir: &Path, from: u32, to: u32, files: &[S], point: Point) -> io::Result<PathBuf> {
    let root = dir.join(BACKUPS_DIR);
    std::fs::create_dir_all(&root)?;
    // (the folder of backups may be new: its name in the library's folder is part of the copy)
    crate::safe_file::try_sync_dir(dir)?;
    remove_partials(&root);
    let stamp = crate::library::stamp(now_secs());
    let name = free_copy_name(&root, &format!("{BEFORE_UPGRADE_PREFIX}{to} {stamp}"))?;
    let partial = root.join(format!(".{name}.partial"));
    let done = root.join(&name);
    #[cfg(test)]
    lcc_testkit::crash::step(&partial);
    std::fs::create_dir(&partial)?;
    match fill(dir, &partial, from, to, files, point) {
        Ok(()) => {}
        // (tests) a simulated crash leaves `.partial` behind, as a real one would; any other error, an
        // `Interrupted` one included, is a failure that cleans up
        #[cfg(test)]
        Err(e) if is_simulated_crash(&e) => return Err(e),
        Err(e) => {
            remove_unfinished(&partial);
            return Err(e);
        }
    }
    #[cfg(test)]
    lcc_testkit::crash::step(&partial);
    if let Err(e) = std::fs::rename(&partial, &done) {
        remove_unfinished(&partial);
        return Err(e);
    }
    #[cfg(test)]
    lcc_testkit::crash::step(&done);
    crate::safe_file::try_sync_dir(&root)?;
    log::info!("catalog: kept a copy of {} (format v{from}) in {} before upgrading it to v{to}", dir.display(), done.display());
    Ok(done)
}

/// `files`, then the entry file of the library in `dir` and its settings file: what a backup of the library holds, as
/// names (the one place that adds those two to the list of [`crate::library`]'s files to keep).
pub(crate) fn with_entry_and_settings<S: AsRef<str>>(dir: &Path, files: &[S]) -> Vec<String> {
    let mut names: Vec<String> = files.iter().map(|f| f.as_ref().to_string()).collect();
    if let Some(entry) = find_entry(dir).and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())) {
        names.push(entry);
    }
    names.push(SETTINGS_FILE.to_string());
    names
}

fn fill<S: AsRef<str>>(dir: &Path, to_dir: &Path, from: u32, to: u32, files: &[S], point: Point) -> io::Result<()> {
    copy_all(dir, to_dir, &with_entry_and_settings(dir, files), &CopyControl::NONE)?;
    let text = format!(
        "This folder keeps the library's catalog as it was before it was upgraded from format v{from} to v{to}.\n\
         The version of the app that made the library can open this folder as a library.\n\
         To go back: quit the app, then open this folder in the older version, as a library of its own.\n\
         Don't copy its files over the ones in the library's folder: the newer catalog would stay beside them,\n\
         and what you then did in the older version would be lost when the newer one next opened the library.\n\
         Edits made after the upgrade are not in this folder.\n"
    );
    #[cfg(test)]
    lcc_testkit::crash::step(to_dir);
    let mut f = File::create(to_dir.join(README))?;
    #[cfg(test)]
    lcc_testkit::crash::step(to_dir);
    f.write_all(text.as_bytes())?;
    crate::safe_file::sync_file(&f, false)?;
    #[cfg(test)]
    lcc_testkit::crash::step(to_dir);
    // the manifest last: the copy is whole once it is there (the library id is read, not minted: an upgrade does not
    // give a library an identity it did not have)
    let library_id = crate::library::CatalogSettings::load(dir).library_id;
    let lineage = crate::lineage::read(to_dir).unwrap_or_else(|e| {
        log::warn!("upgrade: the copy's manifest records no lineage, which can't be read: {e}");
        None
    });
    let manifest = Manifest::of_copy(to_dir, Reason::BeforeUpgrade, library_id, from, point, lineage, &CopyControl::NONE)?;
    #[cfg(test)]
    lcc_testkit::crash::step(to_dir);
    crate::manifest::write(to_dir, &manifest)?;
    #[cfg(test)]
    lcc_testkit::crash::step(to_dir);
    sync_tree(to_dir)
}

/// Flush `dir` and every folder below it, deepest first: a file's own flush need not cover the folder entry that names
/// it, and older backups are pruned on the strength of this one.
pub(crate) fn sync_tree(dir: &Path) -> io::Result<()> {
    let mut folders = vec![dir.to_path_buf()];
    let mut next = 0;
    while let Some(folder) = folders.get(next).cloned() {
        for entry in std::fs::read_dir(&folder)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                folders.push(entry.path());
            }
        }
        next += 1;
    }
    for folder in folders.iter().rev() {
        crate::safe_file::try_sync_dir(folder)?;
    }
    Ok(())
}

/// (the plain copy, for the tests of it: a backup takes [`copy_synced_trees`])
#[cfg(test)]
pub(crate) fn copy_synced(dir: &Path, to_dir: &Path, names: &[String]) -> io::Result<()> {
    copy_synced_trees(dir, to_dir, names, &CopyControl::NONE).map(|_| ())
}

/// What a copy does not hold although the library has it.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct NotCopied {
    pub caches: CachesLeftOut,
    /// Names of the user's own files that are behind a link to somewhere else, which a copy does not follow.
    pub linked: Vec<String>,
    /// Why a folder of the copy could not be flushed: the files are written and read back, but a power cut may lose
    /// some of their names, so nothing older is to be given up for this copy.
    pub unflushed: Option<String>,
}

/// [`copy_all`], with every folder of the copy flushed (a failure to flush is told in the answer, not an error).
pub(crate) fn copy_synced_trees(dir: &Path, to_dir: &Path, names: &[String], ctl: &CopyControl) -> io::Result<NotCopied> {
    let mut left = copy_all(dir, to_dir, names, ctl)?;
    left.unflushed = sync_tree(to_dir).err().map(|e| e.to_string());
    Ok(left)
}

/// Each of `names` that is a file in `dir`, copied into `to_dir` ([`copy_verified`]); one that is a folder is made in
/// `to_dir` and the regular files directly inside it are copied into it (nothing deeper: a library's own folders of
/// state, `Profiles/`, are flat). A name with a folder in it (`Interop/lightroom-index.json`: one file of a folder the
/// copy does not take whole) is copied with its folder made in `to_dir`, and only when every folder in the name is a
/// folder of the library itself, not a link to somewhere else. A name that is none of these is skipped. The progress
/// counts every byte of all of them once. A failure names the file. A folder among `trees` is taken whole instead, at
/// any depth ([`files_in_tree`]): its links are not followed, and a file that is gone by the time it is copied (a fill
/// deleted while the backup ran) is skipped, not a failed backup. Which names are trees is the table's to say
/// ([`crate::library_files::LibraryFile::tree`]). A name behind a link is not copied, and is named in the answer.
fn copy_all(dir: &Path, to_dir: &Path, names: &[String], ctl: &CopyControl) -> io::Result<NotCopied> {
    // what a backup must hold goes first; the caches it takes when it can come after, and never fail it
    let (caches, required): (Vec<&String>, Vec<&String>) =
        names.iter().partition(|name| crate::library_files::entry_for(name).is_some_and(|f| f.remade));
    let mut sources: Vec<CopyFile> = Vec::new();
    let mut linked = Vec::new();
    for name in required {
        if let Listing::Linked = list_sources(dir, to_dir, name, &mut sources)? {
            log::warn!("backup: {name} is behind a link, so it is not in the copy");
            linked.push(name.clone());
        }
    }
    let mut left = CachesLeftOut::default();
    let mut cached: Vec<CopyFile> = Vec::new();
    for name in &caches {
        match list_sources(dir, to_dir, name, &mut cached) {
            Ok(Listing::Taken) => {}
            // (the app follows a link to a cache folder moved elsewhere, a backup does not: it must say so)
            Ok(Listing::Linked) => left.failed += 1,
            Err(e) => {
                log::warn!("backup: {e}");
                if is_full(&e) {
                    left.no_room = true;
                } else {
                    left.failed += 1;
                }
            }
        }
    }
    let size = |of: &[CopyFile]| of.iter().map(|s| s.path.metadata().map(|m| m.len()).unwrap_or(0)).fold(0u64, u64::saturating_add);
    let cache_bytes = size(&cached);
    let total = size(&sources).saturating_add(cache_bytes);
    let mut written = 0u64;
    for source in sources {
        ctl.check()?;
        match copy_source(&source, to_dir, total, &mut written, ctl) {
            Ok(()) => {}
            Err(e) if source.in_tree && e.kind() == io::ErrorKind::NotFound => {
                log::warn!("backup: {} was gone when it was copied, so it is not in the backup", source.path.display());
                continue;
            }
            // (a stop is not a failure of this file, and keeps its type for the caller to tell)
            Err(e) if is_cancelled(&e) => return Err(e),
            Err(e) => return Err(io::Error::new(e.kind(), format!("backup of {}: {e}", source.name))),
        }
        #[cfg(test)]
        // (the first file is the only one that was copied when it ends the backup)
        if fault() == Some(Fault::Crash) {
            return Err(io::Error::other(SimulatedCrash));
        }
    }
    let required_bytes = total.saturating_sub(cache_bytes);
    if !cached.is_empty() && free_space(to_dir).is_some_and(|free| !caches_fit(free, cache_bytes, required_bytes)) {
        log::warn!("backup: there is not enough free space in {} for the caches, so they are left out", to_dir.display());
        left.no_room = true;
    }
    for source in cached {
        if left.no_room {
            break;
        }
        ctl.check()?;
        match copy_source(&source, to_dir, total, &mut written, ctl) {
            Ok(()) => {}
            Err(e) if is_cancelled(&e) => return Err(e),
            Err(e) => {
                // (a half-written copy does not go in)
                remove_if_there(&to_dir.join(&source.name))?;
                if is_full(&e) {
                    left.no_room = true;
                } else if e.kind() != io::ErrorKind::NotFound {
                    log::warn!("backup: {} is left out: {e}", source.path.display());
                    left.failed += 1;
                } else {
                    // (the app let it go while the backup ran)
                    log::info!("backup: {} was gone when it was copied", source.path.display());
                }
            }
        }
    }
    if left.no_room {
        // the room they took goes to the rest of the backup
        for name in caches {
            remove_if_there(&to_dir.join(name))?;
        }
    }
    Ok(NotCopied { caches: left, linked, unflushed: None })
}

/// One file a copy takes: its name in the copy, where it is, and whether it is one of a folder taken whole.
struct CopyFile {
    name: String,
    path: PathBuf,
    in_tree: bool,
}

/// What [`list_sources`] found of a name.
enum Listing {
    Taken,
    /// A folder that is a link, or a name that lies behind one (or points to nothing): nothing of it is copied.
    Linked,
}

/// Add to `sources` the files of `name` (a file, a folder, or a folder taken whole) of the library in `dir`, making
/// its folder in `to_dir`. A name that is not there adds nothing. One that can't be looked at is an error, never "not
/// there": a copy without it would be reported as whole.
fn list_sources(dir: &Path, to_dir: &Path, name: &str, sources: &mut Vec<CopyFile>) -> io::Result<Listing> {
    let named = |e: io::Error| io::Error::new(e.kind(), format!("backup of {name}: {e}"));
    let src = dir.join(name);
    match folders_of(dir, name).map_err(named)? {
        Folders::Real => {}
        Folders::Missing => return Ok(Listing::Taken),
        // (only what is really there behind the link is something left out)
        Folders::Elsewhere => return Ok(if src.try_exists().map_err(named)? { Listing::Linked } else { Listing::Taken }),
    }
    let entry = match std::fs::symlink_metadata(&src) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Listing::Taken),
        Err(e) => return Err(named(e)),
    };
    let link = entry.file_type().is_symlink();
    if crate::library_files::entry_for(name).is_some_and(|f| f.tree) {
        // (a link is not the library's own folder: not followed)
        if link {
            return Ok(Listing::Linked);
        }
        if !entry.is_dir() {
            return Ok(Listing::Taken);
        }
        let inside = files_in_tree(&src, max_tree_entries()).map_err(named)?;
        std::fs::create_dir(to_dir.join(name)).map_err(named)?;
        // (a folder of content-named files: only the finished ones, never one still being written; nor any other
        // tree's unfinished `.tmp`)
        let only = crate::library_files::entry_for(name).and_then(|f| f.content_named);
        let inside = inside.into_iter().filter(|(file, _)| {
            let extension = Path::new(file).extension();
            match only {
                Some(x) => extension.is_some_and(|e| e == x),
                None => extension.is_none_or(|e| e != "tmp"),
            }
        });
        sources.extend(inside.map(|(file, path)| CopyFile { name: format!("{name}/{file}"), path, in_tree: true }));
        return Ok(Listing::Taken);
    }
    // a linked file or flat folder is read through: the copy holds what the app reads
    let target = if link {
        match std::fs::metadata(&src) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Listing::Linked),
            Err(e) => return Err(named(e)),
        }
    } else {
        entry
    };
    if target.is_file() {
        sources.push(CopyFile { name: name.to_string(), path: src, in_tree: false });
    } else if target.is_dir() {
        let inside = files_in(&src, MAX_SCAN).map_err(named)?;
        std::fs::create_dir(to_dir.join(name)).map_err(named)?;
        sources.extend(inside.into_iter().map(|(file, path)| CopyFile { name: format!("{name}/{file}"), path, in_tree: false }));
    }
    Ok(Listing::Taken)
}

fn copy_source(source: &CopyFile, to_dir: &Path, total: u64, written: &mut u64, ctl: &CopyControl) -> io::Result<()> {
    let dest = to_dir.join(&source.name);
    if source.name.contains('/')
        && let Some(parent) = dest.parent()
    {
        std::fs::create_dir_all(parent)?;
    }
    let entry = crate::library_files::entry_for(source.name.split('/').next().unwrap_or(&source.name));
    if !source.in_tree && entry.is_some_and(|f| f.appended) {
        copy_verified_prefix(&source.path, &dest, Some((total, written)), ctl)?;
    } else {
        copy_verified(&source.path, &dest, Some((total, written)), ctl)?;
    }
    if entry.is_some_and(|f| f.content_named.is_some()) {
        keep_modified(&source.path, &dest);
    }
    Ok(())
}

/// Give the copy `dst` the time `src` was last changed: the app lets go of its oldest cache files first, so a copy
/// dated now would outlast newer ones.
pub(crate) fn keep_modified(src: &Path, dst: &Path) {
    let kept =
        std::fs::metadata(src).and_then(|m| m.modified()).and_then(|time| std::fs::OpenOptions::new().write(true).open(dst)?.set_modified(time));
    if let Err(e) = kept {
        log::warn!("backup: {} keeps the time it was copied, not the original's: {e}", dst.display());
    }
}

/// Remove the file or folder at `path` of a copy being made, if there is one.
fn remove_if_there(path: &Path) -> io::Result<()> {
    let removed = match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(e) => Err(e),
    };
    match removed {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

pub(crate) fn is_full(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded)
}

/// What a drive keeps free beside the caches of a backup: it is by default the library's own drive, which the app
/// goes on writing to.
const CACHE_MARGIN: u64 = 1 << 30;

/// Whether `bytes` of caches go on a drive with `free` bytes and leave [`CACHE_MARGIN`] and room for two more copies
/// of the `required` bytes of this one: a backup is pruned only after a later one is whole, so caches that filled the
/// drive would end every later backup.
fn caches_fit(free: u64, bytes: u64, required: u64) -> bool {
    free >= bytes.saturating_add(required.saturating_mul(2)).saturating_add(CACHE_MARGIN)
}

/// The most files, folders and links a tree taken whole may hold; one with more is an error, not a partial copy.
pub(crate) const MAX_TREE_ENTRIES: usize = 1_000_000;

/// Names [`MAX_TREE_ENTRIES`] where a test lowers it.
#[cfg(test)]
pub(crate) const TREE_ENTRIES_LIMIT: &str = "tree entries";

#[cfg(not(test))]
pub(crate) fn max_tree_entries() -> usize {
    MAX_TREE_ENTRIES
}

#[cfg(test)]
pub(crate) fn max_tree_entries() -> usize {
    lcc_testkit::limit::or(TREE_ENTRIES_LIMIT, MAX_TREE_ENTRIES)
}
/// How deep a tree taken whole may go (`genfill/<photo>/edge/` is three below the library).
pub(crate) const MAX_TREE_DEPTH: usize = 8;

/// The regular files of the tree under `root` as `(name, path)`, the name relative to `root` with `/` between its
/// parts, sorted by name. Links are neither followed nor taken. A tree with more than `cap` entries, or one deeper than
/// [`MAX_TREE_DEPTH`], is an error: a copy that left some out would be no copy of it.
pub(crate) fn files_in_tree(root: &Path, cap: usize) -> io::Result<Vec<(String, PathBuf)>> {
    let mut found = Vec::new();
    let mut seen = 0usize;
    let mut pending = vec![(root.to_path_buf(), String::new(), 0usize)];
    while let Some((folder, prefix, depth)) = pending.pop() {
        for entry in std::fs::read_dir(&folder)? {
            seen += 1;
            if seen > cap {
                return Err(io::Error::other(format!("{} holds more than {cap} entries", root.display())));
            }
            let entry = entry?;
            let kind = entry.file_type()?;
            let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
            if kind.is_dir() {
                if depth + 1 > MAX_TREE_DEPTH {
                    return Err(io::Error::other(format!("{} is nested deeper than {MAX_TREE_DEPTH} folders", root.display())));
                }
                pending.push((entry.path(), format!("{name}/"), depth + 1));
            } else if kind.is_file() {
                found.push((name, entry.path()));
            } else {
                log::warn!("backup: {} is a link or not a plain file, so it is left out", entry.path().display());
            }
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(found)
}

/// What stands where the folders of a name (`Interop` in `Interop/lightroom-index.json`) should be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Folders {
    /// Each is a real folder of the library (a name with no folder in it, too).
    Real,
    /// One is not there, so neither is the name.
    Missing,
    /// One is a link to somewhere else, or not a folder.
    Elsewhere,
}

pub(crate) fn folders_of(dir: &Path, name: &str) -> io::Result<Folders> {
    let mut path = dir.to_path_buf();
    let mut parts = name.split('/').peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            break;
        }
        path.push(part);
        match std::fs::symlink_metadata(&path) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => return Ok(Folders::Elsewhere),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Folders::Missing),
            Err(e) => return Err(e),
        }
    }
    Ok(Folders::Real)
}

/// The regular files directly in `folder` as `(name, path)`; a folder with more than `cap` entries is an error (a copy
/// that left some out would be no copy of it).
fn files_in(folder: &Path, cap: usize) -> io::Result<Vec<(String, PathBuf)>> {
    let mut found = Vec::new();
    for (n, entry) in std::fs::read_dir(folder)?.enumerate() {
        if n >= cap {
            return Err(io::Error::other(format!("{} holds more than {cap} entries", folder.display())));
        }
        let entry = entry?;
        // (a link to a file is read through, as the app reads it; a stat that fails is a failed copy, not a smaller one)
        match std::fs::metadata(entry.path()) {
            Ok(m) if m.is_file() => found.push((entry.file_name().to_string_lossy().into_owned(), entry.path())),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => log::warn!("backup: {} points to nothing, or is gone", entry.path().display()),
            Err(e) => return Err(e),
        }
    }
    Ok(found)
}

/// What a copy reads its source through: [`read_retrying`] reads it, so a signal is no failure. (tests)
/// [`Fault::InterruptedReads`] interrupts every other read, as a signal would.
struct Source<'a>(&'a mut File);

impl Read for Source<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        #[cfg(test)]
        if fault() == Some(Fault::InterruptedReads) && INTERRUPT_NEXT.with(|c| c.replace(!c.get())) {
            return Err(io::Error::from(io::ErrorKind::Interrupted));
        }
        self.0.read(buf)
    }
}

/// [`copy_verified`] of a file the app appends to while it runs ([`crate::library_files::LibraryFile::appended`]): the
/// bytes it held when it was opened, and what is added during the copy is not an error.
pub(crate) fn copy_verified_prefix(src: &Path, dst: &Path, progress: Option<(u64, &mut u64)>, ctl: &CopyControl) -> io::Result<()> {
    copy_verified_as(src, dst, progress, ctl, true, true)
}

/// Copy `src` to a NEW file `dst` (never over one that is there), sync it and read it back against what was read from
/// `src` (the file as it was opened: an app that renames a new file over its path meanwhile is no mismatch). The one
/// copy-and-verify of the backups and of an exported catalog's originals. `progress` is `(total, running total)` over
/// all the files of one backup (it is what the migration progress reports); `None` reports nothing.
pub(crate) fn copy_verified(src: &Path, dst: &Path, progress: Option<(u64, &mut u64)>, ctl: &CopyControl) -> io::Result<()> {
    copy_verified_as(src, dst, progress, ctl, true, false)
}

/// [`copy_verified`] that follows no link: `src` must be a regular file itself. A restore's staging copy reads a backup, which
/// is not trusted to hold none.
pub(crate) fn copy_verified_no_follow(src: &Path, dst: &Path, progress: Option<(u64, &mut u64)>, ctl: &CopyControl) -> io::Result<()> {
    copy_verified_as(src, dst, progress, ctl, false, false)
}

fn copy_verified_as(src: &Path, dst: &Path, progress: Option<(u64, &mut u64)>, ctl: &CopyControl, follow: bool, prefix: bool) -> io::Result<()> {
    let counted = progress.is_some();
    let report = counted && crate::progress::active();
    let mut own = 0u64;
    let (total, written) = progress.unwrap_or((0, &mut own));
    let mut input = if follow {
        File::open(src)?
    } else {
        crate::safe_file::open_regular(src, std::fs::OpenOptions::new().read(true))?
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("{} is not there", src.display())))?
    };
    #[cfg(test)]
    lcc_testkit::crash::step(dst);
    let mut out = std::fs::OpenOptions::new().write(true).create_new(true).open(dst)?;
    #[cfg(test)]
    lcc_testkit::crash::step(dst);
    let mut buf = vec![0u8; CHUNK];
    // (a prefix copy stops at the length the file had when it was opened; a whole copy reads to the end)
    let mut left = if prefix { input.metadata()?.len() } else { u64::MAX };
    loop {
        let want = usize::try_from(left).unwrap_or(usize::MAX).min(buf.len());
        let n = read_retrying(&mut Source(&mut input), buf.get_mut(..want).unwrap_or_default())?;
        left = left.saturating_sub(n as u64);
        if n == 0 {
            break;
        }
        ctl.check()?;
        let chunk = buf.get(..n).unwrap_or_default();
        #[cfg(test)]
        if let Some(Fault::DiskFull { after }) = fault()
            && written.saturating_add(n as u64) > after
        {
            let room = usize::try_from(after.saturating_sub(*written)).unwrap_or(0).min(n);
            out.write_all(chunk.get(..room).unwrap_or_default())?;
            return Err(io::Error::new(io::ErrorKind::StorageFull, "No space left on device (simulated)"));
        }
        out.write_all(chunk)?;
        *written = written.saturating_add(n as u64);
        #[cfg(test)]
        if counted {
            REPORTED.with(|r| r.borrow_mut().push((*written, total)));
        }
        if report {
            crate::progress::bytes(*written, total);
        }
        if counted {
            ctl.report(CopyPhase::Copying, *written, total);
        }
        #[cfg(test)]
        if fault() == Some(Fault::Interrupted) {
            return Err(io::Error::from(io::ErrorKind::Interrupted));
        }
    }
    #[cfg(test)]
    if fault() == Some(Fault::FlushFails) {
        return Err(io::Error::other("the copy could not be flushed to disk (simulated)"));
    }
    #[cfg(test)]
    lcc_testkit::crash::step(dst);
    crate::safe_file::sync_file(&out, false)?;
    drop(out);
    #[cfg(test)]
    if fault() == Some(Fault::Spoiled) {
        let mut bytes = std::fs::read(dst)?;
        if let Some(b) = bytes.first_mut() {
            *b ^= 0xff;
        }
        std::fs::write(dst, bytes)?;
    }
    #[cfg(test)]
    if fault() == Some(Fault::SourceRewritten) {
        let next = src.with_extension("rewritten");
        std::fs::write(&next, b"what the app wrote meanwhile, and longer than the file was")?;
        std::fs::rename(&next, src)?;
    }
    // (against the file that was read, from its start: `src` by its path may be another file by now)
    input.seek(SeekFrom::Start(0))?;
    let mut copy = File::open(dst)?;
    let same = if prefix { starts_with(&mut input, &mut copy)? } else { same_bytes(&mut input, &mut copy)? };
    if !same {
        return Err(io::Error::other(format!("the copy of {} doesn't match it (was it changed meanwhile?)", src.display())));
    }
    Ok(())
}

/// `whole`, read from where it stands, begins with every byte of `part`.
fn starts_with(whole: &mut File, part: &mut File) -> io::Result<bool> {
    let (mut ba, mut bb) = (vec![0u8; CHUNK], vec![0u8; CHUNK]);
    loop {
        let m = read_full(part, &mut bb)?;
        if m == 0 {
            return Ok(true);
        }
        let n = read_full(whole, ba.get_mut(..m).unwrap_or_default())?;
        if ba.get(..n) != bb.get(..m) {
            return Ok(false);
        }
    }
}

fn same_bytes(fa: &mut File, fb: &mut File) -> io::Result<bool> {
    if fa.metadata()?.len() != fb.metadata()?.len() {
        return Ok(false);
    }
    let (mut ba, mut bb) = (vec![0u8; CHUNK], vec![0u8; CHUNK]);
    loop {
        let n = read_full(fa, &mut ba)?;
        let m = read_full(fb, &mut bb)?;
        if n != m || ba.get(..n) != bb.get(..m) {
            return Ok(false);
        }
        if n == 0 {
            return Ok(true);
        }
    }
}

/// One `read` that is tried again when a signal interrupted it (`EINTR` is not an end of file and not a failure).
fn read_retrying(r: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    loop {
        match r.read(buf) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            r => return r,
        }
    }
}

fn read_full(f: &mut File, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        let Some(rest) = buf.get_mut(n..) else { break };
        let k = read_retrying(f, rest)?;
        if k == 0 {
            break;
        }
        n += k;
    }
    Ok(n)
}

/// The first of `base`, `base-2` … `base-999` under which `root` holds neither a copy nor one being made.
fn free_copy_name(root: &Path, base: &str) -> io::Result<String> {
    for n in 1..1_000u32 {
        let name = if n == 1 { base.to_string() } else { format!("{base}-{n}") };
        if !root.join(&name).exists() && !root.join(format!(".{name}.partial")).exists() {
            return Ok(name);
        }
    }
    Err(io::Error::other(format!("{} already holds 999 copies under this name", root.display())))
}

fn remove_unfinished(folder: &Path) {
    if let Err(e) = std::fs::remove_dir_all(folder) {
        log::warn!("backups: the unfinished copy in {} could not be removed: {e}", folder.display());
    }
}

fn remove_partials(root: &Path) {
    let listing = match lcc_readcap::list_dir_capped(root, MAX_SCAN) {
        Ok(listing) => listing,
        Err(e) => {
            log::warn!("backups: {} can't be listed for unfinished copies: {e}", root.display());
            return;
        }
    };
    for e in &listing.entries {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.strip_prefix('.').is_some_and(|n| n.starts_with(BEFORE_UPGRADE_PREFIX)) && name.ends_with(".partial") && e.path().is_dir() {
            #[cfg(test)]
            lcc_testkit::crash::step(&e.path());
            remove_unfinished(&e.path());
        }
    }
    if listing.unreadable > 0 {
        log::warn!("backups: {} entries of {} could not be read for unfinished copies", listing.unreadable, root.display());
    }
    if listing.truncated {
        log::warn!("backups: {} holds more than {MAX_SCAN} entries; only the first {MAX_SCAN} were looked at for unfinished copies", root.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> crate::tests_v4::Scratch {
        crate::tests_v4::Scratch::new(tag)
    }

    /// Only unfinished pre-upgrade copies are swept: not a folder of the user's, not another backup being built.
    #[test]
    fn only_unfinished_upgrade_copies_are_removed() {
        let s = temp("rsd-partials");
        let gone = format!(".{BEFORE_UPGRADE_PREFIX}5 2026-10-10 153005.partial");
        let kept = [
            "holiday.partial".to_string(),
            ".holiday.partial".to_string(),
            ".2026-10-10 153005.abc.partial".to_string(),
            format!("{BEFORE_UPGRADE_PREFIX}5 2026-10-10 153005.partial"),
            format!(".{BEFORE_UPGRADE_PREFIX}5 2026-10-10 153005"),
        ];
        for name in kept.iter().chain([&gone]) {
            std::fs::create_dir_all(s.path().join(name)).unwrap();
            std::fs::write(s.path().join(name).join("x"), b"x").unwrap();
        }
        remove_partials(s.path());
        assert!(!s.path().join(&gone).exists());
        for name in &kept {
            assert!(s.path().join(name).join("x").is_file(), "{name}");
        }
    }

    /// The read-back compares every byte, not only the first piece read.
    #[test]
    fn a_difference_after_the_first_piece_is_found() {
        let s = temp("rsd-compare");
        let (a, b) = (s.path().join("a"), s.path().join("b"));
        let bytes: Vec<u8> = (0..2 * CHUNK + 7).map(|i| (i % 251) as u8).collect();
        std::fs::write(&a, &bytes).unwrap();
        let compare = |f: fn(&mut File, &mut File) -> io::Result<bool>| f(&mut File::open(&a).unwrap(), &mut File::open(&b).unwrap()).unwrap();
        std::fs::write(&b, &bytes).unwrap();
        assert!(compare(same_bytes) && compare(starts_with));
        for at in [CHUNK - 1, CHUNK, 2 * CHUNK + 6] {
            let mut other = bytes.clone();
            other[at] ^= 0xff;
            std::fs::write(&b, &other).unwrap();
            assert!(!compare(same_bytes), "byte {at}");
            assert!(!compare(starts_with), "byte {at}");
        }
    }

    /// What a restore stages from is never read through a link, even one put there after the files were listed.
    #[cfg(unix)]
    #[test]
    fn a_copy_that_follows_no_link_refuses_one() {
        let s = temp("rsd-nofollow");
        let (real, link, out) = (s.path().join("real"), s.path().join("link"), s.path().join("out"));
        std::fs::write(&real, b"not the backup's").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(copy_verified_no_follow(&link, &out, None, &CopyControl::NONE).is_err());
        assert!(!out.exists());
        copy_verified(&link, &out, None, &CopyControl::NONE).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), b"not the backup's", "a backup of the library follows it");
    }

    /// A library file that is a link is copied as what it holds; a name that can't be looked at fails the copy rather
    /// than being left out of it; a tree's unfinished files are not taken.
    #[cfg(unix)]
    #[test]
    fn linked_files_are_copied_and_what_cannot_be_looked_at_fails_the_copy() {
        use std::os::unix::fs::PermissionsExt;
        let s = temp("rsd-stat");
        let (from, to) = (s.path().join("from"), s.path().join("to"));
        std::fs::create_dir_all(from.join("genfill").join("7")).unwrap();
        std::fs::create_dir_all(from.join("Profiles")).unwrap();
        std::fs::write(from.join("genfill/7/a-0.lcpatch"), b"fill").unwrap();
        std::fs::write(from.join("genfill/7/a-0.lcpatch.tmp"), b"half").unwrap();
        std::fs::write(s.path().join("real.json"), b"linked presets").unwrap();
        std::os::unix::fs::symlink(s.path().join("real.json"), from.join("presets.json")).unwrap();
        std::os::unix::fs::symlink(s.path().join("nothing"), from.join("people.json")).unwrap();
        let names: Vec<String> = ["presets.json", "people.json", "genfill", "Profiles"].map(String::from).into();
        std::fs::create_dir(&to).unwrap();
        let left = copy_synced_trees(&from, &to, &names, &CopyControl::NONE).unwrap();
        assert_eq!(std::fs::read(to.join("presets.json")).unwrap(), b"linked presets");
        assert!(std::fs::symlink_metadata(to.join("presets.json")).unwrap().is_file());
        assert_eq!(left.linked, ["people.json"], "a link to nothing is said, not passed over");
        assert!(to.join("genfill/7/a-0.lcpatch").is_file() && !to.join("genfill/7/a-0.lcpatch.tmp").exists());

        // a folder that can be listed but not looked into: the names in it can't be stat'd
        std::fs::write(from.join("Profiles/x.lcp"), b"profile").unwrap();
        let mode = |m: u32| std::fs::set_permissions(&from, std::fs::Permissions::from_mode(m)).unwrap();
        mode(0o600);
        if std::fs::symlink_metadata(from.join("presets.json")).is_ok() {
            mode(0o755);
            return; // run by a user no mode stops
        }
        let again = s.path().join("again");
        std::fs::create_dir(&again).unwrap();
        let refused = copy_synced_trees(&from, &again, &names, &CopyControl::NONE);
        mode(0o755);
        assert!(refused.is_err(), "{refused:?}");
    }

    /// A copy whose folders could not be flushed says so.
    #[test]
    fn a_copy_whose_folders_cannot_be_flushed_says_so() {
        let s = temp("rsd-flush");
        let (from, to) = (s.path().join("from"), s.path().join("to"));
        std::fs::create_dir_all(&from).unwrap();
        std::fs::create_dir_all(&to).unwrap();
        std::fs::write(from.join("presets.json"), b"p").unwrap();
        let names = ["presets.json".to_string()];
        let left = {
            let _fault = crate::safe_file::fail_dir_syncs();
            copy_synced_trees(&from, &to, &names, &CopyControl::NONE).unwrap()
        };
        assert!(left.unflushed.is_some());
        std::fs::remove_file(to.join("presets.json")).unwrap();
        assert_eq!(copy_synced_trees(&from, &to, &names, &CopyControl::NONE).unwrap().unflushed, None);
    }

    /// A reader that fails with `Interrupted` `times` times, then reads `data` (a signal arriving mid-copy).
    struct Flaky {
        times: u32,
        data: &'static [u8],
    }

    impl Read for Flaky {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.times > 0 {
                self.times -= 1;
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            let n = self.data.len().min(buf.len());
            buf[..n].copy_from_slice(&self.data[..n]);
            self.data = &self.data[n..];
            Ok(n)
        }
    }

    fn names(of: &[&str]) -> Vec<String> {
        of.iter().map(|n| (*n).to_string()).collect()
    }

    /// A named folder is made in the copy with the regular files directly in it; nothing deeper, and a name that is
    /// not there is skipped as it always was (an empty folder is an empty folder).
    #[test]
    fn a_named_folder_is_copied_one_level_deep() {
        let s = crate::tests_v4::Scratch::new("copy-folder");
        let (from, to) = (s.path().join("from"), s.path().join("to"));
        std::fs::create_dir_all(from.join("Profiles").join("deeper")).unwrap();
        std::fs::create_dir_all(from.join("Empty")).unwrap();
        std::fs::create_dir_all(&to).unwrap();
        std::fs::write(from.join("Profiles").join("warm.cube"), b"warm").unwrap();
        std::fs::write(from.join("Profiles").join("cool.cube"), b"cool").unwrap();
        std::fs::write(from.join("Profiles").join("deeper").join("lost.cube"), b"deeper").unwrap();
        std::fs::write(from.join("plain.json"), b"plain").unwrap();
        copy_synced(&from, &to, &names(&["plain.json", "Profiles", "Empty", "missing", "Missing.d"])).unwrap();
        assert_eq!(std::fs::read(to.join("plain.json")).unwrap(), b"plain", "a file as before");
        assert_eq!(std::fs::read(to.join("Profiles").join("warm.cube")).unwrap(), b"warm");
        assert_eq!(std::fs::read(to.join("Profiles").join("cool.cube")).unwrap(), b"cool");
        assert!(!to.join("Profiles").join("deeper").exists(), "a folder inside is not copied");
        assert!(to.join("Empty").is_dir() && std::fs::read_dir(to.join("Empty")).unwrap().next().is_none(), "an empty folder stays empty");
        assert!(!to.join("missing").exists() && !to.join("Missing.d").exists(), "a name that is not there is skipped");
    }

    /// A folder that is already in the copy is an error naming it (a copy never goes over what is there), and nothing in
    /// it is touched.
    #[test]
    fn a_folder_already_in_the_copy_is_refused_and_named() {
        let s = crate::tests_v4::Scratch::new("copy-folder-fail");
        let (from, to) = (s.path().join("from"), s.path().join("to"));
        std::fs::create_dir_all(from.join("Profiles")).unwrap();
        std::fs::create_dir_all(to.join("Profiles")).unwrap();
        std::fs::write(from.join("Profiles").join("warm.cube"), b"warm").unwrap();
        std::fs::write(to.join("Profiles").join("theirs.cube"), b"theirs").unwrap();
        let e = copy_synced(&from, &to, &names(&["Profiles"])).unwrap_err();
        assert!(e.to_string().contains("Profiles"), "{e}");
        assert!(!to.join("Profiles").join("warm.cube").exists(), "nothing is added to a folder that was already there");
        assert_eq!(std::fs::read(to.join("Profiles").join("theirs.cube")).unwrap(), b"theirs");
    }

    /// A folder with more entries than the cap is refused whole, not copied without some of its files.
    #[test]
    fn a_folder_past_the_cap_is_refused_not_cut_short() {
        let s = crate::tests_v4::Scratch::new("copy-folder-cap");
        for i in 0..3 {
            std::fs::write(s.path().join(format!("{i}.cube")), b"x").unwrap();
        }
        assert_eq!(files_in(s.path(), 4).unwrap().len(), 3, "room to spare");
        assert_eq!(files_in(s.path(), 3).unwrap().len(), 3, "exactly full");
        let e = files_in(s.path(), 2).unwrap_err();
        assert!(e.to_string().contains("more than 2"), "{e}");
        assert_eq!(files_in(s.path(), 0).unwrap_err().kind(), io::ErrorKind::Other, "a cap of none holds nothing");
    }

    /// An interrupted read is tried again, as many times as it takes, and end of file is still end of file; any other
    /// error is passed on.
    #[test]
    fn an_interrupted_read_is_retried_not_taken_for_a_failure() {
        let mut buf = [0u8; 8];
        let n = read_retrying(&mut Flaky { times: 3, data: b"abc" }, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"abc");
        assert_eq!(read_retrying(&mut Flaky { times: 2, data: b"" }, &mut buf).unwrap(), 0, "end of file after the interruptions");
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::from(io::ErrorKind::BrokenPipe))
            }
        }
        assert_eq!(read_retrying(&mut Broken, &mut buf).unwrap_err().kind(), io::ErrorKind::BrokenPipe);
    }

    /// The copy kept before an upgrade takes a tree, and its manifest reads it, up to the entry limit and no further.
    #[test]
    fn a_tree_with_more_entries_than_the_limit_is_neither_copied_nor_recorded_in_part() {
        let _limit = lcc_testkit::limit::lower(TREE_ENTRIES_LIMIT, 3);
        for n in [2usize, 3, 4] {
            let s = temp(&format!("tree-limit-{n}"));
            let (dir, to) = (s.0.join("library"), s.0.join("copy"));
            std::fs::create_dir_all(dir.join("genfill")).unwrap();
            std::fs::create_dir_all(&to).unwrap();
            for i in 0..n {
                std::fs::write(dir.join(format!("genfill/{i}.lcpatch")), [1u8; 10]).unwrap();
            }
            let copied = copy_synced_trees(&dir, &to, &["genfill".to_string()], &CopyControl::NONE);
            let manifest = || Manifest::of_copy(&dir, Reason::BeforeUpgrade, None, 5, Point::default(), None, &CopyControl::NONE);
            if n <= 3 {
                copied.unwrap();
                assert_eq!(std::fs::read_dir(to.join("genfill")).unwrap().count(), n);
                assert_eq!(manifest().unwrap().files.iter().find(|e| e.name == "genfill").and_then(|e| e.files), Some(n as u64));
            } else {
                for e in [copied.map(|_| ()).unwrap_err(), manifest().map(|_| ()).unwrap_err()] {
                    assert!(e.to_string().contains("more than 3 entries"), "{e}");
                }
            }
        }
    }

    /// The names of a copy are the one asked for, then `-2` … `-999`; a copy being made holds its name too. With all of
    /// them taken none is made: the last name is not used twice.
    #[test]
    fn the_name_of_a_copy_is_the_first_free_of_999() {
        let s = temp("copy-names");
        let base = "Before upgrade to v9";
        let taken = |n: u32| if n == 1 { base.to_string() } else { format!("{base}-{n}") };
        assert_eq!(free_copy_name(&s.0, base).unwrap(), base);
        std::fs::create_dir(s.0.join(format!(".{base}.partial"))).unwrap();
        assert_eq!(free_copy_name(&s.0, base).unwrap(), taken(2));
        for n in 2..998 {
            std::fs::create_dir(s.0.join(taken(n))).unwrap();
        }
        assert_eq!(free_copy_name(&s.0, base).unwrap(), taken(998), "two left");
        std::fs::create_dir(s.0.join(taken(998))).unwrap();
        assert_eq!(free_copy_name(&s.0, base).unwrap(), taken(999), "the last");
        std::fs::create_dir(s.0.join(taken(999))).unwrap();
        let e = free_copy_name(&s.0, base).expect_err("none left");
        assert!(e.to_string().contains("999 copies"), "{e}");
    }

    /// The copy kept before an upgrade, killed before each of its file operations (with an earlier crash's unfinished copy
    /// to clear on the way): the library is untouched, a folder under the copy's own name is always a whole copy, and the
    /// next attempt makes one and clears what was left unfinished.
    #[test]
    fn the_copy_before_an_upgrade_killed_at_every_operation_is_never_taken_for_whole_when_it_is_not() {
        let names = ["people.json", "genfill"].map(str::to_string);
        let held = ["people.json", "genfill/7/a.lcpatch", "genfill/7/b.lcpatch", "catalog.redb"];
        let library = |dir: &Path| {
            std::fs::create_dir_all(dir.join("genfill/7")).unwrap();
            for name in held {
                std::fs::write(dir.join(name), format!("the bytes of {name}")).unwrap();
            }
            let stale = dir.join(BACKUPS_DIR).join(format!(".{BEFORE_UPGRADE_PREFIX}5 2020-01-01 000000.partial"));
            std::fs::create_dir_all(&stale).unwrap();
            std::fs::write(stale.join("people.json"), b"half").unwrap();
        };
        let names = [names.to_vec(), vec!["catalog.redb".to_string()]].concat();
        let copies = |dir: &Path| -> (Vec<PathBuf>, Vec<PathBuf>) {
            let mut all: Vec<PathBuf> = std::fs::read_dir(dir.join(BACKUPS_DIR)).map(|d| d.map(|e| e.unwrap().path()).collect()).unwrap_or_default();
            all.sort();
            all.into_iter().partition(|p| p.file_name().unwrap().to_string_lossy().starts_with('.'))
        };
        let whole = |copy: &Path, n: u64| {
            for name in held {
                let got = std::fs::read(copy.join(name)).unwrap_or_else(|e| panic!("op {n}: {name} in the copy: {e}"));
                assert_eq!(got, format!("the bytes of {name}").into_bytes(), "op {n}: {name}");
            }
            assert!(copy.join(README).is_file() && copy.join(crate::manifest::MANIFEST_FILE).is_file(), "op {n}");
            let listed = crate::manifest::read_typed(copy).unwrap_or_else(|_| panic!("op {n}: the manifest reads")).expect("a manifest");
            assert!(listed.files.iter().any(|f| f.name == "genfill" && f.files == Some(2)), "op {n}");
        };
        let mut n = 1;
        loop {
            let s = temp(&format!("copy-kill-{n}"));
            let dir = s.0.join("library");
            library(&dir);
            let watch = lcc_testkit::crash::Crash::at(&dir, n);
            keep_copy(&dir, 4, 5, &names, Point::default()).unwrap();
            if !watch.strike().unwrap() {
                break;
            }
            for name in held {
                assert_eq!(std::fs::read(dir.join(name)).unwrap(), format!("the bytes of {name}").into_bytes(), "op {n}");
            }
            let (_, done) = copies(&dir);
            done.iter().for_each(|copy| whole(copy, n));
            let next = keep_copy(&dir, 4, 5, &names, Point::default()).unwrap_or_else(|e| panic!("op {n}: the next copy: {e}"));
            whole(&next, n);
            assert_eq!(copies(&dir).0, Vec::<PathBuf>::new(), "op {n}: no unfinished copy is left");
            n += 1;
        }
        assert!(n > 20, "{n} crash points is too few for a copy of this library");
    }
}

#[cfg(test)]
mod cache_copy_tests {
    use super::*;

    /// A library with one file a copy must hold (10 bytes) and two caches (100 bytes each), and the folder to copy into.
    fn library(tag: &str) -> (crate::tests_v4::Scratch, PathBuf, PathBuf) {
        let s = crate::tests_v4::Scratch::new(tag);
        let (dir, to) = (s.0.join("library"), s.0.join("copy"));
        std::fs::create_dir_all(dir.join("denoise")).unwrap();
        std::fs::create_dir_all(&to).unwrap();
        std::fs::write(dir.join("people.json"), [1u8; 10]).unwrap();
        std::fs::write(dir.join("denoise/a.lcdn"), [2u8; 100]).unwrap();
        std::fs::write(dir.join("ml-embeddings-a.bin"), [3u8; 100]).unwrap();
        (s, dir, to)
    }

    fn copy(dir: &Path, to: &Path, fault: Option<Fault>) -> io::Result<CachesLeftOut> {
        // (the caches are named first: they are still copied last)
        let names = ["denoise", "ml-embeddings-a.bin", "people.json"].map(str::to_string);
        FAULT.with(|f| f.set(fault));
        let r = copy_synced_trees(dir, to, &names, &CopyControl::NONE).map(|left| left.caches);
        FAULT.with(|f| f.set(None));
        r
    }

    #[test]
    fn a_full_drive_drops_the_caches_and_keeps_the_rest_of_the_copy() {
        for (tag, after) in [("full-at-first", 10), ("full-at-second", 150)] {
            let (_s, dir, to) = library(tag);
            let left = copy(&dir, &to, Some(Fault::DiskFull { after })).unwrap();
            assert_eq!(left, CachesLeftOut { no_room: true, failed: 0 }, "{tag}");
            assert_eq!(std::fs::read(to.join("people.json")).unwrap(), [1u8; 10], "{tag}");
            assert!(!to.join("denoise").exists() && !to.join("ml-embeddings-a.bin").exists(), "{tag}: no cache takes up room");
        }
        // a drive too full for what the copy must hold still fails it
        let (_s, dir, to) = library("full-required");
        assert_eq!(copy(&dir, &to, Some(Fault::DiskFull { after: 9 })).unwrap_err().kind(), io::ErrorKind::StorageFull);
        let (_s, dir, to) = library("not-full");
        assert_eq!(copy(&dir, &to, None).unwrap(), CachesLeftOut::default());
        assert!(to.join("denoise/a.lcdn").is_file() && to.join("ml-embeddings-a.bin").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn a_cache_file_that_cannot_be_read_is_left_out_and_counted() {
        use std::os::unix::fs::PermissionsExt;
        let (_s, dir, to) = library("unreadable");
        std::fs::set_permissions(dir.join("denoise/a.lcdn"), std::fs::Permissions::from_mode(0o000)).unwrap();
        assert_eq!(copy(&dir, &to, None).unwrap(), CachesLeftOut { no_room: false, failed: 1 });
        assert!(!to.join("denoise/a.lcdn").exists() && to.join("ml-embeddings-a.bin").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn a_cache_folder_that_is_a_link_is_left_out_and_counted() {
        let (_s, dir, to) = library("linked");
        let elsewhere = dir.parent().unwrap().join("elsewhere");
        std::fs::rename(dir.join("denoise"), &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, dir.join("denoise")).unwrap();
        assert_eq!(copy(&dir, &to, None).unwrap(), CachesLeftOut { no_room: false, failed: 1 });
        assert!(!to.join("denoise").exists() && to.join("ml-embeddings-a.bin").is_file() && to.join("people.json").is_file());
    }

    #[test]
    fn a_cache_copy_is_dated_as_its_original_so_that_the_oldest_still_go_first() {
        let (_s, dir, to) = library("dated");
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(40 * 24 * 3600);
        std::fs::OpenOptions::new().write(true).open(dir.join("denoise/a.lcdn")).unwrap().set_modified(old).unwrap();
        copy(&dir, &to, None).unwrap();
        let modified = |p: PathBuf| std::fs::metadata(p).unwrap().modified().unwrap();
        assert_eq!(modified(to.join("denoise/a.lcdn")), old);
        assert!(modified(to.join("people.json")) > old, "a file that is not one of these is dated when copied");
    }

    /// The copy of an appended file is read back against its source: a copy that differs, or is longer, is refused.
    #[test]
    fn the_read_back_of_an_appended_file_refuses_a_copy_that_is_not_its_beginning() {
        let s = crate::tests_v4::Scratch::new("starts-with");
        let write = |name: &str, bytes: &[u8]| {
            std::fs::write(s.0.join(name), bytes).unwrap();
            File::open(s.0.join(name)).unwrap()
        };
        let mut whole = write("whole", b"what was there, and more");
        for (copy, expected) in [
            (&b"what was there"[..], true),
            (b"", true),
            (b"what was there, and more", true),
            (b"what was thexe", false),
            (b"what was there, and more!", false),
            (b"Xhat was there", false),
        ] {
            let mut part = write("part", copy);
            whole.seek(SeekFrom::Start(0)).unwrap();
            assert_eq!(starts_with(&mut whole, &mut part).unwrap(), expected, "{:?}", String::from_utf8_lossy(copy));
        }
        // and through a whole copy: one that comes out wrong fails the backup
        std::fs::write(s.0.join("face-embeddings-m.bin"), b"what was there").unwrap();
        FAULT.with(|f| f.set(Some(Fault::Spoiled)));
        let r = copy_verified_prefix(&s.0.join("face-embeddings-m.bin"), &s.0.join("copy"), None, &CopyControl::NONE);
        FAULT.with(|f| f.set(None));
        assert!(r.is_err());
    }

    /// What the drive has free decides whether the caches go, at the margin and with no word from the drive at all.
    #[test]
    fn the_caches_are_copied_by_the_room_the_drive_says_it_has() {
        for (tag, free, copied) in [
            ("no-room", Some(0), false),
            ("one-short", Some(CACHE_MARGIN + 2 * 10 + 200 - 1), false),
            ("exact", Some(CACHE_MARGIN + 2 * 10 + 200), true),
            ("unknown", None, true),
        ] {
            let (_s, dir, to) = library(tag);
            FREE_SPACE.with(|f| f.set(Some(free)));
            let left = copy(&dir, &to, None).unwrap();
            FREE_SPACE.with(|f| f.set(None));
            assert_eq!(left, CachesLeftOut { no_room: !copied, failed: 0 }, "{tag}");
            assert_eq!(to.join("denoise/a.lcdn").exists(), copied, "{tag}");
            assert_eq!(std::fs::read(to.join("people.json")).unwrap(), [1u8; 10], "{tag}: what the copy must hold is always there");
        }
    }

    /// Both limits of a tree taken whole, at their edges: one more level or entry is an error, never a shorter list.
    #[test]
    fn a_tree_is_listed_up_to_its_depth_and_entry_limits_and_not_past() {
        let dir = lcc_testkit::TempDir::new("lcc-tree-limits");
        let root = dir.join("tree");
        let mut deep = root.clone();
        for level in 0..MAX_TREE_DEPTH {
            deep.push(format!("l{level}"));
        }
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("f"), b"x").unwrap();
        // (the folders and the one file)
        let entries = MAX_TREE_DEPTH + 1;
        assert_eq!(files_in_tree(&root, entries).unwrap().len(), 1, "exactly at both");
        assert!(files_in_tree(&root, entries - 1).is_err());
        std::fs::create_dir(deep.join("one-more")).unwrap();
        assert!(files_in_tree(&root, usize::MAX).is_err());
    }

    #[test]
    fn a_cache_folder_that_cannot_be_listed_is_left_out_and_leaves_no_empty_folder() {
        let (_s, dir, to) = library("too-deep");
        let mut deep = dir.join("denoise");
        for level in 0..=MAX_TREE_DEPTH + 1 {
            deep.push(format!("l{level}"));
        }
        std::fs::create_dir_all(&deep).unwrap();
        assert_eq!(copy(&dir, &to, None).unwrap(), CachesLeftOut { no_room: false, failed: 1 });
        assert!(!to.join("denoise").exists() && to.join("ml-embeddings-a.bin").is_file());
    }

    #[test]
    fn the_caches_go_only_where_the_margin_is_left() {
        assert!(caches_fit(CACHE_MARGIN + 100, 100, 0), "exactly");
        assert!(!caches_fit(CACHE_MARGIN + 99, 100, 0), "a byte short");
        assert!(caches_fit(CACHE_MARGIN + 100 + 14, 100, 7), "with room for two more copies of the rest");
        assert!(!caches_fit(CACHE_MARGIN + 100 + 13, 100, 7), "a byte short of that");
        assert!(!caches_fit(u64::MAX - 1, u64::MAX, u64::MAX), "no overflow");
    }
}
