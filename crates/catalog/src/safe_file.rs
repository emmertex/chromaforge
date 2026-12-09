//! Crash-safe writes of user-visible files: exports, renders, DNG conversions, smart previews and
//! XMP sidecars all go through here (the catalog's own files use [`crate::store::FsStore`]).
//!
//! **Write policy** (issue #134): what can't be recreated — originals, XMP sidecars, the catalog,
//! settings, DNGs that replace raws, smart previews (the only stand-in while an original is
//! offline), an edit copy that becomes a library photo — is written **durably**: synced to disk
//! before it counts as written. What can always be made again from the originals — exports,
//! renders, screenshots, merge previews — is written **atomically** only: a half-written file
//! never replaces a good one, but there is no per-file sync (on a USB drive or a NAS that sync
//! dominates a large export).
//!
//! - [`write_atomic`] replaces a file so that after a crash, a full disk or an unplugged drive
//!   either the old or the complete new content is there — never a truncated mix. The content
//!   goes to a new temp file in the same folder (unique name, `create_new`), is synced to disk and
//!   renamed over the target; then the folder is synced (POSIX). Any failure removes the temp
//!   file and leaves the target as it was. The new file keeps the replaced one's permission bits
//!   (Unix); see `keep_mode` for what it doesn't keep.
//! - [`write_atomic_nosync`] is the same temp file + rename without the two syncs, for
//!   recreatable outputs only: a failed write still removes the temp file and leaves the target as
//!   it was, but after a power cut the new file may be lost (on some file systems left empty) —
//!   it is then simply exported again.
//! - [`write_new`] / [`write_new_unique`] write a file that must not exist yet: the same temp file
//!   and sync, plus a read-back check, and the file then appears under its final name **without
//!   replacing anything** (a hard link, which fails on a taken name; where the volume has no hard
//!   links, an exclusive create that claims the name, then a rename over that placeholder).
//! - [`same_file`] tells whether two paths name the same file on disk (device + inode on Unix,
//!   volume serial number + file index on Windows,
//!   resolved paths elsewhere), for "is this target an original?" checks.
//! - [`open_regular`] / [`open_or_create_regular`] open a library file in place (to read, append
//!   or cut it), never through a link planted at its name, nor a FIFO or a device (issue #2552).
//!   The replacing writes above are safe already: a rename replaces a link, it doesn't follow it.
//! - [`open_existing`], [`open_or_create`] and [`read_no_follow`] open a file in place (to append,
//!   cut or read it) **never through a link** planted at its name, nor a FIFO or a device: a
//!   library or photo folder may be shared, synced or unpacked from an archive, and a link there
//!   would have the write land in, or the read copy, a file elsewhere (issue #2122). The replacing
//!   writes above are safe already: a rename replaces a link, it doesn't follow it.
//! - [`sync_file`] flushes a file to disk, with a plain `fsync` where the volume refuses the full
//!   flush (an SMB share mounted by macOS, issue #1407). Every durable write goes through it: the
//!   ones here, the catalog's and the engine's own (import copies, moves, sidecar backups).

use std::cell::Cell;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// How many [`full_sync_unsupported`] guards are alive (for tests). Process-wide, so the flushes
/// made by the catalog's log thread and by the store fail as they would on the share.
static NO_FULL_SYNC: AtomicUsize = AtomicUsize::new(0);
/// Every plain `fsync` fallback [`sync_file`] made, on any thread (for tests).
static PLAIN_FSYNCS_ALL: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static FAIL_AFTER: Cell<Option<u64>> = const { Cell::new(None) };
    static SYNCS: Cell<u64> = const { Cell::new(0) };
    static PLAIN_FSYNCS: Cell<u64> = const { Cell::new(0) };
    static SPOIL: Cell<bool> = const { Cell::new(false) };
    static FAIL_DIR_SYNC: Cell<bool> = const { Cell::new(false) };
}

/// How many file and folder syncs this module made **on the calling thread** (for tests: a
/// durable write path syncs, a recreatable output doesn't).
#[doc(hidden)]
pub fn syncs_on_this_thread() -> u64 {
    SYNCS.with(Cell::get)
}

fn counted_sync(f: &File) -> io::Result<()> {
    SYNCS.with(|c| c.set(c.get() + 1));
    sync_file(f, false)
}

