//! The moves of a restore: [`apply`] writes the journal and moves the files, [`finish`] carries on a restore that stopped,
//! [`roll_back`] and [`undo`] put the library back the way it was.
//!
//! Every change to the file system here goes through [`Fs`], one operation at a time, so that a test can stop a restore as
//! a crash would at any one of them and then finish it, or roll it back, and look at every byte.
//!
//! **The state of a path is read from where its files are.** A path has up to three places: the library's own, the staged
//! copy (`.restore-<stamp>.staged/<path>`) and the set-aside copy (`before-restore <stamp>/<path>`). Which of them hold
//! something says how far that path has got, whatever the journal remembers: a rename that was done and not recorded is
//! the same as one that was recorded. What a path's state means depends on its [`Kind`]: a path that is only set aside
//! has no staged copy, so "in the library" there means "not yet moved", where for a replaced path it means "already
//! restored" once its staged copy is gone.
//!
//! Nothing is deleted. A restored file that a roll back takes out of the way goes into `restore-abandoned-<stamp>/`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::lock::LibraryLock;
use crate::restore::{Plan, RestoreError, exists, refused, weigh};
use crate::restore_journal::{self, Direction, FORMAT, JOURNAL_FILE, JournalState, Kind, RestoreJournal, Restored, Target};

/// The most entries of a library's folder a listing reads: more is an error, never a list that leaves some out.
const MAX_LISTED: usize = 100_000;

// ---- the seam every file-system change goes through ----------------------------------------------------------------

/// The one place `apply`, [`finish`] and [`roll_back`] change the file system. In a test it counts the operations and can
/// stop the restore as a crash would at the Nth of them (after which no further operation happens); otherwise it is the
/// plain call.
#[derive(Clone, Copy)]
pub(crate) struct Fs;

#[cfg(test)]
thread_local! {
    static OPS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static KILL_AT: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
    static KILLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// (tests) Stop the restore on this thread as a crash would, at the `n`th file-system operation counted from now (1 is the
/// first). Returns the guard that clears it.
#[cfg(test)]
pub(crate) fn kill_at_op(n: u64) -> KillGuard {
    OPS.with(|o| o.set(0));
    KILLED.with(|k| k.set(false));
    KILL_AT.with(|k| k.set(Some(n)));
    KillGuard
}

/// (tests) The operations counted since [`kill_at_op`] or [`count_ops`].
#[cfg(test)]
pub(crate) fn ops_so_far() -> u64 {
    OPS.with(std::cell::Cell::get)
}

/// (tests) Count operations without stopping.
#[cfg(test)]
pub(crate) fn count_ops() -> KillGuard {
    OPS.with(|o| o.set(0));
    KILLED.with(|k| k.set(false));
    KILL_AT.with(|k| k.set(None));
    KillGuard
}

#[cfg(test)]
pub(crate) struct KillGuard;

#[cfg(test)]
impl Drop for KillGuard {
    fn drop(&mut self) {
        KILL_AT.with(|k| k.set(None));
        KILLED.with(|k| k.set(false));
    }
}

/// (tests) The restore was stopped as a crash.
#[cfg(test)]
#[derive(Debug)]
pub(crate) struct SimulatedKill;

#[cfg(test)]
impl std::fmt::Display for SimulatedKill {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("simulated kill")
    }
}

#[cfg(test)]
impl std::error::Error for SimulatedKill {}

#[cfg(test)]
pub(crate) fn killed() -> bool {
    KILLED.with(std::cell::Cell::get)
}

#[cfg(not(test))]
pub(crate) fn killed() -> bool {
    false
}

impl Fs {
    /// One operation: counted, and in a test the one a crash may fall on.
    fn tick(self) -> io::Result<()> {
        #[cfg(test)]
        {
            if KILLED.with(std::cell::Cell::get) {
                return Err(io::Error::other(SimulatedKill));
            }
            let n = OPS.with(|o| {
                o.set(o.get() + 1);
                o.get()
            });
            if KILL_AT.with(std::cell::Cell::get) == Some(n) {
                KILLED.with(|k| k.set(true));
                return Err(io::Error::other(SimulatedKill));
            }
        }
        Ok(())
    }

    fn rename(self, from: &Path, to: &Path) -> io::Result<()> {
        self.tick()?;
        fs::rename(from, to)
    }

    fn create_dir(self, dir: &Path) -> io::Result<()> {
        self.tick()?;
        match fs::create_dir(dir) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && dir.is_dir() => Ok(()),
            r => r,
        }
    }

    fn sync_dir(self, dir: &Path) -> io::Result<()> {
        self.tick()?;
        crate::safe_file::try_sync_dir(dir)
    }

    fn write_journal(self, dir: &Path, journal: &RestoreJournal) -> io::Result<()> {
        self.tick()?;
        crate::restore_journal::write(dir, journal)
    }

    /// Make every folder of `rel` above its last part under `root` (mirroring a library's folders), each made durable in
    /// the one above it.
    fn make_parents(self, root: &Path, rel: &str) -> io::Result<()> {
        let mut at = root.to_path_buf();
        let mut parts = rel.split('/').peekable();
        while let Some(part) = parts.next() {
            if parts.peek().is_none() {
                break;
            }
            let next = at.join(part);
            if !exists(&next)? {
                self.create_dir(&next)?;
                self.sync_dir(&at)?;
            }
            at = next;
        }
        Ok(())
    }
}

