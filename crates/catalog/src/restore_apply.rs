//! The moves of a restore: [`apply`] writes the journal and moves the files, [`finish`] carries on a restore that stopped,
//! [`roll_back`] and [`undo`] put the library back the way it was.
//!
//! Every move made here goes through [`Fs`], one operation at a time (only the removal of emptied folders and of unowned
//! staging copies does not), so that a test can stop a restore as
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

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::lock::LibraryLock;
use crate::restore::{Plan, RestoreError, exists, parents_are_real_folders, refused, same_path, weigh};
use crate::restore_journal::{self, Direction, FORMAT, JOURNAL_FILE, JournalState, Kind, RestoreJournal, Restored, Target};

/// The most entries of a library's folder a listing reads: more is an error, never a list that leaves some out.
pub(crate) const MAX_LISTED: usize = 100_000;

/// Names [`MAX_LISTED`] where a test lowers it.
#[cfg(test)]
pub(crate) const LISTED_LIMIT: &str = "restore listed";

#[cfg(not(test))]
fn max_listed() -> usize {
    MAX_LISTED
}

#[cfg(test)]
fn max_listed() -> usize {
    lcc_testkit::limit::or(LISTED_LIMIT, MAX_LISTED)
}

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
    static FAIL_AT: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
    static FLUSH_FAILS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(crate) static SYNCED: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// (tests) Fail the `n`th file-system operation counted from now, as a full or failing drive would, and let the ones after
