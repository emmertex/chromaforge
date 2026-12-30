//! Smart previews fetched only because a photo was opened (on a device that takes less of its
//! collection, Thumbnails say): kept under a disk budget, the least recently viewed going first.
//!
//! What a collection's take asks for is never counted here: a preview is "on open" while the photo
//! holds a preview ([`Depth::Preview`]) that no collection takes it at ([`Replica::depth_wanted`] below
//! a preview), whatever brought it. Each such preview's size and when it was last on screen are kept in
//! `<catalogue>/sync/previews.json` (a small file of its own: viewing a photo must not rewrite the
//! replica). [`sweep`] brings that list in line with the replica when the catalogue opens, so previews
//! held before the list existed, and those a collection stopped taking, count from then on.
//!
//! An evicted preview's file goes, and the photo holds its thumbnail again ([`Depth::Thumb`]; nothing
//! when that is gone too): it is wanted no more than its collections take, so it is fetched again only
//! when it is opened again ([`Session::sync_view`]). Other devices never learn what this one holds
//! (`Item::Photo::here` is not read), and one that asks this device for the preview is told it isn't
//! here, as for any file it lacks.
//!
//! [`Replica::depth_wanted`]: lcc_sync::Replica::depth_wanted

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use lcc_catalog::PhotoId;
use lcc_sync::pill::Depth;
use serde::{Deserialize, Serialize};

use super::{Lib, lock, now_ms, touched};
use crate::Session;

/// The least the automatic budget keeps (where the drive has room for it).
pub const AUTO_MIN: u64 = 1 << 30;
/// The most the automatic budget keeps, however large the drive.
pub const AUTO_MAX: u64 = 16 << 30;
/// The automatic budget's share of the drive's size.
pub const AUTO_SHARE: u64 = 20;
/// The automatic budget when the drive's size is unknown.
const AUTO_UNKNOWN: u64 = 2 << 30;
/// Photos either side of the one on screen (in the view's order) whose previews stay.
const NEIGHBOURS: usize = 2;
/// How long a free-space reading serves.
const DISK_EVERY: std::time::Duration = std::time::Duration::from_secs(60);

/// One preview kept because its photo was opened.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Entry {
    /// When the photo was last on screen (Unix ms).
    pub viewed: u64,
    /// The preview file's size.
    pub bytes: u64,
}

/// The previews kept because their photos were opened, by photo key.
#[derive(Default)]
pub(crate) struct Kept {
    pub entries: BTreeMap<String, Entry>,
    /// Changed since it was last written.
    pub dirty: bool,
    /// The drive's (free, total) bytes, and when they were read.
    disk: Option<(Instant, Option<(u64, u64)>)>,
}

fn path(dir: &Path) -> PathBuf {
    dir.join(lcc_catalog::library_files::DEVICE_SYNC_DIR).join("previews.json")
}

/// The largest list read (some 100 bytes a preview).
const MAX_FILE: u64 = 64 << 20;

/// The list kept in `p` of at most `max` bytes (a FIFO or a device in its place is not opened): `None` when it can't be used.
fn read_entries(p: &Path, max: u64) -> Option<BTreeMap<String, Entry>> {
    serde_json::from_slice(&lcc_readcap::read(p, max).ok()?).ok()
}

impl Kept {
    pub fn load(dir: &Path) -> Kept {
        let p = path(dir);
        let entries = read_entries(&p, MAX_FILE).unwrap_or_default();
        Kept { entries, dirty: false, disk: None }
    }

    /// Writes the list when it changed (nothing for a catalogue that never kept one).
    pub fn save(&mut self, dir: &Path) {
        if !self.dirty {
            return;
        }
        let p = path(dir);
        if self.entries.is_empty() && !p.is_file() {
            self.dirty = false;
            return;
        }
        let written = serde_json::to_vec(&self.entries).map_err(|e| e.to_string()).and_then(|bytes| {
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            lcc_catalog::safe_file::write_atomic(&p, &bytes).map_err(|e| e.to_string())
        });
        match written {
            Ok(()) => self.dirty = false,
            Err(e) => log::warn!("sync: couldn't save {}: {e}", p.display()),
        }
    }