// ---- where a path stands --------------------------------------------------------------------------------------------

/// Which of a path's three places hold something.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Where {
    lib: bool,
    staged: bool,
    aside: bool,
}

fn where_of(dir: &Path, journal: &RestoreJournal, t: &Target) -> Result<Where, String> {
    let at = |base: &Path| exists(&base.join(&t.path)).map_err(|e| format!("{}: {e}", t.path));
    Ok(Where { lib: at(dir)?, staged: at(&journal.staged_dir(dir))?, aside: at(&journal.aside_dir(dir))? })
}

/// What is left to do to bring a path forward.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Forward {
    /// A file the app made at a set-aside path since it was set aside (a cache written again) goes into
    /// `restore-abandoned-<stamp>/`: the original stays where it was put, and the new file is not lost.
    abandon: bool,
    aside: bool,
    install: bool,
}

fn unclear(t: &Target, w: Where) -> String {
    let places = |on: bool, name: &'static str| if on { Some(name) } else { None };
    let found: Vec<&str> =
        [places(w.lib, "the library"), places(w.staged, "the staged copy"), places(w.aside, "the set-aside copy")].into_iter().flatten().collect();
    let found = if found.is_empty() { "nowhere".to_string() } else { found.join(", ") };
    format!(
        "{} is in {found}, which does not match any point of a restore; this restore can't tell which is the original and did not move it",
        t.path
    )
}

/// A path the restore adds to a content-named folder. A job the app had started before the restore may write the same
/// file (or make the folder) while it runs; what it made is one of the app's own caches, not a state nobody can account
/// for.
fn remade_meanwhile(t: &Target) -> bool {
    !t.original && t.kind.installs() && crate::restore::content_named(t.path.split('/').next().unwrap_or(&t.path)).is_some()
}

fn forward_todo(t: &Target, w: Where) -> Result<Forward, String> {
    let (aside, install, done) = (
        Forward { abandon: false, aside: true, install: true },
        Forward { abandon: false, aside: false, install: true },
        Forward { abandon: false, aside: false, install: false },
    );
    match t.kind {
        // there is no staged copy: in the library means not moved yet
        Kind::SetAside => match (w.lib, w.aside) {
            (true, false) => Ok(Forward { abandon: false, aside: true, install: false }),
            (false, _) => Ok(done),
            // the original is aside already, and something else is at the path: the original is the one to keep
            (true, true) => Ok(Forward { abandon: true, aside: false, install: false }),
        },
        Kind::Replace | Kind::Trim => match (t.original, w.lib, w.staged, w.aside) {
            // not started
            (true, true, true, false) => Ok(aside),
            // the original is aside, the staged copy is still to go in (or the original was gone when the plan was made)
            (true, false, true, true) | (true, false, true, false) | (false, false, true, false) => Ok(install),
            // in: the staged copy is the file in the library
            (true, true, false, true) | (false, true, false, false) => Ok(done),
            // the app made one meanwhile: it goes out of the way, and the backup's goes in
            (false, true, true, false) if remade_meanwhile(t) => Ok(Forward { abandon: true, aside: false, install: true }),
            _ => Err(unclear(t, w)),
        },
    }
}

/// The restored file is in place and the original it replaced is nowhere: only a `before-restore` folder that lost files
/// reads this way. It is told from an original that never moved (its staged copy, or all of the staging, gone missing) by
/// the staging folder still being there and by the file in the library having the size and file count that were staged.
fn installed_without_original(dir: &Path, journal: &RestoreJournal, t: &Target, w: Where) -> bool {
    t.original
        && t.kind.installs()
        && w.lib
        && !w.staged
        && !w.aside
        && exists(&journal.staged_dir(dir)).unwrap_or(false)
        && weigh(&dir.join(&t.path), t.folder).is_ok_and(|held| held == (t.bytes, t.files))
}

/// [`forward_todo`], where a finish also accepts a restored file whose original was deleted since: the restore is what is
/// there, and finishing it is the way out, since a roll back no longer has what to put back.
fn forward_step(dir: &Path, journal: &RestoreJournal, t: &Target) -> Result<Forward, String> {
    let w = where_of(dir, journal, t)?;
    if installed_without_original(dir, journal, t, w) {
        return Ok(Forward { abandon: false, aside: false, install: false });
    }
    forward_todo(t, w)
}

/// Looked at before a first roll back records itself or moves anything: every original it is to put back is somewhere. Path by
/// path a `before-restore` folder that was deleted reads like a roll back half done, so the roll back would leave a library
/// that is part restored and part not, and call it done.
fn originals_to_put_back(dir: &Path, journal: &RestoreJournal) -> Result<(), String> {
    for t in journal.targets.iter().filter(|t| t.original) {
        let w = where_of(dir, journal, t)?;
        let still_there = w.aside || (w.lib && !installed_without_original(dir, journal, t, w));
        if !still_there {
            return Err(format!(
                "What this restore set aside is no longer all in `before-restore {}` ({} is missing), so it can't be rolled back. Finish it instead.",
                journal.stamp, t.path
            ));
        }
    }
    Ok(())
}

