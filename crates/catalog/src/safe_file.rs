//! Crash-safe file I/O (issue #134).
//!
//! - **Durable** (`write_atomic`, `write_new`, `replace_verified`): temp file + fsync + rename/link + dir fsync;
//!   for non-recreatable files (originals, XMP, DNG conversions, smart previews).
//! - **Atomic-only** (`write_atomic_nosync`, `write_new_nosync`): temp file + rename without fsync;
//!   for recreatable outputs (exports, renders, screenshots).
//! - **No-follow** (`open_existing`, `open_or_create`, `read_no_follow_max`, `open_regular`, `open_or_create_regular`):
//!   refuses symlinks, FIFOs, and devices (issues #2122, #2552).
//! - `sync_file` (from [`lcc_sysmem`]): falls back to plain `fsync` when `F_FULLFSYNC` returns `ENOTSUP` (macOS SMB,
//!   issue #1407).

use std::cell::Cell;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// (tests) Which durability steps a write took, and in what order, per path: the only way to tell "synced the temp file
/// before the rename" from "after" (the sync counters can't), shared by every writer here and in [`crate::store`].
#[cfg(test)]
pub(crate) mod trace {
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, PoisonError};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Step {
        /// The temp file's data flushed to disk.
        SyncTemp,
        /// The temp file renamed over its target.
        Rename,
        /// The temp file given its new name by a hard link / exclusive create (no replace).
        Publish,
        /// The folder flushed.
        SyncDir,
    }

    static EVENTS: Mutex<Vec<(PathBuf, Step)>> = Mutex::new(Vec::new());

    pub(crate) fn record(path: &Path, step: Step) {
        EVENTS.lock().unwrap_or_else(PoisonError::into_inner).push((path.to_path_buf(), step));
    }

    /// The steps taken on paths under `dir` (any thread), oldest first.
    pub(crate) fn under(dir: &Path) -> Vec<Step> {
        EVENTS.lock().unwrap_or_else(PoisonError::into_inner).iter().filter(|(p, _)| p.starts_with(dir)).map(|(_, s)| *s).collect()
    }
}

thread_local! {
    static FAIL_AFTER: Cell<Option<u64>> = const { Cell::new(None) };
    static SYNCS: Cell<u64> = const { Cell::new(0) };
    static SPOIL: Cell<bool> = const { Cell::new(false) };
    static FAIL_DIR_SYNC: Cell<bool> = const { Cell::new(false) };
    static FOREIGN_OWNER: Cell<bool> = const { Cell::new(false) };
    /// Tests: a temp file stays where it is when it is to be removed.
    #[cfg(test)]
    static FAIL_TEMP_REMOVAL: Cell<bool> = const { Cell::new(false) };
}

#[doc(hidden)]
pub fn syncs_on_this_thread() -> u64 {
    SYNCS.with(Cell::get)
}

/// [`sync_file`] with the sync counted ([`syncs_on_this_thread`]) and, in tests, noted in the [`trace`] against `path`
/// (the staged temp file, or with `folder` the folder) so the order of the durability steps can be asserted.
fn counted_sync(f: &File, _path: &Path, _folder: bool) -> io::Result<()> {
    SYNCS.with(|c| c.set(c.get() + 1));
    #[cfg(test)]
    trace::record(_path, if _folder { trace::Step::SyncDir } else { trace::Step::SyncTemp });
    sync_file(f, false)
}

/// Flush the data of the staged temp file `tmp` to disk: the step that must come BEFORE its rename.
pub(crate) fn sync_staged(f: &File, tmp: &Path) -> io::Result<()> {
    counted_sync(f, tmp, false)
}

/// The one flush with the macOS SMB fallback, and its test hooks: they live in `lcc-sysmem`, below every crate that
/// writes a user's files.
pub use lcc_sysmem::{NoFullSync, full_sync_unsupported, plain_fsyncs_in_process, plain_fsyncs_on_this_thread, sync_file};

#[doc(hidden)]
pub fn fail_writes_after(bytes: u64) -> FaultGuard {
    FAIL_AFTER.with(|c| c.set(Some(bytes)));
    FaultGuard(())
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn injected_fault(len: u64) -> bool {
    FAIL_AFTER.with(Cell::get).is_some_and(|limit| len > limit)
}

#[doc(hidden)]
pub struct FaultGuard(());

impl Drop for FaultGuard {
    fn drop(&mut self) {
        FAIL_AFTER.with(|c| c.set(None));
    }
}

#[doc(hidden)]
pub fn spoil_written_files() -> SpoilGuard {
    SPOIL.with(|c| c.set(true));
    SpoilGuard(())
}

#[doc(hidden)]
pub struct SpoilGuard(());

impl Drop for SpoilGuard {
    fn drop(&mut self) {
        SPOIL.with(|c| c.set(false));
    }
}

/// Test fault injection (any crate): while the guard lives, every folder sync here ([`sync_dir`], [`try_sync_dir`])
/// **on the calling thread** fails as an I/O error from directory `fsync` would (write and rename went through).
#[doc(hidden)]
pub fn fail_dir_syncs() -> DirSyncFaultGuard {
    FAIL_DIR_SYNC.with(|c| c.set(true));
    DirSyncFaultGuard(())
}

/// Ends a [`fail_dir_syncs`] when dropped.
#[doc(hidden)]
pub struct DirSyncFaultGuard(());

impl Drop for DirSyncFaultGuard {
    fn drop(&mut self) {
        FAIL_DIR_SYNC.with(|c| c.set(false));
    }
}

/// Test fault injection (any crate): while the guard lives, a file replaced by [`replace_verified_same_owner_if`]
/// **on the calling thread** counts as another user's, whose owner a new file can't be given.
#[doc(hidden)]
pub fn foreign_owner() -> ForeignOwnerGuard {
    FOREIGN_OWNER.with(|c| c.set(true));
    ForeignOwnerGuard(())
}

/// Ends a [`foreign_owner`] when dropped.
#[doc(hidden)]
pub struct ForeignOwnerGuard(());

impl Drop for ForeignOwnerGuard {
    fn drop(&mut self) {
        FOREIGN_OWNER.with(|c| c.set(false));
    }
}

/// Under [`spoil_written_files`]: change the first byte of the file at `path`.
fn spoil(path: &Path) -> io::Result<()> {
    use std::io::{Read, Seek, SeekFrom};
    if !SPOIL.with(Cell::get) {
        return Ok(());
    }
    let mut f = OpenOptions::new().read(true).write(true).open(path)?;
    let mut b = [0u8; 1];
    if f.read(&mut b)? == 1 {
        f.seek(SeekFrom::Start(0))?;
        f.write_all(&[!b[0]])?;
    }
    Ok(())
}

struct Limited<W> {
    inner: W,
    n: u64,
    limit: Option<u64>,
}

impl<W: Write> Write for Limited<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let buf = match self.limit {
            Some(l) => {
                let room = usize::try_from(l.saturating_sub(self.n)).unwrap_or(usize::MAX);
                if room == 0 && !buf.is_empty() {
                    return Err(io::Error::other("write failed (injected fault)"));
                }
                buf.get(..room.min(buf.len())).unwrap_or(buf)
            }
            None => buf,
        };
        let k = self.inner.write(buf)?;
        self.n += k as u64;
        Ok(k)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

pub(crate) fn parent_of(path: &Path) -> &Path {
    path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."))
}

/// Make a rename/new name in `dir` durable (POSIX); failure ignored: [`try_sync_dir`] with its result dropped, for
/// writes that don't report durability (policy lives in [`try_sync_dir`]). Writes that do (the catalog's
/// [`crate::Store`]) use [`try_sync_dir`].
pub fn sync_dir(dir: &Path) {
    let _ = try_sync_dir(dir);
}

/// [`sync_dir`] that reports failure, for writes that report their own durability ([`crate::Store::write_atomic`]): a
/// rename that may be lost in a power cut is not a success. "Failure" per [`lcc_sysmem::sync_folder_with`]; Windows
/// opens no directory (NTFS journals the rename), so nothing is checked there.
pub fn try_sync_dir(dir: &Path) -> io::Result<()> {
    if FAIL_DIR_SYNC.with(Cell::get) {
        return Err(io::Error::other("the folder could not be flushed (injected fault)"));
    }
    // (on Windows the step is still the one taken, in order, as far as the trace goes)
    #[cfg(test)]
    if cfg!(windows) {
        trace::record(dir, trace::Step::SyncDir);
    }
    lcc_sysmem::sync_folder_with(dir, |d| counted_sync(d, dir, true))
}

fn create_temp(path: &Path) -> io::Result<(PathBuf, File)> {
    create_temp_mode(path, None)
}

/// A new temp file beside `path`, with `mode` from the moment it exists (Unix).
fn create_temp_mode(path: &Path, mode: Option<u32>) -> io::Result<(PathBuf, File)> {
    static N: AtomicU64 = AtomicU64::new(0);
    if path.file_name().is_none() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{} is not a file path", path.display())));
    }
    let dir = parent_of(path);
    for _ in 0..1000 {
        let tmp = dir.join(format!(".{}-{}-{}.tmp", lcc_brand::BINARY, std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let mut open = OpenOptions::new();
        open.write(true).create_new(true);
        #[cfg(unix)]
        if let Some(mode) = mode {
            std::os::unix::fs::OpenOptionsExt::mode(&mut open, mode);
        }
        #[cfg(not(unix))]
        let _ = mode;
        match open.open(&tmp) {
            Ok(f) => return Ok((tmp, f)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("no free temp file name in {}", dir.display())))
}

fn write_temp(path: &Path, sync: Option<&dyn WriteProgress>, fill: &mut dyn FnMut(&mut dyn Write) -> io::Result<()>) -> io::Result<(PathBuf, u64)> {
    write_temp_into(create_temp(path)?, sync, fill)
}

/// [`write_temp`] into a temp file already made.
fn write_temp_into(
    (tmp, file): (PathBuf, File),
    sync: Option<&dyn WriteProgress>,
    fill: &mut dyn FnMut(&mut dyn Write) -> io::Result<()>,
) -> io::Result<(PathBuf, u64)> {
    let r = (|| {
        let limit = FAIL_AFTER.with(Cell::get);
        let mut w = Limited { inner: io::BufWriter::with_capacity(1 << 20, file), n: 0, limit };
        fill(&mut w)?;
        w.flush()?;
        let n = w.n;
        let f = w.inner.into_inner().map_err(|e| e.into_error())?;
        if let Some(p) = sync {
            p.flushing(&mut || sync_staged(&f, &tmp))?;
        }
        drop(f);
        spoil(&tmp)?;
        Ok(n)
    })();
    match r {
        Ok(n) => Ok((tmp, n)),
        Err(e) => Err(discard_temp(&tmp, e)),
    }
}

/// A temp file for a new version of `path`: private (0600) from the moment it exists where `path` is there already, so
/// that its bytes are never more readable than that file's ([`keep_mode`] gives it that file's mode once it is written).
/// A new file gets the usual mode.
fn create_temp_for(path: &Path) -> io::Result<(PathBuf, File)> {
    let new = matches!(fs::metadata(path), Err(e) if e.kind() == io::ErrorKind::NotFound);
    create_temp_mode(path, (!new).then_some(0o600))
}

/// Takes away the temp name a finished write has no more use for. The file is written whatever comes of this, so a name
/// that stays is only logged.
fn drop_temp_name(tmp: &Path) {
    match remove_temp(tmp) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => log::warn!("a temporary file is left at {} ({e})", tmp.display()),
        _ => {}
    }
}

fn remove_temp(tmp: &Path) -> io::Result<()> {
    #[cfg(test)]
    if FAIL_TEMP_REMOVAL.with(Cell::get) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    fs::remove_file(tmp)
}

/// Remove the temp file of a write that failed with `e`, and give the error to report: `e`, or when the temp file stays
/// (it may be a whole copy of a large file) `e` naming it, so it doesn't sit there unreported. (An error with a temp
/// file left is never `AlreadyExists`: a caller reading that as "the name is taken" would drop the message.)
fn discard_temp(tmp: &Path, e: io::Error) -> io::Error {
    match remove_temp(tmp) {
        Err(left) if left.kind() != io::ErrorKind::NotFound => {
            // (logged as well: a caller that was told to stop drops the error)
            log::warn!("a partial file is left at {} ({left})", tmp.display());
            let kind = if e.kind() == io::ErrorKind::AlreadyExists { io::ErrorKind::Other } else { e.kind() };
            io::Error::new(kind, format!("{e}; a partial file is left at {} ({left})", tmp.display()))
        }
        _ => e,
    }
}

/// Publish one of the catalog's own files: write what `fill` writes into the temp file the caller made, flush it, give
/// it the replaced file's permissions and attributes, rename it over `dest`; the length written. Folder sync is the
/// caller's, who says whether its failure is reported. On an `Err` the temp file is removed and `dest` is as it was.
pub(crate) fn publish_staged(made: (PathBuf, File), dest: &Path, fill: &mut dyn FnMut(&mut dyn Write) -> io::Result<()>) -> io::Result<u64> {
    let (tmp, n) = write_temp_into(made, Some(&NoProgress), fill)?;
    keep_mode_if_possible(&tmp, dest);
    if let Err(e) = rename_into_place(&tmp, dest) {
        return Err(discard_temp(&tmp, e));
    }
    Ok(n)
}

/// [`keep_mode`] for a file that must be saved even where the volume refuses its permissions (the catalog's own: a
/// share that answers `chmod` with an error must not stop the library being saved).
pub(crate) fn keep_mode_if_possible(tmp: &Path, path: &Path) {
    if let Err(e) = keep_mode(tmp, path) {
        log::warn!("{e}; it is saved with the default ones");
    }
}

/// Rename the finished temp file over `path`: the one place that step is taken, so the order of the durability steps
/// (temp file synced, THEN this, THEN the folder) is pinned in tests ([`trace`]).
pub(crate) fn rename_into_place(tmp: &Path, path: &Path) -> io::Result<()> {
    #[cfg(test)]
    trace::record(path, trace::Step::Rename);
    fs::rename(tmp, path)
}

/// Atomic + durable replace/create.
pub fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    write_atomic_with(path, &mut |w| w.write_all(data)).map(|_| ())
}

pub fn write_atomic_with(path: &Path, fill: &mut dyn FnMut(&mut dyn Write) -> io::Result<()>) -> io::Result<u64> {
    replace_with(path, true, fill)
}

/// [`write_atomic`] for a file that holds secrets: the temp file is private (0600) from the moment it exists, and so
/// is the file after, whatever the mode of the one it replaces. A link is written through. Windows relies on the
/// folder's ACLs.
pub fn write_atomic_private(path: &Path, data: &[u8]) -> io::Result<()> {
    let real = replace_target(path)?;
    let path = real.as_path();
    let made = create_temp_mode(path, Some(0o600))?;
    let (tmp, _) = write_temp_into(made, Some(&NoProgress), &mut |w| w.write_all(data))?;
    if let Err(e) = rename_into_place(&tmp, path) {
        return Err(discard_temp(&tmp, e));
    }
    sync_dir(parent_of(path));
    Ok(())
}

/// Atomic replace/create without fsync (recreatable outputs only).
pub fn write_atomic_nosync(path: &Path, data: &[u8]) -> io::Result<()> {
    write_atomic_nosync_with(path, &mut |w| w.write_all(data))
}

/// [`write_atomic_nosync`] of what `fill` writes, for data too large to hold in memory. It replaces as that does: a link
/// is written through, and the replaced file's permissions and extended attributes are kept.
pub fn write_atomic_nosync_with(path: &Path, fill: &mut dyn FnMut(&mut dyn Write) -> io::Result<()>) -> io::Result<()> {
    replace_with(path, false, fill).map(|_| ())
}

fn replace_with(path: &Path, sync: bool, fill: &mut dyn FnMut(&mut dyn Write) -> io::Result<()>) -> io::Result<u64> {
    let real = replace_target(path)?;
    let path = real.as_path();
    #[cfg(test)]
    lcc_testkit::crash::step(path);
    let (tmp, n) = write_temp_into(create_temp_for(path)?, sync.then_some(&NoProgress as &dyn WriteProgress), fill)?;
    #[cfg(test)]
    lcc_testkit::crash::step(path);
    if let Err(e) = keep_mode(&tmp, path).and_then(|()| rename_into_place(&tmp, path)) {
        return Err(discard_temp(&tmp, e));
    }
    if sync {
        sync_dir(parent_of(path));
    }
    Ok(n)
}

/// Atomic + durable replace with read-back verification (for originals, issue #134).
pub fn replace_verified(path: &Path, data: &[u8]) -> io::Result<()> {
    replace_verified_if(path, data, &mut |_| Ok(true))
}

/// `replace_verified` gated on `unchanged(target)` right before rename.
pub fn replace_verified_if(path: &Path, data: &[u8], unchanged: &mut dyn FnMut(&Path) -> io::Result<bool>) -> io::Result<()> {
    replace_checked(path, data, |_, _| Ok(true), &NoProgress, unchanged).map(|_| ())
}

/// [`replace_verified_if`] for a file that must stay whose it is: the new file gets the owner and group of the old one,
/// and where the system does not allow that (another user's file in a shared folder) nothing is replaced and the answer
/// is `false`. Unix only: elsewhere the owner is not looked at. Once `progress` says that it is
/// [stopped](WriteProgress::stopped), the new file is taken away and the old one stays.
pub fn replace_verified_same_owner_if(
    path: &Path,
    data: &[u8],
    progress: &dyn WriteProgress,
    unchanged: &mut dyn FnMut(&Path) -> io::Result<bool>,
) -> io::Result<bool> {
    replace_checked(path, data, keep_owner, progress, unchanged)
}

/// Whether a new version of the file at `path` could be given its owner and group, as [`replace_verified_same_owner_if`]
/// asks of it; the file is not changed. Where both are the user's own, nothing is written for the answer. Elsewhere an
/// empty file is made beside it, asked, and taken away again: which ids a new file gets, and may be given, is up to the
/// folder and the volume.
pub fn would_keep_owner(path: &Path) -> io::Result<bool> {
    if FOREIGN_OWNER.with(Cell::get) {
        return Ok(false);
    }
    let real = replace_target(path)?;
    probe_owner(&real)
}

#[cfg(unix)]
fn probe_owner(path: &Path) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let old = fs::metadata(path)?;
    let own = (old.uid(), old.gid()) == (rustix::process::geteuid().as_raw(), rustix::process::getegid().as_raw());
    // (tests: ask a new file also about one of the user's own, as for a file that is someone else's)
    #[cfg(test)]
    let own = own && !PROBE_OWN.with(Cell::get);
    if own {
        return Ok(true);
    }
    let (tmp, file) = create_temp_for(path)?;
    drop(file);
    let kept = keep_owner(&tmp, path);
    match remove_temp(&tmp) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(discard_temp(&tmp, e)),
        _ => kept,
    }
}