/// Flush a file to disk: `sync_all`, or `sync_data` when `data_only`.
///
/// On macOS both are `F_FULLFSYNC`, which an SMB share refuses with ENOTSUP (issue #1407) while a
/// plain `fsync` works there: that is the fallback. If it fails too, the write fails.
pub fn sync_file(f: &File, data_only: bool) -> io::Result<()> {
    let r = if NO_FULL_SYNC.load(Ordering::Relaxed) > 0 {
        Err(enotsup())
    } else if data_only {
        f.sync_data()
    } else {
        f.sync_all()
    };
    match r {
        Err(e) if flush_unsupported(&e) => {
            PLAIN_FSYNCS.with(|c| c.set(c.get() + 1));
            PLAIN_FSYNCS_ALL.fetch_add(1, Ordering::Relaxed);
            lcc_sysmem::fsync(f)
        }
        r => r,
    }
}

/// The volume can't flush a file to disk (ENOTSUP on macOS, `Unsupported` elsewhere).
fn flush_unsupported(e: &io::Error) -> bool {
    const ENOTSUP: i32 = 45;
    e.kind() == io::ErrorKind::Unsupported || (cfg!(target_vendor = "apple") && e.raw_os_error() == Some(ENOTSUP))
}

/// What a volume without a full flush answers (macOS: ENOTSUP, os error 45, from `F_FULLFSYNC`).
fn enotsup() -> io::Error {
    if cfg!(target_vendor = "apple") { io::Error::from_raw_os_error(45) } else { io::Error::from(io::ErrorKind::Unsupported) }
}

/// How many plain `fsync` fallbacks [`sync_file`] made **on the calling thread** (for tests).
#[doc(hidden)]
pub fn plain_fsyncs_on_this_thread() -> u64 {
    PLAIN_FSYNCS.with(Cell::get)
}

/// How many plain `fsync` fallbacks [`sync_file`] made on any thread (for tests: the log thread's
/// and the store's flushes are not on the test's thread).
#[doc(hidden)]
pub fn plain_fsyncs_in_process() -> u64 {
    PLAIN_FSYNCS_ALL.load(Ordering::Relaxed)
}

/// For tests (in any crate): while the guard lives, every full flush [`sync_file`] asks for, on
/// any thread, fails as on an SMB share mounted by macOS (issue #1407). Other tests running at the
/// same time get a plain `fsync` too, which is still a flush.
#[doc(hidden)]
pub fn full_sync_unsupported() -> NoFullSync {
    NO_FULL_SYNC.fetch_add(1, Ordering::Relaxed);
    NoFullSync(())
}

/// Ends a [`full_sync_unsupported`] when dropped.
#[doc(hidden)]
pub struct NoFullSync(());

impl Drop for NoFullSync {
    fn drop(&mut self) {
        NO_FULL_SYNC.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Fault injection for tests (in any crate): while the returned guard lives, every write made by
/// this module **on the calling thread** fails once `bytes` bytes of a file were written — as a
/// full disk or an unplugged drive would.
#[doc(hidden)]
pub fn fail_writes_after(bytes: u64) -> FaultGuard {
    FAIL_AFTER.with(|c| c.set(Some(bytes)));
    FaultGuard(())
}

/// Whether a write of `len` bytes made outside this module (the catalog store's own file, which
/// redb writes) fails under an injected [`fail_writes_after`] limit on the calling thread: when
/// `len` alone exceeds the limit (nothing is counted across such writes).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn injected_fault(len: u64) -> bool {
    FAIL_AFTER.with(Cell::get).is_some_and(|limit| len > limit)
}

/// Ends a [`fail_writes_after`] when dropped.
#[doc(hidden)]
pub struct FaultGuard(());

impl Drop for FaultGuard {
    fn drop(&mut self) {
        FAIL_AFTER.with(|c| c.set(None));
    }
}

/// Fault injection for tests (in any crate): while the returned guard lives, every file this
/// module writes **on the calling thread** reads back with its first byte changed after it was
/// written and synced, as from a failing drive or a flaky network volume.
#[doc(hidden)]
pub fn spoil_written_files() -> SpoilGuard {
    SPOIL.with(|c| c.set(true));
    SpoilGuard(())
}

/// Ends a [`spoil_written_files`] when dropped.
#[doc(hidden)]
pub struct SpoilGuard(());

impl Drop for SpoilGuard {
    fn drop(&mut self) {
        SPOIL.with(|c| c.set(false));
    }
}

/// Fault injection for tests (in any crate): while the returned guard lives, every folder sync this module makes
/// ([`sync_dir`], [`try_sync_dir`]) **on the calling thread** fails as a volume whose directory `fsync` answers
/// with an I/O error would (the write itself, and the rename, went through).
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

/// Counts what is written; fails past an injected limit.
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

fn parent_of(path: &Path) -> &Path {
    path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."))
}

/// Make a rename or a new name in `dir` durable (POSIX), saying nothing when that fails: [`try_sync_dir`] with its
/// result dropped, for writes that don't report their own durability (the policy is in [`try_sync_dir`]; there is
/// no second rule here). A write that does report it (the catalog's [`crate::Store`]) uses [`try_sync_dir`].
pub fn sync_dir(dir: &Path) {
    let _ = try_sync_dir(dir);
}

/// The two steps of making a folder durable, which decide what a failure means ([`dir_sync_outcome`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DirSyncStep {
    /// Opening the folder to flush it.
    Open,
    /// The flush itself (`fsync`, with the plain-`fsync` fallback of [`sync_file`]).
    Flush,
}