/// What is left to do to take a path back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Backward {
    /// The restored file in the library goes into `restore-abandoned-<stamp>/`.
    abandon: bool,
    /// The set-aside original goes back.
    restore: bool,
}

fn backward_todo(t: &Target, w: Where) -> Result<Backward, String> {
    let (none, back, out, swap) = (
        Backward { abandon: false, restore: false },
        Backward { abandon: false, restore: true },
        Backward { abandon: true, restore: false },
        Backward { abandon: true, restore: true },
    );
    match t.kind {
        Kind::SetAside => match (w.lib, w.aside) {
            (false, true) => Ok(back),
            (_, false) => Ok(none),
            // the app made a file here since the restore: it goes out of the way, and the original comes back
            (true, true) => Ok(swap),
        },
        Kind::Replace | Kind::Trim => match (t.original, w.lib, w.staged, w.aside) {
            // nothing was moved, or the original is aside and nothing went in; or the original is back in the library and the
            // restored file has been taken out of the way (the end of a roll back that is being carried on)
            (true, true, true, false)
            | (true, false, true, false)
            | (false, false, true, false)
            | (false, false, false, false)
            | (true, true, false, false) => Ok(none),
            (true, false, true, true) | (true, false, false, true) => Ok(back),
            // went in
            (true, true, false, true) => Ok(swap),
            (false, true, false, false) => Ok(out),
            // nothing went in, and what is there the app made: it stays
            (false, true, true, false) if remade_meanwhile(t) => Ok(none),
            _ => Err(unclear(t, w)),
        },
    }
}

// ---- apply ----------------------------------------------------------------------------------------------------------

/// What a restore that was applied did.
#[derive(Debug)]
pub struct Applied {
    /// The lock the plan held, handed back so the library reopens with it in hand.
    pub lock: Option<LibraryLock>,
    pub stamp: String,
    /// The paths the restore changed.
    pub targets: usize,
}

/// The end of a [`finish`], [`roll_back`] or [`undo`].
#[derive(Debug, PartialEq, Eq)]
pub struct Outcome {
    pub stamp: String,
    pub targets: usize,
    /// The restore was already in the state asked for (the call did nothing).
    pub already: bool,
}

/// Steps 5 and 6 of the restore: the journal, the set-aside, the moves, the check of what came in and the commit. The plan
/// must hold the lock of the library (or the user must have confirmed going on without one, [`Plan::allow_unlocked`]).
///
/// A failure before the journal is written leaves the library as it was and the staging removed. A failure after it is
/// [`RestoreError::Incomplete`], and the library will not open until it is finished ([`finish`]) or rolled back
/// ([`roll_back`]).
pub fn apply(mut plan: Plan) -> Result<Applied, RestoreError> {
    let applied = apply_keeping_lock(&mut plan)?;
    Ok(Applied { lock: plan.lock.take(), ..applied })
}

/// [`apply`], where the plan keeps its lock whether or not the restore went through ([`Plan::take_lock`]): a restore that was
/// refused before its journal was written left the library as it was, and the caller opens it again with the lock it never let
/// go of. The [`Applied`] this returns holds no lock.
pub fn apply_keeping_lock(plan: &mut Plan) -> Result<Applied, RestoreError> {
    if !(plan.lock_held() || plan.unlocked_ok) {
        return Err(refused("the restore does not hold the library's lock, so another program could change it while it moves files"));
    }
    let fs = Fs;
    let dir = plan.dir.clone();
    match restore_journal::state(&dir) {
        JournalState::Absent => {}
        // (an earlier restore's record goes with what it set aside, so that it can still be undone after this one is)
        JournalState::Present(d) if !d.blocks_open() => file_committed(&dir)?,
        _ => return Err(refused("An earlier restore of this library did not finish. Finish it or roll it back first.")),
    }
    let journal = RestoreJournal {
        format: FORMAT,
        stamp: plan.stamp.clone(),
        backup: plan.backup.display().to_string(),
        direction: Direction::Forward,
        targets: plan.targets.clone(),
        restored: Some(plan.restored),
    };
    journal.validate().map_err(|why| refused(format!("the restore can't be recorded: {why}")))?;
    if !restore_journal::fits(&journal) {
        return Err(refused("the restore can't be recorded: it moves too many files at once. The library was not changed."));
    }
    let aside = journal.aside_dir(&dir);
    let begun = fs.create_dir(&aside).and_then(|()| fs.sync_dir(&dir)).and_then(|()| fs.write_journal(&dir, &journal));
    if let Err(e) = begun {
        // a journal that is there and is this restore's was written, and what failed was making its folder durable: the restore
        // goes on (stopping would leave a journal no staging stands behind)
        let written = restore_journal::read(&dir).ok().flatten().is_some_and(|j| j.stamp == journal.stamp);
        if written && !killed() {
            log::warn!("restore: the record was written but the folder could not be flushed: {e}");
        } else {
            // (an empty folder this restore made: if it can't be removed it is only clutter, and Library Settings offers to remove it)
            let _ = fs::remove_dir(&aside);
            return Err(refused(format!("the restore can't begin: {e}. The library was not changed.")));
        }
    }
    // from here the journal owns the staging folder
    plan.staging.armed = false;
    let journal_path = dir.join(JOURNAL_FILE);
    run_forward(&dir, &journal, fs).map_err(|why| RestoreError::Incomplete { journal: journal_path, why })?;
    Ok(Applied { lock: None, stamp: journal.stamp.clone(), targets: journal.targets.len() })
}

