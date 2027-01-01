//! How the replica is kept: `sync/replica.json` whole, and `sync/replica.log`, one line per save with what changed since
//! ([`lcc_sync::log`]). `docs/sync.md` ▸ Files on disk.
//!
//! The replica never says more than the saved catalogue holds. A line carries the number the catalogue will have once the
//! changes it goes with are written, and is put down **before** them; a line the catalogue didn't get to is not used.
//! The whole file is written only after the catalogue.

use std::collections::{BTreeSet, HashMap};
use std::io::{Seek as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::Instant;

use lcc_catalog::{CatalogError, Op};
use lcc_sync::Replica;
use lcc_sync::log::{self as changes, Marks};
use lcc_sync::proto::Batch;

use super::{Lib, MAX_REPLICA, catalog, load_replica, now_ms, replica_path};
use crate::Session;

/// The log is folded into the whole file when it is larger than half of that, and than this.
const MIN_LOG: u64 = 4 << 20;

/// What is on disk of the open replica.
#[derive(Debug, Default)]
pub(crate) struct Saved {
    /// What the log was last told of the parts written only when they change. `None`: the next save writes the whole
    /// replica (there is none yet, or the log holds something that must not be added to).
    marks: Option<Marks>,
    json: u64,
    log: u64,
    /// The last save failed: nothing is asked of other devices until one goes through.
    pub failed: bool,
    /// The log's entry in its folder is on disk (a line that isn't waited for may have made the file).
    listed: bool,
    /// Not to be used any more: it couldn't be read back after a batch was taken back.
    pub off: bool,
}

/// Why the replica of the library in `dir` can't be read just now: sync is off for it, and tried again.
#[derive(Debug)]
pub(crate) struct Unread {
    pub dir: PathBuf,
    /// The catalogue's change number to read it against.
    pub seq: u64,
    pub at: Instant,
    pub why: String,
}

/// What went wrong with a write, in the words the catalogue has for it.
fn said(e: &std::io::Error) -> String {
    let words = e.to_string();
    if lcc_catalog::is_drive_full(e.kind()) { CatalogError::StorageFull(words) } else { CatalogError::Io(words) }.to_string()
}

/// Why `path` can't be read, naming it.
pub(super) fn cant_read(path: &Path, e: lcc_readcap::ReadError) -> String {
    log::warn!("sync: {} can't be read: {e}", path.display());
    let why = match e {
        lcc_readcap::ReadError::Io(e) => said(&e),
        e => CatalogError::Io(e.to_string()).to_string(),
    };
    format!("{}: {why}", path.display())
}

fn not_written(e: crate::EngineError) -> String {
    match e {
        crate::EngineError::DiskFull(w) => CatalogError::StorageFull(w).to_string(),
        crate::EngineError::NotSaved(w) => CatalogError::Io(w).to_string(),
        e => e.to_string(),
    }
}

fn log_path(dir: &Path) -> PathBuf {
    dir.join(lcc_catalog::library_files::DEVICE_SYNC_DIR).join("replica.log")
}

/// A place where a test makes a write fail.
fn fault(_point: &'static str) -> std::io::Result<()> {
    #[cfg(test)]
    lcc_catalog::fault::io(_point)?;
    Ok(())
}

/// The replica of the catalogue in `dir`, whose last change was number `seq` when it was opened. `Err`: one of its
/// files can't be read, and nothing may be written until it can.
pub(super) fn load(dir: &Path, device: &str, seq: u64) -> Result<(Replica, Saved), String> {
    let mut r = load_replica(dir, device)?;
    let ahead = r.cat > seq;
    if ahead {
        log::warn!("sync: {} is ahead of its catalogue (restored or repaired?)", replica_path(dir).display());
    }
    let path = log_path(dir);
    let bytes = match lcc_readcap::read(&path, MAX_REPLICA) {
        Ok(b) => b,
        Err(lcc_readcap::ReadError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(cant_read(&path, e)),
    };
    let mut clean = changes::replay(&mut r, &bytes, seq);
    if changes::damaged(&bytes) {
        // what is behind the damage is not thrown away with the next whole save: a copy is kept. The log stays, its
        // lines before the damage being all there is of them until that save, and nothing is added to it (`clean`).
        lcc_catalog::safe_file::write_atomic(&path.with_extension("log.damaged"), &bytes).map_err(|e| said(&e))?;
        log::warn!("sync: {} is damaged; a copy was kept", path.display());
        clean = false;
    }
    let saved = Saved {
        marks: (clean && !ahead && r.epoch != 0).then(|| changes::marks(&r)),
        json: std::fs::metadata(replica_path(dir)).map_or(0, |m| m.len()),
        log: bytes.len() as u64,
        ..Saved::default()
    };
    Ok((r, saved))
}

/// Cuts off the log the lines that are ahead of a catalogue whose last change is `seq`: it is about to give their
/// numbers to other changes. Done as the library opens, whether or not sync runs in this session.
fn cut(dir: &Path, seq: u64) {
    let path = log_path(dir);
    let Ok(bytes) = lcc_readcap::read(&path, MAX_REPLICA) else { return };
    let Some(at) = changes::cut(&bytes, seq) else { return };
    let done = std::fs::OpenOptions::new().write(true).open(&path).and_then(|f| {
        f.set_len(at as u64)?;
        lcc_sysmem::sync_file(&f, true)
    });
    match done {
        Ok(()) => log::info!("sync: {} bytes the catalogue never got were cut off {}", bytes.len() - at, path.display()),
        Err(e) => log::warn!("sync: couldn't cut {}: {e}", path.display()),
    }
}

/// Whether this catalogue has anything to keep (nothing is written for one that never synced).
fn worth(lib: &Lib) -> bool {
    lib.replica.group.is_some() || replica_path(&lib.dir).is_file()
}

fn whole_wanted(lib: &Lib) -> bool {
    lib.saved.marks.is_none() || lib.replica.epoch == 0
}

/// Writes the queued catalogue changes and waits until they are on disk. Says the catalogue's change number then.
fn persist_now(s: &mut Session) -> Result<u64, String> {
    // (the sidecar auto-write reads the queue when the command ends, which would find it empty)
    let ops = if s.xmp.auto_write && s.interaction.is_none() { s.pending_log.clone() } else { Vec::new() };
    if !s.pending_log.is_empty() {
        s.persist().map_err(not_written)?;
    }
    s.flush_catalog().map_err(not_written)?;
    if !s.pending_log.is_empty() {
        return Err(CatalogError::Io("the changes are still queued".into()).to_string());
    }
    let seq = s.live_seq().unwrap_or(0);
    if !ops.is_empty() {
        s.auto_write_sidecars(&ops);
    }
    Ok(seq)
}

/// Writes the whole replica, after the catalogue, and empties the log.
fn whole(s: &mut Session, lib: &mut Lib) -> Result<(), String> {
    if s.catalog.is_suspect() {
        return Err("the catalogue is half changed".into());
    }
    if !worth(lib) {
        lib.dirty = false;
        return Ok(());
    }
    let seq = persist_now(s)?;
    let before = (lib.replica.epoch, lib.replica.cat);
    lib.replica.epoch = now_ms().max(before.0.saturating_add(1));
    lib.replica.cat = seq;
    let path = replica_path(&lib.dir);
    let written = serde_json::to_vec(&lib.replica).map_err(|e| e.to_string()).and_then(|bytes| {
        fault("sync.json").map_err(|e| said(&e))?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| said(&e))?;
        }
        lcc_catalog::safe_file::write_atomic(&path, &bytes).map_err(|e| said(&e))?;
        Ok(bytes.len() as u64)
    });
    match written {
        Ok(json) => {
            // (killed here: the old lines name the old copy and are passed over)
            if let Err(e) = std::fs::remove_file(log_path(&lib.dir))
                && e.kind() != std::io::ErrorKind::NotFound
            {
                log::warn!("sync: couldn't empty {}: {e}", log_path(&lib.dir).display());
            }
            lib.saved = Saved { marks: Some(changes::marks(&lib.replica)), json, ..Saved::default() };
            lib.replica.clear_changes();
            lib.dirty = false;
            Ok(())
        }
        Err(e) => {
            (lib.replica.epoch, lib.replica.cat) = before;
            lib.saved.failed = true;
            log::warn!("sync: couldn't save {}: {e}", path.display());
            Err(e)
        }
    }
}