/// The one rule of which folder-sync failures are errors (the single source for [`try_sync_dir`] and [`sync_dir`]):
/// - `Open` fails with `PermissionDenied`: a folder we may write and enter but not read (mode `0o300`) can't be opened
///   to flush it; nothing can verify it, as on Windows. Not an error.
/// - `Flush` fails with `Unsupported` or `InvalidInput` (ENOTSUP / EINVAL: a volume that can't flush a folder at all,
///   which [`sync_file`]'s plain `fsync` fallback could not do either): nothing to verify. Not an error.
/// - Everything else (the folder is gone, EIO, a share that dropped, ...) is an error: the rename may not survive a
///   power cut, and the caller that reports its own durability must not say it did.
///
/// Not run against a real SMB share or an external volume (only the kinds above, injected, and a removed folder).
fn dir_sync_outcome(step: DirSyncStep, r: io::Result<()>) -> io::Result<()> {
    match r {
        Err(e) if step == DirSyncStep::Open && e.kind() == io::ErrorKind::PermissionDenied => Ok(()),
        Err(e) if step == DirSyncStep::Flush && matches!(e.kind(), io::ErrorKind::Unsupported | io::ErrorKind::InvalidInput) => Ok(()),
        r => r,
    }
}

/// [`sync_dir`] that says when the directory could not be made durable, for a write that reports its own
/// durability ([`crate::Store::write_atomic`]): a rename that may be lost in a power cut is not a success. What
/// counts as "could not" is [`dir_sync_outcome`]'s rule; Windows opens no directory (NTFS journals the rename
/// itself), so nothing is checked there.
pub fn try_sync_dir(dir: &Path) -> io::Result<()> {
    if FAIL_DIR_SYNC.with(Cell::get) {
        return Err(io::Error::other("the folder could not be flushed (injected fault)"));
    }
    if cfg!(windows) {
        return Ok(());
    }
    match File::open(dir) {
        Ok(d) => dir_sync_outcome(DirSyncStep::Flush, counted_sync(&d)),
        Err(e) => dir_sync_outcome(DirSyncStep::Open, Err(e)),
    }
}