fn ctx<T>(r: io::Result<T>, what: impl FnOnce() -> String) -> Result<T, String> {
    r.map_err(|e| format!("{}: {e}", what()))
}

/// Move the files forward as far as the state of each path says, check them, and commit. The same for [`apply`] and for
/// [`finish`]: a path already moved is found moved and left.
fn run_forward(dir: &Path, journal: &RestoreJournal, fs: Fs) -> Result<(), String> {
    let (aside, staged) = (journal.aside_dir(dir), journal.staged_dir(dir));
    // every path is looked at before the first move: one that can't be placed stops the restore with nothing half done by this call
    for t in &journal.targets {
        forward_step(dir, journal, t)?;
    }
    if !exists(&aside).map_err(|e| e.to_string())? {
        ctx(fs.create_dir(&aside), || "the set-aside folder can't be made".into())?;
        ctx(fs.sync_dir(dir), || "the library's folder can't be flushed".into())?;
    }
    // every original that is replaced or set aside goes into the folder beside, at the same relative path
    for t in &journal.targets {
        let todo = forward_step(dir, journal, t)?;
        if todo.abandon {
            abandon(dir, journal, t, fs)?;
        }
        if todo.aside {
            ctx(fs.make_parents(&aside, &t.path), || format!("{} can't be set aside", t.path))?;
            ctx(fs.rename(&dir.join(&t.path), &aside.join(&t.path)), || format!("{} can't be set aside", t.path))?;
        }
    }
    ctx(fs.sync_dir(&aside), || "the set-aside folder can't be flushed".into())?;
    ctx(fs.sync_dir(dir), || "the library's folder can't be flushed".into())?;
    // then the staged files go into place
    for t in journal.targets.iter().filter(|t| t.kind.installs()) {
        let todo = forward_step(dir, journal, t)?;
        if todo.install {
            ctx(fs.make_parents(dir, &t.path), || format!("{} can't be put in place", t.path))?;
            ctx(fs.rename(&staged.join(&t.path), &dir.join(&t.path)), || format!("{} can't be put in place", t.path))?;
        }
    }
    ctx(fs.sync_dir(dir), || "the library's folder can't be flushed".into())?;
    // (each folder once: a restore may add many files to one)
    let parents: std::collections::BTreeSet<&Path> = journal
        .targets
        .iter()
        .filter(|t| t.kind.installs())
        .filter_map(|t| Path::new(&t.path).parent().filter(|p| !p.as_os_str().is_empty()))
        .collect();
    for parent in parents {
        ctx(fs.sync_dir(&dir.join(parent)), || format!("{} can't be flushed", parent.display()))?;
    }
    // what came in is what was staged: a rename that a power cut lost shows as a size that is not the staged one
    // (not what the app may write beside or over at any moment: it is made again if it is lost)
    for t in journal.targets.iter().filter(|t| t.kind.installs() && !remade_meanwhile(t)) {
        let (bytes, files) = ctx(weigh(&dir.join(&t.path), t.folder), || format!("{} isn't what was staged", t.path))?;
        if (bytes, files) != (t.bytes, t.files) {
            return Err(format!("{} isn't what was staged ({bytes} bytes in {files} files, not {} in {})", t.path, t.bytes, t.files));
        }
    }
    let committed = RestoreJournal { direction: Direction::Committed, ..journal.clone() };
    ctx(fs.write_journal(dir, &committed), || "the restore can't be recorded as done".into())?;
    remove_empty_tree(&staged);
    Ok(())
}

/// Remove the folders of `root` that are empty, deepest first, and `root` itself if nothing is left in it.
fn remove_empty_tree(root: &Path) {
    let mut folders = vec![root.to_path_buf()];
    let mut at = 0;
    while let Some(folder) = folders.get(at).cloned() {
        at += 1;
        if let Ok(rd) = fs::read_dir(&folder) {
            for item in rd.flatten() {
                if fs::symlink_metadata(item.path()).is_ok_and(|m| m.is_dir()) {
                    folders.push(item.path());
                }
            }
        }
    }
    for folder in folders.iter().rev() {
        // (only an empty folder is removed, and a failure leaves one that Library Settings offers to remove)
        let _ = fs::remove_dir(folder);
    }
}

// ---- finish, roll back, undo ----------------------------------------------------------------------------------------