/// Adds a line with what changed. `durable`: waits until it is on disk.
fn append(s: &mut Session, lib: &mut Lib, durable: bool) -> Result<(), String> {
    if s.catalog.is_suspect() {
        return Err("the catalogue is half changed".into());
    }
    if !worth(lib) {
        lib.dirty = false;
        return Ok(());
    }
    // (a first join, or an earlier save that failed; [`ready`] does this before a change where it can)
    let Some(marks) = lib.saved.marks.filter(|_| lib.replica.epoch != 0) else { return whole(s, lib) };
    let seq = s.live_seq().unwrap_or(0);
    let path = log_path(&lib.dir);
    let written = changes::line(&lib.replica, seq, marks).ok_or_else(|| "the changes can't be written".to_string()).and_then(|(line, marks)| {
        // (a FIFO or a folder in its place is not opened)
        if std::fs::metadata(&path).is_ok_and(|m| !m.is_file()) {
            return Err("not a plain file".into());
        }
        let listed = lib.saved.listed;
        let io = || -> std::io::Result<()> {
            fault("sync.log")?;
            // (not opened to append: Windows can't shorten such a file)
            let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(&path)?;
            let before = f.seek(std::io::SeekFrom::End(0))?;
            let done = f.write_all(line.as_bytes()).and_then(|()| fault("sync.log.sync")).and_then(|()| {
                if !durable {
                    return Ok(());
                }
                lcc_sysmem::sync_file(&f, true)?;
                if listed {
                    return Ok(());
                }
                fault("sync.folder")?;
                lcc_sysmem::sync_folder(&lib.dir.join(lcc_catalog::library_files::DEVICE_SYNC_DIR))
            });
            if done.is_err() {
                let _ = f.set_len(before);
            }
            done
        };
        io().map_err(|e| said(&e))?;
        Ok((line.len() as u64, marks))
    });
    match written {
        Ok((len, marks)) => {
            lib.saved.log += len;
            lib.saved.marks = Some(marks);
            lib.saved.failed = false;
            lib.saved.listed |= durable;
            lib.replica.clear_changes();
            lib.dirty = false;
            #[cfg(test)]
            check(lib);
            Ok(())
        }
        Err(e) => {
            // (what of the line is on disk is not known: the whole replica is written next)
            lib.saved.marks = None;
            lib.saved.failed = true;
            log::warn!("sync: couldn't save {}: {e}", path.display());
            Err(e)
        }
    }
}