    /// Photo `key` is on screen now: its preview, if one is kept, is the most recently viewed.
    pub fn viewed(&mut self, key: &str, at: u64) {
        if let Some(e) = self.entries.get_mut(key) {
            e.viewed = at;
            self.dirty = true;
        }
    }

    /// The drive of `dir`: (free, total) bytes, read at most once a minute.
    fn disk(&mut self, dir: &Path) -> Option<(u64, u64)> {
        match self.disk {
            Some((at, d)) if at.elapsed() < DISK_EVERY => d,
            _ => {
                let d = crate::cmd::folders::disk_space(&dir.to_string_lossy());
                self.disk = Some((Instant::now(), d));
                d
            }
        }
    }
}

/// The automatic budget for on-open previews: a share ([`AUTO_SHARE`]) of the drive's size, between
/// [`AUTO_MIN`] and [`AUTO_MAX`], so it scales with each device's storage; never more than half the room
/// there is for it (`free` plus what the previews take, `used`), so a nearly full device gives space back.
/// The drive unknown: [`AUTO_UNKNOWN`].
pub fn automatic_bytes(disk: Option<(u64, u64)>, used: u64) -> u64 {
    let Some((free, total)) = disk else { return AUTO_UNKNOWN };
    let want = (total / AUTO_SHARE).clamp(AUTO_MIN, AUTO_MAX);
    want.min(free.saturating_add(used) / 2)
}

/// Whether photo `key` holds a preview no collection takes it at (one fetched on open).
fn on_open(s: &Session, lib: &Lib, key: &str) -> bool {
    let held = lib.replica.photos.get(key).is_some_and(|e| e.have == Depth::Preview && e.ghost.is_none());
    held && lib.replica.depth_wanted(key) < Depth::Preview
        && lib.keys.get(key).and_then(|id| s.catalog.photo(*id)).is_some_and(|p| !crate::remote::is_link_only(p))
}

fn preview_path(s: &Session, lib: &Lib, key: &str) -> Option<PathBuf> {
    let p = lib.keys.get(key).and_then(|id| s.catalog.photo(*id))?;
    Some(crate::smart::sharded_file_path(s.media.smart_dir.as_ref()?, p))
}

/// The preview of `key` arrived: kept as an on-open one when no collection takes it at a preview.
pub(crate) fn arrived(s: &Session, lib: &mut Lib, key: &str) -> bool {
    if !on_open(s, lib, key) {
        return false;
    }
    let bytes = preview_path(s, lib, key).and_then(|p| std::fs::metadata(p).ok()).map_or(0, |m| m.len());
    lib.kept.entries.insert(key.to_string(), Entry { viewed: now_ms(), bytes });
    lib.kept.dirty = true;
    true
}

/// Brings the list in line with the replica (the catalogue was opened): a preview held that no collection
/// takes counts as on-open (viewed now, when it wasn't listed), and an entry whose photo holds no preview
/// any more goes.
pub(crate) fn sweep(s: &Session, lib: &mut Lib) {
    let before = lib.kept.entries.len();
    let held: Vec<String> = lib.replica.photos.iter().filter(|(_, e)| e.have == Depth::Preview).map(|(k, _)| k.clone()).collect();
    let held_set: HashSet<&String> = held.iter().collect();
    lib.kept.entries.retain(|k, _| held_set.contains(k));
    let mut changed = lib.kept.entries.len() != before;
    let now = now_ms();
    for key in held {
        if lib.kept.entries.contains_key(&key) || !on_open(s, lib, &key) {
            continue;
        }
        let Some(meta) = preview_path(s, lib, &key).and_then(|p| std::fs::metadata(p).ok()) else { continue };
        lib.kept.entries.insert(key, Entry { viewed: now, bytes: meta.len() });
        changed = true;
    }
    lib.kept.dirty |= changed;
}

/// Bytes the on-open previews take, and the budget for them (the setting, or [`automatic_bytes`]).
pub(crate) fn usage(s: &Session, lib: &mut Lib) -> (u64, u64, u64) {
    let used: u64 = lib.kept.entries.iter().filter(|(k, _)| on_open(s, lib, k)).map(|(_, e)| e.bytes).sum();
    let auto = automatic_bytes(lib.kept.disk(&lib.dir.clone()), used);
    let budget = match s.device_sync.keep_mb {
        0 => auto,
        mb => u64::from(mb) << 20,
    };
    (used, budget, auto)
}