fn journal_of(dir: &Path) -> Result<RestoreJournal, RestoreError> {
    match restore_journal::read(dir) {
        Ok(Some(j)) => Ok(j),
        Ok(None) => Err(refused("There is no restore to finish or roll back in this library.")),
        Err(why) => Err(refused(why)),
    }
}

fn incomplete(dir: &Path, why: String) -> RestoreError {
    RestoreError::Incomplete { journal: dir.join(JOURNAL_FILE), why }
}

/// Carry on a restore that stopped: what is left of the moves is done, and the restore is committed. A restore that is
/// already committed is left (the call says so); one that is being rolled back is not finished (the user chose the other
/// way). `_lock` is the lock of the closed library.
pub fn finish(dir: &Path, _lock: &LibraryLock) -> Result<Outcome, RestoreError> {
    let journal = journal_of(dir)?;
    let done = |already| Outcome { stamp: journal.stamp.clone(), targets: journal.targets.len(), already };
    match journal.direction {
        Direction::Committed => Ok(done(true)),
        Direction::RollingBack | Direction::RolledBack => {
            Err(refused("This restore is being rolled back, so it can't be finished. Roll it back instead."))
        }
        Direction::Forward => {
            run_forward(dir, &journal, Fs).map_err(|why| incomplete(dir, why))?;
            Ok(done(false))
        }
    }
}

/// Put the library back the way it was before the restore: each restored file in place goes into
/// `restore-abandoned-<stamp>/` and each set-aside original goes back, never over a file (the one that is there moves
/// aside first). Idempotent, and it carries on one that stopped. A restore that is already committed is rolled back with
/// [`undo`], which checks that the library has not moved past it.
pub fn roll_back(dir: &Path, _lock: &LibraryLock) -> Result<Outcome, RestoreError> {
    let journal = journal_of(dir)?;
    match journal.direction {
        Direction::Committed => Err(refused("This restore is done. Undo it instead.")),
        Direction::RolledBack => {
            retire_rolled_back(dir, &journal, Fs).map_err(|why| incomplete(dir, why))?;
            Ok(Outcome { stamp: journal.stamp.clone(), targets: journal.targets.len(), already: true })
        }
        Direction::Forward | Direction::RollingBack => back(dir, journal, Fs),
    }
}

fn back(dir: &Path, journal: RestoreJournal, fs: Fs) -> Result<Outcome, RestoreError> {
    let journal = if journal.direction == Direction::RollingBack {
        journal
    } else {
        if journal.direction == Direction::Forward {
            originals_to_put_back(dir, &journal).map_err(refused)?;
        }
        // from here only the undoing is offered: a finish is refused
        let going = RestoreJournal { direction: Direction::RollingBack, ..journal };
        fs.write_journal(dir, &going).map_err(|e| incomplete(dir, format!("the roll back can't be recorded: {e}")))?;
        going
    };
    run_back(dir, &journal, fs).map_err(|why| incomplete(dir, why))?;
    Ok(Outcome { stamp: journal.stamp.clone(), targets: journal.targets.len(), already: false })
}

fn run_back(dir: &Path, journal: &RestoreJournal, fs: Fs) -> Result<(), String> {
    let aside = journal.aside_dir(dir);
    // (every path is looked at before the first move)
    for t in &journal.targets {
        backward_todo(t, where_of(dir, journal, t)?)?;
    }
    for t in &journal.targets {
        let todo = backward_todo(t, where_of(dir, journal, t)?)?;
        if todo.abandon {
            abandon(dir, journal, t, fs)?;
        }
        if todo.restore {
            ctx(fs.make_parents(dir, &t.path), || format!("{} can't be put back", t.path))?;
            ctx(fs.rename(&aside.join(&t.path), &dir.join(&t.path)), || format!("{} can't be put back", t.path))?;
        }
    }
    ctx(fs.sync_dir(dir), || "the library's folder can't be flushed".into())?;
    let done = RestoreJournal { direction: Direction::RolledBack, ..journal.clone() };
    ctx(fs.write_journal(dir, &done), || "the roll back can't be recorded as done".into())?;
    retire_rolled_back(dir, &done, fs)
}

/// The file at `t`'s path in the library goes into `restore-abandoned-<stamp>/` at the same relative path (a name that is taken
/// gets a number): a rename, so nothing is deleted.
fn abandon(dir: &Path, journal: &RestoreJournal, t: &Target, fs: Fs) -> Result<(), String> {
    let abandoned = journal.abandoned_dir(dir);
    if !exists(&abandoned).map_err(|e| e.to_string())? {
        ctx(fs.create_dir(&abandoned), || "the folder for the abandoned files can't be made".into())?;
        ctx(fs.sync_dir(dir), || "the library's folder can't be flushed".into())?;
    }
    let to = free_name(&abandoned, &t.path)?;
    let rel = to.strip_prefix(&abandoned).map_err(|e| e.to_string())?.to_string_lossy().replace('\\', "/");
    ctx(fs.make_parents(&abandoned, &rel), || format!("{} can't be taken out of the way", t.path))?;
    ctx(fs.rename(&dir.join(&t.path), &to), || format!("{} can't be taken out of the way", t.path))
}

