//! Device-side Auto Mask stroke cache (16-bit coverage in `BLOCK`-px frame blocks, GPU twin of `lcc_pipeline::masks::auto_stroke`).
//! Blocks are stored only where the window saw the full refine margin; shared across tiles of the same frame.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use lcc_raster::Rgb32f;

use crate::ctx::Buf;

pub(crate) const STORE_BYTES: usize = 512 << 20;

/// 1/8 of `vram`, clamped to `[STORE_BYTES, 1 GiB]`.
pub(crate) fn store_bytes(vram: Option<u64>) -> usize {
    vram.map_or(STORE_BYTES, |v| usize::try_from(v / 8).unwrap_or(usize::MAX).clamp(STORE_BYTES, 1 << 30))
}

pub(crate) const BLOCK: usize = 512;

/// Staleness threshold for blocks of the current view (e.g. edited/removed strokes).
const VIEW_KEEPS: Duration = Duration::from_secs(10);

/// Stroke block coverage over `rect` `(x0, y0, x1, y1)` in `pack2x16unorm` words.
pub(crate) struct Kept {
    pub rect: (usize, usize, usize, usize),
    pub packed: Buf,
}

struct Entry {
    key: u64,
    view: u64,
    pass: u64,
    used: Instant,
    /// Batch-only entries never evict interactive entries.
    batch: bool,
    /// Single-window edge block ([`put_loose`]); evicted first.
    loose: bool,
    src: Weak<Rgb32f>,
    kept: Arc<Kept>,
}