#[cfg(not(unix))]
fn probe_owner(_: &Path) -> io::Result<bool> {
    Ok(true)
}

/// Why a file was not replaced: `unchanged` said no.
pub const CHANGED_MEANWHILE: &str = "it changed while the new file was being made, so it was left as it is now; try again";
/// Why a file was not replaced: the new one can't be given the old one's owner.
pub const OWNER_NOT_KEPT: &str = "the file belongs to another user or group, which a rewrite would change";
/// Why a file was not replaced: the new one can't be trusted.
pub const READ_BACK_DIFFERENT: &str = "the new file read back different from what was written (a failing drive or connection?), so it did not replace the original, which was left as it was";

/// Replaces `path` as [`replace_verified_if`] does, if `owned(temp file, target)` says yes; whether it did.
fn replace_checked(
    path: &Path,
    data: &[u8],
    owned: fn(&Path, &Path) -> io::Result<bool>,
    progress: &dyn WriteProgress,
    unchanged: &mut dyn FnMut(&Path) -> io::Result<bool>,
) -> io::Result<bool> {
    let real = replace_target(path)?;
    let path = real.as_path();
    let made = create_temp_for(path)?;
    let (tmp, _) = write_temp_into(made, Some(progress), &mut |w| write_chunks(w, data, REPLACE_CHUNK, progress))?;
    // (before the mode is set: a file given to someone else can lose bits of it)
    match owned(&tmp, path) {
        Ok(true) => {}
        Ok(false) => {
            // (a copy that stays is an error, which names it)
            return match remove_temp(&tmp) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(discard_temp(&tmp, io::Error::other(OWNER_NOT_KEPT))),
                _ => Ok(false),
            };
        }
        Err(e) => return Err(discard_temp(&tmp, e)),
    }
    let checked = match keep_mode(&tmp, path).and_then(|()| same_content(&tmp, data, progress)) {
        Ok(true) => match unchanged(path) {
            Ok(true) => rename_into_place(&tmp, path),
            Ok(false) => Err(io::Error::other(CHANGED_MEANWHILE)),
            Err(e) => Err(e),
        },
        Ok(false) => Err(io::Error::other(READ_BACK_DIFFERENT)),
        Err(e) => Err(e),
    };
    if let Err(e) = checked {
        return Err(discard_temp(&tmp, e));
    }
    sync_dir(parent_of(path));
    Ok(true)
}

/// Gives `tmp` the owner and group of `path` where they differ; whether it has them now. The new file is asked, not the
/// user's own ids: which ones it gets is up to the folder and the volume (a set-group-ID folder, a network share).
#[cfg(unix)]
fn keep_owner(tmp: &Path, path: &Path) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    if FOREIGN_OWNER.with(Cell::get) {
        return Ok(false);
    }
    let owner = |p: &Path| fs::metadata(p).map(|m| (m.uid(), m.gid()));
    let (old, new) = (owner(path)?, owner(tmp)?);
    // (tests: the original is of a group the new file can't be given)
    #[cfg(test)]
    let old = if CHOWN_FAULT.with(Cell::get).is_some() { (old.0, old.1.wrapping_add(1)) } else { old };
    if old == new {
        return Ok(true);
    }
    // (a user may give their own file to another of their groups; only the system's administrator gives files away)
    if let Err(e) = give_owner(tmp, (old.0 != new.0).then_some(old.0), (old.1 != new.1).then_some(old.1)) {
        log::info!("a new file for {} can't be given its owner and group ({e})", path.display());
        return Ok(false);
    }
    Ok(owner(tmp)? == old)
}

#[cfg(unix)]
fn give_owner(tmp: &Path, uid: Option<u32>, gid: Option<u32>) -> io::Result<()> {
    #[cfg(test)]
    match CHOWN_FAULT.with(Cell::get) {
        Some(ChownFault::Refused) => return Err(io::ErrorKind::PermissionDenied.into()),
        Some(ChownFault::Ignored) => return Ok(()),
        None => {}
    }
    std::os::unix::fs::chown(tmp, uid, gid)
}

/// Test fault injection: what the system does when [`keep_owner`] asks for another owner.
#[cfg(all(test, unix))]
#[derive(Clone, Copy, Debug)]
enum ChownFault {
    /// It says no.
    Refused,
    /// It says yes and changes nothing, as some network and removable volumes do.
    Ignored,
}

#[cfg(all(test, unix))]
thread_local! {
    static CHOWN_FAULT: Cell<Option<ChownFault>> = const { Cell::new(None) };
    static PROBE_OWN: Cell<bool> = const { Cell::new(false) };
}