/// it go on. With `flush_only`, a record that is that operation is written and only reported as failed (a folder flush).
#[cfg(test)]
pub(crate) fn fail_at_op(n: u64, flush_only: bool) -> KillGuard {
    let guard = count_ops();
    FAIL_AT.with(|f| f.set(Some(n)));
    FLUSH_FAILS.with(|f| f.set(flush_only));
    guard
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
        FAIL_AT.with(|f| f.set(None));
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
            if FAIL_AT.with(std::cell::Cell::get) == Some(n) {
                return Err(io::Error::other("an injected failure"));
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
        #[cfg(test)]
        SYNCED.with(|s| s.borrow_mut().push(dir.to_path_buf()));
        crate::safe_file::try_sync_dir(dir)
    }

    fn write_journal(self, dir: &Path, journal: &RestoreJournal) -> io::Result<()> {
        #[cfg(test)]
        if let Err(e) = self.tick() {
            if !killed() && FLUSH_FAILS.with(std::cell::Cell::get) {
                crate::restore_journal::write(dir, journal)?;
            }
            return Err(e);
        }
        #[cfg(not(test))]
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
/// the journal saying the staged files were going in (so every original had been set aside), the staging folder still
/// being there and the file in the library having the size and file count that were staged.
fn installed_without_original(dir: &Path, journal: &RestoreJournal, t: &Target, w: Where) -> Result<bool, String> {
    let may_be = journal.installing && t.original && t.kind.installs() && w.lib && !w.staged && !w.aside;
    if !may_be {
        return Ok(false);
    }
    let staging = exists(&journal.staged_dir(dir)).map_err(|e| format!("{}: {e}", t.path))?;
    if !staging {
        return Ok(false);
    }
    weigh(&dir.join(&t.path), t.folder).map(|held| held == (t.bytes, t.files)).map_err(|e| format!("{}: {e}", t.path))
}

/// [`forward_todo`], where a finish also accepts a restored file whose original was deleted since: the restore is what is
/// there, and finishing it is the way out, since a roll back no longer has what to put back.
fn forward_step(dir: &Path, journal: &RestoreJournal, t: &Target) -> Result<Forward, String> {
    let w = where_of(dir, journal, t)?;
    if installed_without_original(dir, journal, t, w)? {
        return Ok(Forward { abandon: false, aside: false, install: false });
    }
    forward_todo(t, w).map_err(|why| if backward_todo(t, w).is_ok() { format!("{why}. Roll the restore back instead.") } else { why })
}

/// Looked at before a first roll back records itself or moves anything: every original it is to put back is somewhere. Path by
/// path a `before-restore` folder that was deleted reads like a roll back half done, so the roll back would leave a library
/// that is part restored and part not, and call it done.
fn originals_to_put_back(dir: &Path, journal: &RestoreJournal) -> Result<(), String> {
    for t in journal.targets.iter().filter(|t| t.original) {
        let w = where_of(dir, journal, t)?;
        let still_there = w.aside || (w.lib && !installed_without_original(dir, journal, t, w)?);
        if !still_there {
            return Err(format!(
                "What this restore set aside is no longer all in `before-restore {}` ({} is missing), so it can't be rolled back. Finish it instead.",
                journal.stamp, t.path
            ));
        }
    }
    Ok(())
}

/// Looked at before a roll back that stopped is carried on: every original is set aside still, or is back. An original is
/// back when it is in the library and either nothing was put in its place or what was put there has been taken out of the
/// way; anything else has lost the original, and calling the roll back done would leave a library that is part restored.
fn originals_still_somewhere(dir: &Path, journal: &RestoreJournal) -> Result<(), String> {
    for t in journal.targets.iter().filter(|t| t.original) {
        let w = where_of(dir, journal, t)?;
        if w.aside || w.staged {
            continue;
        }
        let taken_out = !t.kind.installs() || exists(&journal.abandoned_dir(dir).join(&t.path)).map_err(|e| format!("{}: {e}", t.path))?;
        if !(w.lib && taken_out) {
            return Err(format!(
                "What this restore set aside is no longer all in `before-restore {}` ({} is missing), so the roll back can't be completed. \
                 Put the folder back and roll back again, or delete `{JOURNAL_FILE}` to open the catalog as it is now, with some files \
                 from the backup and some from before.",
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
            // went in; or nothing went in and something else was written here since the original was set aside, which goes
            // out of the way the same: the original comes back
            (true, true, false, true) | (true, true, true, true) => Ok(swap),
            (false, true, false, false) => Ok(out),
            // nothing went in, and there was nothing here: what is there now is not the restore's, and stays
            (false, true, true, false) => Ok(none),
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
    crate::restore::refuse_unfinished(&dir)?;
    match restore_journal::state(&dir) {
        // (a record that a roll back did not get to retire goes with what it abandoned: left here it would be written over,
        // and its empty set-aside folder would read as a restore that still stands)
        JournalState::Present(Direction::RolledBack) => {
            let old = journal_of(&dir)?;
            check_ways(&dir, &old).map_err(refused)?;
            retire_rolled_back(&dir, &old, fs).map_err(refused)?;
        }
        // (an earlier restore's record goes with what it set aside, so that it can still be undone after this one is)
        JournalState::Present(_) => file_committed(&dir)?,
        _ => {}
    }
    let journal = RestoreJournal {
        format: FORMAT,
        stamp: plan.stamp.clone(),
        backup: plan.backup.display().to_string(),
        direction: Direction::Forward,
        targets: plan.targets.clone(),
        installing: false,
        restored: Some(plan.restored),
    };
    journal.validate().map_err(|why| refused(format!("the restore can't be recorded: {why}")))?;
    if !restore_journal::fits(&journal) {
        return Err(refused("the restore can't be recorded: it moves too many files at once. The library was not changed."));
    }
    let aside = journal.aside_dir(&dir);
    let begun = fs.create_dir(&aside).and_then(|()| fs.sync_dir(&dir)).and_then(|()| fs.write_journal(&dir, &journal));
    if let Err(e) = begun {
        // No original moves until the record is durable. One that was written and could not be made so is taken back (a
        // crash leaves it, and the restore is then finished or rolled back from it); where it can't be taken back, the
        // library does not open until it is dealt with.
        let journal_path = dir.join(JOURNAL_FILE);
        if !killed() {
            let taken_back = match fs::remove_file(&journal_path) {
                Ok(()) => true,
                Err(gone) => gone.kind() == io::ErrorKind::NotFound,
            };
            if !taken_back {
                plan.staging.armed = false;
                return Err(RestoreError::Incomplete { journal: journal_path, why: format!("the restore's record can't be made durable: {e}") });
            }
        }
        // (an empty folder this restore made: if it can't be removed it is only clutter, and it sets nothing aside)
        let _ = fs::remove_dir(&aside);
        return Err(refused(format!("the restore can't begin: {e}. The library was not changed.")));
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
    let mut journal = journal.clone();
    let (aside, staged) = (journal.aside_dir(dir), journal.staged_dir(dir));
    check_ways(dir, &journal)?;
    // every path is looked at before the first move: one that can't be placed stops the restore with nothing half done by this call
    for t in &journal.targets {
        forward_step(dir, &journal, t)?;
    }
    if !exists(&aside).map_err(|e| e.to_string())? {
        ctx(fs.create_dir(&aside), || "the set-aside folder can't be made".into())?;
        ctx(fs.sync_dir(dir), || "the library's folder can't be flushed".into())?;
    }
    // every original that is replaced or set aside goes into the folder beside, at the same relative path
    for t in &journal.targets {
        let todo = forward_step(dir, &journal, t)?;
        if todo.abandon {
            abandon(dir, &journal, t, fs)?;
        }
        if todo.aside {
            ctx(fs.make_parents(&aside, &t.path), || format!("{} can't be set aside", t.path))?;
            ctx(fs.rename(&dir.join(&t.path), &aside.join(&t.path)), || format!("{} can't be set aside", t.path))?;
        }
    }
    sync_ways(&aside, &journal, fs)?;
    ctx(fs.sync_dir(&aside), || "the set-aside folder can't be flushed".into())?;
    sync_ways(dir, &journal, fs)?;
    ctx(fs.sync_dir(dir), || "the library's folder can't be flushed".into())?;
    // then the staged files go into place, which is recorded first
    if !journal.installing && journal.targets.iter().any(|t| t.kind.installs()) {
        journal.installing = true;
        ctx(fs.write_journal(dir, &journal), || "the restore's record can't be updated".into())?;
    }
    for t in journal.targets.iter().filter(|t| t.kind.installs()) {
        let todo = forward_step(dir, &journal, t)?;
        if todo.install {
            ctx(fs.make_parents(dir, &t.path), || format!("{} can't be put in place", t.path))?;
            ctx(fs.rename(&staged.join(&t.path), &dir.join(&t.path)), || format!("{} can't be put in place", t.path))?;
        }
    }
    sync_ways(dir, &journal, fs)?;
    ctx(fs.sync_dir(dir), || "the library's folder can't be flushed".into())?;
    // what came in is what was staged: a file that is not the size it was staged at stops the restore before its commit
    // (not what the app may write beside or over at any moment: it is made again if it is lost)
    for t in journal.targets.iter().filter(|t| t.kind.installs() && !remade_meanwhile(t)) {
        let (bytes, files) = ctx(weigh(&dir.join(&t.path), t.folder), || format!("{} isn't what was staged", t.path))?;
        if (bytes, files) != (t.bytes, t.files) {
            return Err(format!("{} isn't what was staged ({bytes} bytes in {files} files, not {} in {})", t.path, t.bytes, t.files));
        }
    }
    let committed = RestoreJournal { direction: Direction::Committed, ..journal.clone() };
    record(dir, &committed, fs).map_err(|e| format!("the restore can't be recorded as done: {e}"))?;
    remove_empty_tree(&staged);
    Ok(())
}

/// Record the end of a restore or a roll back. A record that is on disk as written, with only the flush of its folder
/// failing, is the end all the same: every move was flushed before it, and a record a power cut loses is redone from
/// where the files are.
fn record(dir: &Path, journal: &RestoreJournal, fs: Fs) -> io::Result<()> {
    let Err(e) = fs.write_journal(dir, journal) else { return Ok(()) };
    if killed() || !restore_journal::read(dir).is_ok_and(|on_disk| on_disk.as_ref() == Some(journal)) {
        return Err(e);
    }
    log::warn!("restore: the record was written but the folder could not be flushed: {e}");
    Ok(())
}

/// No folder on the way to any place the journal's paths stand in is a link: a move through one would take files out of
/// the library, or bring others in. Planning refuses such a library; a journal that is replayed may be in one that was
/// changed since, or made to.
fn check_ways(dir: &Path, journal: &RestoreJournal) -> Result<(), String> {
    let roots = [journal.aside_dir(dir), journal.staged_dir(dir), journal.abandoned_dir(dir)];
    for t in &journal.targets {
        parents_are_real_folders(dir, &t.path).map_err(|e| e.to_string())?;
        for root in &roots {
            let Some(root) = root.file_name().and_then(|n| n.to_str()) else { continue };
            parents_are_real_folders(dir, &format!("{root}/{}", t.path)).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// Flush every folder between `root` and each of the journal's paths, once each and the deepest first: a rename into or out
/// of a nested folder is durable when that folder is.
fn sync_ways(root: &Path, journal: &RestoreJournal, fs: Fs) -> Result<(), String> {
    let folders: BTreeSet<&Path> =
        journal.targets.iter().flat_map(|t| Path::new(&t.path).ancestors().skip(1)).filter(|p| !p.as_os_str().is_empty()).collect();
    for folder in folders.iter().rev() {
        let at = root.join(folder);
        if exists(&at).map_err(|e| format!("{}: {e}", folder.display()))? {
            ctx(fs.sync_dir(&at), || format!("{} can't be flushed", folder.display()))?;
        }
    }
    Ok(())
}

/// Remove the folders of `root` that are empty, deepest first, and `root` itself if nothing is left in it.
fn remove_empty_tree(root: &Path) {
    if !fs::symlink_metadata(root).is_ok_and(|m| m.is_dir()) {
        return;
    }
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

/// The lock handed in is of this library. (Where a drive can't lock, it is not held, and these go on as the open does.)
fn lock_of(dir: &Path, lock: &LibraryLock) -> Result<(), RestoreError> {
    if same_path(lock.dir(), dir) { Ok(()) } else { Err(refused("the lock is of another folder than the library")) }
}

/// Carry on a restore that stopped: what is left of the moves is done, and the restore is committed. A restore that is
/// already committed is left (the call says so); one that is being rolled back is not finished (the user chose the other
/// way). `lock` is the lock of the closed library.
pub fn finish(dir: &Path, lock: &LibraryLock) -> Result<Outcome, RestoreError> {
    lock_of(dir, lock)?;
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
pub fn roll_back(dir: &Path, lock: &LibraryLock) -> Result<Outcome, RestoreError> {
    lock_of(dir, lock)?;
    let journal = journal_of(dir)?;
    match journal.direction {
        Direction::Committed => Err(refused("This restore is done. Undo it instead.")),
        Direction::RolledBack => {
            check_ways(dir, &journal).map_err(refused)?;
            retire_rolled_back(dir, &journal, Fs).map_err(|why| incomplete(dir, why))?;
            Ok(Outcome { stamp: journal.stamp.clone(), targets: journal.targets.len(), already: true })
        }
        Direction::Forward | Direction::RollingBack => back(dir, journal, Fs),
    }
}

fn back(dir: &Path, journal: RestoreJournal, fs: Fs) -> Result<Outcome, RestoreError> {
    check_ways(dir, &journal).map_err(refused)?;
    let journal = if journal.direction == Direction::RollingBack {
        originals_still_somewhere(dir, &journal).map_err(refused)?;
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
    sync_ways(dir, journal, fs)?;
    ctx(fs.sync_dir(dir), || "the library's folder can't be flushed".into())?;
    for root in [aside, journal.abandoned_dir(dir)] {
        if exists(&root).map_err(|e| e.to_string())? {
            sync_ways(&root, journal, fs)?;
            ctx(fs.sync_dir(&root), || format!("{} can't be flushed", root.display()))?;
        }
    }
    let done = RestoreJournal { direction: Direction::RolledBack, ..journal.clone() };
    record(dir, &done, fs).map_err(|e| format!("the roll back can't be recorded as done: {e}"))?;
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
/// leftover committed journal is ignored by the open, and filed the same way by the next restore). Where the journal is not
/// committed, or is not there, nothing happens.
pub fn retire_committed(dir: &Path, lock: &LibraryLock) -> Result<(), RestoreError> {
    lock_of(dir, lock)?;
    file_committed(dir)
}

fn file_committed(dir: &Path) -> Result<(), RestoreError> {
    let Some(journal) = restore_journal::read(dir).map_err(refused)? else { return Ok(()) };
    if journal.direction != Direction::Committed {
        return Ok(());
    }
    let fs = Fs;
    check_ways(dir, &journal).map_err(refused)?;
    let aside = journal.aside_dir(dir);
    // (the folder itself, which a journal of no paths would not have covered)
    if fs::symlink_metadata(&aside).is_ok_and(|m| !m.is_dir()) {
        return Err(refused("the restore's record can't be filed: what it set aside is not a folder of the library"));
    }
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
        if n >= max_listed() {
            return Err(io::Error::other(format!("{} holds more than {} entries", dir.display(), max_listed())));
        }
        let item = item?;
        let Some(name) = item.file_name().to_str().map(str::to_string) else { continue };
        let Some(other) = name.strip_prefix(restore_journal::SET_ASIDE_PREFIX) else { continue };
        let (Some(theirs), Some(ours)) = (crate::library::stamp_order(other), ours) else { continue };
        // (one that was undone left its record with what it abandoned: it no longer stands after this one)
        if crate::restore_journal::abandoned_dir(dir, other).join(JOURNAL_FILE).is_file() {
            continue;
        }
        // (a folder with no file in it set nothing aside: a restore that was stopped before its record, or one that was
        // taken back and whose record was since deleted)
        if !holds_a_file(&item.path())? {
            continue;
        }
        if theirs > ours && latest.as_deref().is_none_or(|l| crate::library::stamp_order(l).is_some_and(|l| theirs > l)) {
            latest = Some(other.to_string());
        }
    }
    Ok(latest)
}

/// Whether there is anything but folders in `folder`. What can't be looked at is an error, never "nothing".
fn holds_a_file(folder: &Path) -> io::Result<bool> {
    let mut pending = vec![folder.to_path_buf()];
    let mut seen = 0usize;
    while let Some(at) = pending.pop() {
        if !fs::symlink_metadata(&at)?.is_dir() {
            return Ok(true);
        }
        for item in fs::read_dir(&at)? {
            seen += 1;
            if seen > max_listed() {
                return Ok(true);
            }
            pending.push(item?.path());
        }
    }
    Ok(false)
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
pub fn undo(dir: &Path, lock: &LibraryLock, stamp: &str, now: &Restored) -> Result<Outcome, RestoreError> {
    lock_of(dir, lock)?;
    if !crate::library::is_stamp(stamp) {
        return Err(refused(format!("{stamp:?} is not a restore's stamp")));
    }
    let fs = Fs;
    let journal = match restore_journal::read(dir).map_err(refused)? {
        Some(j) if j.stamp == stamp => j,
        Some(_) => return Err(refused("Another restore of this library is in the folder; deal with it first.")),
        None => {
            parents_are_real_folders(dir, &format!("{}{stamp}/{JOURNAL_FILE}", restore_journal::SET_ASIDE_PREFIX))?;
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
            check_ways(dir, &journal).map_err(refused)?;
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
        if n >= max_listed() {
            return Err(io::Error::other(format!("{} holds more than {} entries", dir.display(), max_listed())));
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
pub fn remove_stale_staging(dir: &Path, lock: &LibraryLock, live: Option<&str>) -> io::Result<usize> {
    lock_of(dir, lock).map_err(io::Error::other)?;
    let mut removed = 0;
    let mut failed = None;
    // (one that can't be removed does not keep the others)
    for folder in stale_staging(dir, live)? {
        #[cfg(test)]
        lcc_testkit::crash::step(&folder);
        match fs::remove_dir_all(&folder) {
            Ok(()) => removed += 1,
            Err(e) => failed = Some(e),
        }
    }
    failed.map_or(Ok(removed), Err)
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
        if n >= max_listed() {
            return Err(io::Error::other(format!("{} holds more than {} entries", dir.display(), max_listed())));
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
    let read = || -> Result<Restored, String> {
        let mut db = crate::db::CatalogDb::open(&store).map_err(|e| e.to_string())?;
        let standing = db.standing().map_err(|e| e.to_string())?;
        // (changes that are only in the log count: where they can't be followed, where it stands isn't known)
        match crate::restore::staged_log(&store).map_err(|e| e.to_string())? {
            Some(log) => {
                let (catalog, seq) = db.load_with_log(&log).map_err(|e| e.to_string())?;
                Ok(Restored { seq: Some(seq), next_photo: Some(catalog.next_photo_id()), next_photo_exact: false })
            }
            None => Ok(Restored { seq: Some(standing.seq), next_photo: standing.head_next_photo, next_photo_exact: false }),
        }
    };
    read().unwrap_or_else(|why| {
        log::warn!("restore: where the catalog in {} stands can't be read: {why}", dir.display());
        Restored::default()
    })
}

/// The first photo number the catalog in `dir` has not given out, as a load of it counts: the head record [`standing_of`]
/// reads can be stale. The whole catalog is read, with its log, and nothing is written. Where it can't be loaded, the
/// head record's answer.
pub fn next_photo_of(dir: &Path) -> Option<u64> {
    let store = dir.join(crate::library_files::DB_FILE);
    let load = || -> Result<u64, String> {
        let mut db = crate::db::CatalogDb::open(&store).map_err(|e| e.to_string())?;
        let log = crate::restore::staged_log(&store).map_err(|e| e.to_string())?.unwrap_or_default();
        Ok(db.load_with_log(&log).map_err(|e| e.to_string())?.0.next_photo_id())
    };
    match load() {
        Ok(next) => Some(next),
        Err(why) => {
            log::warn!("restore: the catalog in {} can't be loaded: {why}", dir.display());
            standing_of(dir).next_photo
        }
    }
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
    // (one that says it is over is not pending, whether or not this version can act on it)
    if matches!(restore_journal::state(dir), JournalState::Present(d) if !d.blocks_open()) {
        return Ok(None);
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_v4::Scratch;

    /// What is taken out of the way never lands on a file taken out before: a number is added, up to 99.
    #[test]
    fn a_name_that_is_taken_gets_a_number_up_to_the_last() {
        let s = Scratch::new("rs-free-name");
        let rel = "Interop/index.json";
        fs::create_dir(s.path().join("Interop")).unwrap();
        assert_eq!(free_name(s.path(), rel).unwrap(), s.path().join(rel));
        fs::write(s.path().join(rel), b"1").unwrap();
        assert_eq!(free_name(s.path(), rel).unwrap(), s.path().join(format!("{rel}.2")));
        for n in 2..99 {
            fs::write(s.path().join(format!("{rel}.{n}")), b"x").unwrap();
        }
        assert_eq!(free_name(s.path(), rel).unwrap(), s.path().join(format!("{rel}.99")));
        fs::write(s.path().join(format!("{rel}.99")), b"x").unwrap();
        assert!(free_name(s.path(), rel).is_err());
    }

    /// A file at a path the restore adds is set out of the way only when the app makes such files itself.
    #[test]
    fn only_a_cache_the_app_makes_may_have_appeared_at_an_added_path() {
        let added = |path: &str| Target { path: path.to_string(), kind: Kind::Replace, original: false, folder: false, bytes: 1, files: 1 };
        let both = Where { lib: true, staged: true, aside: false };
        assert!(forward_todo(&added("prefs.json"), both).is_err(), "nobody can say whose file that is");
        let cache = added("subject-masks/a.lcsm");
        assert_eq!(forward_todo(&cache, both).unwrap(), Forward { abandon: true, aside: false, install: true });
        // and a roll back leaves either where it is
        for t in [added("prefs.json"), cache] {
            assert_eq!(backward_todo(&t, both).unwrap(), Backward { abandon: false, restore: false });
        }
    }

    /// Each place that reads a library's folder for what restores left in it reads up to the limit and no further: one
    /// entry more is an error, and a set-aside folder too large to look through counts as holding a file.
    #[test]
    fn the_listings_of_earlier_restores_stop_at_their_limit() {
        assert_eq!(MAX_LISTED, 100_000);
        assert_eq!(max_listed(), MAX_LISTED);
        let _limit = lcc_testkit::limit::lower(LISTED_LIMIT, 3);
        let s = Scratch::new("rs-listed");
        let dir = s.path().join("lib");
        let stamp = "2026-12-24 101010";
        for n in [2usize, 3, 4] {
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            for i in 0..n {
                fs::write(dir.join(format!("f{i}")), b"x").unwrap();
            }
            let answers = [
                stale_staging(&dir, None).map(|f| assert!(f.is_empty())),
                later_restore(&dir, stamp).map(|f| assert!(f.is_none())),
                latest_restore(&dir).map(|f| assert!(f.is_none())),
            ];
            for answer in answers {
                match answer {
                    Ok(()) => assert!(n <= 3, "{n} entries were read past the limit"),
                    Err(e) => assert!(n == 4 && e.to_string().contains("more than 3 entries"), "{n}: {e}"),
                }
            }
            let folders = s.path().join("set-aside");
            let _ = fs::remove_dir_all(&folders);
            for i in 0..n {
                fs::create_dir_all(folders.join(format!("d{i}"))).unwrap();
            }
            assert_eq!(holds_a_file(&folders).unwrap(), n == 4, "{n} folders and no file");
        }
    }
}