static STORE: Mutex<VecDeque<Entry>> = Mutex::new(VecDeque::new());
static PASSES: AtomicU64 = AtomicU64::new(0);
thread_local! {
    static REUSED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static REFINED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

pub(crate) fn note_refined() {
    REFINED.with(|r| r.set(r.get().saturating_add(1)));
}

pub(crate) fn refined() -> u64 {
    REFINED.with(std::cell::Cell::get)
}

pub(crate) fn pass() -> u64 {
    PASSES.fetch_add(1, Ordering::Relaxed).wrapping_add(1)
}

pub(crate) fn view(frame_lin_key: u64, generation: u64) -> u64 {
    hash((frame_lin_key, generation))
}

pub(crate) fn loose_key(view: u64, stroke: u64, plane: impl std::hash::Hash) -> u64 {
    hash(("window", view, stroke, plane))
}

pub(crate) fn key(view: u64, stroke: u64, bx: usize, by: usize) -> u64 {
    hash((view, stroke, bx, by))
}

fn hash<T: std::hash::Hash>(v: T) -> u64 {
    use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
    BuildHasherDefault::<DefaultHasher>::default().hash_one(v)
}

fn bytes_of(k: &Kept) -> usize {
    k.packed.len.saturating_mul(4)
}

fn lock() -> std::sync::MutexGuard<'static, VecDeque<Entry>> {
    STORE.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn get(src: &Arc<Rgb32f>, key: u64, pass: u64, generation: u64, batch: bool) -> Option<Arc<Kept>> {
    let mut store = lock();
    let me = Arc::downgrade(src);
    let i = store.iter().position(|e| e.key == key && Weak::ptr_eq(&e.src, &me) && e.kept.packed.generation() == generation)?;
    let mut e = store.remove(i)?;
    e.pass = pass;
    e.used = Instant::now();
    e.batch &= batch;
    let kept = e.kept.clone();
    store.push_back(e);
    REUSED.with(|r| r.set(r.get().saturating_add(1)));
    Some(kept)
}

/// Eviction order: dead photos -> `loose` -> other-view batch -> other-view interactive (if `!batch`) -> stale current-view; never evicts current `pass`.
pub(crate) fn put(src: &Arc<Rgb32f>, key: u64, view: u64, pass: u64, batch: bool, cap: usize, kept: Arc<Kept>) {
    put_entry(src, key, (view, pass), batch, false, cap, kept);
}

/// Stores a single-window edge block; evicted before shared blocks and never evicts them.
pub(crate) fn put_loose(src: &Arc<Rgb32f>, key: u64, view: u64, pass: u64, batch: bool, cap: usize, kept: Arc<Kept>) {
    put_entry(src, key, (view, pass), batch, true, cap, kept);
}

fn put_entry(src: &Arc<Rgb32f>, key: u64, (view, pass): (u64, u64), batch: bool, loose: bool, cap: usize, kept: Arc<Kept>) {
    let mut store = lock();
    store.retain(|e| e.src.strong_count() > 0);
    store.retain(|e| e.key != key);
    let now = Instant::now();
    keep(&mut store, Entry { key, view, pass, used: now, batch, loose, src: Arc::downgrade(src), kept }, cap, now);
}

fn keep(store: &mut VecDeque<Entry>, entry: Entry, cap: usize, now: Instant) {
    let mut total = store.iter().map(|e| bytes_of(&e.kept)).fold(bytes_of(&entry.kept), usize::saturating_add);
    while total > cap {
        let free = |e: &Entry| e.pass != entry.pass;
        let other = |e: &Entry| free(e) && e.view != entry.view;
        let stale = |e: &Entry| free(e) && e.view == entry.view && now.saturating_duration_since(e.used) >= VIEW_KEEPS;
        // whole strokes of single windows first; a whole stroke makes way for nothing else
        let loose = store.iter().position(|e| free(e) && e.loose);
        let pick = if entry.loose {
            loose
        } else {
            loose
                .or_else(|| store.iter().position(|e| other(e) && e.batch))
                .or_else(|| (!entry.batch).then(|| store.iter().position(other)).flatten())
                .or_else(|| store.iter().position(stale))
        };
        let Some(i) = pick else { break };
        let Some(old) = store.remove(i) else { break };
        total = total.saturating_sub(bytes_of(&old.kept));
    }
    if total <= cap {
        store.push_back(entry);
    }
}

pub(crate) fn bytes() -> usize {
    lock().iter().map(|e| bytes_of(&e.kept)).fold(0, usize::saturating_add)
}

pub(crate) fn reused() -> u64 {
    REUSED.with(std::cell::Cell::get)
}

pub(crate) fn clear() {
    let old = std::mem::take(&mut *lock());
    drop(old);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept(words: usize) -> Arc<Kept> {
        Arc::new(Kept { rect: (0, 0, 0, 0), packed: Buf::detached(words) })
    }

    fn entry(src: &Arc<Rgb32f>, key: u64, view: u64, pass: u64, batch: bool, used: Instant) -> Entry {
        Entry { key, view, pass, used, batch, loose: false, src: Arc::downgrade(src), kept: kept(10) }
    }

    fn keys(store: &VecDeque<Entry>) -> Vec<u64> {
        store.iter().map(|e| e.key).collect()
    }

    #[test]
    fn tiles_of_the_view_on_screen_never_evict_each_other() {
        let src = Arc::new(Rgb32f::new(1, 1));
        let now = Instant::now();
        let mut store = VecDeque::new();
        // a cap of 3 blocks; tile 1 keeps three, tile 2 tries two more
        for key in 0..3 {
            keep(&mut store, entry(&src, key, 7, 1, false, now), 3 * 40, now);
        }
        for key in 10..12 {
            keep(&mut store, entry(&src, key, 7, 2, false, now), 3 * 40, now);
        }
        assert_eq!(keys(&store), [0, 1, 2]);
        // another frame (Fit) makes way for this one's
        let mut store = VecDeque::new();
        keep(&mut store, entry(&src, 20, 8, 1, false, now), 3 * 40, now);
        for key in 0..3 {
            keep(&mut store, entry(&src, key, 7, 2, false, now), 3 * 40, now);
        }
        assert_eq!(keys(&store), [0, 1, 2]);
        // blocks of this frame nobody used for a while (a stroke removed) make way too
        let later = now + VIEW_KEEPS + Duration::from_secs(1);
        keep(&mut store, entry(&src, 30, 7, 3, false, later), 3 * 40, later);
        assert_eq!(keys(&store), [1, 2, 30]);
    }

    #[test]
    fn blocks_made_ahead_never_evict_the_view_on_screen() {
        let src = Arc::new(Rgb32f::new(1, 1));
        let now = Instant::now();
        let mut store = VecDeque::new();
        for key in 0..3 {
            keep(&mut store, entry(&src, key, 7, 1, false, now), 3 * 40, now);
        }
        for key in 10..13 {
            keep(&mut store, entry(&src, key, 9, 2, true, now), 3 * 40, now);
        }
        assert_eq!(keys(&store), [0, 1, 2]);
        store.pop_back();
        keep(&mut store, entry(&src, 20, 9, 3, true, now), 3 * 40, now);
        keep(&mut store, entry(&src, 21, 10, 4, true, now), 3 * 40, now);
        assert_eq!(keys(&store), [0, 1, 21]);
        // an interactive render of another frame takes the batch block's place, then the oldest
        keep(&mut store, entry(&src, 30, 8, 5, false, now), 3 * 40, now);
        keep(&mut store, entry(&src, 31, 8, 5, false, now), 3 * 40, now);
        assert_eq!(keys(&store), [1, 30, 31]);
    }

    #[test]
    fn whole_strokes_of_one_window_make_way_for_blocks() {
        let src = Arc::new(Rgb32f::new(1, 1));
        let now = Instant::now();
        let mut store = VecDeque::new();
        let mut w = entry(&src, 1, 7, 1, false, now);
        w.loose = true;
        keep(&mut store, w, 3 * 40, now);
        for key in 10..12 {
            keep(&mut store, entry(&src, key, 7, 1, false, now), 3 * 40, now);
        }
        // a block of the next tile: the whole stroke goes, not a block
        keep(&mut store, entry(&src, 20, 7, 2, false, now), 3 * 40, now);
        assert_eq!(keys(&store), [10, 11, 20]);
        let mut w = entry(&src, 2, 7, 3, false, now);
        w.loose = true;
        keep(&mut store, w, 3 * 40, now);
        assert_eq!(keys(&store), [10, 11, 20], "a whole stroke takes no block's place");
    }

    #[test]
    fn a_block_is_found_only_for_its_photo_and_device() {
        let (a, b) = (Arc::new(Rgb32f::new(1, 1)), Arc::new(Rgb32f::new(1, 1)));
        let v = view(3, 0);
        let k = key(v, 1, 0, 0);
        put(&a, k, v, pass(), false, STORE_BYTES, kept(4));
        assert!(get(&a, k, pass(), 0, false).is_some());
        assert!(get(&b, k, pass(), 0, false).is_none(), "another photo");
        assert!(get(&a, k, pass(), 7, false).is_none(), "another device");
        assert_ne!(key(view(3, 1), 1, 0, 0), k, "another device's frame");
        assert_ne!(key(v, 1, 1, 0), k, "another block");
        drop(a);
        put(&b, key(v, 5, 0, 0), v, pass(), false, STORE_BYTES, kept(4));
        assert_eq!(store_bytes(None), STORE_BYTES);
        assert_eq!(store_bytes(Some(12 << 30)), 1 << 30, "an eighth of 12 GB, at most 1 GB");
        assert_eq!(store_bytes(Some(2 << 30)), STORE_BYTES);
        assert!(lock().iter().all(|e| e.src.strong_count() > 0), "a closed photo's blocks go");
        clear();
    }
}