/// A name under `root` for `rel` that nothing has: `rel`, or `rel.2`, `rel.3`… when two rollbacks leave the same path.
fn free_name(root: &Path, rel: &str) -> Result<PathBuf, String> {
    for n in 1..100u32 {
        let candidate = if n == 1 { root.join(rel) } else { root.join(format!("{rel}.{n}")) };
        if !exists(&candidate).map_err(|e| format!("{rel}: {e}"))? {
            return Ok(candidate);
        }
    }
    Err(format!("{rel}: too many files were taken out of the way already"))
}

/// The journal of a rolled-back restore goes into the folder of what it abandoned, so the library holds none.
fn retire_rolled_back(dir: &Path, journal: &RestoreJournal, fs: Fs) -> Result<(), String> {
    let abandoned = journal.abandoned_dir(dir);
    if !exists(&abandoned).map_err(|e| e.to_string())? {
        ctx(fs.create_dir(&abandoned), || "the folder for the abandoned files can't be made".into())?;
        ctx(fs.sync_dir(dir), || "the library's folder can't be flushed".into())?;
    }
    ctx(fs.rename(&dir.join(JOURNAL_FILE), &abandoned.join(JOURNAL_FILE)), || "the restore's record can't be retired".into())?;
    ctx(fs.sync_dir(dir), || "the library's folder can't be flushed".into())
}

/// The restored library has been opened. What the open itself wrote (records it upgrades or forgets) belongs to the
/// restore and not to the user, so the standing an undo is checked against moves up to it.
pub fn record_standing(dir: &Path, stamp: &str, seq: u64, next_photo: u64) -> Result<(), RestoreError> {
    let Some(mut journal) = restore_journal::read(dir).map_err(refused)? else { return Ok(()) };
    if journal.direction != Direction::Committed || journal.stamp != stamp {
        return Ok(());
    }
    // (a standing that isn't known stays unknown: an undo of it is refused)
    let Some(restored) = journal.restored.as_mut().filter(|r| r.seq.is_some()) else { return Ok(()) };
    let before = *restored;
    restored.seq = restored.seq.max(Some(seq));
    restored.next_photo = restored.next_photo.map(|n| n.max(next_photo));
    if *restored == before {
        return Ok(());
    }
    Fs.write_journal(dir, &journal).map_err(|e| refused(format!("the restore's record can't be updated: {e}")))
}

/// A committed restore's journal goes into `before-restore <stamp>/` once the library has been reopened (a convenience: a
/// leftover committed journal is ignored by the open, and removed by the next restore). Where the journal is not
/// committed, or is not there, nothing happens.
pub fn retire_committed(dir: &Path, _lock: &LibraryLock) -> Result<(), RestoreError> {
    file_committed(dir)
}

fn file_committed(dir: &Path) -> Result<(), RestoreError> {
    let Some(journal) = restore_journal::read(dir).map_err(refused)? else { return Ok(()) };
    if journal.direction != Direction::Committed {
        return Ok(());
    }
    let fs = Fs;
    let aside = journal.aside_dir(dir);
    // (the user may have deleted what was set aside: the record still has to go somewhere)
    if !exists(&aside).map_err(|e| refused(format!("the library's folder can't be read: {e}")))? {
        fs.create_dir(&aside).map_err(|e| refused(format!("the restore's record can't be filed: {e}")))?;
    }
    let moved = fs.rename(&dir.join(JOURNAL_FILE), &aside.join(JOURNAL_FILE)).and_then(|()| fs.sync_dir(dir)).and_then(|()| fs.sync_dir(&aside));
    moved.map_err(|e| refused(format!("the restore's record can't be filed with what it set aside: {e}")))
}

/// The stamp of a restore made after `stamp` that left its set-aside folder in `dir`, if there is one.
fn later_restore(dir: &Path, stamp: &str) -> io::Result<Option<String>> {
    let ours = crate::library::stamp_order(stamp);
    let mut latest: Option<String> = None;
    for (n, item) in fs::read_dir(dir)?.enumerate() {
        if n >= MAX_LISTED {
            return Err(io::Error::other(format!("{} holds more than {MAX_LISTED} entries", dir.display())));
        }
        let item = item?;
        let Some(name) = item.file_name().to_str().map(str::to_string) else { continue };
        let Some(other) = name.strip_prefix(restore_journal::SET_ASIDE_PREFIX) else { continue };
        let (Some(theirs), Some(ours)) = (crate::library::stamp_order(other), ours) else { continue };
        // (one that was undone left its record with what it abandoned: it no longer stands after this one)
        if crate::restore_journal::abandoned_dir(dir, other).join(JOURNAL_FILE).is_file() {
            continue;
        }
        if theirs > ours && latest.as_deref().is_none_or(|l| crate::library::stamp_order(l).is_some_and(|l| theirs > l)) {
            latest = Some(other.to_string());
        }
    }
    Ok(latest)
}

