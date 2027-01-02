//! Preview cache and worker pool (L3, no UI dependencies).
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod disk;
pub mod hash;
mod legacy;
pub mod lru;
pub mod pool;
mod share;

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use disk::latest_meta_key;
pub use disk::{DATA_EXT, DiskCache, decode_jpeg, encode_jpeg, jpeg_dims};
pub use hash::{Hash128, Hasher128, hash_bytes};
use lcc_raster::Rgba8;
pub use lru::{Lru, next_tick};
pub use pool::JobPool;

/// Max bytes queued for deferred disk writes; excess writes are skipped (issue #1522).
#[cfg(not(target_arch = "wasm32"))]
const MAX_QUEUED_BYTES: usize = 128 << 20;

/// A disk write to make (in the browser, at once).
struct Write {
    generation: u64,
    key: Hash128,
    img: Arc<Rgba8>,
    cost: usize,
    /// Coalesces writes in a series until quiet for [`SERIES_QUIET`].
    series: Option<u64>,
    /// `img` is the one a series is waiting to write: it takes no memory of its own.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    shared: bool,
    /// `Some` when `key` is a photo's latest picture, written together with its record (if any).
    latest: Option<LatestWrite>,
}

/// What a queued write of a photo's latest picture carries.
struct LatestWrite {
    /// The key the same picture is kept under: while that waits in a series, so does this write.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    real: Hash128,
    record: Option<Arc<[u8]>>,
    /// Which queued write of this alias it is (`Queued`).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    serial: u64,
}