#[cfg(not(unix))]
fn keep_owner(_: &Path, _: &Path) -> io::Result<bool> {
    Ok(!FOREIGN_OWNER.with(Cell::get))
}

/// Give `tmp` what `path` has that survives a replace: its extended attributes, then (Unix) its `0o777` permission bits
/// (setuid/setgid/sticky are stripped). The attributes go FIRST: once `tmp` carries a read-only mode (0444, 0400) it
/// can no longer be written, so a `setxattr` after the `chmod` fails for exactly the files whose owner made them
/// read-only (and on Linux an ACL set after the `chmod` can rewrite the mode bits again).
pub(crate) fn keep_mode(tmp: &Path, path: &Path) -> io::Result<()> {
    keep_xattrs(tmp, path);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let old = match fs::metadata(path) {
            Ok(m) => m.permissions().mode() & 0o777,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        fs::set_permissions(tmp, fs::Permissions::from_mode(old))
            .map_err(|e| io::Error::new(e.kind(), format!("can't give the new file the permissions of {} ({e})", path.display())))?;
    }
    #[cfg(not(unix))]
    let _ = (tmp, path);
    Ok(())
}

/// How many extended attributes [`keep_xattrs`] copies, and the largest value it copies (a macOS resource fork can be
/// large; one past this stays behind with a log line rather than be read whole into memory).
#[cfg(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "ios"))]
const MAX_XATTRS: usize = 256;
#[cfg(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "ios"))]
const MAX_XATTR_BYTES: usize = 64 << 20;

/// Copy `path`'s extended attributes (Finder tags and comments, quarantine, POSIX ACLs on Linux) to `tmp`, so the
/// file that replaces it keeps them (issue #1638 entry 10). Best effort: one the system won't let this process set
/// (a `security.` or `trusted.` one, an ACL a volume doesn't support) is left behind with a log line, never failing
/// the save. macOS ACLs aren't extended attributes and aren't kept.
#[cfg(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "ios"))]
fn keep_xattrs(tmp: &Path, path: &Path) {
    use std::os::unix::ffi::OsStrExt;
    let size = match rustix::fs::listxattr_query(path) {
        Ok(0) | Err(_) => return,
        Ok(n) => n.min(1 << 20),
    };
    let mut list = vec![0u8; size];
    let Ok(n) = rustix::fs::listxattr(path, &mut list[..]) else {
        log::warn!("the extended attributes of {} could not be listed, so the saved file goes without them", path.display());
        return;
    };
    for name in list.get(..n).unwrap_or_default().split(|b| *b == 0).filter(|n| !n.is_empty()).take(MAX_XATTRS) {
        let name = std::ffi::OsStr::from_bytes(name);
        let copied = rustix::fs::getxattr_query(path, name).map_err(io::Error::from).and_then(|len| {
            if len > MAX_XATTR_BYTES {
                return Err(io::Error::other(format!("{len} bytes is more than this copies")));
            }
            let mut value = vec![0u8; len];
            let got = rustix::fs::getxattr(path, name, &mut value[..])?;
            rustix::fs::setxattr(tmp, name, value.get(..got).unwrap_or_default(), rustix::fs::XattrFlags::empty())?;
            Ok(())
        });
        if let Err(e) = copied {
            log::warn!("extended attribute {} of {} was not kept ({e})", name.to_string_lossy(), path.display());
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "ios")))]
fn keep_xattrs(_: &Path, _: &Path) {}

/// Resolve symlink target for replacement (refuses dangling links, dirs, and non-regular files).
pub(crate) fn replace_target(path: &Path) -> io::Result<PathBuf> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => {
            let real = fs::canonicalize(path).map_err(|e| {
                io::Error::new(e.kind(), format!("{} is a symbolic link that leads nowhere usable ({e}); not replacing it", path.display()))
            })?;
            if !fs::metadata(&real).is_ok_and(|m| m.is_file()) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("{} is a symbolic link to {}, which is not a regular file; not replacing it", path.display(), real.display()),
                ));
            }
            Ok(real)
        }
        Ok(m) if m.is_dir() => Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{} is a folder, not a file", path.display()))),
        _ => Ok(path.to_path_buf()),
    }
}

/// Durable exclusive create with read-back verification (`AlreadyExists` if taken).
pub fn write_new(path: &Path, data: &[u8]) -> io::Result<()> {
    write_new_unique(&mut std::iter::once(path.to_path_buf()), data).map(|_| ())
}

/// Atomic exclusive create without fsync/read-back (recreatable outputs only).
pub fn write_new_nosync(path: &Path, data: &[u8]) -> io::Result<()> {
    write_new_nosync_with(path, &mut |w| w.write_all(data))
}

/// [`write_new_nosync`] of what `fill` writes, for data too large to hold in memory.
pub fn write_new_nosync_with(path: &Path, fill: &mut dyn FnMut(&mut dyn Write) -> io::Result<()>) -> io::Result<()> {
    let (tmp, _) = write_temp(path, None, fill)?;
    match publish_new(&tmp, path) {
        Ok(()) => {
            // (a hard link leaves the temp name behind, a second name of the file; a rename has taken it)
            drop_temp_name(&tmp);
            Ok(())
        }
        Err(e) => Err(discard_temp(&tmp, e)),
    }
}

pub fn write_new_unique(candidates: &mut dyn Iterator<Item = PathBuf>, data: &[u8]) -> io::Result<PathBuf> {
    write_new_unique_progress(candidates, data, &NoProgress)
}

pub const NUMBERED_NAME_TRIES: u32 = 1_000_000;
pub fn split_extension(name: &str) -> (&str, Option<&str>) {
    match name.rfind('.').filter(|&i| i > 0) {
        Some(i) => (name.get(..i).unwrap_or(name), name.get(i + 1..)),
        None => (name, None),
    }
}
pub fn numbered_name(stem: &str, ext: Option<&str>, n: u32) -> String {
    match ext {
        Some(x) => format!("{stem}-{n}.{x}"),
        None => format!("{stem}-{n}"),
    }
}
pub fn first_free_numbered(stem: &str, ext: Option<&str>, from: u32, free: impl FnMut(&str) -> bool) -> Option<String> {
    first_free_numbered_below(stem, ext, from, NUMBERED_NAME_TRIES, free)
}
pub fn first_free_numbered_below(stem: &str, ext: Option<&str>, from: u32, below: u32, mut free: impl FnMut(&str) -> bool) -> Option<String> {
    (from..below).map(|n| numbered_name(stem, ext, n)).find(|name| free(name))
}
const PROGRESS_CHUNK: usize = 4 << 20;
/// The same for a file that replaces another: what is written or read, at most, after its write was stopped.
const REPLACE_CHUNK: usize = 1 << 20;

pub trait WriteProgress {
    fn wrote(&self, n: usize);
    fn read_back(&self, n: usize);
    fn flushing(&self, flush: &mut dyn FnMut() -> io::Result<()>) -> io::Result<()>;
    /// Whether nobody wants the file any more, asked after each chunk that is written and before each that is read: the
    /// write then ends with an error, and its temp file is removed.
    fn stopped(&self) -> bool {
        false
    }
}

/// Writes `data` to `w`, `size` bytes at a time, until `progress` says to stop.
fn write_chunks(w: &mut dyn Write, data: &[u8], size: usize, progress: &dyn WriteProgress) -> io::Result<()> {
    for chunk in data.chunks(size.max(1)) {
        w.write_all(chunk)?;
        progress.wrote(chunk.len());
        go_on(progress)?;
    }
    Ok(())
}

fn go_on(progress: &dyn WriteProgress) -> io::Result<()> {
    if progress.stopped() { Err(io::Error::other("the work was stopped")) } else { Ok(()) }
}

pub struct NoProgress;

impl WriteProgress for NoProgress {
    fn wrote(&self, _: usize) {}
    fn read_back(&self, _: usize) {}
    fn flushing(&self, flush: &mut dyn FnMut() -> io::Result<()>) -> io::Result<()> {
        flush()
    }
}

pub fn write_new_unique_progress(candidates: &mut dyn Iterator<Item = PathBuf>, data: &[u8], progress: &dyn WriteProgress) -> io::Result<PathBuf> {
    let mut candidates = candidates.peekable();
    let Some(first) = candidates.peek().cloned() else {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "no file name to write"));
    };
    let (tmp, _) = write_temp(&first, Some(progress), &mut |w| write_chunks(w, data, PROGRESS_CHUNK, progress))?;
    let r = (|| {
        // Read-back verification (issue #134 point 4) for DNG conversions and merges.
        if !same_content(&tmp, data, progress)? {
            return Err(io::Error::other("the written file reads back different (failing drive or connection?)"));
        }
        for path in candidates.by_ref().take(NUMBERED_NAME_TRIES as usize) {
            match publish_new(&tmp, &path) {
                Ok(()) => {
                    sync_dir(parent_of(&path));
                    return Ok(path);
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{}: no free file name", first.display())))
    })();
    match r {
        Ok(path) => {
            drop_temp_name(&tmp);
            Ok(path)
        }
        Err(e) => Err(discard_temp(&tmp, e)),
    }
}

/// Publish `tmp` at `path` without replacing a file there: by hard link, which is atomic. Where the volume has no hard
/// links (FAT, exFAT, many network shares) the name is claimed with an empty file and `tmp` renamed over it, so a kill
/// or power loss between the two leaves an empty file at `path`, and a reader at that moment sees one: std has no
/// atomic exclusive rename.
pub fn publish_new(tmp: &Path, path: &Path) -> io::Result<()> {
    #[cfg(test)]
    trace::record(path, trace::Step::Publish);
    match fs::hard_link(tmp, path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(e),
        Err(_) => publish_new_by_rename(tmp, path, &|| {}),
    }
}

fn publish_new_by_rename(tmp: &Path, path: &Path, before_claim: &dyn Fn()) -> io::Result<()> {
    before_claim();
    OpenOptions::new().write(true).create_new(true).open(path)?;
    if let Err(e) = fs::rename(tmp, path) {
        // (the empty file that claimed the name)
        return Err(discard_temp(path, e));
    }
    Ok(())
}

pub fn same_content_as(path: &Path, data: &[u8]) -> io::Result<bool> {
    same_content(path, data, &NoProgress)
}

/// The file at `path`, open, when it holds exactly `data`. Reading it can take long, and goes on after the file was moved
/// or deleted: [`is_at`] says whether the name still leads to it. An error once `progress` is stopped.
pub fn open_same_content(path: &Path, data: &[u8], progress: &dyn WriteProgress) -> io::Result<Option<File>> {
    let mut f = File::open(path)?;
    Ok(holds(&mut f, data, progress)?.then_some(f))
}

/// Whether `path` itself (not a link there) is the name of the open `file`: not when that was moved or deleted, also if
/// another file has taken the name since.
pub fn is_at(file: &File, path: &Path) -> io::Result<bool> {
    let there = match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => m,
        Ok(_) => return Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    let ours = file.metadata()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok((ours.dev(), ours.ino()) == (there.dev(), there.ino()))
    }
    #[cfg(not(unix))]
    {
        #[cfg(windows)]
        {
            use winapi_util::{Handle, file::information};
            let (a, b) = (information(file)?, information(&Handle::from_path_any(path)?)?);
            let ids = ((a.volume_serial_number(), a.file_index()), (b.volume_serial_number(), b.file_index()));
            if let Some(same) = same_by_index((ours.len(), there.len()), ids.0, ids.1) {
                return Ok(same);
            }
        }
        Ok(ours.len() == there.len() && ours.modified().ok() == there.modified().ok())
    }
}

fn same_content(path: &Path, data: &[u8], progress: &dyn WriteProgress) -> io::Result<bool> {
    holds(&mut File::open(path)?, data, progress)
}

/// Whether the whole of `f`, just opened, is `data`.
fn holds(f: &mut File, data: &[u8], progress: &dyn WriteProgress) -> io::Result<bool> {
    use std::io::Read;
    if f.metadata()?.len() != data.len() as u64 {
        return Ok(false);
    }
    let mut buf = vec![0u8; 1 << 20];
    let mut at = 0usize;
    loop {
        go_on(progress)?;
        let k = match f.read(&mut buf) {
            Ok(0) => return Ok(at == data.len()),
            Ok(k) => k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        progress.read_back(k);
        if data.get(at..at + k) != buf.get(..k) {
            return Ok(false);
        }
        at += k;
    }
}

fn not_plain(path: &Path) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, format!("{} is a link or not a regular file: not opened", path.display()))
}

