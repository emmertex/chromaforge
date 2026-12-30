//! Import → **Move**: the file transfer behind [`crate::import::ImportMode::Move`].
//!
//! Moving deletes the user's originals, so it is done in two phases and every step that could
//! lose data comes last:
//!
//! 1. [`place`] puts the photo (and its XMP sidecars) at the destination **without touching the
//!    source**: a hard link when source and destination share a volume (instant, no extra space,
//!    never overwrites), else a copy that is written to a new file (never overwriting), synced to
//!    disk and compared byte for byte with the original. A name that is taken gets -1, -2…
//!    Anything that fails is undone ([`rollback`]): the partial destination is removed (one that
//!    can't be removed is named in the error) and the source stays as it was.
//! 2. Only after the catalog records pointing at the destinations were committed and saved
//!    does [`finish`] remove each source — after checking once more that its destination is
//!    still there with the same bytes. A source that can't be removed (a read-only card, a
//!    locked file) stays and is reported; the photo is then imported from the copy.
//!
//! A `IMG_1.xmp` sidecar is shared by `IMG_1.CR3` and `IMG_1.JPG`: it is copied along with each,
//! and removed from the source only once no photo with that name is left beside it.
//!
//! (Not `std::fs::rename`: it would remove the source before the catalog knows the new place,
//! and on Unix it silently replaces an existing destination.)

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use crate::bounded_read::on;
use crate::io_sched::job::{ByteKind, Side};

/// A photo put in place by [`place`]; its source is untouched.
#[derive(Clone, Debug)]
pub(crate) struct Placed {
    pub src: PathBuf,
    pub dst: PathBuf,
    pub sidecars: Vec<PlacedSidecar>,
    /// A raw's companion JPEG (issue #1692) placed beside it, sources untouched like the raw's.
    pub companions: Vec<PlacedCompanion>,
}

/// A companion JPEG put beside its raw by [`place_companion`].
#[derive(Clone, Debug)]
pub(crate) struct PlacedCompanion {
    pub src: PathBuf,
    pub dst: PathBuf,
    /// The companion's own sidecars (`IMG_1.JPG.xmp`): they move and roll back with it.
    pub sidecars: Vec<PlacedSidecar>,
}

#[derive(Clone, Debug)]
pub(crate) struct PlacedSidecar {
    pub src: PathBuf,
    pub dst: PathBuf,
    /// `false`: an identical sidecar was already there (the other half of a raw + JPEG pair).
    pub created: bool,
    /// Named after the photo's stem (`IMG_1.xmp`), so possibly shared with a sibling photo.
    pub stem: bool,
}

/// How many names a placement tries: the file's own, then `-1` … `-99999`.
pub(crate) const MAX_NAMES: usize = 100_000;
/// Names [`MAX_NAMES`] where a test lowers it.
#[cfg(test)]
pub(crate) const NAMES_LIMIT: &str = "import names";

#[cfg(not(test))]
fn max_names() -> usize {
    MAX_NAMES
}

#[cfg(test)]
fn max_names() -> usize {
    lcc_testkit::limit::or(NAMES_LIMIT, MAX_NAMES)
}

/// Test-only fault injection (per thread), to exercise the failure paths.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum Fault {
    #[default]
    None,
    /// Hard links fail, as across volumes: the copy path runs.
    NoLink,
    /// Writing the copy fails half-way (implies `NoLink`).
    FailWrite,
    /// [`Fault::FailWrite`] for a file whose name holds `unwritable` only (one file of an import).
    FailWriteMarked,
    /// The copy comes out different from the original, caught by the verification (implies `NoLink`).
    Corrupt,
    /// Removing the source fails (as on a read-only card).
    FailRemove,
    /// Removing something made at the destination fails (as on a share that drops, implies [`Fault::Corrupt`]'s
    /// verification failure when a copy is made).
    FailCleanup,
    /// Syncing the destination's folder to disk fails.
    FailDirSync,
    /// Each copy takes a little longer and notes the thread it ran on ([`copy_threads`]), to see
    /// an import's copies run side by side.
    Slow,
}

#[cfg(test)]
thread_local! {
    static FAULT: std::cell::Cell<Fault> = const { std::cell::Cell::new(Fault::None) };
}

/// Inject a fault for the calling thread's next moves (tests only).
#[cfg(test)]
pub(crate) fn inject(f: Fault) {
    FAULT.with(|c| c.set(f));
}

/// The calling thread's injected fault (tests only), for the workers it starts to inherit.
#[cfg(test)]
pub(crate) fn injected_fault() -> Fault {
    FAULT.with(|c| c.get())
}