/// A new, empty temp file next to `path` (hidden, unique in this process and folder).
fn create_temp(path: &Path) -> io::Result<(PathBuf, File)> {
    static N: AtomicU64 = AtomicU64::new(0);
    if path.file_name().is_none() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{} is not a file path", path.display())));
    }
    let dir = parent_of(path);
    for _ in 0..1000 {
        let tmp = dir.join(format!(".{}-{}-{}.tmp", lcc_brand::BINARY, std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(f) => return Ok((tmp, f)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("no free temp file name in {}", dir.display())))
}

/// Write a temp file next to `path` with what `fill` writes, synced to disk when `sync` is given
/// (the sync runs through its [`WriteProgress::flushing`]). On failure the temp file is removed.
/// Returns its path and length.
fn write_temp(path: &Path, sync: Option<&dyn WriteProgress>, fill: &mut dyn FnMut(&mut dyn Write) -> io::Result<()>) -> io::Result<(PathBuf, u64)> {
    let (tmp, file) = create_temp(path)?;
    let r = (|| {
        let limit = FAIL_AFTER.with(Cell::get);
        let mut w = Limited { inner: io::BufWriter::with_capacity(1 << 20, file), n: 0, limit };
        fill(&mut w)?;
        w.flush()?;
        let n = w.n;
        let f = w.inner.into_inner().map_err(|e| e.into_error())?;
        if let Some(p) = sync {
            p.flushing(&mut || counted_sync(&f))?;
        }
        drop(f);
        spoil(&tmp)?;
        Ok(n)
    })();
    match r {
        Ok(n) => Ok((tmp, n)),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Replace (or create) `path` with `data` atomically and durably; see the module docs. The
/// folder must exist.
pub fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    write_atomic_with(path, &mut |w| w.write_all(data)).map(|_| ())
}

/// [`write_atomic`] with streamed content: `fill` writes it (an error aborts and leaves the old
/// file). Returns the length written.
pub fn write_atomic_with(path: &Path, fill: &mut dyn FnMut(&mut dyn Write) -> io::Result<()>) -> io::Result<u64> {
    replace_with(path, true, fill)
}

/// Replace (or create) `path` with `data` atomically but **without syncing** it to disk — only for
/// outputs that can always be recreated (exports, renders, screenshots); see the module docs.
/// Anything that can't be made again goes through [`write_atomic`].
pub fn write_atomic_nosync(path: &Path, data: &[u8]) -> io::Result<()> {
    replace_with(path, false, &mut |w| w.write_all(data)).map(|_| ())
}

/// Temp file (synced when `sync`) renamed over `path`, then the folder synced when `sync`.
fn replace_with(path: &Path, sync: bool, fill: &mut dyn FnMut(&mut dyn Write) -> io::Result<()>) -> io::Result<u64> {
    let real = replace_target(path)?;
    let path = real.as_path();
    let (tmp, n) = write_temp(path, sync.then_some(&NoProgress as &dyn WriteProgress), fill)?;
    if let Err(e) = keep_mode(&tmp, path).and_then(|()| fs::rename(&tmp, path)) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if sync {
        sync_dir(parent_of(path));
    }
    Ok(n)
}

/// Replace `path`, an original the user may have no other copy of (Update DNG rewrites a raw in
/// place), with `data`: as [`write_atomic`], but the synced temp file is read back and must hold
/// exactly `data` before it is renamed over `path`. When it reads back different (a failing drive,
/// a flaky network volume) the temp file is removed and `path` is left as it was. The same check
/// as [`write_new`]'s (issue #134 point 4), for a file that replaces rather than adds one.
pub fn replace_verified(path: &Path, data: &[u8]) -> io::Result<()> {
    replace_verified_if(path, data, &mut |_| Ok(true))
}

/// [`replace_verified`], and only while `path` is still what the caller read: `unchanged` is asked about the file
/// (the one a symbolic link leads to) right before the rename, after the new file was written and read back, and
/// the replacement goes ahead only on `Ok(true)`. On `Ok(false)` or an error (a file moved or deleted meanwhile
/// gives `NotFound`: it is never recreated) the temp file is removed and the file is left as it is. What remains is
/// the moment between that check and the rename.
pub fn replace_verified_if(path: &Path, data: &[u8], unchanged: &mut dyn FnMut(&Path) -> io::Result<bool>) -> io::Result<()> {
    let real = replace_target(path)?;
    let path = real.as_path();
    let (tmp, _) = write_temp(path, Some(&NoProgress), &mut |w| w.write_all(data))?;
    let checked = match keep_mode(&tmp, path).and_then(|()| same_content(&tmp, data, &NoProgress)) {
        Ok(true) => match unchanged(path) {
            Ok(true) => fs::rename(&tmp, path),
            Ok(false) => Err(io::Error::other("it changed while the new file was being made, so it was left as it is now; try again")),
            Err(e) => Err(e),
        },
        Ok(false) => Err(io::Error::other(
            "the new file read back different from what was written (a failing drive or connection?), so it did not replace the \
             original, which was left as it was",
        )),
        Err(e) => Err(e),
    };
    if let Err(e) = checked {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    sync_dir(parent_of(path));
    Ok(())
}

/// Give the temp file `tmp` that is about to replace `path` the permission bits `path` has (Unix): a file the user
/// made private or read-only stays so. Only the permission bits (`0o777`): set-user-ID, set-group-ID and sticky are
/// not carried to a file that may belong to whoever replaced it. Nothing to do when `path` doesn't exist (it is
/// created with the usual mode) and on other systems (Windows refuses to replace a read-only file).
///
/// Not kept (yet): extended attributes (macOS Finder tags), ACLs, the owner (only an administrator could set it),
/// the creation date; and a hard link to the old file keeps the old content, since the new file is renamed over
/// the name (writing in place would keep the link but lose the all-or-nothing replace).
fn keep_mode(tmp: &Path, path: &Path) -> io::Result<()> {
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

/// The file a replacement of `path` must land on. A symbolic link is written **through**: the
/// file it points to is replaced (next to it, so the rename stays on one volume) and the link
/// itself is kept, never clobbered with a regular file. A link that leads nowhere, or to
/// something that isn't a regular file, is refused.
fn replace_target(path: &Path) -> io::Result<PathBuf> {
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

/// Write `data` as the new file `path`: never replaces an existing file (`AlreadyExists`), and
/// the file only appears once it is complete, synced and read back identical.
pub fn write_new(path: &Path, data: &[u8]) -> io::Result<()> {
    write_new_unique(&mut std::iter::once(path.to_path_buf()), data).map(|_| ())
}

/// [`write_new`] for an output that can always be made again (an export), so neither synced nor
/// read back (as [`write_atomic_nosync`]): `data` goes to a temp file, which takes the name `path`
/// only while it is free ([`publish_new`]). Never replaces a file, also not one that appeared
/// after the caller looked: `AlreadyExists` then, with that file left as it is.
pub fn write_new_nosync(path: &Path, data: &[u8]) -> io::Result<()> {
    let (tmp, _) = write_temp(path, None, &mut |w| w.write_all(data))?;
    let r = publish_new(&tmp, path);
    // after a hard link the temp name is a second name of the new file; after a rename it's gone
    let _ = fs::remove_file(&tmp);
    r
}

/// [`write_new`] under the first free name of `candidates` (all in the same folder, e.g.
/// `IMG_1.dng`, `IMG_1-2.dng`, …): the file is written once and then given the first name that
/// is not taken. Returns that name; `AlreadyExists` when every candidate is taken.
pub fn write_new_unique(candidates: &mut dyn Iterator<Item = PathBuf>, data: &[u8]) -> io::Result<PathBuf> {
    write_new_unique_progress(candidates, data, &NoProgress)
}

/// How many numbered names ([`first_free_numbered`]) a search tries before it gives up: `a-2` … `a-999999`. One
/// limit for every place that numbers a clashing file name (export, Edit In, publishing, a catalog's copied
/// originals), so none runs out sooner than the others (FX-235).
pub const NUMBERED_NAME_TRIES: u32 = 1_000_000;

/// `name` as stem and extension, split at the last dot. A leading dot (a hidden file's) starts no extension:
/// `.hidden` has the stem `.hidden`. (The one rule of where a clash number goes.)
pub fn split_extension(name: &str) -> (&str, Option<&str>) {
    match name.rfind('.').filter(|&i| i > 0) {
        Some(i) => (name.get(..i).unwrap_or(name), name.get(i + 1..)),
        None => (name, None),
    }
}

/// The name `stem-n.ext` (`stem-n` with no extension): `a`, `jpg`, 2 is `a-2.jpg`. `stem` may carry a folder in
/// front (`dir/a`): it is kept as given.
pub fn numbered_name(stem: &str, ext: Option<&str>, n: u32) -> String {
    match ext {
        Some(x) => format!("{stem}-{n}.{x}"),
        None => format!("{stem}-{n}"),
    }
}

/// The first of `stem-from.ext`, `stem-{from+1}.ext`, … (below [`NUMBERED_NAME_TRIES`]) that `free` accepts, or
/// `None` when every one is taken: the caller reports that, it never reuses a taken name.
pub fn first_free_numbered(stem: &str, ext: Option<&str>, from: u32, free: impl FnMut(&str) -> bool) -> Option<String> {
    first_free_numbered_below(stem, ext, from, NUMBERED_NAME_TRIES, free)
}

/// [`first_free_numbered`] with its own bound (the numbers `from..below`).
pub fn first_free_numbered_below(stem: &str, ext: Option<&str>, from: u32, below: u32, mut free: impl FnMut(&str) -> bool) -> Option<String> {
    (from..below).map(|n| numbered_name(stem, ext, n)).find(|name| free(name))
}

/// Bytes per write (and at most per read back) of [`write_new_unique_progress`], so `progress`
/// hears from a slow volume often.
const PROGRESS_CHUNK: usize = 4 << 20;

/// What [`write_new_unique_progress`] tells its caller as it goes, so a caller watching a slow
/// volume sees it moving, and can mark the new file's flush, which moves no byte it sees (the
/// device writes what the page cache holds: seconds per gigabyte on a slow drive).
pub trait WriteProgress {
    /// `n` more bytes written to the new file (at most 4 MiB at a time).
    fn wrote(&self, n: usize);
    /// `n` more bytes of it read back to check it.
    fn read_back(&self, n: usize);
    /// Run `flush`, the new file's sync to disk, and return its result.
    fn flushing(&self, flush: &mut dyn FnMut() -> io::Result<()>) -> io::Result<()>;
}

/// A [`WriteProgress`] no one listens to.
pub struct NoProgress;

impl WriteProgress for NoProgress {
    fn wrote(&self, _: usize) {}
    fn read_back(&self, _: usize) {}
    fn flushing(&self, flush: &mut dyn FnMut() -> io::Result<()>) -> io::Result<()> {
        flush()
    }
}

/// [`write_new_unique`], telling `progress` the bytes it writes and reads back as it goes (at most
/// 4 MiB at a time), and running the temp file's flush through it.
pub fn write_new_unique_progress(candidates: &mut dyn Iterator<Item = PathBuf>, data: &[u8], progress: &dyn WriteProgress) -> io::Result<PathBuf> {
    let mut candidates = candidates.peekable();
    let Some(first) = candidates.peek().cloned() else {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "no file name to write"));
    };
    let (tmp, _) = write_temp(&first, Some(progress), &mut |w| {
        for chunk in data.chunks(PROGRESS_CHUNK) {
            w.write_all(chunk)?;
            progress.wrote(chunk.len());
        }
        Ok(())
    })?;
    let r = (|| {
        // Kept (issue #134 point 4): these files replace raws (Convert / Copy as DNG) or become
        // library photos (merges). On a local disk the read usually comes from the cache, but on a
        // network volume it can go back to the server, and next to encoding a DNG it costs little.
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
    // after a hard link the temp name is a second name of the new file; after a rename it's gone
    let _ = fs::remove_file(&tmp);
    r
}

/// Give the complete temp file `tmp` the name `path`, unless that is taken (`AlreadyExists`): a hard
/// link, or where the volume has none (FAT/exFAT, some shares) an exclusive placeholder renamed over.
/// After a link `tmp` is a second name of the file, after a rename it is gone.
pub fn publish_new(tmp: &Path, path: &Path) -> io::Result<()> {
    match fs::hard_link(tmp, path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(e),
        // no hard links on this volume (FAT/exFAT, some shares)
        Err(_) => publish_new_by_rename(tmp, path, &|| {}),
    }
}

/// Fallback of [`publish_new`]: reserve the name with an exclusive create (atomic, so a file that
/// appears at the same time is never replaced), then rename the complete temp file over our own
/// empty placeholder. `before_claim` runs just before the name is claimed (a test hook).
fn publish_new_by_rename(tmp: &Path, path: &Path, before_claim: &dyn Fn()) -> io::Result<()> {
    before_claim();
    OpenOptions::new().write(true).create_new(true).open(path)?;
    if let Err(e) = fs::rename(tmp, path) {
        let _ = fs::remove_file(path);
        return Err(e);
    }
    Ok(())
}

/// Does the file at `path` hold exactly `data`?
/// Whether the file at `path` holds exactly `data` (read in 1 MiB pieces, stopping at the first difference).
pub fn same_content_as(path: &Path, data: &[u8]) -> io::Result<bool> {
    same_content(path, data, &NoProgress)
}

fn same_content(path: &Path, data: &[u8], progress: &dyn WriteProgress) -> io::Result<bool> {
    use std::io::Read;
    let mut f = File::open(path)?;
    if f.metadata()?.len() != data.len() as u64 {
        return Ok(false);
    }
    let mut buf = vec![0u8; 1 << 20];
    let mut at = 0usize;
    loop {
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

/// The error for a name that is a link, or not a regular file (a FIFO, a device, a folder).
fn not_plain(path: &Path) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, format!("{} is a link or not a regular file: not opened", path.display()))
}

/// Windows: open a reparse point (a symbolic link or junction) itself rather than its target, so
/// a link swapped in after the check is opened as the link and refused
/// (`FILE_FLAG_OPEN_REPARSE_POINT`).
#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

/// Open the existing regular file `path` with `opts`, never through a link at that name: a link,
/// a FIFO (whose open would block) or a device is refused (`InvalidInput`), and a missing file is
/// `NotFound`. Between the check and the open a link could be swapped in; the opened file is
/// checked to be the one looked at (same device and inode on Unix; on Windows the link itself is
/// opened, and refused).
pub fn open_existing(path: &Path, opts: &OpenOptions) -> io::Result<File> {
    let before = fs::symlink_metadata(path)?;
    if !before.file_type().is_file() {
        return Err(not_plain(path));
    }
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut opts = opts.clone();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let f = opts.open(path)?;
    let after = f.metadata()?;
    #[cfg(unix)]
    let same = {
        use std::os::unix::fs::MetadataExt;
        after.dev() == before.dev() && after.ino() == before.ino()
    };
    #[cfg(not(unix))]
    let same = after.file_type().is_file();
    if !same {
        return Err(not_plain(path));
    }
    Ok(f)
}

/// [`open_existing`], or when nothing is at `path` a new file created exclusively (`create_new`),
/// so a link planted there meanwhile is refused rather than followed.
pub fn open_or_create(path: &Path, opts: &OpenOptions) -> io::Result<File> {
    match open_existing(path, opts) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let mut create = opts.clone();
            create.create_new(true);
            match create.open(path) {
                // created by someone else since: open that, by the same rules
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => open_existing(path, opts),
                r => r,
            }
        }
        r => r,
    }
}

/// The content of the regular file `path`, never read through a link ([`open_existing`]).
pub fn read_no_follow(path: &Path) -> io::Result<Vec<u8>> {
    use std::io::Read;
    let mut b = Vec::new();
    open_existing(path, OpenOptions::new().read(true))?.read_to_end(&mut b)?;
    Ok(b)
}

/// [`read_no_follow`], at most `max` bytes: a file bigger than that, or one that grows past it
/// while it is read, is refused rather than read to its end.
pub fn read_no_follow_max(path: &Path, max: u64) -> io::Result<Vec<u8>> {
    use std::io::Read;
    let f = open_existing(path, OpenOptions::new().read(true))?;
    let mut b = Vec::new();
    f.take(max.saturating_add(1)).read_to_end(&mut b)?;
    if b.len() as u64 > max {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("{} is more than the {max} bytes allowed", path.display())));
    }
    Ok(b)
}

/// Do `a` and `b` name the same existing file (through links, `..`, case-insensitive names)?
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
        // A hard link has its own path but shares the volume serial number and file index with
        // its original. A volume that reports file index 0 is compared by resolved path below.
        // On ReFS two files can share the 64-bit file index, so the lengths are compared first.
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

/// The volume serial number and file index of `a` and `b`, read while both files are open.
#[cfg(windows)]
fn file_ids(a: &Path, b: &Path) -> io::Result<((u64, u64), (u64, u64))> {
    use winapi_util::{Handle, file::information};
    let (ha, hb) = (Handle::from_path_any(a)?, Handle::from_path_any(b)?);
    let (ia, ib) = (information(&ha)?, information(&hb)?);
    Ok(((ia.volume_serial_number(), ia.file_index()), (ib.volume_serial_number(), ib.file_index())))
}

/// Whether two (volume serial number, file index) pairs name one file. A file index of 0 is not
/// an identity and matches nothing.
#[cfg(any(windows, test))]
fn same_file_id(a: (u64, u64), b: (u64, u64)) -> bool {
    a.1 != 0 && b.1 != 0 && a == b
}

/// Open the regular file `path` in place with `opts`, never through a link at that name: a library
/// folder may come from a share, a sync or an archive, and a link planted there would have a write
/// land in, or a read take, a file elsewhere (issue #2552). A link, a FIFO (whose open would block),
/// a device or a folder at the name is refused with a message saying what to do; nothing there is
/// `None`. `opts` must not create or truncate: [`open_or_create_regular`] makes a missing file.
///
/// On Unix the opened file is checked to be the one looked at (same device and inode) before
/// anything is read or written through it, so a link swapped in meanwhile is refused too.
pub fn open_regular(path: &Path, opts: &OpenOptions) -> io::Result<Option<File>> {
    let before = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if !before.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "{} is a link or not a regular file; the app won't read or write a catalog file through one. Remove it or put the real file there.",
                path.display()
            ),
        ));
    }
    let f = match opts.open(path) {
        Ok(f) => f,
        // removed since it was looked at
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let after = f.metadata()?;
        if (after.dev(), after.ino()) != (before.dev(), before.ino()) {
            return Err(io::Error::other(format!("{} changed while it was being opened; try again", path.display())));
        }
    }
    Ok(Some(f))
}