/// (tests) The whole copy and its lines give what is in memory, after every line.
#[cfg(test)]
#[allow(clippy::unwrap_used)]
fn check(lib: &Lib) {
    if lib.replica.photos.len() > 2000 {
        return;
    }
    let (back, _) = load(&lib.dir, &lib.replica.device, u64::MAX).unwrap();
    assert_eq!(serde_json::to_value(&back).unwrap(), serde_json::to_value(&lib.replica).unwrap(), "replica.json and replica.log");
}

/// Writes the whole replica now if that is due. Called before a change to the catalogue and the replica together, so
/// that the save after it only adds a line.
pub(crate) fn ready(s: &mut Session, lib: &mut Lib) -> Result<(), String> {
    if (whole_wanted(lib) || lib.saved.log > (lib.saved.json / 2).max(MIN_LOG)) && worth(lib) { whole(s, lib) } else { Ok(()) }
}

/// Puts the catalogue's changes queued from `at` on into one record, so its log has all of them or none.
pub(crate) fn one_record(s: &mut Session, at: usize) {
    if s.pending_log.len() > at.saturating_add(1) {
        let ops = s.pending_log.split_off(at);
        s.pending_log.push(Op::Batch { ops });
    }
}

/// Saves what changed and waits for the disk: a choice the person made, or a change the catalogue also got (the line
/// goes down before the command ends and the catalogue's changes are written).
pub(crate) fn now(s: &mut Session, lib: &mut Lib) {
    if lib.dirty || lib.replica.has_changes() {
        let _ = append(s, lib, true);
    }
}

/// [`now`] for the open replica.
pub(super) fn save_now(s: &mut Session) {
    if let Some(mut lib) = s.device_sync.lib.take() {
        now(s, &mut lib);
        s.device_sync.lib = Some(lib);
    }
}

/// The regular save from `sync.tick`: what changed, without waiting for the disk.
pub(super) fn periodic(s: &mut Session, lib: &mut Lib) {
    lib.saved_at = Instant::now();
    lib.kept.save(&lib.dir);
    if !lib.dirty {
        return;
    }
    let _ = ready(s, lib);
    if lib.dirty && !whole_wanted(lib) {
        let _ = append(s, lib, false);
    }
}

/// The catalogue is being closed (its changes are written) or the app quits: the whole replica, which an older version
/// of the app reads.
pub(super) fn close(s: &mut Session, lib: &mut Lib) {
    lib.kept.save(&lib.dir);
    if (lib.dirty || lib.saved.log > 0 || lib.replica.has_changes()) && whole(s, lib).is_err() && !whole_wanted(lib) {
        let _ = append(s, lib, true);
    }
}

/// The library in `dir` is opening, its catalogue at change `seq`: the one that is left is let go (written whole if its
/// catalogue is), and lines the catalogue never got are cut off.
pub(crate) fn library_opening(s: &mut Session, dir: &Path, seq: u64) {
    (s.device_sync.unread, s.device_sync.opening) = (None, None);
    if let Some(mut lib) = s.device_sync.lib.take() {
        if s.pending_log.is_empty() {
            close(s, &mut lib);
        } else {
            lib.kept.save(&lib.dir);
        }
    }
    cut(dir, seq);
}