/// The threads copies made under [`Fault::Slow`] ran on (tests only).
#[cfg(test)]
static COPY_THREADS: std::sync::Mutex<Vec<std::thread::ThreadId>> = std::sync::Mutex::new(Vec::new());

#[cfg(test)]
pub(crate) fn copy_threads() -> Vec<std::thread::ThreadId> {
    COPY_THREADS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

/// What a copy into a held folder does (tests only, [`hold_copies_into`]).
#[cfg(test)]
// (the tests that hold copies are Unix only)
#[cfg_attr(not(unix), allow(dead_code))]
#[derive(Clone)]
pub(crate) enum Hold {
    /// Wait, once its bytes are written and before the flush, until the gate opens.
    Wait(std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>),
    /// Panic, once its bytes are written.
    Panic,
    /// Wait inside the flush (as a flush to a slow device does) until the gate opens.
    InFlush(std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>),
}

#[cfg(test)]
static HOLDS: std::sync::Mutex<Vec<(PathBuf, Hold)>> = std::sync::Mutex::new(Vec::new());

/// Copies into `dir` (any thread) hold as `hold` says until [`release_copies_into`] (tests only):
/// a fake hung or failing destination for real copies.
#[cfg(test)]
// (the tests that hold copies are Unix only)
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn hold_copies_into(dir: &Path, hold: Hold) {
    HOLDS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((dir.to_path_buf(), hold));
}

/// Copies into `dir` go on: a waiting copy resumes, later ones run as usual (tests only).
#[cfg(test)]
// (the tests that hold copies are Unix only)
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn release_copies_into(dir: &Path) {
    let mut holds = HOLDS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    for (_, h) in holds.iter().filter(|(d, _)| d == dir) {
        if let Hold::Wait(g) | Hold::InFlush(g) = h {
            *g.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = true;
            g.1.notify_all();
        }
    }
    holds.retain(|(d, _)| d != dir);
}

#[cfg(test)]
fn held(dst: &Path, flushing: bool) {
    let hold = HOLDS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .find(|(d, _)| Some(d.as_path()) == dst.parent())
        .map(|(_, h)| h.clone());
    match hold {
        Some(Hold::Wait(g)) if !flushing => wait_open(&g),
        Some(Hold::InFlush(g)) if flushing => wait_open(&g),
        Some(Hold::Panic) if !flushing => panic!("copy into {} (injected)", dst.display()),
        _ => {}
    }
}

#[cfg(test)]
fn wait_open(g: &(std::sync::Mutex<bool>, std::sync::Condvar)) {
    let mut open = g.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    while !*open {
        open = g.1.wait(open).unwrap_or_else(std::sync::PoisonError::into_inner);
    }
}

/// [`Fault::FailWriteMarked`] holds for a copy from `src`.
fn marked_to_fail(src: &Source<'_>) -> bool {
    injected(Fault::FailWriteMarked) && matches!(src, Source::Path(p) if p.file_name().is_some_and(|n| n.to_string_lossy().contains("unwritable")))
}

fn injected(f: Fault) -> bool {
    #[cfg(test)]
    {
        FAULT.with(|c| c.get()) == f
    }
    #[cfg(not(test))]
    {
        let _ = f;
        false
    }
}

/// Is `path` inside `dir` (as written, or once symlinks and `..` are resolved)?
pub(crate) fn inside(path: &Path, dir: &Path) -> bool {
    if path.starts_with(dir) {
        return true;
    }
    match (fs::canonicalize(path), fs::canonicalize(dir)) {
        (Ok(p), Ok(d)) => p.starts_with(d),
        _ => false,
    }
}

pub(crate) fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

/// Put `src` into `dir` as `name` (-1, -2… when taken) with its sidecars, leaving the source
/// untouched. On failure nothing is left at the destination.
pub(crate) fn place(src: &Path, dir: &Path, name: &str) -> Result<Placed, String> {
    on(Side::Dest);
    #[cfg(test)]
    lcc_testkit::crash::step(dir);
    create_dir_durable(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut dst = None;
    for d in candidates(dir, name) {
        match link_or_copy(src, &d) {
            Ok(()) => {
                dst = Some(d);
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("move {}: {e} (the original is kept)", src.display())),
        }
    }
    let Some(dst) = dst else { return Err(format!("move {}: no free name in {}", src.display(), dir.display())) };
    let mut placed = Placed { src: src.to_path_buf(), dst, sidecars: Vec::new(), companions: Vec::new() };
    on(Side::Source);
    // the photo's own sidecars, and the stem one only when it is this file's (a raw's, not its JPEG's: a `{seq}`
    // rename must not give both a copy of one packet), by the rule of `sidecar_owner`
    // (a folder that can't be listed refuses the move: its sidecars would be left behind without a word)
    let sidecars = match crate::sidecar_owner::sidecars_beside(src, false) {
        Ok(found) => found,
        Err(e) => {
            return Err(with_leftovers(
                format!("move {}: its sidecars can't be looked for ({e}); the original is kept", src.display()),
                rollback(&placed),
            ));
        }
    };
    on(Side::Dest);
    for (sc, stem_named) in sidecars {
        let sc_ext = sc.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_else(|| "xmp".into());
        let sc_dst = if stem_named {
            placed.dst.with_extension(&sc_ext)
        } else {
            let mut whole = placed.dst.clone().into_os_string();
            whole.push(format!(".{sc_ext}"));
            PathBuf::from(whole)
        };
        let r = if sc_dst.exists() {
            match same_bytes(&sc, &sc_dst) {
                Ok(true) => Ok(false),
                Ok(false) => Err(format!("a different sidecar is already at {} (the original is kept)", sc_dst.display())),
                Err(e) => Err(format!("{}: {e} (the original is kept)", sc_dst.display())),
            }
        } else {
            link_or_copy(&sc, &sc_dst).map(|()| true).map_err(|e| format!("move {}: {e} (the original is kept)", sc.display()))
        };
        match r {
            Ok(created) => placed.sidecars.push(PlacedSidecar { src: sc, dst: sc_dst, created, stem: stem_named }),
            Err(e) => return Err(with_leftovers(e, rollback(&placed))),
        }
    }
    Ok(placed)
}

/// Import → **Copy**: copy `src` into `dir` as `name` (-1, -2… when taken) with the same checks as
/// a move's copy — a new file (never overwriting one, even one that appears meanwhile), synced to
/// disk and verified, and its name in the folder synced too, along with any folders made for it; a
/// bad copy is removed and reported, so a card is never wiped on the strength of it. Returns the new
/// path.
///
/// `expect` is the content hash the import's probe computed from its full read of the source
/// ([`lcc_preview::hash_bytes`]): the copy is read back and checked against it, which spares
/// a third read of the card (issue #134). It also catches a source that changed since the probe
/// (whose recorded metadata and hash would be stale). Without one the copy is compared byte for
/// byte with the source.
pub(crate) fn copy_new(src: &Path, dir: &Path, name: &str, expect: Option<lcc_preview::Hash128>) -> Result<PathBuf, String> {
    on(Side::Dest);
    create_dir_durable(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for d in candidates(dir, name) {
        match copy_verified(src, &d, expect) {
            Ok(()) => {
                // the copy's contents are on disk; its name in the folder must be too before it counts as imported, or a
                // crash after the card is wiped could lose it (as for a move, issue #1501). A volume that can't be asked
                // to flush a folder is accepted here: the original stays (a move asks again, strictly, before it goes)
                if let Err(e) = flush_new_names(dir) {
                    let why = format!(
                        "copy {}: could not make the copy's folder durable ({e}); nothing was imported from it, the original is untouched",
                        src.display()
                    );
                    return Err(with_leftovers(why, remove_made([d.as_path()])));
                }
                return Ok(d);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("copy {}: {e} (nothing was imported from it; the original is untouched)", src.display())),
        }
    }
    Err(format!("copy {}: no free name in {}", src.display(), dir.display()))
}

/// The names `name` may be placed under in `dir`: itself, then `-1`, `-2`… before its extension.
fn candidates<'a>(dir: &'a Path, name: &'a str) -> impl Iterator<Item = PathBuf> + 'a {
    use lcc_catalog::safe_file::{numbered_name, split_extension};
    let (stem, ext) = split_extension(name);
    let numbers = u32::try_from(max_names()).unwrap_or(u32::MAX);
    std::iter::once(dir.join(name)).chain((1..numbers).map(move |i| dir.join(numbered_name(stem, ext, i))))
}

/// The first of `name`'s [`candidates`] in `dir` that is free both for the file and for its companion (`companion`'s
/// extension under the same stem): a raw and its JPEG take one number, or the raw would sit beside another photo's
/// JPEG. `name` when there is none (the placement then says so).
pub(crate) fn pair_name(dir: &Path, name: &str, companion: &Path) -> String {
    let ext = companion.extension().map(|e| e.to_string_lossy().into_owned());
    let taken = |p: &Path| fs::symlink_metadata(p).is_ok();
    candidates(dir, name)
        .filter_map(|d| d.file_name().map(|n| n.to_string_lossy().into_owned()))
        .find(|n| {
            let stem = lcc_catalog::safe_file::split_extension(n).0;
            let other = match &ext {
                Some(ext) => format!("{stem}.{ext}"),
                None => stem.to_string(),
            };
            !taken(&dir.join(n)) && !taken(&dir.join(other))
        })
        .unwrap_or_else(|| name.to_string())
}

/// Put a raw's companion JPEG (issue #1692) beside a placed raw, under the raw's new name with
/// the JPEG's own extension (`IMG_0001.CR2` placed as `Trip-1.CR2` puts `IMG_0001.JPG` at
/// `Trip-1.JPG`), with its own sidecars, leaving the source untouched. On failure nothing of the
/// companion is left: the caller takes the raw's placement back (the pair moves together).
pub(crate) fn place_companion(placed: &mut Placed, src: &Path) -> Result<(), String> {
    let ext = src.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    let stem = placed.dst.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let dir = placed.dst.parent().map(Path::to_path_buf).unwrap_or_default();
    let c = place(src, &dir, &format!("{stem}{ext}"))?;
    placed.companions.push(PlacedCompanion { src: c.src, dst: c.dst, sidecars: c.sidecars });
    Ok(())
}

/// Removes files made at the destination; those that are still there, with why.
fn remove_made<'a>(paths: impl IntoIterator<Item = &'a Path>) -> Vec<(PathBuf, io::Error)> {
    paths
        .into_iter()
        .filter_map(|p| {
            #[cfg(test)]
            lcc_testkit::crash::step(p);
            let r = if injected(Fault::FailCleanup) { Err(io::Error::other("removal failed (injected)")) } else { fs::remove_file(p) };
            r.err().filter(|e| e.kind() != io::ErrorKind::NotFound).map(|e| (p.to_path_buf(), e))
        })
        .collect()
}

/// `why`, naming what a failed step could not remove from the destination.
pub(crate) fn with_leftovers(why: String, left: Vec<(PathBuf, io::Error)>) -> String {
    match left.first() {
        Some((path, e)) => format!("{why}. {} file(s) made at the destination could not be removed: {} ({e})", left.len(), path.display()),
        None => why,
    }
}

/// Undo a [`place`]: remove what it created at the destination (the sources were never touched). What could not be
/// removed, for the caller's error ([`with_leftovers`]).
#[must_use]
pub(crate) fn rollback(p: &Placed) -> Vec<(PathBuf, io::Error)> {
    let sidecars = p.sidecars.iter().chain(p.companions.iter().flat_map(|c| &c.sidecars)).filter(|s| s.created).map(|s| s.dst.as_path());
    remove_made(sidecars.chain(p.companions.iter().map(|c| c.dst.as_path())).chain(std::iter::once(p.dst.as_path())))
}

/// [`rollback`] where there is no one to tell but the log.
pub(crate) fn rollback_logged(p: &Placed) {
    for (path, e) in rollback(p) {
        log::warn!("import: {} was made at the destination and could not be removed: {e}", path.display());
    }
}

/// Why `src` must stay: its copy `dst` is missing or not the same, or one of the two can't be read.
fn unlike(src: &Path, dst: &Path) -> Option<String> {
    let regular = |p: &Path| fs::metadata(p).map(|m| m.is_file());
    let same = match (regular(src), regular(dst)) {
        (Ok(true), Ok(true)) => same_bytes(src, dst),
        (Err(e), _) | (_, Err(e)) => Err(e),
        _ => Ok(false),
    };
    match same {
        Ok(true) => None,
        Ok(false) => Some(format!("{} is missing or changed", dst.display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Some(format!("{} is missing or changed", dst.display())),
        Err(e) => Some(format!("{} can't be compared with the original ({e})", dst.display())),
    }
}

/// Once the records pointing at the copies are committed **and saved**: remove the source, when its
/// destination is still there with the same bytes. Then its sidecars, unless another photo still
/// uses a shared one; then its companions and theirs. `Err` = the source was kept (why), with
/// everything that goes with it; `Ok` lists what else was kept (path, why).
pub(crate) fn finish(p: &Placed) -> Result<Vec<(String, String)>, String> {
    // compare the bytes now: either file may have changed since the copy was verified
    if let Some(why) = unlike(&p.src, &p.dst) {
        return Err(format!("{why}: the original is kept"));
    }
    if injected(Fault::FailRemove) {
        return Err("could not remove the original (injected): it stays where it was".into());
    }
    // the copy's contents are on disk (synced when written); its name in the folder must be too before the original
    // goes, or a crash in between could keep the deletion and lose the new name (issue #1501)
    if let Some(dir) = p.dst.parent() {
        sync_dir(dir).map_err(|e| format!("could not make the copy's folder durable ({e}): the original is kept"))?;
    }
    #[cfg(test)]
    lcc_testkit::crash::step(&p.src);
    fs::remove_file(&p.src).map_err(|e| format!("could not remove the original ({e}): it stays where it was"))?;
    let mut kept = Vec::new();
    finish_sidecars(&p.sidecars, &mut kept);
    // the companions move with their raw: their destinations were verified with its, their
    // sources go once its did (a companion whose copy changed stays at the source, with its sidecars)
    for c in &p.companions {
        let path = c.src.to_string_lossy().to_string();
        if let Some(why) = unlike(&c.src, &c.dst) {
            kept.push((path, format!("{why}: the companion is kept")));
            continue;
        }
        #[cfg(test)]
        lcc_testkit::crash::step(&c.src);
        if let Err(e) = fs::remove_file(&c.src) {
            kept.push((path, format!("could not remove the companion ({e})")));
            continue;
        }
        finish_sidecars(&c.sidecars, &mut kept);
    }
    Ok(kept)
}

/// Removes the source sidecars of a photo that moved, adding those that stay to `kept`.
fn finish_sidecars(sidecars: &[PlacedSidecar], kept: &mut Vec<(String, String)>) {
    for sc in sidecars {
        let path = sc.src.to_string_lossy().to_string();
        if let Some(why) = unlike(&sc.src, &sc.dst) {
            kept.push((path, format!("{why}: the sidecar is kept")));
            continue;
        }
        if sc.stem {
            let user = sc.src.parent().and_then(crate::sidecar_owner::list).map(|names| {
                let name = sc.src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                crate::sidecar_owner::stem_user(&name, &names, &[]).map(str::to_string)
            });
            match user {
                Some(Some(other)) => {
                    kept.push((path, format!("also the sidecar of {other}: kept beside it")));
                    continue;
                }
                // a folder that can't be listed: the sidecar may be another photo's, so it stays
                None => {
                    kept.push((path, "its folder can't be listed, so it may be another photo's: kept".into()));
                    continue;
                }
                Some(None) => {}
            }
        }
        #[cfg(test)]
        lcc_testkit::crash::step(&sc.src);
        if let Err(e) = fs::remove_file(&sc.src) {
            kept.push((path, format!("could not remove the sidecar ({e})")));
        }
    }
}

/// After every photo of an import finished: a stem sidecar its owner left on the card because another photo sharing its
/// stem was still there (`IMG_1.xmp` while `IMG_1.JPG` waited its turn) goes once none is left, when its copy at the
/// destination is still the same. `Ok`: whether it went; `Err`: it should have and could not be removed.
pub(crate) fn finish_left_stem(sc: &PlacedSidecar) -> Result<bool, String> {
    if !sc.stem || !sc.src.is_file() || sibling_photo(&sc.src).is_some() || unlike(&sc.src, &sc.dst).is_some() {
        return Ok(false);
    }
    #[cfg(test)]
    lcc_testkit::crash::step(&sc.src);
    fs::remove_file(&sc.src).map(|()| true).map_err(|e| format!("could not remove the sidecar ({e})"))
}

/// A photo (by extension) still beside a stem-named sidecar, sharing its stem (compared without case). A folder that
/// can't be listed answers with the sidecar's own name: it may be another photo's, so it stays.
pub(crate) fn sibling_photo(sidecar: &Path) -> Option<String> {
    let name = sidecar.file_name()?.to_string_lossy().into_owned();
    let Some(names) = sidecar.parent().and_then(crate::sidecar_owner::list) else { return Some(name) };
    crate::sidecar_owner::stem_user(&name, &names, &[]).map(str::to_string)
}

/// Flush folder `dir`'s entries (the names in it) to disk. A file's own sync doesn't cover the folder entry that names
/// it. Windows can't open a folder for this; NTFS journals those entries itself, so there it does nothing. An SMB share
/// on macOS refuses a folder's full flush as it does a file's, so this takes the same plain `fsync` fallback.
pub(crate) fn sync_dir(dir: &Path) -> io::Result<()> {
    if injected(Fault::FailDirSync) {
        return Err(io::Error::other("folder sync failed (injected)"));
    }
    #[cfg(unix)]
    {
        lcc_catalog::safe_file::sync_file(&File::open(dir)?, false)
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

/// [`sync_dir`] where the source is not removed on its word: a folder the volume won't let be opened or flushed
/// (`lcc_catalog::safe_file::try_sync_dir`) is not an error, so a copy to such a volume is kept, not taken back.
fn flush_new_names(dir: &Path) -> io::Result<()> {
    if injected(Fault::FailDirSync) {
        return Err(io::Error::other("folder sync failed (injected)"));
    }
    lcc_catalog::safe_file::try_sync_dir(dir)
}

/// [`fs::create_dir_all`], with every folder it creates made durable: each new folder's entry is in its parent, so
/// the parent is synced too.
fn create_dir_durable(dir: &Path) -> io::Result<()> {
    let mut missing: Vec<&Path> = Vec::new();
    let mut at = Some(dir);
    // (only a folder known to be missing counts as made here: one that can't be looked at is never removed below)
    while let Some(d) = at.filter(|d| !d.as_os_str().is_empty() && matches!(d.try_exists(), Ok(false))) {
        missing.push(d);
        at = d.parent();
    }
    fs::create_dir_all(dir)?;
    for d in &missing {
        // (a relative top folder's parent is the current one)
        let parent = d.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
        if let Err(e) = flush_new_names(parent) {
            // nothing is left at the destination on failure: the folders made here go again, deepest first
            for d in &missing {
                let _ = fs::remove_dir(d);
            }
            return Err(e);
        }
    }
    Ok(())
}

/// `dst` = `src` without touching `src`: a hard link, else a verified copy. Never overwrites
/// (`AlreadyExists` when `dst` is taken).
fn link_or_copy(src: &Path, dst: &Path) -> io::Result<()> {
    let force_copy = injected(Fault::NoLink)
        || injected(Fault::FailWrite)
        || injected(Fault::FailCleanup)
        || injected(Fault::Corrupt)
        || marked_to_fail(&Source::Path(src));
    // a hard link of a file only: of a link (or of what can't be looked at) `finish` would remove the only name
    if !force_copy && fs::symlink_metadata(src).is_ok_and(|m| m.is_file()) {
        on(Side::Dest);
        #[cfg(test)]
        lcc_testkit::crash::step(dst);
        match fs::hard_link(src, dst) {
            Ok(()) => {
                let checked = fs::metadata(src).and_then(|a| fs::metadata(dst).map(|b| a.len() == b.len()));
                let why = match checked {
                    Ok(true) => return Ok(()),
                    Ok(false) => io::Error::other("the link doesn't match the original"),
                    Err(e) => e,
                };
                return Err(io::Error::other(with_leftovers(why.to_string(), remove_made([dst]))));
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Err(e),
            // another volume, or no hard links there (FAT/exFAT cards, some shares): copy
            Err(_) => {}
        }
    }
    // Move keeps the byte-for-byte comparison: the source is deleted on the strength of it
    copy_verified(src, dst, None)
}

/// Copy into a new file, sync it to disk and verify it: against `expect` (the probe's hash of the
/// source) when given, else byte for byte against the source. On any failure the partial copy is
/// removed.
///
/// Every byte read, written and read back counts for the thread's I/O job on the volume it moved
/// on (the source's reads on the source, the writes and the read-back on the destination), each
/// call first tells the job which volume it is on, and the flush counts as
/// [`crate::memory::flushing`].
pub(crate) fn copy_verified(src: &Path, dst: &Path, expect: Option<lcc_preview::Hash128>) -> io::Result<()> {
    copy_verified_watched(src, dst, expect, None)
}

/// Someone watching a copy ([`copy_verified_watched`]) from another thread: the bytes read so far,
/// and a flag that stops it.
#[derive(Clone, Default)]
pub(crate) struct CopyWatch {
    pub(crate) bytes: std::sync::Arc<std::sync::atomic::AtomicU64>,
    pub(crate) cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// The source of a watched copy: counts what it reads into [`CopyWatch::bytes`], and fails
/// ("cancelled") once [`CopyWatch::cancel`] is set.
struct Watched<'a, R> {
    inner: R,
    watch: &'a CopyWatch,
}

impl<R: Read> Read for Watched<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        use std::sync::atomic::Ordering;
        if self.watch.cancel.load(Ordering::Relaxed) {
            return Err(io::Error::other("cancelled"));
        }
        let n = self.inner.read(buf)?;
        self.watch.bytes.fetch_add(u64::try_from(n).unwrap_or(u64::MAX), Ordering::Relaxed);
        Ok(n)
    }
}

/// [`copy_verified`], reporting to `watch` when given (and stopped by it: the partial copy is
/// removed, as on any failure).
pub(crate) fn copy_verified_watched(src: &Path, dst: &Path, expect: Option<lcc_preview::Hash128>, watch: Option<&CopyWatch>) -> io::Result<()> {
    copy_verified_from(Source::Path(src), dst, &|_| Ok(()), expect, watch).map(|_| ())
}

/// [`copy_verified_watched`] from a source already open (a plug-in's `fs.copy` opens it checked,
/// so a link swapped in for its path afterwards is never followed): the copy is verified against
/// that open file, never the path. `check_dst` runs on the new file `dst` before anything is
/// written to it (a folder swapped for a link: refused, the file it made removed). → the bytes
/// copied. (Not in the web build, which has no `fs.copy`.)
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn copy_verified_open(
    src: &File,
    dst: &Path,
    check_dst: &dyn Fn(&Path) -> io::Result<()>,
    expect: Option<lcc_preview::Hash128>,
    watch: Option<&CopyWatch>,
) -> io::Result<u64> {
    copy_verified_from(Source::File(src), dst, check_dst, expect, watch)
}

/// Where [`copy_verified_from`] reads.
enum Source<'a> {
    Path(&'a Path),
    /// An open file ([`copy_verified_open`]; not in the web build).
    #[cfg(not(target_arch = "wasm32"))]
    File(&'a File),
}

fn copy_verified_from(
    src: Source<'_>,
    dst: &Path,
    check_dst: &dyn Fn(&Path) -> io::Result<()>,
    expect: Option<lcc_preview::Hash128>,
    watch: Option<&CopyWatch>,
) -> io::Result<u64> {
    on(Side::Dest);
    #[cfg(test)]
    lcc_testkit::crash::step(dst);
    let mut out = OpenOptions::new().write(true).create_new(true).open(dst)?;
    #[cfg(test)]
    lcc_testkit::crash::step(dst);
    let r = (|| {
        check_dst(dst)?;
        on(Side::Source);
        let unwatched = CopyWatch::default();
        let file = match src {
            Source::Path(p) => File::open(p)?,
            #[cfg(not(target_arch = "wasm32"))]
            Source::File(f) => {
                let mut f = f.try_clone()?;
                io::Seek::rewind(&mut f)?;
                f
            }
        };
        let mut inp = Watched { inner: file, watch: watch.unwrap_or(&unwatched) };
        if injected(Fault::FailWrite) || marked_to_fail(&src) {
            out.write_all(b"partial")?;
            return Err(io::Error::other("write failed (injected)"));
        }
        let n = copy_in_chunks(&mut inp, &mut out)?;
        #[cfg(test)]
        if injected(Fault::Slow) {
            COPY_THREADS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(std::thread::current().id());
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        #[cfg(test)]
        held(dst, false);
        if injected(Fault::Corrupt) || injected(Fault::FailCleanup) {
            out.write_all(b"!")?;
        }
        #[cfg(test)]
        lcc_testkit::crash::step(dst);
        // (the device writes what the page cache holds: seconds per gigabyte on a slow drive)
        on(Side::Dest);
        crate::memory::while_flushing(|| {
            #[cfg(test)]
            held(dst, true);
            lcc_catalog::safe_file::sync_file(&out, false)
        })?;
        on(Side::Source);
        let modified = match src {
            Source::Path(p) => fs::metadata(p).and_then(|m| m.modified()),
            #[cfg(not(target_arch = "wasm32"))]
            Source::File(f) => f.metadata().and_then(|m| m.modified()),
        };
        if let Ok(m) = modified {
            on(Side::Dest);
            let _ = out.set_modified(m);
        }
        let same = match (expect, src) {
            (Some(h), _) => hash_file(dst)? == h,
            (None, Source::Path(p)) => same_bytes(p, dst)?,
            #[cfg(not(target_arch = "wasm32"))]
            (None, Source::File(f)) => {
                let mut f = f.try_clone()?;
                io::Seek::rewind(&mut f)?;
                same_content(f, dst)?
            }
        };
        match (same, expect) {
            (true, _) => Ok(n),
            (false, Some(_)) => {
                Err(io::Error::other("the copy differs from the original as it was read for the import (a bad copy, or the file changed meanwhile)"))
            }
            (false, None) => Err(io::Error::other("the copy differs from the original")),
        }
    })();
    drop(out);
    r.map_err(|e| {
        let left = remove_made([dst]);
        if left.is_empty() { e } else { io::Error::new(e.kind(), with_leftovers(e.to_string(), left)) }
    })
}

/// Bytes per write of [`copy_in_chunks`]. `io::copy` from one `File` to another writes 8 KiB at a
/// time on Windows, and on a network share every write waits for the server: 1.9 MB/s on gigabit
/// SMB, against 17 MB/s in 1 MiB writes (upstream issue #3561).
pub(crate) const COPY_CHUNK: usize = 1 << 20;

/// Copy `from` into `to` in writes of [`COPY_CHUNK`], however little each read returns.
/// Returns the number of bytes copied. Each write waits until the buffer is full (or the source
/// ends), so the writes stay large on a share where every write waits for the server.
///
/// The reads and the writes are separate calls, each counted for the thread's I/O job on its own
/// volume and preceded by telling the job which volume it is on: a slow card or destination shows
/// its progress to the I/O scheduler (one 2 GB clip at 50 MB/s takes 40 s), and a copy that stops
/// inside a write is judged on its destination, not on the card it reads (§5.2). Linux's in-kernel
/// copy, which would hide which of the two a stuck copy waits on, is given up for this: one more
/// pass over each byte in memory.
pub(crate) fn copy_in_chunks<W: Write>(from: &mut impl Read, to: &mut W) -> io::Result<u64> {
    copy_in_chunks_checked(from, to, &mut |_| Ok(()))
}

/// [`copy_in_chunks`], asking `before(copied)` ahead of every chunk (the first included, with the bytes copied so far):
/// its error ends the copy and is returned as it is. For a copy that can be cancelled or whose source may change under
/// it (an export's large Original, [`crate::export::copy_file`]); the one chunked copy of the engine.
pub(crate) fn copy_in_chunks_checked<W: Write + ?Sized>(
    from: &mut impl Read,
    to: &mut W,
    before: &mut dyn FnMut(u64) -> io::Result<()>,
) -> io::Result<u64> {
    let mut from = crate::bounded_read::counting(from);
    let mut to = crate::bounded_read::counting_writer(to);
    let mut buf = vec![0u8; COPY_CHUNK];
    let mut total = 0u64;
    loop {
        before(total)?;
        let n = fill(&mut from, &mut buf)?;
        let Some(chunk) = buf.get(..n).filter(|c| !c.is_empty()) else { break };
        to.write_all(chunk)?;
        total = total.saturating_add(u64::try_from(n).unwrap_or(u64::MAX));
    }
    to.flush()?;
    Ok(total)
}

/// [`lcc_preview::hash_bytes`] of a file's content, read in chunks.
fn hash_file(path: &Path) -> io::Result<lcc_preview::Hash128> {
    on(Side::Dest);
    let mut f = crate::bounded_read::counting_as(ByteKind::ReadBack, File::open(path)?);
    let mut h = lcc_preview::Hasher128::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = fill(&mut f, &mut buf)?;
        if n == 0 {
            return Ok(h.finish());
        }
        h.update(buf.get(..n).unwrap_or(&[]));
    }
}

/// Do two files hold the same bytes? `a` is on a copy's source, `b` on its destination (each
/// read counted on its own volume).
pub(crate) fn same_bytes(a: &Path, b: &Path) -> io::Result<bool> {
    on(Side::Source);
    let la = fs::metadata(a)?.len();
    on(Side::Dest);
    if la != fs::metadata(b)?.len() {
        return Ok(false);
    }
    on(Side::Source);
    same_content(File::open(a)?, b)
}

/// Does the rest of open file `fa` (on a copy's source) hold the same bytes as file `b` (on its
/// destination)?
fn same_content(fa: File, b: &Path) -> io::Result<bool> {
    on(Side::Dest);
    let fb = File::open(b)?;
    let (mut fa, mut fb) = (crate::bounded_read::counting(fa), crate::bounded_read::counting_as(ByteKind::ReadBack, fb));
    let (mut ba, mut bb) = (vec![0u8; 1 << 20], vec![0u8; 1 << 20]);
    loop {
        let (na, nb) = (fill(&mut fa, &mut ba)?, fill(&mut fb, &mut bb)?);
        if na != nb || ba.get(..na) != bb.get(..nb) {
            return Ok(false);
        }
        if na == 0 {
            return Ok(true);
        }
    }
}

/// Read until `buf` is full or the file ends.
fn fill(f: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while let Some(rest) = buf.get_mut(n..).filter(|r| !r.is_empty()) {
        match f.read(rest) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}
