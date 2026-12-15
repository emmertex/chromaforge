//! The session's part of a restore in place: close the library and hand over its lock, and open it again with the lock in
//! hand. What happens between is the catalog crate's ([`lcc_catalog::restore`]); the two meet in the command, the
//! command-line subcommand and the problem window.
//!
//! The lock is handed over, not let go and taken again: the window in which another program could open the folder between
//! the plan and the moves stays closed through the reopen.

use lcc_catalog::FsStore;
use lcc_catalog::lock::LibraryLock;

use crate::library::LibraryStores;
use crate::{EngineError, Result, Session};

impl Session {
    /// The folder of the library this session closed for a restore and has not reopened: while it is `Some`, no library is
    /// open and no command but the restore's own runs.
    pub fn restoring(&self) -> Option<&std::path::Path> {
        self.restoring.as_deref()
    }

    /// Step 4 of a restore: the library is saved and closed, the stores that hold what they learned about it forget it, and
    /// the lock is handed out (`None` where the library had none), for the plan to hold while its files are moved. The
    /// library's files are then closed to this process, so a rename of one works where a file cannot be renamed while
    /// something holds it open; the session holds no library until [`Session::reopen_after_restore`].
    ///
    /// Nothing is closed if the library cannot be saved (the error is [`EngineError::NotSaved`]) or a backup of it is being
    /// made. Everything the app keeps in memory about the library's files is flushed first (the close does it: sidecar
    /// writes, the embeddings, the skip record, the device-sync replica, the catalog and its presets), so that a roll back or a
    /// cancel loses no pending scan result; what a restore replaces is then set aside whole, and nothing flushed here lands
    /// in the restored files, because the stores that keep a file of their own forget it now ([`Session::forget_library_files`]).
    pub fn close_for_restore(&mut self) -> Result<Option<LibraryLock>> {
        let Some(lib) = self.library.as_ref() else { return Err(EngineError::Other("no library is open".into())) };
        if !lib.on_disk {
            return Err(EngineError::Other("the library is not kept in a folder, so it can't be restored in place".into()));
        }
        if self.backup_running() {
            return Err(EngineError::Other("a backup of the catalog is being made; the library can be restored when it is finished".into()));
        }
        let dir = lib.dir.clone();
        self.close_library()?;
        self.forget_library_files();
        let lock = self.take_library_lock();
        // (the journal, the files and the stores of the library are let go: its files are not open in this process)
        self.library = None;
        self.restoring = Some(dir);
        Ok(lock)
    }

    /// The stores that keep a file of their own in the library's folder let go of what they hold. They were saved by the close
    /// just before, and a save after this is a no-op (a store with no path writes nowhere); a later `library_changed` of
    /// theirs, at the reopen, finds nothing to write, where without this it would write the old library's state over the
    /// restored files (`Scanned::reset` skips a reload on an unchanged path, and `Prototypes::save` deletes its file when
    /// its set is empty).
    fn forget_library_files(&mut self) {
        self.faces.library_changed();
        self.ml.library_changed();
        self.skips.library_changed();
    }

    /// Open the library again after [`Session::close_for_restore`] with the lock the restore handed back (the restore was
    /// applied, cancelled, or finished by hand): the library opens as it is in its folder now, a plain open that finds
    /// the restored files. An unfinished restore is refused, whatever the lock. If it fails the library stays closed (and
    /// the lock is let go with it); the restored files are where the restore left them, and the problem window offers
    /// Undo.
    pub fn reopen_after_restore(&mut self, lock: Option<LibraryLock>) -> Result<&lcc_catalog::LoadReport> {
        let Some(dir) = self.restoring.take() else {
            return Err(EngineError::Other("the library was not closed for a restore".into()));
        };
        lcc_catalog::restore_apply::guard(&dir)?;
        let open = || FsStore::open(&dir).map_err(|e| EngineError::Other(format!("can't open catalog {}: {e}", dir.display())));
        let stores = LibraryStores { catalog: Box::new(open()?), files: Box::new(open()?), on_disk: true, dir: dir.clone() };
        let mut lock = lock;
        self.open_stores(stores, false, &mut lock, None)?;
        self.loaded_report()
    }
}