/// The writes of latest pictures still to be made that count. A write asked for later, made at once or queued,
/// takes the place of the one before it, which is then dropped instead of undoing it.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct Queued {
    /// The serial of the last one noted.
    serial: u64,
    /// By alias, the serial of the write to make.
    of: std::collections::HashMap<Hash128, u64>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Queued {
    /// The next serial, now the one of the write of `alias` to make.
    fn note(&mut self, alias: Hash128) -> u64 {
        self.serial = self.serial.wrapping_add(1);
        self.of.insert(alias, self.serial);
        self.serial
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct LatestWrites {
    /// Never held across a disk access: queueing does not wait for a write.
    queued: Mutex<Queued>,
    /// One of them, by alias ([`LatestWrites::order`]), is held from telling whether a write still counts until it
    /// is made, so that none comes between. Several, so that preview builds still write side by side.
    disk: [Mutex<()>; 16],
}

#[cfg(not(target_arch = "wasm32"))]
const SERIES_QUIET: std::time::Duration = std::time::Duration::from_millis(400);

/// Max photos tracked in memory by alias before the alias map resets (disk files remain).
const MAX_ALIASES: usize = 1 << 16;

/// A photo's latest picture of a kind and its record, held together: the picture is the one in
/// memory under `real`.
#[derive(Clone)]
struct Latest {
    real: Hash128,
    record: Option<Arc<[u8]>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl LatestWrites {
    /// Held across a write of `alias`'s picture.
    fn order(&self, alias: Hash128) -> Option<std::sync::MutexGuard<'_, ()>> {
        self.disk.get((alias.0 % 16) as usize).map(|m| m.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    /// Make the write `serial` of `alias`, unless another one has taken its place.
    fn make(&self, alias: Hash128, serial: u64, write: impl FnOnce()) {
        let _order = self.order(alias);
        {
            let mut queued = self.queued.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if queued.of.get(&alias) != Some(&serial) {
                return;
            }
            queued.of.remove(&alias);
        }
        write();
    }
}

type Generation = Arc<RwLock<Option<u64>>>;

/// Rendered-thumbnail cache: memory LRU over an optional disk cache.
///
/// The methods that write return whether what they were asked to keep is on its way to the disk or
/// there: `false` means the disk cache was to hold it and does not (failures are counted in
/// [`DiskCache::failed_writes`]). Without a disk cache, and for a job from before a clear, there is
/// nothing to lose and they return `true`.
pub struct PreviewCache {
    /// Current generation; `None` once [`Self::retire`]d (nothing is read or written any more).
    /// Held to read across every disk access, so a clear or retire waits for those in progress.
    generation: Generation,
    mem: Mutex<Lru<Hash128, Arc<Rgba8>>>,
    disk: Option<Arc<DiskCache>>,
    /// A photo's latest picture of a kind (its last loupe view, its last grid thumbnail, whatever its
    /// settings were then), by alias, with the record of what it was made with
    /// ([`Self::put_latest_with`]).
    latest: Mutex<std::collections::HashMap<Hash128, Latest>>,
    /// The writer thread's queue (started with the first deferred write), and the bytes waiting in it.
    #[cfg(not(target_arch = "wasm32"))]
    writer: Mutex<Option<std::sync::mpsc::Sender<Write>>>,
    #[cfg(not(target_arch = "wasm32"))]
    latest_writes: Arc<LatestWrites>,
    queued: Arc<AtomicUsize>,
    /// Of those, the bytes that are a series' own picture ([`Write::shared`]).
    #[cfg(not(target_arch = "wasm32"))]
    shared: Arc<AtomicUsize>,
    /// The bytes and key of each series' newest queued image: the next one of the series replaces it.
    #[cfg(not(target_arch = "wasm32"))]
    series_queued: Arc<Mutex<std::collections::HashMap<u64, (usize, Hash128)>>>,
    /// [`MAX_QUEUED_BYTES`] (tests lower it).
    #[cfg(not(target_arch = "wasm32"))]
    max_queued: usize,
}

impl PreviewCache {
    /// Memory-only cache of at most `mem_bytes`.
    pub fn memory(mem_bytes: usize) -> PreviewCache {
        Self::new(mem_bytes, None)
    }

    fn new(mem_bytes: usize, disk: Option<Arc<DiskCache>>) -> PreviewCache {
        PreviewCache {
            generation: Arc::new(RwLock::new(Some(0))),
            mem: Mutex::new(Lru::new(mem_bytes)),
            disk,
            latest: Mutex::new(Default::default()),
            #[cfg(not(target_arch = "wasm32"))]
            writer: Mutex::new(None),
            #[cfg(not(target_arch = "wasm32"))]
            latest_writes: Default::default(),
            queued: Arc::new(AtomicUsize::new(0)),
            #[cfg(not(target_arch = "wasm32"))]
            shared: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            series_queued: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            max_queued: MAX_QUEUED_BYTES,
        }
    }

    /// The generation, held for as long as the disk is used; `None` once retired.
    fn live(&self) -> Option<std::sync::RwLockReadGuard<'_, Option<u64>>> {
        let current = self.generation.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        current.is_some().then_some(current)
    }

    /// A lower bound on waiting bytes than [`MAX_QUEUED_BYTES`], to reach it with small images.
    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) fn set_max_queued(&mut self, bytes: usize) {
        self.max_queued = bytes;
    }

    /// Bytes of images waiting for a deferred disk write.
    pub fn queued_bytes(&self) -> usize {
        self.queued.load(Ordering::Relaxed)
    }

    /// Memory LRU + disk cache in `dir` (at most `disk_bytes`).
    pub fn with_disk(mem_bytes: usize, dir: &Path, disk_bytes: u64) -> PreviewCache {
        Self::new(mem_bytes, Some(Arc::new(DiskCache::new(dir, disk_bytes))))
    }

    pub fn disk(&self) -> Option<&DiskCache> {
        self.disk.as_deref()
    }

    /// The disk cache, for saving to it: its size is counted on the side meanwhile, so the save
    /// doesn't wait for that.
    fn disk_to_write(&self) -> Option<&DiskCache> {
        let d = self.disk.as_ref()?;
        #[cfg(not(target_arch = "wasm32"))]
        d.count_in_background();
        Some(d)
    }

    /// The disk cache's bytes, for the interface: never waits. `None` while they are not known yet
    /// (without a disk cache too); the first call then counts them on a thread of its own (a walk of
    /// the whole folder, which Settings > Performance did on the interface's thread every frame).
    pub fn disk_size_now(self: &Arc<Self>) -> Option<u64> {
        self.disk_size_now_with(|| ())
    }

    /// [`Self::disk_size_now`] where `hold` is called when a count starts, and what it returns is kept
    /// by the counting thread until the count ends (the interface passes an activity-stack guard, so
    /// the walk of the folder shows as a task).
    pub fn disk_size_now_with<G: Send + 'static>(self: &Arc<Self>, hold: impl FnOnce() -> G) -> Option<u64> {
        let d = self.disk.as_ref()?;
        if let Some(b) = d.known_size() {
            return Some(b);
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = hold;
            Some(d.size())
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if d.claim_count() {
                let held = hold();
                let cache = Arc::downgrade(self);
                let spawned = std::thread::Builder::new().name("lc-preview-size".into()).spawn(move || {
                    let _held = held;
                    if let Some(me) = cache.upgrade()
                        && let Some(d) = &me.disk
                    {
                        d.size();
                        d.count_ended();
                    }
                });
                if spawned.is_err() {
                    d.count_ended();
                }
            }
            None
        }
    }

    pub fn get(&self, key: Hash128) -> Option<Arc<Rgba8>> {
        self.get_at(self.generation(), key)
    }

    /// A small record kept on disk beside the thumbnails ([`DiskCache::get_data`]); `None` without
    /// a disk cache, or once retired.
    pub fn get_data(&self, key: Hash128) -> Option<Vec<u8>> {
        let _live = self.live()?;
        self.disk.as_ref()?.get_data(key)
    }

    /// Keep a small record on disk beside the thumbnails ([`DiskCache::put_data`]): nothing
    /// without a disk cache, or once retired.
    pub fn put_data(&self, key: Hash128, bytes: &[u8]) -> bool {
        let Some(_live) = self.live() else { return true };
        let Some(d) = self.disk_to_write() else { return true };
        d.put_data(key, bytes)
    }

    /// Drop a record that could not be read ([`DiskCache::remove_data`]); nothing once retired.
    pub fn remove_data(&self, key: Hash128) {
        let Some(_live) = self.live() else { return };
        if let Some(d) = &self.disk {
            d.remove_data(key);
        }
    }

    /// `key` if it is held in memory (never reads the disk).
    pub fn get_in_memory(&self, key: Hash128) -> Option<Arc<Rgba8>> {
        if self.generation.read().unwrap_or_else(std::sync::PoisonError::into_inner).is_none() {
            return None;
        }
        self.mem.lock().unwrap_or_else(|e| e.into_inner()).get(&key).cloned()
    }

    /// Changes when explicitly cleared; jobs captured before that clear cannot repopulate it.
    /// A retired cache reports `u64::MAX`, which no job's generation matches.
    pub fn generation(&self) -> u64 {
        self.generation.read().unwrap_or_else(std::sync::PoisonError::into_inner).unwrap_or(u64::MAX)
    }

    pub fn get_at(&self, generation: u64, key: Hash128) -> Option<Arc<Rgba8>> {
        let current = self.generation.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        if *current != Some(generation) {
            return None;
        }
        if let Some(v) = self.mem.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
            return Some(v.clone());
        }
        let img = self.disk.as_ref()?.get_shared(key)?;
        self.mem.lock().unwrap_or_else(|e| e.into_inner()).insert(key, img.clone(), cost(&img));
        Some(img)
    }

    /// Keep `img` under `key` in memory only (never written to disk): a decoded camera JPEG the
    /// loupe steps back to.
    pub fn put_memory(&self, key: Hash128, img: Arc<Rgba8>) {
        if self.generation.read().unwrap_or_else(std::sync::PoisonError::into_inner).is_none() {
            return;
        }
        let c = cost(&img);
        self.mem.lock().unwrap_or_else(|e| e.into_inner()).insert(key, img, c);
    }

    pub fn put(&self, key: Hash128, img: Arc<Rgba8>) -> bool {
        self.put_at(self.generation(), key, img)
    }

    pub fn put_at(&self, generation: u64, key: Hash128, img: Arc<Rgba8>) -> bool {
        let current = self.generation.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        if *current != Some(generation) {
            return true;
        }
        let saved = self.disk_to_write().is_none_or(|d| d.put_shared(key, &img));
        let c = cost(&img);
        self.mem.lock().unwrap_or_else(|e| e.into_inner()).insert(key, img, c);
        saved
    }

    /// Have the picture held in memory under `key` on disk too (a write that failed, or was still
    /// waiting); `false` when it can't be put there. `true` also for a key not held.
    pub fn persist(&self, generation: u64, key: Hash128) -> bool {
        let current = self.generation.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        if *current != Some(generation) {
            return true;
        }
        let Some(d) = &self.disk else { return true };
        if d.dims(key).is_some() {
            return true;
        }
        let img = self.mem.lock().unwrap_or_else(|e| e.into_inner()).peek(&key).cloned();
        img.is_none_or(|img| d.put_shared(key, &img))
    }

    /// Like [`Self::put`], but the disk write (a JPEG encode) happens on a background thread, so
    /// the caller (a render about to hand its result to the screen) isn't held up.
    pub fn put_deferred(self: &Arc<Self>, key: Hash128, img: Arc<Rgba8>) {
        self.put_deferred_at(self.generation(), key, img);
    }

    pub fn put_deferred_at(self: &Arc<Self>, generation: u64, key: Hash128, img: Arc<Rgba8>) {
        self.put_deferred_in(generation, None, key, img);
    }

    /// [`Self::put_deferred_at`] for one of a series of images (a photo's view as an edit moves):
    /// in memory at once, and on disk only the last of the series, once it has been quiet for a
    /// moment (a high quality slider drag wrote dozens of intermediate previews).
    pub fn put_deferred_series(self: &Arc<Self>, generation: u64, series: u64, key: Hash128, img: Arc<Rgba8>) {
        self.put_deferred_in(generation, Some(series), key, img);
    }

    fn put_deferred_in(self: &Arc<Self>, generation: u64, series: Option<u64>, key: Hash128, img: Arc<Rgba8>) {
        let current = self.generation.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        if *current != Some(generation) {
            return;
        }
        let c = cost(&img);
        self.mem.lock().unwrap_or_else(|e| e.into_inner()).insert(key, img.clone(), c);
        drop(current);
        self.write_deferred(Write { generation, key, img, cost: c, series, shared: false, latest: None });
    }

    /// `img`, just kept under `real` (by [`Self::put_at`] or [`Self::put_deferred_at`]), is also
    /// its photo's latest picture of a kind: `alias` names it whatever the settings it was made
    /// with (an edited photo whose preview for its current settings is not there yet shows its last
    /// rendered picture, never the camera's unedited JPEG). In memory the alias points at `real`
    /// (the picture is kept once); on disk it has a name of its own, so the next session has it too: a
    /// second name of `real`'s file where the file system can do that and both are given the same
    /// picture (`img`, the same `Arc`), whichever is written first; else a copy (issue #2295).
    /// `now`: written before this returns (a preview build), else by the cache's writer thread.
    pub fn put_latest(self: &Arc<Self>, generation: u64, alias: Hash128, real: Hash128, img: Arc<Rgba8>, now: bool) -> bool {
        self.put_latest_with(generation, alias, real, img, now, None)
    }

    /// [`Self::put_latest`] with a small record of what the picture was made with, read back with it
    /// by [`Self::get_latest_with`] (kept beside the picture on disk too). `None` forgets the
    /// alias's record: a picture never pairs with the record of another.
    pub fn put_latest_with(
        self: &Arc<Self>,
        generation: u64,
        alias: Hash128,
        real: Hash128,
        img: Arc<Rgba8>,
        now: bool,
        meta: Option<&[u8]>,
    ) -> bool {
        let current = self.generation.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        if *current != Some(generation) {
            return true;
        }
        // (a picture read from the disk under the alias earlier is the old one)
        if alias != real {
            self.mem.lock().unwrap_or_else(|e| e.into_inner()).remove(&alias);
        }
        self.remember(alias, Latest { real, record: meta.map(Arc::from) });
        let Some(d) = self.disk_to_write() else { return true };
        // (the photo's only picture of its edit, until its next render: pruned last)
        d.keep_last_one(alias);
        if now || cfg!(target_arch = "wasm32") {
            // (a write of an earlier picture still queued, or being made, does not come after this one; nor does this
            // one come after a later one queued or asked for while it waits its turn)
            #[cfg(not(target_arch = "wasm32"))]
            {
                let serial = self.latest_writes.queued.lock().unwrap_or_else(std::sync::PoisonError::into_inner).note(alias);
                let mut saved = true;
                self.latest_writes.make(alias, serial, || saved = d.put_latest(alias, &img, meta));
                saved
            }
            #[cfg(target_arch = "wasm32")]
            d.put_latest(alias, &img, meta)
        } else {
            let c = cost(&img);
            self.write_deferred(Write {
                generation,
                key: alias,
                img,
                cost: c,
                series: None,
                shared: false,
                latest: Some(LatestWrite { real, record: meta.map(Arc::from), serial: 0 }),
            })
        }
    }

    fn remember(&self, alias: Hash128, latest: Latest) {
        let mut all = self.latest.lock().unwrap_or_else(|e| e.into_inner());
        if all.len() >= MAX_ALIASES && !all.contains_key(&alias) {
            all.clear();
        }
        all.insert(alias, latest);
    }

    /// `alias`'s latest picture and its record when the picture is held in memory.
    fn held_latest(&self, alias: Hash128) -> Option<(Arc<Rgba8>, Option<Arc<[u8]>>)> {
        let latest = self.latest.lock().unwrap_or_else(|e| e.into_inner()).get(&alias).cloned()?;
        Some((self.get_in_memory(latest.real)?, latest.record))
    }

    /// Whether the latest write of `alias`'s picture to the disk did not happen (skipped or failed):
    /// worth putting again, though memory holds it.
    pub fn latest_unsaved(&self, alias: Hash128) -> bool {
        self.disk.as_ref().is_some_and(|d| d.is_unsaved(alias))
    }

    /// The latest picture kept under `alias` ([`Self::put_latest`]): from memory when the picture it
    /// points at is still there, else from its own file on disk (then kept in memory under the alias).
    pub fn get_latest(&self, alias: Hash128) -> Option<Arc<Rgba8>> {
        self.get_latest_with(alias).map(|(img, _)| img)
    }

    /// [`Self::get_latest`] and the record kept with it ([`Self::put_latest_with`]; `None` for a
    /// picture kept without one). The record is always the one of the picture returned.
    pub fn get_latest_with(&self, alias: Hash128) -> Option<(Arc<Rgba8>, Option<Arc<[u8]>>)> {
        if let Some(pair) = self.held_latest(alias) {
            return Some(pair);
        }
        let _live = self.live()?;
        let Some(d) = &self.disk else {
            let img = self.mem.lock().unwrap_or_else(|e| e.into_inner()).get(&alias).cloned()?;
            return Some((img, None));
        };
        let (img, record) = d.latest(alias)?;
        let record: Option<Arc<[u8]>> = record.map(Arc::from);
        self.mem.lock().unwrap_or_else(|e| e.into_inner()).insert(alias, img.clone(), cost(&img));
        self.remember(alias, Latest { real: alias, record: record.clone() });
        Some((img, record))
    }

    /// The record kept with `alias`'s picture ([`Self::put_latest_with`]) without reading the picture: the one of the
    /// picture [`Self::get_latest_with`] would return, from memory when that picture is held there, else from its file.
    /// `None`: no record, or none kept with it.
    pub fn latest_meta(&self, alias: Hash128) -> Option<Arc<[u8]>> {
        let latest = self.latest.lock().unwrap_or_else(|e| e.into_inner()).get(&alias).cloned();
        match latest {
            // (without a disk there is no other picture it could belong to)
            Some(l) if self.disk.is_none() || self.get_in_memory(l.real).is_some() => l.record,
            _ => self.get_data(latest_meta_key(alias)).map(Arc::from),
        }
    }

    /// Whether a picture is kept under `key` or as the latest picture `key` aliases, in memory or on
    /// disk, without reading it (a file's existence is looked up): cheap enough for a grid cell.
    pub fn has(&self, key: Hash128) -> bool {
        if self.generation.read().unwrap_or_else(std::sync::PoisonError::into_inner).is_none() {
            return false;
        }
        let real = self.latest.lock().unwrap_or_else(|e| e.into_inner()).get(&key).map(|l| l.real);
        {
            let m = self.mem.lock().unwrap_or_else(|e| e.into_inner());
            if m.peek(&key).is_some() || real.is_some_and(|r| m.peek(&r).is_some()) {
                return true;
            }
        }
        self.disk.as_ref().is_some_and(|d| d.modified(key).is_some())
    }

    /// Queue a disk write for the writer thread (nothing without a disk); whether it was taken.
    fn write_deferred(self: &Arc<Self>, write: Write) -> bool {
        let Some(d) = &self.disk else { return true };
        // (the size is counted on the side, as for a write made here)
        #[cfg(not(target_arch = "wasm32"))]
        d.count_in_background();
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (write.generation, write.series, write.cost);
            match &write.latest {
                Some(latest) => d.put_latest(write.key, &write.img, latest.record.as_deref()),
                None => d.put_shared(write.key, &write.img),
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let (key, c, series, latest) = (write.key, write.cost, write.series, write.latest.is_some());
            let mut series_queued = self.series_queued.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            // (the queued image of the same series makes way for this one)
            let replaced = series.and_then(|s| series_queued.get(&s)).map_or(0, |q| q.0);
            let others = self.queued.load(Ordering::Relaxed).saturating_sub(replaced).saturating_sub(self.shared.load(Ordering::Relaxed));
            // (a latest picture that a series is waiting to write is the same pixels: it adds nothing)
            let shared = write.latest.as_ref().is_some_and(|l| series_queued.values().any(|q| q.1 == l.real));
            // (one image alone is always taken: a big one would otherwise never be written)
            if !shared && others > 0 && others.saturating_add(c) > self.max_queued {
                log::debug!("preview cache: disk writes are behind; this one is skipped (the image stays in memory)");
                d.note_skipped_write(key, latest);
                return false;
            }
            let mut writer = self.writer.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if writer.is_none() {
                *writer = self.start_writer(d.clone());
            }
            let Some(tx) = writer.as_ref() else {
                d.note_no_writer(key, latest);
                return false;
            };
            // (held across the send: the writer can't look for the serial before it is noted)
            let mut latest_queued = self.latest_writes.queued.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut write = write;
            write.shared = shared;
            let serial = latest_queued.serial.wrapping_add(1);
            if let Some(l) = write.latest.as_mut() {
                l.serial = serial;
            }
            self.queued.fetch_add(c, Ordering::Relaxed);
            if shared {
                self.shared.fetch_add(c, Ordering::Relaxed);
            }
            if tx.send(write).is_err() {
                self.queued.fetch_sub(c, Ordering::Relaxed);
                if shared {
                    self.shared.fetch_sub(c, Ordering::Relaxed);
                }
                *writer = None;
                d.note_no_writer(key, latest);
                return false;
            }
            if latest {
                latest_queued.serial = serial;
                latest_queued.of.insert(key, serial);
            }
            if let Some(s) = series {
                series_queued.insert(s, (c, key));
            }
            true
        }
    }

    /// The thread that makes the deferred disk writes, one after another; a series' writes wait until it is quiet
    /// and only its last is made. A latest picture whose series is waiting waits with it, so that a drag writes its
    /// latest picture once, and after the picture, so that the two can be names of one file. It holds the disk cache and the generation, not this cache, so it ends once the
    /// cache is dropped (its queue's sender with it), writing what it still holds first. A retired cache's writes
    /// are not made.
    #[cfg(not(target_arch = "wasm32"))]
    fn start_writer(&self, disk: Arc<DiskCache>) -> Option<std::sync::mpsc::Sender<Write>> {
        use std::sync::mpsc::RecvTimeoutError;
        let (tx, rx) = std::sync::mpsc::channel::<Write>();
        let generation = self.generation.clone();
        let queued = self.queued.clone();
        let shared = self.shared.clone();
        let latest_writes = self.latest_writes.clone();
        let series_queued = self.series_queued.clone();
        let spawned = std::thread::Builder::new().name("lc-preview-write".into()).spawn(move || {
            // (a job that is done with: written, or replaced before it was)
            let release = |job: &Write| {
                if job.shared {
                    shared.fetch_sub(job.cost, Ordering::Relaxed);
                }
                queued.fetch_sub(job.cost, Ordering::Relaxed);
            };
            let write = |job: Write| {
                {
                    let current = generation.read().unwrap_or_else(std::sync::PoisonError::into_inner);
                    if *current == Some(job.generation) {
                        // (a failure is counted and remembered by the disk cache)
                        match &job.latest {
                            Some(latest) => latest_writes.make(job.key, latest.serial, || {
                                let _ = disk.put_latest(job.key, &job.img, latest.record.as_deref());
                            }),
                            None => {
                                let _ = disk.put_shared(job.key, &job.img);
                            }
                        }
                    }
                }
                if let Some(s) = job.series {
                    series_queued.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&s);
                }
                release(&job);
            };
            let mut held: std::collections::HashMap<u64, (Write, std::time::Instant)> = std::collections::HashMap::new();
            // latest pictures that wait with their series: alias -> (its write, since when)
            let mut waiting: std::collections::HashMap<Hash128, (Write, std::time::Instant)> = std::collections::HashMap::new();
            loop {
                let next = if held.is_empty() && waiting.is_empty() {
                    rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
                } else {
                    rx.recv_timeout(SERIES_QUIET / 4)
                };
                match next {
                    Ok(job) => match job.series {
                        Some(series) => {
                            // (the image it replaces is never written)
                            if let Some((old, _)) = held.insert(series, (job, std::time::Instant::now())) {
                                queued.fetch_sub(old.cost, Ordering::Relaxed);
                            }
                        }
                        None => {
                            // (what this alias was waiting to write is not written any more)
                            if job.latest.is_some()
                                && let Some((old, _)) = waiting.remove(&job.key)
                            {
                                release(&old);
                            }
                            if job.latest.as_ref().is_some_and(|l| held.values().any(|(w, _)| w.key == l.real)) {
                                waiting.insert(job.key, (job, std::time::Instant::now()));
                            } else {
                                write(job);
                            }
                        }
                    },
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => {
                        for (job, _) in held.into_values().chain(waiting.into_values()) {
                            write(job);
                        }
                        return;
                    }
                }
                let quiet: Vec<u64> = held.iter().filter(|(_, (_, at))| at.elapsed() >= SERIES_QUIET).map(|(s, _)| *s).collect();
                for series in quiet {
                    if let Some((job, _)) = held.remove(&series) {
                        write(job);
                    }
                }
                // (quiet for as long as a series: between a series' next picture and its latest write, the one waiting
                // here names a picture that is no longer held, and must not be written for that)
                let ready: Vec<Hash128> = waiting
                    .iter()
                    .filter(|(_, (job, at))| {
                        at.elapsed() >= SERIES_QUIET && !job.latest.as_ref().is_some_and(|l| held.values().any(|(w, _)| w.key == l.real))
                    })
                    .map(|(alias, _)| *alias)
                    .collect();
                for alias in ready {
                    if let Some((job, _)) = waiting.remove(&alias) {
                        write(job);
                    }
                }
            }
        });
        if spawned.is_err() {
            log::warn!("preview cache: could not start the writer thread");
            return None;
        }
        Some(tx)
    }

    /// Drop everything (memory and disk). Does nothing once [`Self::retire`]d.
    pub fn clear(&self) {
        let mut generation = self.generation.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        // a retired cache no longer owns its directory (its replacement may)
        let Some(g) = generation.as_mut() else { return };
        // (never reaches u64::MAX, which stands for "retired")
        *g = g.wrapping_add(1) % u64::MAX;
        self.mem.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.latest.lock().unwrap_or_else(|e| e.into_inner()).clear();
        if let Some(d) = &self.disk {
            d.clear();
        }
    }

    /// Drop one image (memory and disk); whether there was one. Nothing once retired (the files
    /// may be the replacement cache's).
    pub fn remove(&self, key: Hash128) -> bool {
        let Some(_live) = self.live() else { return false };
        let in_mem = self.mem.lock().unwrap_or_else(|e| e.into_inner()).remove(&key).is_some();
        // (also when the picture stays under another name, and nothing is freed)
        let on_disk = self.disk.as_ref().is_some_and(|d| d.remove(key).is_some());
        in_mem || on_disk
    }

    /// The size of the image kept under `key` (memory, else disk: read from its file's header),
    /// without loading it or changing what is kept.
    pub fn dims(&self, key: Hash128) -> Option<(usize, usize)> {
        let _live = self.live()?;
        if let Some(v) = self.mem.lock().unwrap_or_else(|e| e.into_inner()).peek(&key) {
            return Some((v.width, v.height));
        }
        self.disk.as_ref()?.dims(key)
    }

    /// The size of the image kept under `key` as the next session will find it: the disk cache's,
    /// else (without one) memory's.
    pub fn saved_dims(&self, key: Hash128) -> Option<(usize, usize)> {
        let _live = self.live()?;
        match &self.disk {
            Some(d) => d.dims(key),
            None => self.mem.lock().unwrap_or_else(|e| e.into_inner()).peek(&key).map(|v| (v.width, v.height)),
        }
    }

    /// Whether `key` is held in memory or on disk (without reading it).
    pub fn contains(&self, key: Hash128) -> bool {
        let Some(_live) = self.live() else { return false };
        self.mem.lock().unwrap_or_else(|e| e.into_inner()).contains(&key) || self.disk.as_ref().is_some_and(|d| d.modified(key).is_some())
    }

    /// Stop this cache object for good, leaving its disk files alone: called when another cache
    /// object replaces it (a library reopened or another one opened). Jobs still holding it then
    /// can neither read nor write through it, so a later clear of the replacement's directory
    /// (possibly the same one) can't be repopulated by them. Waits for writes in progress, like
    /// [`Self::clear`].
    pub fn retire(&self) {
        let mut generation = self.generation.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        *generation = None;
        self.mem.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    /// Use tick ([`next_tick`]) of the least recently used image in memory.
    pub fn oldest_tick(&self) -> Option<u64> {
        self.mem.lock().unwrap_or_else(|e| e.into_inner()).oldest_tick()
    }

    /// Drop the least recently used image from memory (it stays on disk); returns its bytes.
    pub fn evict_oldest(&self) -> Option<usize> {
        self.mem.lock().unwrap_or_else(|e| e.into_inner()).pop_oldest()
    }

    /// Change the memory budget (bytes), evicting at once if needed.
    pub fn set_mem_budget(&self, bytes: usize) {
        let mut m = self.mem.lock().unwrap_or_else(|e| e.into_inner());
        m.set_budget(bytes);
        while m.cost() > bytes && m.len() > 1 {
            m.pop_oldest();
        }
    }

    /// (entries, bytes) held in memory.
    pub fn mem_usage(&self) -> (usize, usize) {
        let m = self.mem.lock().unwrap_or_else(|e| e.into_inner());
        (m.len(), m.cost())
    }
}

fn cost(img: &Rgba8) -> usize {
    img.width * img.height * 4 + 64
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod share_tests;