/// The one "open a plain file, never through a link" ([`open_existing`], [`open_regular`]) is [`lcc_readcap::open_plain`]
/// with [`lcc_readcap::Follow::Never`]: the name must be a regular file (not a link, FIFO, device or folder) when looked
/// at, is opened without following a reparse point (Windows), and must still be the same file once open, so a swap
/// between the look and the open is caught too. `refused` is the error for a name that is not a regular file, `swapped`
/// the one for a name that turned into something else while it was opened.
fn open_plain(path: &Path, opts: &OpenOptions, refused: fn(&Path) -> io::Error, swapped: fn(&Path) -> io::Error) -> io::Result<File> {
    lcc_readcap::open_plain(path, opts, lcc_readcap::Follow::Never, refused, swapped)
}

/// Open existing regular file without following symlinks, FIFOs, or devices (issue #2122).
pub fn open_existing(path: &Path, opts: &OpenOptions) -> io::Result<File> {
    open_plain(path, opts, not_plain, not_plain)
}

pub fn open_or_create(path: &Path, opts: &OpenOptions) -> io::Result<File> {
    match open_existing(path, opts) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let mut create = opts.clone();
            create.create_new(true);
            match create.open(path) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => open_existing(path, opts),
                r => r,
            }
        }
        r => r,
    }
}

pub fn read_no_follow_max(path: &Path, max: u64) -> io::Result<Vec<u8>> {
    lcc_readcap::read_no_follow(path, max).map_err(|e| match e {
        lcc_readcap::ReadError::Io(e) => e,
        lcc_readcap::ReadError::NotAFile => not_plain(path),
        lcc_readcap::ReadError::TooLarge(_) => {
            io::Error::new(io::ErrorKind::InvalidData, format!("{} is more than the {max} bytes allowed", path.display()))
        }
    })
}

/// True if `a` and `b` refer to the same underlying file (inode/dev on Unix, file_index on Windows, canonical path fallback).
pub fn same_file(a: &Path, b: &Path) -> bool {
    let (Ok(ma), Ok(mb)) = (fs::metadata(a), fs::metadata(b)) else { return false };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ma.dev() == mb.dev() && ma.ino() == mb.ino()
    }
    #[cfg(not(unix))]
    {
        if ma.len() != mb.len() {
            return false;
        }
        // On ReFS two files can share the 64-bit file index, so lengths are compared first above.
        #[cfg(windows)]
        {
            if file_ids(a, b).is_ok_and(|(ia, ib)| same_file_id(ia, ib)) {
                return true;
            }
        }
        match (fs::canonicalize(a), fs::canonicalize(b)) {
            (Ok(x), Ok(y)) => x == y || x.to_string_lossy().to_lowercase() == y.to_string_lossy().to_lowercase(),
            _ => false,
        }
    }
}

/// How many names (hard links) the file at `path` has on disk: replacing it under one parts it from the others. A
/// symbolic link is not for this (Unix counts the link's own names, Windows those of the file it leads to). 1 where
/// there are no hard links to ask about.
pub fn link_count(path: &Path) -> io::Result<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        fs::symlink_metadata(path).map(|m| m.nlink())
    }
    #[cfg(windows)]
    {
        use winapi_util::{Handle, file::information};
        information(&Handle::from_path_any(path)?).map(|i| i.number_of_links())
    }
    #[cfg(not(any(unix, windows)))]
    {
        fs::symlink_metadata(path).map(|_| 1)
    }
}

#[cfg(windows)]
fn file_ids(a: &Path, b: &Path) -> io::Result<((u64, u64), (u64, u64))> {
    use winapi_util::{Handle, file::information};
    let (ha, hb) = (Handle::from_path_any(a)?, Handle::from_path_any(b)?);
    let (ia, ib) = (information(&ha)?, information(&hb)?);
    Ok(((ia.volume_serial_number(), ia.file_index()), (ib.volume_serial_number(), ib.file_index())))
}

/// What the lengths and the file indexes (each with its volume's serial number) say about whether two opens are of one
/// file; `None` where the volume numbers no files.
#[cfg(any(windows, test))]
fn same_by_index(len: (u64, u64), a: (u64, u64), b: (u64, u64)) -> Option<bool> {
    // On ReFS two files can share the 64-bit file index, so the lengths are compared first.
    if len.0 != len.1 {
        return Some(false);
    }
    (a.1 != 0 && b.1 != 0).then(|| same_file_id(a, b))
}

/// File index 0 is not a valid identity.
#[cfg(any(windows, test))]
fn same_file_id(a: (u64, u64), b: (u64, u64)) -> bool {
    a.1 != 0 && b.1 != 0 && a == b
}