/// Why a restore can't be undone: the restored library has moved past the point the restore left it at, so the caches of
/// the photos made since hold ids that the older catalog also uses, and nothing in an undo would trim them. `None` when the
/// library stands where the restore left it. `now` is where the library stands now (a closed library's `standing()`, an open
/// one's session). Where either side is not known the undo is refused: it is the safe side.
pub fn undo_refusal(restored: &Restored, now: &Restored) -> Option<String> {
    let moved = "The library has changed since it was restored, so the restore can't be undone: the photos added since have ids the older catalog also uses. Restore a backup instead.";
    match (restored.seq, now.seq) {
        (Some(was), Some(is)) if is > was => return Some(moved.to_string()),
        (Some(_), Some(_)) => {}
        _ => return Some("The restore can't be undone: where the restored catalog stood isn't known, so it can't be told that the library was not changed since. Restore a backup instead.".to_string()),
    }
    if restored.next_photo_exact {
        match (restored.next_photo, now.next_photo) {
            (Some(was), Some(is)) if is > was => return Some(moved.to_string()),
            (Some(_), Some(_)) => {}
            _ => return Some("The restore can't be undone: the library's photo counter can't be read. Restore a backup instead.".to_string()),
        }
    }
    None
}

/// Undo a restore that was done: the journal it left (in the library's folder, or filed in `before-restore <stamp>/`) is
/// rolled back like any other. Refused unless the library stands where the restore left it ([`undo_refusal`]); a restore
/// that is already being rolled back carries on without the check (it began when the library had not moved).
pub fn undo(dir: &Path, _lock: &LibraryLock, stamp: &str, now: &Restored) -> Result<Outcome, RestoreError> {
    let fs = Fs;
    let journal = match restore_journal::read(dir).map_err(refused)? {
        Some(j) if j.stamp == stamp => j,
        Some(_) => return Err(refused("Another restore of this library is in the folder; deal with it first.")),
        None => {
            let filed = crate::restore_journal::aside_dir(dir, stamp).join(JOURNAL_FILE);
            let j = restore_journal::read_file(&filed).map_err(refused)?.ok_or_else(|| refused("There is no record of that restore to undo."))?;
            if j.stamp != stamp {
                return Err(refused("The record is of another restore."));
            }
            j
        }
    };
    match journal.direction {
        Direction::Committed => {
            // an older restore's undo would silently undo the newer one too (its originals are the older restore's files)
            if let Some(later) = later_restore(dir, stamp).map_err(|e| refused(format!("the library's folder can't be read: {e}")))? {
                return Err(refused(format!(
                    "A later restore ({later}) was made after this one, so this one can't be undone any more. Undo the later one first."
                )));
            }
            let restored = journal.restored.unwrap_or_default();
            if let Some(why) = undo_refusal(&restored, now) {
                return Err(refused(why));
            }
            // (without every original it set aside, "undone" would take the restored files away and put nothing back)
            let aside = journal.aside_dir(dir);
            for t in journal.targets.iter().filter(|t| t.original) {
                if !exists(&aside.join(&t.path)).map_err(|e| refused(format!("{} can't be read: {e}", t.path)))? {
                    return Err(refused(format!(
                        "What this restore set aside is no longer all in `before-restore {stamp}` ({} is missing), so it can't be undone. Restore a backup instead.",
                        t.path
                    )));
                }
            }
            let in_library = dir.join(JOURNAL_FILE);
            if !exists(&in_library).map_err(|e| incomplete(dir, e.to_string()))? {
                let filed = journal.aside_dir(dir).join(JOURNAL_FILE);
                fs.rename(&filed, &in_library).map_err(|e| incomplete(dir, format!("the restore's record can't be taken out to undo it: {e}")))?;
            }
            back(dir, journal, fs)
        }
        Direction::RollingBack => back(dir, journal, fs),
        Direction::Forward => Err(refused("This restore did not finish. Roll it back instead.")),
        Direction::RolledBack => Err(refused("This restore was rolled back already.")),
    }
}

// ---- what is left behind --------------------------------------------------------------------------------------------

/// The staging folders in `dir` that no restore owns: `.restore-<stamp>.staged` and `.restore-<stamp>.partial` that are not
/// `live`'s (the stamp of a plan this process holds) and, while a restore's journal is unfinished, none (the journal
/// honours its own staging).
pub fn stale_staging(dir: &Path, live: Option<&str>) -> io::Result<Vec<PathBuf>> {
    if matches!(restore_journal::state(dir), JournalState::Unreadable(_))
        || restore_journal::restore_journal_present(dir).is_some_and(Direction::blocks_open)
    {
        return Ok(Vec::new());
    }
    let mut found = Vec::new();
    for (n, item) in fs::read_dir(dir)?.enumerate() {
        if n >= MAX_LISTED {
            return Err(io::Error::other(format!("{} holds more than {MAX_LISTED} entries", dir.display())));
        }
        let item = item?;
        let Some(name) = item.file_name().to_str().map(str::to_string) else { continue };
        let Some(rest) = name.strip_prefix(restore_journal::STAGING_PREFIX) else { continue };
        let stamp = rest.strip_suffix(restore_journal::STAGED_SUFFIX).or_else(|| rest.strip_suffix(restore_journal::PARTIAL_SUFFIX));
        let Some(stamp) = stamp else { continue };
        if live == Some(stamp) || !crate::library::is_stamp(stamp) {
            continue;
        }
        if fs::symlink_metadata(item.path()).is_ok_and(|m| m.is_dir()) {
            found.push(item.path());
        }
    }
    found.sort();
    Ok(found)
}