/// [`open_regular`], or, when nothing is at `path`, a new file made exclusively (`create_new`),
/// which neither follows a link planted there meanwhile nor creates its target. `true` when this
/// call made the file.
pub fn open_or_create_regular(path: &Path, opts: &OpenOptions) -> io::Result<(File, bool)> {
    if let Some(f) = open_regular(path, opts)? {
        return Ok((f, false));
    }
    match opts.clone().create_new(true).open(path) {
        Ok(f) => Ok((f, true)),
        // made by another program since: opened by the same rules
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

    /// Which folder-sync failures are errors: the exemptions (a folder that can't be opened by permission, a volume
    /// that can't flush a folder) on one side, everything else (and the same kinds at the other step) on the other.
    /// Both sides of each match arm, with the error itself passed through untouched.
    #[test]
    fn a_folder_sync_failure_is_an_error_except_for_the_documented_exemptions() {
        use io::ErrorKind::*;
        let fail = |k: io::ErrorKind| Err(io::Error::new(k, "x"));
        for step in [DirSyncStep::Open, DirSyncStep::Flush] {
            assert!(dir_sync_outcome(step, Ok(())).is_ok());
        }
        // exempt: open refused by permission; flush unsupported / invalid
        assert!(dir_sync_outcome(DirSyncStep::Open, fail(PermissionDenied)).is_ok());
        assert!(dir_sync_outcome(DirSyncStep::Flush, fail(Unsupported)).is_ok());
        assert!(dir_sync_outcome(DirSyncStep::Flush, fail(InvalidInput)).is_ok());
        // not exempt: the same kinds at the other step, and every other kind at either
        assert_eq!(dir_sync_outcome(DirSyncStep::Flush, fail(PermissionDenied)).unwrap_err().kind(), PermissionDenied);
        assert_eq!(dir_sync_outcome(DirSyncStep::Open, fail(Unsupported)).unwrap_err().kind(), Unsupported);
        assert_eq!(dir_sync_outcome(DirSyncStep::Open, fail(InvalidInput)).unwrap_err().kind(), InvalidInput);
        for step in [DirSyncStep::Open, DirSyncStep::Flush] {
            for k in [NotFound, Other, TimedOut, BrokenPipe, UnexpectedEof, WriteZero] {
                let e = dir_sync_outcome(step, fail(k)).unwrap_err();
                assert_eq!((e.kind(), e.to_string().as_str()), (k, "x"), "{step:?}");
            }
        }
    }

    /// The same rule on real folders: a folder that is gone is an error (not found), a present one is synced, and
    /// the void [`sync_dir`] is the same function with the answer dropped: an injected failure fails
    /// [`try_sync_dir`] and nothing else.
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

    /// A folder we can enter and write in but not read can't be opened to be flushed: not an error (nothing can
    /// verify it; the old `sync_dir` swallowed it too). Skipped where the permission bits don't bind (root).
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

    /// [`NUMBERED_NAME_TRIES`] is the one limit of how many clashing names are tried: the name after the old hidden
    /// 100,000 cap is found.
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
        assert!(flush_unsupported(&enotsup()));
        assert!(!flush_unsupported(&io::Error::from(io::ErrorKind::StorageFull)));
        assert!(!flush_unsupported(&io::Error::from_raw_os_error(5)), "an I/O error is still one");
        let _ = fs::remove_dir_all(&d);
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
        assert_eq!(read_no_follow(&f).unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(open_existing(&f, OpenOptions::new().append(true)).unwrap_err().kind(), io::ErrorKind::NotFound);
        open_or_create(&f, OpenOptions::new().append(true)).unwrap().write_all(b"a").unwrap();
        open_or_create(&f, OpenOptions::new().append(true)).unwrap().write_all(b"b").unwrap();
        assert_eq!(read_no_follow(&f).unwrap(), b"ab");
        fs::create_dir(d.join("sub")).unwrap();
        for r in [read_no_follow(&d.join("sub")).map(|_| ()), open_or_create(&d.join("sub"), OpenOptions::new().append(true)).map(|_| ())] {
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
}