/// Open regular file without following symlinks, FIFOs, devices, or dirs (issue #2552); `None` if missing.
/// `opts` must not create or truncate. The same open as [`open_existing`] (one [`open_plain`]), with a name that is
/// missing, or removed while it was opened, as `None` and an error that tells the user what to do.
pub fn open_regular(path: &Path, opts: &OpenOptions) -> io::Result<Option<File>> {
    fn refused(path: &Path) -> io::Error {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "{} is a link or not a regular file; the app won't read or write a catalog file through one. Remove it or put the real file there.",
                path.display()
            ),
        )
    }
    fn swapped(path: &Path) -> io::Error {
        io::Error::other(format!("{} changed while it was being opened; try again", path.display()))
    }
    match open_plain(path, opts, refused, swapped) {
        Ok(f) => Ok(Some(f)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

pub fn open_or_create_regular(path: &Path, opts: &OpenOptions) -> io::Result<(File, bool)> {
    if let Some(f) = open_regular(path, opts)? {
        return Ok((f, false));
    }
    match opts.clone().create_new(true).open(path) {
        Ok(f) => Ok((f, true)),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => open_regular(path, opts)?.map(|f| (f, false)).ok_or(e),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_no_follow_max_refuses_what_is_over_the_cap_or_not_a_plain_file() {
        let d = temp("read-max");
        let p = d.join("a");
        fs::write(&p, b"abcd").unwrap();
        assert_eq!(read_no_follow_max(&p, 4).unwrap(), b"abcd");
        assert!(read_no_follow_max(&p, 3).is_err());
        assert!(read_no_follow_max(&d, 100).is_err(), "a folder");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/dev/zero", d.join("z")).unwrap();
            assert!(read_no_follow_max(&d.join("z"), 1 << 20).is_err(), "a link to an endless source");
        }
        let _ = fs::remove_dir_all(&d);
    }

    /// One rule for where a clash number goes, and for which numbers are tried (FX-235).
    #[test]
    fn numbered_names_split_at_the_last_dot_and_start_where_asked() {
        // a leading dot starts no extension; neither does a name with no dot
        assert_eq!(split_extension("a.jpg"), ("a", Some("jpg")));
        assert_eq!(split_extension("a.b.jpg"), ("a.b", Some("jpg")));
        assert_eq!(split_extension(".hidden"), (".hidden", None));
        assert_eq!(split_extension("noext"), ("noext", None));
        assert_eq!(split_extension("a."), ("a", Some("")));
        assert_eq!(split_extension(""), ("", None));
        assert_eq!(numbered_name("a", Some("jpg"), 2), "a-2.jpg");
        assert_eq!(numbered_name("dir/a", None, 7), "dir/a-7");
        // the first free one from `from` on; a taken number is stepped over
        let taken = ["a-2.jpg", "a-3.jpg"];
        assert_eq!(first_free_numbered("a", Some("jpg"), 2, |n| !taken.contains(&n)).as_deref(), Some("a-4.jpg"));
        assert_eq!(first_free_numbered("a", Some("jpg"), 1, |_| true).as_deref(), Some("a-1.jpg"), "`from` itself is tried");
        // the bound: below / at / above the last number tried
        let all_but = |last: u32| move |n: &str| n == numbered_name("a", None, last);
        assert_eq!(first_free_numbered_below("a", None, 2, 6, all_but(5)).as_deref(), Some("a-5"), "the last number below the bound");
        assert_eq!(first_free_numbered_below("a", None, 2, 6, all_but(6)), None, "the bound itself is not tried");
        assert_eq!(first_free_numbered_below("a", None, 2, 6, all_but(7)), None);
        assert_eq!(first_free_numbered_below("a", None, 6, 6, |_| true), None, "an empty range");
        assert_eq!(first_free_numbered_below("a", None, 2, 6, |_| false), None, "all taken");
        assert_eq!(NUMBERED_NAME_TRIES, 1_000_000);
        let last = NUMBERED_NAME_TRIES - 1;
        assert_eq!(first_free_numbered("a", None, 2, |n| n == numbered_name("a", None, last)).as_deref(), Some("a-999999"));
        assert_eq!(first_free_numbered("a", None, 2, |n| n == numbered_name("a", None, last + 1)), None);
    }

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lc-safe-file-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
        v.sort();
        v
    }

    /// The rule on real folders: gone = error (not found), present = synced; void [`sync_dir`] is the same with the
    /// answer dropped, so an injected failure fails [`try_sync_dir`] only.
    #[test]
    fn try_sync_dir_reports_a_missing_folder_and_the_injected_fault() {
        let d = temp("try-sync-dir");
        try_sync_dir(&d).unwrap();
        {
            let _fault = fail_dir_syncs();
            assert!(try_sync_dir(&d).is_err());
            sync_dir(&d);
        }
        try_sync_dir(&d).unwrap();
        fs::remove_dir_all(&d).unwrap();
        if cfg!(unix) {
            assert_eq!(try_sync_dir(&d).unwrap_err().kind(), io::ErrorKind::NotFound);
        }
    }

    /// A folder we can enter/write but not read can't be flushed: not an error (unverifiable; old `sync_dir` swallowed
    /// it too). Skipped where permission bits don't bind (root).
    #[cfg(unix)]
    #[test]
    fn a_folder_that_cannot_be_opened_for_lack_of_read_permission_is_not_an_error() {
        use std::os::unix::fs::PermissionsExt;
        let d = temp("write-only-dir");
        fs::set_permissions(&d, fs::Permissions::from_mode(0o300)).unwrap();
        let opens = File::open(&d).is_ok();
        let r = try_sync_dir(&d);
        fs::set_permissions(&d, fs::Permissions::from_mode(0o700)).unwrap();
        let _ = fs::remove_dir_all(&d);
        if opens {
            return; // root: the mode doesn't bind
        }
        r.unwrap();
    }

    /// [`NUMBERED_NAME_TRIES`] is the sole limit on clashing names tried: the name past the old hidden 100,000 cap is
    /// found.
    #[test]
    fn write_new_unique_tries_past_a_hundred_thousand_taken_names() {
        let d = temp("many-taken");
        let taken = d.join("a.bin");
        fs::write(&taken, b"x").unwrap();
        let free = d.join("b.bin");
        let mut c = std::iter::repeat_n(taken.clone(), 100_000).chain(std::iter::once(free.clone()));
        assert_eq!(write_new_unique(&mut c, b"new").unwrap(), free);
        assert_eq!(fs::read(&free).unwrap(), b"new");
        assert_eq!(fs::read(&taken).unwrap(), b"x");
        let _ = fs::remove_dir_all(&d);
    }

    /// A sidecar or a DNG on an SMB share mounted by macOS (issue #1407), where the full flush
    /// fails with ENOTSUP: the file and its folder are flushed with a plain `fsync` instead, and
    /// any other failure is still one.
    #[test]
    fn durable_writes_fall_back_to_fsync_without_a_full_flush() {
        let d = temp("no-full-flush");
        let before = plain_fsyncs_on_this_thread();
        {
            let _smb = full_sync_unsupported();
            write_atomic(&d.join("DSC_0001.xmp"), b"<x/>").unwrap();
        }
        // (Windows can't open a folder to flush it: NTFS journals the rename, `sync_dir`)
        let expected = if cfg!(windows) { 1 } else { 2 };
        assert_eq!(plain_fsyncs_on_this_thread() - before, expected, "the file and its folder");
        assert_eq!(names(&d), vec!["DSC_0001.xmp"]);
        let _ = fs::remove_dir_all(&d);
    }

    /// The durability order of every writer here (issue #134): the temp file's data is flushed BEFORE the rename (a
    /// rename that lands first leaves a zero-length or partial file after a power cut), the folder after it, and a
    /// recreatable output takes no sync at all. The sync counters can't see order; [`trace`] can. Verified to fail
    /// when the rename is moved before the data sync, or the folder sync before the rename.
    #[test]
    fn a_durable_write_syncs_the_file_then_renames_then_syncs_the_folder() {
        use trace::Step::{Publish, Rename, SyncDir, SyncTemp};
        let steps = |tag: &str, run: &dyn Fn(&Path)| {
            let d = temp(&format!("order-{tag}"));
            run(&d);
            let s = trace::under(&d);
            let _ = fs::remove_dir_all(&d);
            s
        };
        let atomic = [SyncTemp, Rename, SyncDir];
        assert_eq!(steps("atomic-new", &|d| write_atomic(&d.join("a.xmp"), b"x").unwrap()), atomic, "a new file");
        assert_eq!(
            steps("atomic-replace", &|d| {
                fs::write(d.join("a.xmp"), b"old").unwrap();
                write_atomic(&d.join("a.xmp"), b"x").unwrap();
            }),
            atomic,
            "a replace"
        );
        assert_eq!(
            steps("atomic-with", &|d| {
                let _len = write_atomic_with(&d.join("a.xmp"), &mut |w| w.write_all(b"x")).unwrap();
            }),
            atomic
        );
        assert_eq!(
            steps("verified", &|d| {
                fs::write(d.join("a.dng"), b"old").unwrap();
                replace_verified(&d.join("a.dng"), b"new").unwrap();
            }),
            atomic,
            "an original replaced after read-back"
        );
        assert_eq!(steps("new", &|d| write_new(&d.join("a.dng"), b"x").unwrap()), [SyncTemp, Publish, SyncDir], "a new file is linked into place");
        assert_eq!(steps("nosync", &|d| write_atomic_nosync(&d.join("a.jpg"), b"x").unwrap()), [Rename], "a recreatable output: no sync at all");
    }

    #[test]
    fn fallback_publish_never_replaces_a_file_that_appears_at_the_same_time() {
        let d = temp("nolink-race");
        let tmp = d.join(".tmp-new");
        let dest = d.join("IMG_1.dng");
        fs::write(&tmp, b"new").unwrap();
        let e = publish_new_by_rename(&tmp, &dest, &|| fs::write(&dest, b"other writer").unwrap()).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&dest).unwrap(), b"other writer");
        fs::remove_file(&dest).unwrap();
        publish_new_by_rename(&tmp, &dest, &|| {}).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"new");
        assert!(!tmp.exists());
        let _ = fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_goes_through_a_symlink_and_keeps_it() {
        let d = temp("symlink");
        let real_dir = d.join("real");
        fs::create_dir_all(&real_dir).unwrap();
        let real = real_dir.join("settings.json");
        fs::write(&real, b"old").unwrap();
        let link = d.join("settings.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        write_atomic(&link, b"new").unwrap();
        write_atomic_nosync(&link, b"newer").unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "the link was replaced by a file");
        assert_eq!(fs::read(&real).unwrap(), b"newer");
        // no temp files left beside either name
        assert_eq!(names(&d), vec!["real", "settings.json"]);
        assert_eq!(names(&real_dir), vec!["settings.json"]);
        // a dangling link and a link to a folder are refused, and left as they were
        let dangling = d.join("dangling");
        std::os::unix::fs::symlink(d.join("missing"), &dangling).unwrap();
        assert!(write_atomic(&dangling, b"x").is_err());
        assert!(fs::symlink_metadata(&dangling).unwrap().file_type().is_symlink());
        assert!(!d.join("missing").exists());
        let to_dir = d.join("to-dir");
        std::os::unix::fs::symlink(&real_dir, &to_dir).unwrap();
        assert!(write_atomic(&to_dir, b"x").is_err());
        assert!(fs::symlink_metadata(&to_dir).unwrap().file_type().is_symlink());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn atomic_write_replaces_and_leaves_no_temp() {
        let d = temp("replace");
        let p = d.join("out.jpg");
        write_atomic(&p, b"one").unwrap();
        write_atomic(&p, b"two two").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"two two");
        assert_eq!(names(&d), vec!["out.jpg"]);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_failure_mid_write_keeps_the_old_file() {
        let d = temp("midwrite");
        let p = d.join("photo.jpg");
        fs::write(&p, b"the original bytes").unwrap();
        {
            let _f = fail_writes_after(4);
            let e = write_atomic(&p, &[7u8; 10_000]).unwrap_err();
            assert!(e.to_string().contains("injected"), "{e}");
            assert!(write_new(&d.join("new.dng"), &[1u8; 100]).is_err());
        }
        assert_eq!(fs::read(&p).unwrap(), b"the original bytes", "the target is untouched");
        assert_eq!(names(&d), vec!["photo.jpg"], "no temp file and no partial new file");
        // a fill error aborts the same way
        let r = write_atomic_with(&p, &mut |w| {
            w.write_all(b"half")?;
            Err(io::Error::other("encoder failed"))
        });
        assert!(r.is_err());
        assert_eq!(fs::read(&p).unwrap(), b"the original bytes");
        assert_eq!(names(&d), vec!["photo.jpg"]);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn recreatable_outputs_are_atomic_without_a_sync() {
        let d = temp("nosync");
        let p = d.join("export.jpg");
        let before = syncs_on_this_thread();
        write_atomic_nosync(&p, b"one").unwrap();
        write_atomic_nosync(&p, b"two two").unwrap();
        assert_eq!(syncs_on_this_thread(), before, "no file or folder sync");
        assert_eq!(fs::read(&p).unwrap(), b"two two");
        assert_eq!(names(&d), vec!["export.jpg"], "no temp file left");
        // still atomic: a failure part-way leaves the previous file and no temp file
        {
            let _f = fail_writes_after(3);
            assert!(write_atomic_nosync(&p, &[9u8; 10_000]).is_err());
        }
        assert_eq!(fs::read(&p).unwrap(), b"two two");
        assert_eq!(names(&d), vec!["export.jpg"]);
        // the durable writers do sync (the file; the folder too where it can be opened)
        let before = syncs_on_this_thread();
        write_atomic(&p, b"three").unwrap();
        let mid = syncs_on_this_thread();
        assert!(mid > before);
        write_new(&d.join("new.dng"), b"dng").unwrap();
        assert!(syncs_on_this_thread() > mid);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn new_files_never_replace_anything() {
        let d = temp("new");
        let p = d.join("a.dng");
        fs::write(&p, b"keep").unwrap();
        assert_eq!(write_new(&p, b"other").unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&p).unwrap(), b"keep");
        let mut c = (1..).map(|k| if k == 1 { d.join("a.dng") } else { d.join(format!("a-{k}.dng")) });
        let got = write_new_unique(&mut c, b"fresh").unwrap();
        assert_eq!(got, d.join("a-2.dng"));
        assert_eq!(fs::read(&got).unwrap(), b"fresh");
        assert_eq!(names(&d), vec!["a-2.dng", "a.dng"], "the temp file is gone");
        let _ = fs::remove_dir_all(&d);
    }

    /// What a [`WriteProgress`] heard: (written, read back) chunks, and the syncs made inside its
    /// `flushing` and outside it.
    #[derive(Default)]
    struct Heard {
        wrote: std::sync::Mutex<Vec<usize>>,
        read_back: std::sync::Mutex<Vec<usize>>,
        synced_inside: Cell<u64>,
    }

    impl WriteProgress for Heard {
        fn wrote(&self, n: usize) {
            self.wrote.lock().unwrap().push(n);
        }
        fn read_back(&self, n: usize) {
            self.read_back.lock().unwrap().push(n);
        }
        fn flushing(&self, flush: &mut dyn FnMut() -> io::Result<()>) -> io::Result<()> {
            let before = syncs_on_this_thread();
            let r = flush();
            self.synced_inside.set(self.synced_inside.get() + syncs_on_this_thread() - before);
            r
        }
    }

    /// Progress hears every byte written and every byte read back, each as its own kind, never
    /// more than 4 MiB at a time (an empty file: nothing; a file of exactly 4 MiB, one write;
    /// 4 MiB + 1, two), and the temp file's sync runs inside its `flushing` (the folder's after
    /// the name is given doesn't).
    #[test]
    fn new_files_report_their_progress() {
        for len in [0usize, 1, PROGRESS_CHUNK - 1, PROGRESS_CHUNK, PROGRESS_CHUNK + 1, 2 * PROGRESS_CHUNK + 7] {
            let d = temp(&format!("progress-{len}"));
            let data: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            let heard = Heard::default();
            #[cfg_attr(not(unix), allow(unused_variables))]
            let syncs = syncs_on_this_thread();
            let got = write_new_unique_progress(&mut std::iter::once(d.join("a.dng")), &data, &heard).unwrap();
            assert_eq!(fs::read(&got).unwrap(), data);
            let (wrote, back) = (heard.wrote.into_inner().unwrap(), heard.read_back.into_inner().unwrap());
            assert_eq!((wrote.iter().sum::<usize>(), back.iter().sum::<usize>()), (len, len), "{len}: written and read back");
            assert!(wrote.iter().chain(&back).all(|&n| n > 0 && n <= PROGRESS_CHUNK), "{len}: {wrote:?} {back:?}");
            assert_eq!(wrote.len(), len.div_ceil(PROGRESS_CHUNK), "{len}: {wrote:?}");
            assert_eq!(heard.synced_inside.get(), 1, "{len}: the temp file's sync, through `flushing`");
            // Unix only: on Windows a directory cannot be opened, so there is no folder sync to
            // hear (`sync_dir` ignores the error; NTFS journals the rename itself).
            #[cfg(unix)]
            assert!(syncs_on_this_thread() - syncs > 1, "{len}: and the folder's, outside it");
            let _ = fs::remove_dir_all(&d);
        }
    }

    #[test]
    fn same_file_sees_a_hard_link_under_another_name() {
        let d = temp("same-link");
        let p = d.join("IMG_1.jpg");
        fs::write(&p, b"original").unwrap();
        let linked = d.join("linked.png");
        match fs::hard_link(&p, &linked) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => panic!("{}: {e}", linked.display()),
            // no hard links on this volume (FAT/exFAT, some shares), as in `publish_new`
            Err(e) => {
                let _ = fs::remove_dir_all(&d);
                lcc_testkit::skip!(System, "no hard links in {}: {e}", d.display());
                return;
            }
        }
        fs::write(d.join("copy.png"), b"original").unwrap();
        assert!(same_file(&p, &linked), "a hard link is the same file");
        assert!(same_file(&linked, &p));
        assert!(!same_file(&p, &d.join("copy.png")), "a copy with the same content and length is another file");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_files_names_are_counted() {
        let d = lcc_testkit::TempDir::new("safe-file-link-count");
        let (p, linked) = (d.path().join("IMG_1.jpg"), d.path().join("linked.jpg"));
        assert!(link_count(&p).is_err(), "nothing there to count");
        fs::write(&p, b"original").unwrap();
        assert_eq!(link_count(&p).unwrap(), 1);
        if let Err(e) = fs::hard_link(&p, &linked) {
            lcc_testkit::skip!(System, "no hard links on this volume: {e}");
            return;
        }
        assert_eq!((link_count(&p).unwrap(), link_count(&linked).unwrap()), (2, 2));
        fs::remove_file(&linked).unwrap();
        assert_eq!(link_count(&p).unwrap(), 1);
    }

    /// A file that was compared is told from what is at its name later: nothing, or another file, even one that says the
    /// same.
    #[test]
    fn a_compared_file_is_told_from_what_takes_its_name() {
        let d = lcc_testkit::TempDir::new("safe-file-is-at");
        let (p, moved) = (d.path().join("IMG_1.jpg"), d.path().join("moved.jpg"));
        assert!(open_same_content(&p, b"original", &NoProgress).is_err(), "nothing there to compare");
        fs::write(&p, b"original").unwrap();
        assert!(open_same_content(&p, b"0riginal", &NoProgress).unwrap().is_none());
        assert!(open_same_content(&p, b"original, and more", &NoProgress).unwrap().is_none());
        let file = open_same_content(&p, b"original", &NoProgress).unwrap().unwrap();
        assert!(is_at(&file, &p).unwrap());
        fs::rename(&p, &moved).unwrap();
        assert!(!is_at(&file, &p).unwrap() && is_at(&file, &moved).unwrap());
        fs::write(&p, b"original").unwrap();
        assert!(!is_at(&file, &p).unwrap(), "a copy that took the name");
        assert!(!is_at(&file, d.path()).unwrap(), "a folder");
    }

    /// Another user's file is not replaced by one of our own, and nothing is left beside it.
    #[test]
    fn a_file_whose_owner_can_not_be_kept_is_not_replaced() {
        let d = lcc_testkit::TempDir::new("safe-file-foreign");
        let p = d.path().join("IMG_1.jpg");
        fs::write(&p, b"old").unwrap();
        {
            let _foreign = foreign_owner();
            assert!(!replace_verified_same_owner_if(&p, b"new", &NoProgress, &mut |_| Ok(true)).unwrap());
        }
        assert_eq!((fs::read(&p).unwrap(), names(d.path())), (b"old".to_vec(), vec!["IMG_1.jpg".to_string()]));
        assert!(replace_verified_same_owner_if(&p, b"new", &NoProgress, &mut |_| Ok(true)).unwrap());
        assert_eq!((fs::read(&p).unwrap(), names(d.path())), (b"new".to_vec(), vec!["IMG_1.jpg".to_string()]));
    }

    /// Asking whether the owner would be kept changes nothing and leaves nothing beside the file.
    #[test]
    fn asking_about_the_owner_changes_nothing() {
        let d = lcc_testkit::TempDir::new("safe-file-would-keep");
        let p = d.path().join("IMG_1.jpg");
        fs::write(&p, b"old").unwrap();
        assert!(would_keep_owner(&p).unwrap());
        {
            let _foreign = foreign_owner();
            assert!(!would_keep_owner(&p).unwrap());
        }
        assert_eq!((fs::read(&p).unwrap(), names(d.path())), (b"old".to_vec(), vec!["IMG_1.jpg".to_string()]));
    }

    /// The owner is the new file's own after `chown`, whatever the call answered.
    #[cfg(unix)]
    #[test]
    fn a_replace_whose_new_file_does_not_get_the_owner_is_not_made() {
        let d = lcc_testkit::TempDir::new("safe-file-chown");
        let p = d.path().join("IMG_1.jpg");
        fs::write(&p, b"old").unwrap();
        for fault in [ChownFault::Refused, ChownFault::Ignored] {
            CHOWN_FAULT.with(|c| c.set(Some(fault)));
            let replaced = replace_verified_same_owner_if(&p, b"new", &NoProgress, &mut |_| Ok(true));
            CHOWN_FAULT.with(|c| c.set(None));
            assert!(!replaced.unwrap(), "{fault:?}");
            assert_eq!((fs::read(&p).unwrap(), names(d.path())), (b"old".to_vec(), vec!["IMG_1.jpg".to_string()]), "{fault:?}");
        }
    }

    /// Where a new file has to be asked, it is made beside the file and taken away again, whatever the answer is.
    #[cfg(unix)]
    #[test]
    fn the_file_made_to_ask_about_the_owner_is_taken_away() {
        use std::os::unix::fs::PermissionsExt;
        let d = lcc_testkit::TempDir::new("safe-file-probe");
        let p = d.path().join("IMG_1.jpg");
        fs::write(&p, b"old").unwrap();
        let only_the_file = (b"old".to_vec(), vec!["IMG_1.jpg".to_string()]);
        let ask = |fault: Option<ChownFault>| {
            PROBE_OWN.with(|c| c.set(true));
            CHOWN_FAULT.with(|c| c.set(fault));
            let kept = would_keep_owner(&p);
            CHOWN_FAULT.with(|c| c.set(None));
            PROBE_OWN.with(|c| c.set(false));
            kept
        };
        for (fault, kept) in [(None, true), (Some(ChownFault::Refused), false), (Some(ChownFault::Ignored), false)] {
            assert_eq!(ask(fault).unwrap(), kept, "{fault:?}");
            assert_eq!((fs::read(&p).unwrap(), names(d.path())), only_the_file, "{fault:?}");
        }
        // a folder no file can be made in gives no answer (root writes into any folder)
        if !rustix::process::geteuid().is_root() {
            fs::set_permissions(d.path(), fs::Permissions::from_mode(0o500)).unwrap();
            let kept = ask(None);
            fs::set_permissions(d.path(), fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!(kept.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
            assert_eq!((fs::read(&p).unwrap(), names(d.path())), only_the_file);
        }
        // one that can't be taken away is an error that names it
        FAIL_TEMP_REMOVAL.with(|c| c.set(true));
        let kept = ask(Some(ChownFault::Refused));
        FAIL_TEMP_REMOVAL.with(|c| c.set(false));
        let left: Vec<_> = names(d.path()).into_iter().filter(|name| name != "IMG_1.jpg").collect();
        assert_eq!(left.len(), 1, "{left:?}");
        let said = kept.unwrap_err().to_string();
        assert!(said.contains(left[0].as_str()), "{said}");
    }

    #[test]
    fn same_file_sees_through_other_spellings() {
        let d = temp("same");
        let p = d.join("x.jpg");
        fs::write(&p, b"x").unwrap();
        fs::write(d.join("y.jpg"), b"x").unwrap();
        fs::create_dir_all(d.join("sub")).unwrap();
        assert!(same_file(&p, &d.join("sub/../x.jpg")));
        assert!(!same_file(&p, &d.join("y.jpg")));
        assert!(!same_file(&p, &d.join("missing.jpg")));
        let _ = fs::remove_dir_all(&d);
    }

    /// What can't be a link (Windows test runs can't make one): a folder at the name is refused, a
    /// missing file is `NotFound`, and `open_or_create` makes the file once and then opens it.
    #[test]
    fn opening_in_place_takes_regular_files_only() {
        let d = temp("in-place");
        let f = d.join("catalog.log");
        assert_eq!(read_no_follow_max(&f, 1 << 20).unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(open_existing(&f, OpenOptions::new().append(true)).unwrap_err().kind(), io::ErrorKind::NotFound);
        open_or_create(&f, OpenOptions::new().append(true)).unwrap().write_all(b"a").unwrap();
        open_or_create(&f, OpenOptions::new().append(true)).unwrap().write_all(b"b").unwrap();
        assert_eq!(read_no_follow_max(&f, 1 << 20).unwrap(), b"ab");
        fs::create_dir(d.join("sub")).unwrap();
        for r in
            [read_no_follow_max(&d.join("sub"), 1 << 20).map(|_| ()), open_or_create(&d.join("sub"), OpenOptions::new().append(true)).map(|_| ())]
        {
            assert_eq!(r.unwrap_err().kind(), io::ErrorKind::InvalidInput);
        }
        let _ = fs::remove_dir_all(&d);
    }

    /// Links planted in a library folder are never written, cut or read through (issue #2122):
    /// the lock owner note, the lock itself, `catalog.log` (appended to and cut back by the
    /// journal) and `prefs.json` (read, and copied aside when damaged). Each target keeps its bytes.
    #[cfg(unix)]
    #[test]
    fn links_in_a_library_folder_are_never_followed() {
        use crate::store::{FsStore, Store};
        use std::os::unix::fs::symlink;
        let d = temp("library-links");
        let outside = temp("library-links-outside");
        let victim = |name: &str| {
            let v = outside.join(name);
            fs::write(
                &v, b"keep
",
            )
            .unwrap();
            v
        };
        let owner = victim("owner");
        symlink(&owner, d.join(crate::lock::OWNER)).unwrap();
        {
            let lock = crate::lock::LibraryLock::acquire(&d, "test").unwrap();
            assert!(lock.held());
            assert!(!fs::symlink_metadata(d.join(crate::lock::OWNER)).unwrap().file_type().is_symlink(), "the link was replaced by the note");
        }
        assert_eq!(
            fs::read(&owner).unwrap(),
            b"keep
"
        );

        // a lock file linked elsewhere is not created or locked there: the library opens unprotected
        let d2 = temp("library-links-lock");
        let missing = outside.join("created-by-lock");
        symlink(&missing, d2.join(crate::lock::LOCK)).unwrap();
        assert!(!crate::lock::LibraryLock::acquire(&d2, "test").unwrap().held());
        assert!(!missing.exists(), "nothing was created through the link");

        let log = victim("log");
        symlink(&log, d.join("catalog.log")).unwrap();
        let prefs = victim("prefs");
        symlink(&prefs, d.join("prefs.json")).unwrap();
        let mut store = FsStore::open(&d).unwrap();
        assert!(store.truncate("catalog.log", 0).is_err());
        assert!(
            store
                .append(
                    "catalog.log",
                    b"[1]
"
                )
                .is_err()
        );
        assert!(store.read("catalog.log").is_err());
        assert!(store.read("prefs.json").is_err(), "refused: a damaged prefs.json is copied aside");
        assert_eq!(
            (fs::read(&log).unwrap(), fs::read(&prefs).unwrap()),
            (
                b"keep
"
                .to_vec(),
                b"keep
"
                .to_vec()
            )
        );
        // the journal refuses the library rather than cutting the log's target back
        assert!(crate::journal::Journal::open(Box::new(FsStore::open(&d).unwrap())).is_err());
        assert_eq!(
            fs::read(&log).unwrap(),
            b"keep
"
        );
        for dir in [&d, &d2, &outside] {
            let _ = fs::remove_dir_all(dir);
        }
    }

    /// Issue #2552: only a regular file is opened in place. A link (even to a regular file), a
    /// folder, a FIFO or a device at the name is refused without being opened, and a missing file
    /// is `None` until `open_or_create_regular` makes it.
    #[cfg(unix)]
    #[test]
    fn only_regular_files_are_opened_in_place() {
        let d = temp("regular");
        let p = d.join("catalog.log");
        assert!(open_regular(&p, OpenOptions::new().read(true)).unwrap().is_none());
        assert!(open_or_create_regular(&p, OpenOptions::new().append(true)).unwrap().1, "a missing file is made");
        assert!(!open_or_create_regular(&p, OpenOptions::new().append(true)).unwrap().1, "an existing one is opened");
        assert!(open_regular(&p, OpenOptions::new().read(true)).unwrap().is_some());
        std::os::unix::fs::symlink(&p, d.join("link.log")).unwrap();
        fs::create_dir_all(d.join("folder.log")).unwrap();
        let fifo = d.join("fifo.log");
        assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
        for refused in [d.join("link.log"), d.join("folder.log"), fifo, PathBuf::from("/dev/null")] {
            let e = open_regular(&refused, OpenOptions::new().read(true)).unwrap_err();
            assert!(e.to_string().contains("is a link or not a regular file"), "{}: {e}", refused.display());
            assert!(open_or_create_regular(&refused, OpenOptions::new().append(true)).is_err(), "{}", refused.display());
        }
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_zero_file_index_is_not_a_file_identity() {
        assert!(same_file_id((7, 42), (7, 42)));
        assert!(!same_file_id((7, 42), (7, 43)));
        assert!(!same_file_id((7, 42), (8, 42)));
        assert!(!same_file_id((7, 0), (7, 0)), "two files on a volume that reports index 0 are not the same file");
        assert!(!same_file_id((0, 0), (0, 0)));
    }
}

/// A file that replaces an original ([`replace_verified`]) or adds one ([`write_new`]) must read back as written
/// before it takes the name; [`write_atomic`] (catalog files, sidecars) has no such check.
#[cfg(test)]
mod read_back_tests {
    use super::*;

    fn scratch(tag: &str) -> lcc_testkit::TempDir {
        lcc_testkit::TempDir::new(&format!("safe-file-read-back-{tag}"))
    }

    /// The names in `dir`, sorted.
    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    #[test]
    fn an_original_is_replaced_by_a_file_that_reads_back_as_written() {
        let d = scratch("ok");
        let p = d.path().join("IMG_1.dng");
        fs::write(&p, b"the original").unwrap();
        replace_verified(&p, b"the new file").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"the new file");
        assert_eq!(names(d.path()), ["IMG_1.dng"], "no temp file left");
    }

    /// The caller's "still what I read" check runs after the new file is written and read back, right before the
    /// rename, and decides: a changed file is left as it is now, a vanished one is not recreated, and neither keeps
    /// a temp file.
    #[test]
    fn an_original_is_replaced_only_while_the_caller_says_it_is_unchanged() {
        let d = scratch("unchanged");
        let p = d.path().join("IMG_1.dng");
        fs::write(&p, b"the original").unwrap();
        let mut asked = Vec::new();
        let e = replace_verified_if(&p, b"the new file", &mut |at| {
            asked.push(at.to_path_buf());
            fs::write(at, b"another program's").map(|()| false)
        })
        .unwrap_err();
        assert!(e.to_string().contains("changed"), "{e}");
        assert_eq!(asked, vec![p.clone()], "asked once, about the file itself");
        assert_eq!(fs::read(&p).unwrap(), b"another program's");
        assert_eq!(names(d.path()), ["IMG_1.dng"], "no temp file left");

        let e = replace_verified_if(&p, b"the new file", &mut |at| fs::remove_file(at).and_then(|()| fs::metadata(at)).map(|_| true)).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::NotFound, "{e}");
        assert!(names(d.path()).is_empty(), "not recreated, no temp file left");

        fs::write(&p, b"the original").unwrap();
        replace_verified_if(&p, b"the new file", &mut |at| same_content_as(at, b"the original")).unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"the new file");
    }

    #[test]
    fn an_original_is_left_as_it_was_when_its_replacement_reads_back_different() {
        let d = scratch("spoiled");
        let p = d.path().join("IMG_1.dng");
        fs::write(&p, b"the original").unwrap();
        let e = {
            let _spoil = spoil_written_files();
            replace_verified(&p, b"the new file").expect_err("refused")
        };
        assert!(e.to_string().contains("read back different") && e.to_string().contains("left as it was"), "{e}");
        assert_eq!(fs::read(&p).unwrap(), b"the original");
        assert_eq!(names(d.path()), ["IMG_1.dng"], "the temp file is removed");
    }

    /// Stops the write after `left` chunks, written or read.
    struct Stops {
        left: std::cell::Cell<usize>,
        heard: std::cell::Cell<usize>,
    }

    impl Stops {
        fn chunk(&self) {
            self.left.set(self.left.get().saturating_sub(1));
            self.heard.set(self.heard.get() + 1);
        }
    }

    impl WriteProgress for Stops {
        fn wrote(&self, _: usize) {
            self.chunk();
        }
        fn read_back(&self, _: usize) {
            self.chunk();
        }
        fn flushing(&self, flush: &mut dyn FnMut() -> io::Result<()>) -> io::Result<()> {
            flush()
        }
        fn stopped(&self) -> bool {
            self.left.get() == 0
        }
    }

    /// A write nobody wants any more ends at the next chunk, while the new file is written, read back, or the old one
    /// compared: the original stays, and no temp file does.
    #[test]
    fn a_stopped_write_ends_soon_and_leaves_no_temp_file() {
        let d = scratch("stopped");
        let p = d.path().join("IMG_1.jpg");
        let data = vec![7u8; 3 * REPLACE_CHUNK];
        let old = vec![5u8; 3 * REPLACE_CHUNK];
        fs::write(&p, &old).unwrap();
        // (three chunks are written, then at least three are read back)
        for (after, asked) in [(1, false), (3, false), (4, false), (usize::MAX, true)] {
            let stops = Stops { left: std::cell::Cell::new(after), heard: Default::default() };
            let mut compared = false;
            let e = replace_verified_same_owner_if(&p, &data, &stops, &mut |at| {
                compared = true;
                stops.left.set(1);
                stops.heard.set(0);
                open_same_content(at, &old, &stops).map(|file| file.is_some())
            })
            .unwrap_err();
            assert!(e.to_string().contains("stopped"), "{after}: {e}");
            assert_eq!((stops.heard.get(), compared), (if asked { 1 } else { after }, asked), "{after}");
            assert_eq!(names(d.path()), ["IMG_1.jpg"], "{after}");
            assert!(fs::read(&p).unwrap() == old, "{after}: the original stays");
        }
    }

    /// Issue #134 point 4: a new file that replaces a raw (Convert / Copy as DNG) is read back too.
    #[test]
    fn a_new_file_that_reads_back_different_is_not_published() {
        let d = scratch("new");
        let p = d.path().join("IMG_1.dng");
        let e = {
            let _spoil = spoil_written_files();
            write_new(&p, b"converted").expect_err("refused")
        };
        assert!(e.to_string().contains("reads back different"), "{e}");
        assert!(names(d.path()).is_empty(), "neither the file nor its temp file is left");
    }

    #[test]
    fn a_folder_or_a_dangling_link_is_never_replaced() {
        let d = scratch("targets");
        let folder = d.path().join("dir.dng");
        fs::create_dir(&folder).unwrap();
        assert!(replace_verified(&folder, b"x").is_err());
        assert!(folder.is_dir());
        #[cfg(unix)]
        {
            let link = d.path().join("gone.dng");
            std::os::unix::fs::symlink(d.path().join("nowhere"), &link).unwrap();
            assert!(replace_verified(&link, b"x").is_err());
            assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "the link is kept");
        }
    }
}

/// A replaced file keeps its permission bits (Unix): a sidecar or original the user made private (0600) or
/// read-only (0444) stays so after a save or an Update DNG. What is not kept, by design or for now, is pinned here.
#[cfg(test)]
#[cfg(unix)]
mod mode_tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    fn mode(p: &Path) -> u32 {
        fs::metadata(p).unwrap().permissions().mode() & 0o7777
    }

    fn file(d: &lcc_testkit::TempDir, mode: u32) -> PathBuf {
        let p = d.path().join("IMG_1.xmp");
        fs::write(&p, b"old").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(mode)).unwrap();
        p
    }

    #[test]
    fn a_replaced_file_keeps_its_permission_bits() {
        let d = lcc_testkit::TempDir::new("safe-file-mode");
        for m in [0o600, 0o640, 0o644, 0o664, 0o444, 0o400] {
            let p = file(&d, m);
            write_atomic(&p, b"new").unwrap();
            assert_eq!((fs::read(&p).unwrap(), mode(&p)), (b"new".to_vec(), m), "write_atomic, {m:o}");
            fs::set_permissions(&p, fs::Permissions::from_mode(0o600)).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(m)).unwrap();
            replace_verified(&p, b"newer").unwrap();
            assert_eq!(mode(&p), m, "replace_verified, {m:o}");
            write_atomic_nosync(&p, b"newest").unwrap();
            assert_eq!(mode(&p), m, "write_atomic_nosync, {m:o}");
            fs::set_permissions(&p, fs::Permissions::from_mode(0o600)).unwrap();
            fs::remove_file(&p).unwrap();
        }
    }

    /// A file of another group its user is in: a new file gets the folder's or the user's own group, and is given the
    /// old one's.
    #[test]
    fn a_replace_that_keeps_the_owner_keeps_the_group() {
        let d = lcc_testkit::TempDir::new("safe-file-group");
        let p = file(&d, 0o640);
        let gid = |p: &Path| fs::metadata(p).unwrap().gid();
        let usual = gid(&p);
        let mine = std::process::Command::new("id").arg("-G").output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
        let gives = |g: &u32| *g != usual && std::os::unix::fs::chown(&p, None, Some(*g)).is_ok() && gid(&p) == *g;
        let Some(group) = mine.split_whitespace().filter_map(|g| g.parse::<u32>().ok()).find(gives) else {
            lcc_testkit::skip!(System, "the user is in one group only, or this volume keeps none");
            return;
        };
        assert!(replace_verified_same_owner_if(&p, b"new", &NoProgress, &mut |_| Ok(true)).unwrap());
        assert_eq!((fs::read(&p).unwrap(), gid(&p), mode(&p)), (b"new".to_vec(), group, 0o640));
        // (what the plain replace makes of it)
        replace_verified(&p, b"newer").unwrap();
        assert_eq!(gid(&p), usual);
    }

    /// Only the permission bits: set-user-ID, set-group-ID and sticky are not carried to the new file (it may
    /// belong to whoever replaced it).
    #[test]
    fn the_special_bits_are_not_carried_over() {
        let d = lcc_testkit::TempDir::new("safe-file-mode-special");
        let p = file(&d, 0o644);
        if fs::set_permissions(&p, fs::Permissions::from_mode(0o4755)).is_err() || mode(&p) != 0o4755 {
            lcc_testkit::skip!(System, "can't set the set-user-ID bit here");
        }
        write_atomic(&p, b"new").unwrap();
        assert_eq!(mode(&p), 0o755);
    }

    /// A file that is created (nothing to keep) gets the usual mode, whatever the folder holds.
    #[test]
    fn a_new_file_gets_the_usual_mode() {
        let d = lcc_testkit::TempDir::new("safe-file-mode-new");
        let _private = file(&d, 0o600);
        let p = d.path().join("IMG_2.xmp");
        write_atomic(&p, b"new").unwrap();
        assert_ne!(mode(&p), 0o600, "not the mode of another file");
    }

    #[test]
    fn a_secret_is_written_private_through_a_link_and_leaves_no_temp_file() {
        let d = lcc_testkit::TempDir::new("safe-file-private");
        let real = file(&d, 0o644);
        let link = d.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        write_atomic_private(&link, b"secret").unwrap();
        assert_eq!((fs::read(&real).unwrap(), mode(&real)), (b"secret".to_vec(), 0o600));
        assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "written through, not replaced");
        let new = d.path().join("new");
        write_atomic_private(&new, b"secret").unwrap();
        assert_eq!(mode(&new), 0o600);
        // a write that can't land leaves nothing behind
        let folder = d.path().join("folder");
        fs::create_dir(&folder).unwrap();
        let before = fs::read_dir(&d).unwrap().count();
        assert!(write_atomic_private(&folder, b"secret").is_err());
        assert_eq!(fs::read_dir(&d).unwrap().count(), before);
    }

    /// Pinned as it is: a replace is a new file renamed over the old one, so a hard link to the old one keeps the
    /// old content (the name that was saved to gets the new one). Writing in place would keep the link but lose
    /// the all-or-nothing replace.
    #[test]
    fn a_hard_link_keeps_the_old_content() {
        let d = lcc_testkit::TempDir::new("safe-file-hard-link");
        let p = file(&d, 0o644);
        let link = d.path().join("link.xmp");
        if fs::hard_link(&p, &link).is_err() {
            lcc_testkit::skip!(System, "no hard links on this volume");
        }
        write_atomic(&p, b"new").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"new");
        assert_eq!(fs::read(&link).unwrap(), b"old");
        assert_ne!(fs::metadata(&p).unwrap().ino(), fs::metadata(&link).unwrap().ino());
    }

    /// Issue #1638 entry 10: a replaced file keeps its extended attributes (a Finder tag, a comment), through a
    /// sidecar save and an Update DNG's verified replace alike; a file without any gets none.
    #[cfg(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "ios"))]
    #[test]
    fn a_replaced_file_keeps_its_extended_attributes() {
        let d = lcc_testkit::TempDir::new("safe-file-xattr");
        let p = file(&d, 0o644);
        let (tag, comment) = ("user.app-test.tag", "user.app-test.comment");
        if rustix::fs::setxattr(&p, tag, b"Red", rustix::fs::XattrFlags::empty()).is_err() {
            lcc_testkit::skip!(System, "no user extended attributes on this volume");
        }
        // a read-only original (0444, 0400) keeps them too: they are copied before the new file is made read-only
        for m in [0o444, 0o400] {
            let ro = d.path().join(format!("readonly-{m:o}.xmp"));
            fs::write(&ro, b"old").unwrap();
            rustix::fs::setxattr(&ro, tag, b"Blue", rustix::fs::XattrFlags::empty()).unwrap();
            fs::set_permissions(&ro, fs::Permissions::from_mode(m)).unwrap();
            write_atomic(&ro, b"new").unwrap();
            let mut buf = [0u8; 16];
            let got = rustix::fs::getxattr(&ro, tag, &mut buf[..]).ok().map(|n| buf[..n].to_vec());
            assert_eq!((fs::read(&ro).unwrap(), mode(&ro), got), (b"new".to_vec(), m, Some(b"Blue".to_vec())), "read-only {m:o}");
        }
        rustix::fs::setxattr(&p, comment, &[0xffu8, 0, 1][..], rustix::fs::XattrFlags::empty()).unwrap();
        let read = |p: &Path, name: &str| {
            let mut buf = [0u8; 16];
            rustix::fs::getxattr(p, name, &mut buf[..]).ok().map(|n| buf[..n].to_vec())
        };
        write_atomic(&p, b"new").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"new");
        assert_eq!((read(&p, tag), read(&p, comment)), (Some(b"Red".to_vec()), Some(vec![0xff, 0, 1])));
        replace_verified(&p, b"newer").unwrap();
        assert_eq!(read(&p, tag), Some(b"Red".to_vec()), "a verified replace keeps it too");
        let plain = d.path().join("plain.xmp");
        fs::write(&plain, b"old").unwrap();
        write_atomic(&plain, b"new").unwrap();
        assert_eq!(read(&plain, tag), None);
    }
}