/// The photos whose previews stay whatever the budget: the one on screen and its neighbours.
fn protected(s: &mut Session) -> HashSet<PhotoId> {
    let Some((id, _)) = s.device_sync.viewing else { return HashSet::new() };
    let (_, ids) = s.visible_shared();
    let mut out: HashSet<PhotoId> = HashSet::from([id]);
    if let Some(i) = ids.iter().position(|p| *p == id) {
        out.extend(ids.iter().skip(i.saturating_sub(NEIGHBOURS)).take(2 * NEIGHBOURS + 1).copied());
    }
    out
}

/// Deletes on-open previews, the least recently viewed first, until they fit the budget. Never the
/// photo on screen or its neighbours, one whose edits a device hasn't confirmed, nor one whose file is
/// travelling. Says how many went.
pub(crate) fn evict(s: &mut Session) -> usize {
    if s.device_sync.lib.is_none() {
        return 0;
    }
    let keep = protected(s);
    let moving: HashSet<String> = s.device_sync.hub.as_ref().map(|h| lock(&h.moving).clone()).unwrap_or_default();
    let Some(mut lib) = s.device_sync.lib.take() else { return 0 };
    let (mut used, budget, _) = usage(s, &mut lib);
    let mut gone = 0;
    if used > budget {
        let mut order: Vec<(u64, String, u64)> =
            lib.kept.entries.iter().filter(|(k, _)| on_open(s, &lib, k)).map(|(k, e)| (e.viewed, k.clone(), e.bytes)).collect();
        order.sort();
        for (_, key, bytes) in order {
            if used <= budget {
                break;
            }
            let Some(id) = lib.keys.get(&key).copied() else { continue };
            if keep.contains(&id) || moving.contains(&key) || lib.replica.photo_ahead(&key) {
                continue;
            }
            let Some(file) = preview_path(s, &lib, &key) else { continue };
            match std::fs::remove_file(&file) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    log::warn!("sync: couldn't remove the preview {}: {e}", file.display());
                    continue;
                }
            }
            let thumb = s.catalog.photo(id).zip(s.media.thumb_dir.as_ref()).map(|(p, d)| crate::smart::sharded_file_path(d, p));
            let have = if thumb.is_some_and(|t| t.is_file()) { Depth::Thumb } else { Depth::None };
            lib.replica.set_have(&key, have);
            if have < lib.depth_wanted(&key) {
                lib.wanting.insert(key.clone());
            }
            lib.kept.entries.remove(&key);
            lib.kept.dirty = true;
            s.media.availability.removed(&file.to_string_lossy());
            s.media.forget(id);
            used = used.saturating_sub(bytes);
            gone += 1;
        }
    }
    if gone > 0 {
        log::info!("sync: {gone} previews of opened photos removed to stay under {} MB", budget >> 20);
        touched(&mut lib);
    }
    s.device_sync.lib = Some(lib);
    gone
}

#[cfg(test)]
mod tests_hostile_reads {
    use super::*;

    #[test]
    fn a_fifo_for_the_kept_list_is_not_opened_and_is_an_empty_list() {
        let dir = lcc_testkit::TempDir::new("lc-sync-kept-fifo");
        std::fs::create_dir_all(dir.join("sync")).unwrap();
        if !lcc_testkit::make_fifo(&path(&dir)) {
            lcc_testkit::skip!(System, "mkfifo is not available");
            return;
        }
        let d = dir.to_path_buf();
        assert!(lcc_testkit::within(10, move || Kept::load(&d).entries.is_empty()).expect("a FIFO must not be opened"));
    }

    #[test]
    fn a_kept_list_is_read_at_the_limit_and_not_one_byte_past_it() {
        let dir = lcc_testkit::TempDir::new("lc-sync-kept-cap");
        let file = dir.join("previews.json");
        for (len, read) in [(9, true), (10, true), (11, false)] {
            let mut text = String::from("{}");
            text.push_str(&" ".repeat(len - 2));
            std::fs::write(&file, text).unwrap();
            assert_eq!(read_entries(&file, 10).is_some(), read, "{len} bytes under a limit of 10");
        }
    }
}