/// Remove the folders [`stale_staging`] names. They hold copies of what a backup holds (never an original), so removing
/// them loses nothing; the caller holds the library's lock.
pub fn remove_stale_staging(dir: &Path, _lock: &LibraryLock, live: Option<&str>) -> io::Result<usize> {
    let stale = stale_staging(dir, live)?;
    let n = stale.len();
    for folder in stale {
        fs::remove_dir_all(&folder)?;
    }
    Ok(n)
}

/// The guard at every place that opens, migrates or reads a library: `Ok` when no restore is unfinished in `dir`, the typed
/// [`crate::CatalogError::RestorePending`] otherwise, naming what to do. Read-only, so it writes nothing at an open, and is
/// called after the lock is taken where there is one (the lock-free readers call it too: a half-restored folder is no
/// library to read).
pub fn guard(dir: &Path) -> crate::Result<()> {
    let say = match pending_restore(dir) {
        Ok(None) => return Ok(()),
        Ok(Some(p)) => {
            let what = match p.direction {
                Direction::RollingBack => "A restore of this library was being rolled back and the roll back did not finish",
                _ => "A restore of this library did not finish",
            };
            format!(
                "{what}: its {} paths were being moved ({}). The library can't be opened until the restore is finished or rolled back.",
                p.targets,
                p.journal.display()
            )
        }
        Err(why) => format!(
            "This folder holds the record of a restore that can't be used ({why}), so it is a half restored library and is not opened. Its set-aside files are in the `before-restore` folders beside it."
        ),
    };
    Err(crate::CatalogError::RestorePending(say))
}

/// The stamp of the newest restore of `dir` that can be undone: the one whose committed record is in the folder, else the newest
/// `before-restore <stamp>` folder that holds its filed record.
pub fn latest_restore(dir: &Path) -> io::Result<Option<String>> {
    if let Ok(Some(j)) = restore_journal::read(dir)
        && j.direction == Direction::Committed
    {
        return Ok(Some(j.stamp));
    }
    let mut best: Option<String> = None;
    for (n, item) in fs::read_dir(dir)?.enumerate() {
        if n >= MAX_LISTED {
            return Err(io::Error::other(format!("{} holds more than {MAX_LISTED} entries", dir.display())));
        }
        let item = item?;
        let Some(name) = item.file_name().to_str().map(str::to_string) else { continue };
        let Some(stamp) = name.strip_prefix(restore_journal::SET_ASIDE_PREFIX) else { continue };
        if crate::library::stamp_order(stamp).is_none() || !item.path().join(restore_journal::JOURNAL_FILE).is_file() {
            continue;
        }
        if best.as_deref().is_none_or(|b| crate::library::stamp_order(stamp) > crate::library::stamp_order(b)) {
            best = Some(stamp.to_string());
        }
    }
    Ok(best)
}

/// Where the closed library in `dir` stands, read from its store without writing: what an undo is checked against
/// ([`undo_refusal`]). Not known (`Restored::default()`) for a v3 library or one whose store can't be read.
pub fn standing_of(dir: &Path) -> Restored {
    let store = dir.join(crate::library_files::DB_FILE);
    let read = || -> Option<Restored> {
        let mut db = crate::db::CatalogDb::open(&store).ok()?;
        let standing = db.standing().ok()?;
        // (changes that are only in the log count: where they can't be followed, where it stands isn't known)
        match crate::restore::staged_log(&store).ok()? {
            Some(log) => {
                let (catalog, seq) = db.load_with_log(&log).ok()?;
                Some(Restored { seq: Some(seq), next_photo: Some(catalog.next_photo_id()), next_photo_exact: false })
            }
            None => Some(Restored { seq: Some(standing.seq), next_photo: standing.head_next_photo, next_photo_exact: false }),
        }
    };
    read().unwrap_or_default()
}

/// A restore that has not finished, as the guard at the open reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    pub direction: Direction,
    pub stamp: String,
    pub backup: String,
    pub targets: usize,
    pub journal: PathBuf,
}

/// The unfinished restore of the library in `dir`, if there is one: a journal going `forward` or `rolling-back`. Called
/// after the lock is taken, at the places that open a library; `Err` says a journal is there and can't be used (the
/// library is half restored and nobody can say more). A committed or rolled-back journal is not pending.
pub fn pending_restore(dir: &Path) -> Result<Option<Pending>, String> {
    match restore_journal::read(dir)? {
        Some(j) if j.direction.blocks_open() => Ok(Some(Pending {
            direction: j.direction,
            stamp: j.stamp.clone(),
            backup: j.backup.clone(),
            targets: j.targets.len(),
            journal: dir.join(JOURNAL_FILE),
        })),
        _ => Ok(None),
    }
}