#[cfg(all(test, unix))]
mod tests_streamed {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    /// The writers of a streamed file behave as the byte writers do: a new file only under a free name, a replacement
    /// through a link and with the replaced file's permissions, and no temp file left after a failure.
    #[test]
    fn streamed_writes_behave_as_the_byte_writers_do() {
        let d = lcc_testkit::TempDir::new("safe-file-streamed");
        let real = d.path().join("real.bin");
        fs::write(&real, b"old").unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o600)).unwrap();
        let link = d.path().join("link.bin");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        write_atomic_nosync_with(&link, &mut |w| w.write_all(b"new")).unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "written through the link");
        assert_eq!((fs::read(&real).unwrap(), fs::metadata(&real).unwrap().permissions().mode() & 0o777), (b"new".to_vec(), 0o600));
        let e = write_new_nosync_with(&real, &mut |w| w.write_all(b"other")).unwrap_err();
        assert_eq!((e.kind(), fs::read(&real).unwrap()), (io::ErrorKind::AlreadyExists, b"new".to_vec()));
        let fresh = d.path().join("fresh.bin");
        for publish in [write_atomic_nosync_with, write_new_nosync_with] {
            let e = publish(&fresh, &mut |_| Err(io::Error::other("the source went away"))).unwrap_err();
            assert_eq!(e.to_string(), "the source went away");
        }
        assert_eq!(fs::read_dir(d.path()).unwrap().count(), 2, "no file and no temp file is left");
    }

    /// A temp file that can't be removed after a failed write is named in the error.
    #[test]
    fn a_temp_file_that_stays_is_named() {
        let d = lcc_testkit::TempDir::new("safe-file-leftover");
        let folder = d.path().join("locked");
        fs::create_dir(&folder).unwrap();
        for publish in [write_atomic_nosync_with, write_new_nosync_with] {
            let lock = folder.clone();
            let e = publish(&folder.join("big.bin"), &mut |_| {
                fs::set_permissions(&lock, fs::Permissions::from_mode(0o500))?;
                Err(io::Error::new(io::ErrorKind::AlreadyExists, "the copy failed"))
            });
            fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
            let e = e.unwrap_err();
            let left: Vec<_> = fs::read_dir(&folder).unwrap().flatten().map(|f| f.path()).collect();
            // (a user who may write anywhere removes it, and the error is the write's alone)
            if let [temp] = left.as_slice() {
                let message = e.to_string();
                assert!(message.starts_with("the copy failed") && message.contains(&temp.display().to_string()), "{message}");
                assert_ne!(e.kind(), io::ErrorKind::AlreadyExists, "not to be read as a taken name");
                fs::remove_file(temp).unwrap();
            } else {
                assert_eq!(e.to_string(), "the copy failed");
            }
        }
    }
}