/// Takes in a batch another device sent. `Ok`: it is on disk, in the catalogue and in the replica, and may be confirmed.
/// An error: it is sent again (and taking it a second time changes nothing). `Err(Some(_))` says what can't be written;
/// `Err(None)`: it only has to wait.
///
/// The order: the replica's line first, then the catalogue. Killed between them, the line is ahead of the catalogue and
/// not used. All the catalogue's changes go as one op, and the line names its last record. A line that can't be written
/// takes the batch back.
pub(super) fn receive(s: &mut Session, lib: &mut Lib, peer: &lcc_peer::Peer, batch: &Batch) -> Result<(), Option<String>> {
    let empty = batch.items.is_empty() && batch.accounts.is_empty();
    // (a backup holds the catalogue still: nothing could be written)
    if s.backup_running() {
        return if empty { Ok(()) } else { Err(None) };
    }
    // what isn't saved yet goes down first: a batch that then can't be saved is taken back by reading the disk
    let saved = ready(s, lib).and_then(|()| if lib.dirty || lib.replica.has_changes() { append(s, lib, false) } else { Ok(()) });
    if let Err(why) = saved {
        lib.saved.failed = true;
        return if empty { Ok(()) } else { Err(Some(why)) };
    }
    let at = s.pending_log.len();
    let seq = s.live_seq().unwrap_or(0);
    let (base, removed) = (lib.base.clone(), lib.removed.clone());
    s.sync_undo = Some(Vec::new());
    let applied = catalog::apply(s, lib, peer, batch);
    let undo = s.sync_undo.take().unwrap_or_default();
    // (refused before anything changed: a photo of it is being edited)
    applied.map_err(|_| None)?;
    one_record(s, at);
    if !batch.items.is_empty() {
        lib.generation = lib.generation.wrapping_add(1);
    }
    if empty && !lib.replica.has_changes() && s.pending_log.len() == at {
        return Ok(());
    }
    lib.dirty = true;
    if let Err(why) = append(s, lib, true) {
        take_back(s, lib, Before { at, seq, undo, base, removed });
        return Err(Some(why));
    }
    let written = persist_now(s).map(drop);
    lib.saved.failed = written.is_err();
    written.map_err(Some)
}

/// A change of the catalogue and the replica together that no batch brought ([`super::cleanup`]): on disk in the same
/// order as a received batch, and taken back the same way. `change` changes nothing when it fails.
pub(super) fn change(s: &mut Session, lib: &mut Lib, change: impl FnOnce(&mut Session, &mut Lib) -> Result<(), String>) -> Result<(), String> {
    ready(s, lib)?;
    if lib.dirty || lib.replica.has_changes() {
        append(s, lib, false)?;
    }
    let at = s.pending_log.len();
    let seq = s.live_seq().unwrap_or(0);
    let (base, removed) = (lib.base.clone(), lib.removed.clone());
    s.sync_undo = Some(Vec::new());
    let changed = change(s, lib);
    let undo = s.sync_undo.take().unwrap_or_default();
    changed?;
    one_record(s, at);
    lib.dirty = true;
    if let Err(why) = append(s, lib, true) {
        take_back(s, lib, Before { at, seq, undo, base, removed });
        return Err(why);
    }
    let written = persist_now(s).map(drop);
    lib.saved.failed = written.is_err();
    written
}

/// What was there before a batch was applied.
struct Before {
    /// How many catalogue changes were queued, and the number of the last.
    at: usize,
    seq: u64,
    /// The inverses of the batch's catalogue changes.
    undo: Vec<Op>,
    base: HashMap<String, BTreeSet<String>>,
    removed: HashMap<lcc_catalog::PhotoId, (String, lcc_sync::replica::PhotoEntry)>,
}

/// Undoes a batch whose line couldn't be written: the catalogue by the inverse changes, the replica as on disk.
fn take_back(s: &mut Session, lib: &mut Lib, before: Before) {
    for op in before.undo.into_iter().rev() {
        if let Err(e) = s.catalog.apply(op) {
            // (half taken back: nothing of it may be saved)
            log::error!("sync: a change couldn't be taken back: {e}");
            s.catalog.mark_torn();
        }
    }
    s.pending_log.truncate(before.at);
    cut(&lib.dir, before.seq);
    match load(&lib.dir, &lib.replica.device, before.seq) {
        Ok((replica, saved)) => {
            lib.replica = replica;
            lib.saved = saved;
            lib.base = before.base;
            lib.removed = before.removed;
            catalog::index(s, lib);
            (lib.revision, lib.reconciled, lib.dirty) = (None, None, false);
            lib.generation = lib.generation.wrapping_add(1);
        }
        Err(why) => {
            lib.saved.off = true;
            s.device_sync.unread = Some(Unread { dir: lib.dir.clone(), seq: before.seq, at: Instant::now(), why });
        }
    }
    lib.saved.failed = true;
}