/// What stays beside a user's file when a write does not finish as it should.
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests_leftovers {
    use super::*;

    /// While it lives, no temp file can be removed on this thread.
    struct Stuck;

    impl Stuck {
        fn new() -> Stuck {
            FAIL_TEMP_REMOVAL.with(|c| c.set(true));
            Stuck
        }
    }

    impl Drop for Stuck {
        fn drop(&mut self) {
            FAIL_TEMP_REMOVAL.with(|c| c.set(false));
        }
    }

    fn temps(dir: &Path) -> Vec<PathBuf> {
        fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).filter(|p| p.extension().is_some_and(|x| x == "tmp")).collect()
    }

    fn named(e: &io::Error, dir: &Path) {
        let left = temps(dir);
        assert_eq!(left.len(), 1, "{left:?}");
        let name = left[0].file_name().unwrap().to_string_lossy().into_owned();
        assert!(e.to_string().contains(&name), "the error does not name {name}: {e}");
    }

    #[test]
    fn a_copy_that_stays_beside_the_original_is_named() {
        let file = |name: &str| {
            let d = lcc_testkit::TempDir::new(name);
            let p = d.path().join("IMG_1.jpg");
            fs::write(&p, b"old").unwrap();
            (d, p)
        };
        let _stuck = Stuck::new();
        // refused right before the rename
        let (d, p) = file("safe-file-left-changed");
        let e = replace_verified_if(&p, b"the new file", &mut |_| Ok(false)).unwrap_err();
        named(&e, d.path());
        // read back different
        let (d, p) = file("safe-file-left-spoiled");
        let e = {
            let _spoil = spoil_written_files();
            replace_verified(&p, b"the new file").unwrap_err()
        };
        named(&e, d.path());
        // an owner that can't be kept (only Unix looks)
        #[cfg(unix)]
        {
            let (d, p) = file("safe-file-left-foreign");
            let _foreign = foreign_owner();
            let e = replace_verified_same_owner_if(&p, b"the new file", &NoProgress, &mut |_| Ok(true)).unwrap_err();
            named(&e, d.path());
            assert_eq!(fs::read(&p).unwrap(), b"old");
        }
        // no free name for a new file
        let (d, p) = file("safe-file-left-taken");
        let e = write_new(&p, b"the new file").unwrap_err();
        named(&e, d.path());
    }

    #[test]
    fn a_length_that_differs_is_another_file_whatever_the_index_says() {
        assert_eq!(same_by_index((3, 3), (1, 7), (1, 7)), Some(true));
        assert_eq!(same_by_index((3, 4), (1, 7), (1, 7)), Some(false), "ReFS gives two files one 64-bit index");
        assert_eq!(same_by_index((4, 3), (1, 7), (1, 7)), Some(false));
        assert_eq!(same_by_index((3, 3), (1, 7), (1, 8)), Some(false));
        assert_eq!(same_by_index((3, 3), (1, 7), (2, 7)), Some(false), "another volume");
        assert_eq!(same_by_index((3, 3), (1, 0), (1, 0)), None, "no numbers: the caller looks at the times");
        assert_eq!(same_by_index((3, 3), (1, 7), (1, 0)), None);
    }

    /// The new bytes are no more readable than the file they replace, also while they are being written.
    #[cfg(unix)]
    #[test]
    fn the_copy_of_a_private_file_is_private_while_it_is_written() {
        use std::os::unix::fs::PermissionsExt;
        struct Watch<'a> {
            dir: &'a Path,
            modes: std::cell::RefCell<Vec<u32>>,
        }
        impl WriteProgress for Watch<'_> {
            fn wrote(&self, _: usize) {
                self.modes.borrow_mut().extend(temps(self.dir).iter().map(|t| fs::metadata(t).unwrap().permissions().mode() & 0o777));
            }
            fn read_back(&self, _: usize) {}
            fn flushing(&self, flush: &mut dyn FnMut() -> io::Result<()>) -> io::Result<()> {
                flush()
            }
        }
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let d = lcc_testkit::TempDir::new("safe-file-private-temp");
        let p = d.path().join("IMG_1.jpg");
        fs::write(&p, b"old").unwrap();
        for was in [0o600, 0o644, 0o444] {
            fs::set_permissions(&p, fs::Permissions::from_mode(was)).unwrap();
            let watch = Watch { dir: d.path(), modes: Default::default() };
            assert!(replace_verified_same_owner_if(&p, b"the new file", &watch, &mut |_| Ok(true)).unwrap());
            assert_eq!(*watch.modes.borrow(), [0o600], "while written over a file of mode {was:o}");
            assert_eq!(mode(&p), was, "afterwards");

            // the other replacing writer
            let mut seen = Vec::new();
            write_atomic_with(&p, &mut |w| {
                seen.extend(temps(d.path()).iter().map(|t| mode(t)));
                w.write_all(b"newer")
            })
            .unwrap();
            assert_eq!(seen, [0o600], "while written over a file of mode {was:o}");
            assert_eq!(mode(&p), was, "afterwards");
        }
        // a new file gets the usual mode, not a private one
        let (usual, new) = (d.path().join("usual"), d.path().join("new"));
        File::create(&usual).unwrap();
        write_atomic(&new, b"x").unwrap();
        assert_eq!(mode(&new), mode(&usual));
    }
}
