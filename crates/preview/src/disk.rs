//! Disk thumbnail cache: `<dir>/<2 hex>/<32 hex>.lcthumb`, bounded in bytes (pruned oldest-mtime-first to 80% budget).
//! Temp+rename writes (no fsync); corrupt files are deleted. Uses `.lcthumb` (migrating legacy `.jpg`) and `.nomedia`/tag
//! so OS galleries ignore it (#610, #1066). Only touches own-shape files (#98); ignores symlinked shards (#1504).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError, RwLock};

use lcc_raster::Rgba8;

use crate::Hash128;
use crate::share::{self, Recent, Stamp, is_real_dir};

mod count;

const QUALITY: u8 = 90;

pub const EXT: &str = "lcthumb";
const OLD_EXT: &str = "jpg";
pub const DATA_EXT: &str = "lcdata";

/// Min age before a read updates mtime (avoids write amplification on launch).
pub const STALE: std::time::Duration = std::time::Duration::from_secs(7 * 24 * 3600);

/// Marker file written after `take_over_old` completes a full pass.
const TIDIED: &str = crate::legacy::TIDIED;

/// Files an operating system leaves in a folder that was looked at: nobody's, and no reason
/// to take a folder for more than a cache.
const DROPPINGS: [&str; 3] = [".DS_Store", "desktop.ini", "Thumbs.db"];

/// The file that says a folder is a cache, for backup programs and the like (the Cache
/// Directory Tagging Specification: the first line is the signature).
pub const TAG: &str = "CACHEDIR.TAG";
/// The text of the [`TAG`] file.
fn tag_text() -> String {
    let app = lcc_brand::DISPLAY_NAME;
    format!(
        "Signature: 8a477f597d28d172789f06886806bc55\n\
# This folder holds {app}'s thumbnail cache. It is safe to delete: {app} renders what it needs again.\n\
# See https://bford.info/cachedir/\n"
    )
}

/// Write `bytes` as a new file at `path`: whatever is at that name already (a leftover, or a
/// link) is removed first, the link itself and never what it points to, and the file is then
/// created exclusively, so a write never follows a link planted in the cache folder (issue #2122).
fn write_fresh(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    if std::fs::symlink_metadata(path).is_ok() {
        std::fs::remove_file(path)?;
    }
    std::fs::OpenOptions::new().write(true).create_new(true).open(path)?.write_all(bytes)
}

/// Most bytes of one cache entry read into memory or written (a thumbnail is a few hundred KB; a
/// 1:1 preview of a 200 MP photo is tens of MB).
pub(crate) const MAX_ENTRY_BYTES: u64 = 128 << 20;

/// The entry at `path`, with what its file looked like: a plain file within [`MAX_ENTRY_BYTES`], never read
/// through a link, and looked at before it is opened, so a link or a FIFO planted in the cache is neither followed
/// nor waited on (upstream #3728).
fn read_regular(path: &Path) -> Result<(Vec<u8>, std::fs::Metadata), lcc_readcap::ReadError> {
    let (mut f, len) = lcc_readcap::open_read(path, lcc_readcap::Follow::Never)?;
    let meta = f.metadata()?;
    let bytes = lcc_readcap::read_opened(len, MAX_ENTRY_BYTES, |out, limit| lcc_readcap::read_to_end_at_most(&mut f, out, limit))?;
    Ok((bytes, meta))
}

/// Most keys remembered as not saved ([`DiskCache::is_unsaved`]) before the set starts over.
const MAX_UNSAVED: usize = 1 << 16;

/// Where the record of an alias's picture is kept ([`DiskCache::put_latest`]): its own inverse, so
/// the record's key also names the alias ([`DiskCache::prune`] keeps the two together).
pub(crate) fn latest_meta_key(alias: Hash128) -> Hash128 {
    Hash128(alias.0 ^ 0x6c61_7465_7374_2d6d_6574_612d_7265_636f)
}

pub struct DiskCache {
    dir: PathBuf,
    /// Bytes the cache may hold (changed in place by [`DiskCache::set_budget`]).
    budget: AtomicU64,
    /// Bytes on disk (`None` until first scanned). Held across the first scan of the folder and each
    /// file's write: never taken on the interface's thread, which reads [`Self::known_size`]. Only
    /// this file's methods take it, so that rule lives here.
    total: Mutex<Option<u64>>,
    /// A copy of `total` that never waits ([`UNKNOWN`] until first scanned): the interface shows
    /// the cache's size every frame and must not wait for a scan or a write.
    known: AtomicU64,
    /// One walk of the folder at a time ([`Self::walk`]).
    counting: Mutex<()>,
    /// The names that changed while a walk runs (`None`: none runs).
    changed: Mutex<Option<HashSet<PathBuf>>>,
    /// A background count for [`Self::known_size`] is running ([`Self::claim_count`],
    /// [`crate::PreviewCache::disk_size_now_with`]).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    sizing: std::sync::atomic::AtomicBool,
    pub hits: AtomicU64,
    pub misses: AtomicU64,
    pub writes: AtomicU64,
    /// Writes that did not reach the disk (it is full or read-only, or the entry is too large).
    pub failed_writes: AtomicU64,
    /// Deferred writes given up because too many bytes were already waiting.
    pub skipped_writes: AtomicU64,
    /// One prune at a time (and no prune while the cache is cleared).
    pruning: Mutex<()>,
    /// Held to write while a picture and its record are replaced ([`Self::put_latest`]), to read
    /// while the two are read, so neither is seen with the other's partner.
    pairs: RwLock<()>,
    /// Pictures whose latest write did not happen ([`Self::is_unsaved`]).
    unsaved: Mutex<std::collections::HashSet<u128>>,
    /// The thumbnails read in this session: a full cache lets them go last ([`Self::prune`]).
    read: Mutex<std::collections::HashSet<u128>>,
    /// Pictures a full cache lets go only after everything else ([`Self::keep_last`]): the edited
    /// photos' latest previews, the only pictures of their edits (a photo as shot has its camera JPEG).
    last: Mutex<std::collections::HashSet<u128>>,
    /// The set of [`Self::keep_last`] is being worked out (in the background, issue #979): a full
    /// cache prunes nothing meanwhile, so the pictures to keep last are not let go before they are known.
    last_pending: std::sync::atomic::AtomicBool,
    /// Which files hold which pictures, so a second name for one is a link to it (issue #2295).
    recent: Recent,
    /// The last link could not be made (a drive without hard links): [`Self::put_latest`] then
    /// encodes before it takes its lock.
    links_failed: std::sync::atomic::AtomicBool,
    /// Tests only: as on a drive without hard links.
    #[cfg(test)]
    pub(crate) no_links: std::sync::atomic::AtomicBool,
    /// Tests only: no file says how many names it has.
    #[cfg(test)]
    pub(crate) cannot_ask: std::sync::atomic::AtomicBool,
    /// Tests only: run once, between a walk's listing and its sum.
    #[cfg(test)]
    pub(crate) during_count: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Tests only: how many names a prune takes away before it stops.
    #[cfg(test)]
    pub(crate) deletions_left: std::sync::atomic::AtomicUsize,
}

impl DiskCache {
    pub fn new(dir: &Path, budget: u64) -> DiskCache {
        DiskCache {
            dir: dir.to_path_buf(),
            budget: AtomicU64::new(budget),
            total: Mutex::new(None),
            known: AtomicU64::new(UNKNOWN),
            counting: Default::default(),
            changed: Default::default(),
            sizing: Default::default(),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            writes: AtomicU64::new(0),
            failed_writes: AtomicU64::new(0),
            skipped_writes: AtomicU64::new(0),
            pruning: Default::default(),
            pairs: Default::default(),
            unsaved: Default::default(),
            read: Mutex::new(Default::default()),
            last: Mutex::new(Default::default()),
            last_pending: Default::default(),
            recent: Default::default(),
            links_failed: Default::default(),
            #[cfg(test)]
            no_links: Default::default(),
            #[cfg(test)]
            cannot_ask: Default::default(),
            #[cfg(test)]
            during_count: Default::default(),
            #[cfg(test)]
            deletions_left: std::sync::atomic::AtomicUsize::new(usize::MAX),
        }
    }

    /// Let the pictures under `keys` go last when the cache is full (after the ones read in this
    /// session too): the edited photos' latest previews (a full cache pruned the rendered edits and
    /// the loupe had nothing but the unedited camera JPEG). Added to the set (keys added one by one
    /// with [`Self::keep_last_one`] meanwhile stay), and the set is known from now on
    /// ([`Self::keep_last_pending`]).
    pub fn keep_last(&self, keys: impl IntoIterator<Item = Hash128>) {
        self.last.lock().unwrap_or_else(|e| e.into_inner()).extend(keys.into_iter().map(|k| k.0));
        self.last_pending.store(false, Ordering::Release);
    }

    /// Say that [`Self::keep_last`]'s set is being worked out: until it is given (or
    /// [`Self::keep_last_unknown`] says it won't be), a full cache prunes nothing.
    pub fn keep_last_pending(&self) {
        self.last_pending.store(true, Ordering::Release);
    }

    /// The set [`Self::keep_last_pending`] waited for won't come (the work was stopped): the cache
    /// prunes again as it fills, with the keys it has.
    pub fn keep_last_unknown(&self) {
        self.last_pending.store(false, Ordering::Release);
    }

    /// Whether [`Self::keep_last`]'s set is still being worked out.
    pub fn is_keep_last_pending(&self) -> bool {
        self.last_pending.load(Ordering::Acquire)
    }

    /// Whether `key` is among the pictures a full cache lets go last ([`Self::keep_last`]).
    pub fn is_kept_last(&self, key: Hash128) -> bool {
        goes_last(&self.last.lock().unwrap_or_else(|e| e.into_inner()), key.0)
    }

    /// Whether the last write meant to put the picture of `key` on disk did not happen (skipped or
    /// failed): the file, if there is one, is an older picture.
    pub(crate) fn is_unsaved(&self, key: Hash128) -> bool {
        self.unsaved.lock().unwrap_or_else(PoisonError::into_inner).contains(&key.0)
    }

    fn mark_saved(&self, key: Hash128, saved: bool) {
        let mut unsaved = self.unsaved.lock().unwrap_or_else(PoisonError::into_inner);
        if saved {
            unsaved.remove(&key.0);
        } else {
            if unsaved.len() >= MAX_UNSAVED {
                unsaved.clear();
            }
            unsaved.insert(key.0);
        }
    }

    /// Count a write that did not reach the disk (said once at `warn`, then quietly).
    fn note_failed_write(&self, p: &Path, why: &dyn std::fmt::Display) {
        if self.failed_writes.fetch_add(1, Ordering::Relaxed) == 0 {
            log::warn!("preview cache: could not write {}: {why} (later failures are not repeated here)", p.display());
        } else {
            log::debug!("preview cache: could not write {}: {why}", p.display());
        }
    }

    /// The deferred write of `key` was given up (`latest`: it was a photo's latest picture).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn note_skipped_write(&self, key: Hash128, latest: bool) {
        self.skipped_writes.fetch_add(1, Ordering::Relaxed);
        if latest {
            self.mark_saved(key, false);
        }
    }

    /// The deferred write of `key` could not be handed to a writer.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn note_no_writer(&self, key: Hash128, latest: bool) {
        self.note_failed_write(&self.path(key), &"no writer thread");
        if latest {
            self.mark_saved(key, false);
        }
    }

    /// Add one key to [`Self::keep_last`]'s set.
    pub fn keep_last_one(&self, key: Hash128) {
        self.last.lock().unwrap_or_else(|e| e.into_inner()).insert(key.0);
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Bytes the cache may hold.
    pub fn budget(&self) -> u64 {
        self.budget.load(Ordering::Relaxed)
    }

    /// Change the budget in place: the files stay valid (they are keyed by content), so a resize
    /// keeps them; a smaller budget is enforced by the next write, like any other overflow.
    pub fn set_budget(&self, bytes: u64) {
        self.budget.store(bytes, Ordering::Relaxed);
    }

    fn path(&self, key: Hash128) -> PathBuf {
        self.named(key, EXT)
    }

    fn named(&self, key: Hash128, ext: &str) -> PathBuf {
        let hex = key.to_string();
        // (32 hex digits: the first two are there)
        self.dir.join(hex.get(..2).unwrap_or("00")).join(format!("{hex}.{ext}"))
    }

    /// The file's bytes: under its name, or under the name it had before ([`OLD_EXT`]), which
    /// it then no longer has.
    fn read(&self, key: Hash128) -> Option<(PathBuf, Vec<u8>, std::fs::Metadata)> {
        let p = self.path(key);
        // a shard that is a symlink (or junction) leads outside the cache: nothing is read
        // through it, under either name
        if !p.parent().is_some_and(is_real_dir) {
            return None;
        }
        if let Ok((bytes, meta)) = read_regular(&p) {
            return Some((p, bytes, meta));
        }
        let old = self.named(key, OLD_EXT);
        let Ok((bytes, meta)) = read_regular(&old) else {
            // (taken over by the tidying between the two looks: it is under the new name now)
            return read_regular(&p).ok().map(|(bytes, meta)| (p, bytes, meta));
        };
        // (taken over; if that can't be done it is read where it is, and tried again next time)
        match std::fs::rename(&old, &p) {
            Ok(()) => Some((p, bytes, meta)),
            Err(_) => Some((old, bytes, meta)),
        }
    }

    pub fn get(&self, key: Hash128) -> Option<Rgba8> {
        self.get_from(key).map(|(img, ..)| img)
    }

    /// [`Self::get`] as a shared picture, remembered as what its file holds: kept under another
    /// key too ([`Self::put_shared`]), it is that file under a second name.
    pub(crate) fn get_shared(&self, key: Hash128) -> Option<std::sync::Arc<Rgba8>> {
        let (img, path, stamp) = self.get_from(key)?;
        let img = std::sync::Arc::new(img);
        if let Some(stamp) = stamp {
            self.recent.remember(&img, &path, stamp);
        }
        Some(img)
    }

    /// [`Self::get`], with the file it was read from and what that file looked like (`None`: it
    /// may have changed meanwhile).
    fn get_from(&self, key: Hash128) -> Option<(Rgba8, PathBuf, Option<Stamp>)> {
        let Some((p, bytes, meta)) = self.read(key) else {
            self.misses.fetch_add(1, Ordering::Relaxed);
            return None;
        };
        // (a file cut short decodes with its end grey: it counts as unreadable)
        match is_whole_jpeg(&bytes).then(|| decode_jpeg(&bytes)).flatten() {
            Some(img) => {
                self.hits.fetch_add(1, Ordering::Relaxed);
                // Recency for pruning, without a write for every read: it is remembered here for
                // this session, and only a file that was not used for a long while has its date
                // brought forward (for the sessions after).
                self.read.lock().unwrap_or_else(|e| e.into_inner()).insert(key.0);
                #[allow(clippy::disallowed_methods)] // after a successful std::fs call: never reached in the browser
                let now = std::time::SystemTime::now();
                let unused = std::fs::metadata(&p).and_then(|m| m.modified()).ok().and_then(|at| now.duration_since(at).ok());
                let mut stamp = Some(Stamp::of(&meta));
                if unused.is_some_and(|d| d > STALE)
                    && let Ok(mut f) = std::fs::File::options().read(true).write(true).open(&p)
                {
                    // (the date and the stamp from one open file, and only if it still holds what
                    // was decoded)
                    use std::io::Read;
                    let mut again = Vec::with_capacity(bytes.len());
                    let same = (&mut f).take(MAX_ENTRY_BYTES).read_to_end(&mut again).is_ok() && again == bytes;
                    let _ = f.set_modified(now);
                    stamp = f.metadata().ok().filter(|_| same).map(|m| Stamp::of(&m));
                }
                Some((img, p, stamp))
            }
            None => {
                log::warn!("preview cache: dropping unreadable {}", p.display());
                {
                    let mut total = self.total.lock().unwrap_or_else(|e| e.into_inner());
                    let freed = self.weight(&p);
                    if std::fs::remove_file(&p).is_ok() {
                        self.note(&p);
                        self.account(&mut total, freed, 0);
                    }
                    self.recent.forget(&p);
                }
                self.misses.fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }

    /// The size (width, height) of the picture kept under `key`, read from the start of its file
    /// only (no decode, no hit counted, nothing written): whether a preview is there and big
    /// enough, without loading it.
    pub fn dims(&self, key: Hash128) -> Option<(usize, usize)> {
        jpeg_dims(&self.head(key)?)
    }

    /// [`Self::dims`] of a picture that carries no colour profile, as every one this cache writes: what another
    /// picture may be scaled from without asking what colours its numbers mean.
    pub fn plain_dims(&self, key: Hash128) -> Option<(usize, usize)> {
        let head = self.head(key)?;
        (!head.windows(11).any(|w| w == b"ICC_PROFILE")).then(|| jpeg_dims(&head)).flatten()
    }

    /// The start of the file kept under `key`.
    fn head(&self, key: Hash128) -> Option<Vec<u8>> {
        use std::io::Read;
        let p = self.path(key);
        if !p.parent().is_some_and(is_real_dir) {
            return None;
        }
        // (a plain file only, looked at before it is opened: this runs on the interface's thread)
        let open = |p: &Path| lcc_readcap::open_read(p, lcc_readcap::Follow::Never);
        let (f, _) = open(&p).or_else(|_| open(&self.named(key, OLD_EXT))).ok()?;
        let mut head = Vec::with_capacity(HEADER_BYTES as usize);
        f.take(HEADER_BYTES).read_to_end(&mut head).ok()?;
        Some(head)
    }

    /// Keep `img` under `key`; whether it is on disk now.
    #[must_use]
    pub fn put(&self, key: Hash128, img: &Rgba8) -> bool {
        let ok = self.encode(key, img).is_some_and(|bytes| self.write(self.path(key), &bytes));
        self.mark_saved(key, ok);
        ok
    }

    /// `img` as the cache stores it; `None` (counted as a failed write) for what `get` would refuse
    /// to read back, or what can't be encoded.
    fn encode(&self, key: Hash128, img: &Rgba8) -> Option<Vec<u8>> {
        let bytes = fits_cache(img.width, img.height).then(|| encode_jpeg(img)).flatten();
        if bytes.is_none() {
            self.note_failed_write(&self.path(key), &format_args!("a {}×{} picture is not one the cache holds", img.width, img.height));
        }
        bytes
    }

    #[cfg(test)]
    pub(crate) fn remembered(&self) -> usize {
        self.recent.len()
    }

    /// [`Self::put`] for a shared picture: where a file already holds exactly this one, `key` is
    /// made a second name of that file, with no encoding and no second copy (issue #2295).
    #[must_use]
    pub(crate) fn put_shared(&self, key: Hash128, img: &std::sync::Arc<Rgba8>) -> bool {
        let mut over = false;
        let ok = self.keep_picture(key, img, None, &mut over);
        self.mark_saved(key, ok);
        self.prune_if(over);
        ok
    }

    /// Put `img` under `key`: one more name of a file that holds it where that can be done, else
    /// written from `encoded` (`None`: encoded here). Counts a failure; sets `over` when the cache
    /// is then over its budget.
    fn keep_picture(&self, key: Hash128, img: &std::sync::Arc<Rgba8>, encoded: Option<Vec<u8>>, over: &mut bool) -> bool {
        let p = self.path(key);
        {
            let mut total = self.total.lock().unwrap_or_else(PoisonError::into_inner);
            if self.link(&mut total, &p, img) {
                *over |= self.is_over(&total);
                return true;
            }
        }
        let Some(bytes) = encoded.or_else(|| self.encode(key, img)) else { return false };
        self.write_counted(&p, &bytes, Some(img), over)
    }

    /// Make `p` a name of a file that holds `img`, under the writes' lock (`total`); whether it is
    /// one now (false: there is no such file, or it can't be done; nothing changed then).
    fn link(&self, total: &mut Option<u64>, p: &Path, img: &std::sync::Arc<Rgba8>) -> bool {
        #[cfg(test)]
        if self.no_links.load(Ordering::Relaxed) {
            return false;
        }
        let Some(src) = self.recent.holding(img) else { return false };
        let Some(parent) = p.parent() else { return false };
        if std::fs::create_dir_all(parent).is_err() || !is_real_dir(parent) {
            return false;
        }
        // (a name the file has already changes nothing in the size)
        let (mut freed, mut added) = (0, 0);
        if src != p {
            freed = self.weight(p);
            self.recent.forget(p);
            let linked = share::link_over(&src, p);
            self.links_failed.store(!linked, Ordering::Relaxed);
            if !linked {
                return false;
            }
            added = self.weight(p);
            self.note(&src);
        }
        self.note(p);
        share::touch(p);
        // (both names now have the new date)
        for name in [src.as_path(), p] {
            if let Some(stamp) = Stamp::at(name) {
                self.recent.remember(img, name, stamp);
            }
        }
        self.writes.fetch_add(1, Ordering::Relaxed);
        self.account(total, freed, added);
        true
    }

    /// Whether the size, under the writes' lock, is known to be over the budget.
    fn is_over(&self, total: &Option<u64>) -> bool {
        total.is_some_and(|used| used > self.budget())
    }

    /// The writes' lock, with the size counted: the size is what tells a full cache to prune, so it
    /// is counted here, without the lock, when nobody counts it already (the app's does so in the
    /// background).
    fn lock_counted(&self) -> std::sync::MutexGuard<'_, Option<u64>> {
        let total = self.total.lock().unwrap_or_else(PoisonError::into_inner);
        if total.is_some() || self.sizing.load(Ordering::Acquire) {
            return total;
        }
        drop(total);
        self.size();
        self.total.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Keep `img` as the picture of `alias` with its `record` (`None`: it has none); whether both are on disk now.
    /// The old record goes before the new picture is written and the new one follows it, so a record on disk never
    /// belongs to another picture, however the write ends. The picture is one more name of a file that holds it
    /// already, where there is one ([`Self::put_shared`]).
    #[must_use]
    pub(crate) fn put_latest(&self, alias: Hash128, img: &std::sync::Arc<Rgba8>, record: Option<&[u8]>) -> bool {
        // (encoded and counted before the lock: readers don't wait for it. Not encoded when a file holds the
        // picture already and linking to it has not just failed)
        let encoded = if self.recent.holding(img).is_some() && !self.links_failed.load(Ordering::Relaxed) {
            None
        } else {
            let Some(bytes) = self.encode(alias, img) else {
                self.mark_saved(alias, false);
                return false;
            };
            Some(bytes)
        };
        drop(self.lock_counted());
        let record_key = latest_meta_key(alias);
        let mut over = false;
        let ok = {
            let _pair = self.pairs.write().unwrap_or_else(PoisonError::into_inner);
            self.remove_data(record_key);
            let old = self.named(record_key, DATA_EXT);
            if old.parent().is_some_and(is_real_dir) && std::fs::symlink_metadata(&old).is_ok_and(|m| m.is_file()) {
                self.note_failed_write(&old, &"the old record could not be removed");
                false
            } else {
                self.keep_picture(alias, img, encoded, &mut over)
                    && record.is_none_or(|r| self.write_counted(&self.named(record_key, DATA_EXT), r, None, &mut over))
            }
        };
        self.mark_saved(alias, ok);
        self.prune_if(over);
        ok
    }

    /// The picture of `alias` and the record kept with it ([`Self::put_latest`]), read as one.
    pub(crate) fn latest(&self, alias: Hash128) -> Option<(std::sync::Arc<Rgba8>, Option<Vec<u8>>)> {
        let _pair = self.pairs.read().unwrap_or_else(PoisonError::into_inner);
        let img = self.get_shared(alias)?;
        Some((img, self.get_data(latest_meta_key(alias))))
    }

    /// The record kept under `key` with [`Self::put_data`] (`None`: there is none). A read
    /// counts as a use, like a thumbnail's. What the bytes mean is the caller's: one it can't
    /// read it drops with [`Self::remove_data`].
    pub fn get_data(&self, key: Hash128) -> Option<Vec<u8>> {
        let p = self.named(key, DATA_EXT);
        if !p.parent().is_some_and(is_real_dir) {
            return None;
        }
        let Ok((bytes, _)) = read_regular(&p) else {
            self.misses.fetch_add(1, Ordering::Relaxed);
            return None;
        };
        self.hits.fetch_add(1, Ordering::Relaxed);
        self.read.lock().unwrap_or_else(|e| e.into_inner()).insert(key.0);
        #[allow(clippy::disallowed_methods)] // after a successful std::fs call: never reached in the browser
        let now = std::time::SystemTime::now();
        let unused = std::fs::metadata(&p).and_then(|m| m.modified()).ok().and_then(|at| now.duration_since(at).ok());
        if unused.is_some_and(|d| d > STALE)
            && let Ok(f) = std::fs::File::options().write(true).open(&p)
        {
            let _ = f.set_modified(now);
        }
        Some(bytes)
    }

    /// Keep `bytes` under `key` (written via temp + rename, counted in the cache's size and let
    /// go like a thumbnail when the cache is full). Whether it is on disk now.
    #[must_use]
    pub fn put_data(&self, key: Hash128, bytes: &[u8]) -> bool {
        self.write(self.named(key, DATA_EXT), bytes)
    }

    /// Drop the record under `key` (one that could not be read).
    pub fn remove_data(&self, key: Hash128) {
        let p = self.named(key, DATA_EXT);
        if !p.parent().is_some_and(is_real_dir) {
            return;
        }
        let mut total = self.total.lock().unwrap_or_else(|e| e.into_inner());
        let Ok(m) = std::fs::symlink_metadata(&p) else { return };
        if !m.is_file() {
            return;
        }
        let freed = self.weight(&p);
        if std::fs::remove_file(&p).is_ok() {
            self.note(&p);
            self.account(&mut total, freed, 0);
        }
    }

    /// Write `bytes` to the cache file `p` and trim the cache when that takes it over its budget;
    /// whether the file is there now.
    fn write(&self, p: PathBuf, bytes: &[u8]) -> bool {
        let mut over = false;
        let ok = self.write_counted(&p, bytes, None, &mut over);
        self.prune_if(over);
        ok
    }

    fn prune_if(&self, over: bool) {
        // (not while the pictures to keep last are being worked out: the first write after prunes)
        if over && !self.is_keep_last_pending() {
            self.prune();
        }
    }

    /// [`Self::replace`], counting a failure. Sets `over` when the cache is then over its budget.
    fn write_counted(&self, p: &Path, bytes: &[u8], img: Option<&std::sync::Arc<Rgba8>>, over: &mut bool) -> bool {
        match self.replace(p, bytes, img) {
            Ok(o) => {
                *over |= o;
                true
            }
            Err(e) => {
                self.note_failed_write(p, &e);
                false
            }
        }
    }

    /// Put `bytes` (those of `img`, for a picture) at the cache file `p` (via temp + rename); whether
    /// the cache is over its budget.
    fn replace(&self, p: &Path, bytes: &[u8], img: Option<&std::sync::Arc<Rgba8>>) -> std::io::Result<bool> {
        use std::io::{Error, ErrorKind};
        if u64::try_from(bytes.len()).map_or(true, |n| n > MAX_ENTRY_BYTES) {
            return Err(Error::new(ErrorKind::InvalidData, "larger than a cache entry may be"));
        }
        let Some(parent) = p.parent() else { return Err(Error::new(ErrorKind::InvalidInput, "no folder")) };
        // a folder the cache makes for itself says that it is a cache; one that was there
        // already may hold somebody's files, and is not declared one
        let made = !self.dir.exists();
        std::fs::create_dir_all(parent)?;
        if !is_real_dir(parent) {
            return Err(Error::new(ErrorKind::InvalidInput, "the folder is a link"));
        }
        if made && let Err(e) = write_fresh(&self.dir.join(TAG), tag_text().as_bytes()) {
            log::debug!("preview cache: could not tag {}: {e}", self.dir.display());
        }
        // Serialize the file replacement and its size accounting. A repeated render of
        // the same key replaces its JPEG; it must not count as another cache entry.
        let mut total = self.lock_counted();
        // (another thread may have written this picture while it was encoded here)
        if let Some(img) = img
            && self.link(&mut total, p, img)
        {
            return Ok(self.is_over(&total));
        }
        let freed = self.weight(p);
        self.recent.forget(p);
        let tmp = p.with_extension(format!("tmp{:?}", std::thread::current().id()).replace(['(', ')'], ""));
        if let Err(e) = write_fresh(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, p)) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        self.writes.fetch_add(1, Ordering::Relaxed);
        self.note(p);
        self.account(&mut total, freed, bytes.len() as u64);
        if let Some(img) = img
            && let Some(stamp) = Stamp::at(p)
        {
            self.recent.remember(img, p, stamp);
        }
        Ok(self.is_over(&total))
    }

    /// All cache files (only names of the cache's own shape, see [`is_cache_file`]):
    /// (path, size, modified).
    fn scan(&self) -> Vec<(PathBuf, u64, std::time::SystemTime)> {
        self.scan_until(&|| false).unwrap_or_default()
    }

    /// [`Self::scan`], given up (`None`) when `stop` says so, which is asked for each shard.
    fn scan_until(&self, stop: &dyn Fn() -> bool) -> Option<Vec<(PathBuf, u64, std::time::SystemTime)>> {
        let mut out = Vec::new();
        let Ok(rd) = std::fs::read_dir(&self.dir) else { return Some(out) };
        for sub in rd.flatten() {
            if stop() {
                return None;
            }
            let sub_name = sub.file_name();
            let Some(sub_name) = sub_name.to_str() else { continue };
            if !is_shard_name(sub_name) {
                continue;
            }
            // a shard that is a symlink (or junction) leads outside the cache: never walk it
            if !is_real_dir(&sub.path()) {
                continue;
            }
            let Ok(files) = std::fs::read_dir(sub.path()) else { continue };
            for f in files.flatten() {
                let name = f.file_name();
                let Some(name) = name.to_str() else { continue };
                if !is_cache_file(sub_name, name) {
                    continue;
                }
                // `DirEntry::metadata` does not follow symlinks: a link is never a cache file
                if let Ok(m) = f.metadata()
                    && m.is_file()
                {
                    out.push((f.path(), m.len(), m.modified().unwrap_or(std::time::UNIX_EPOCH)));
                }
            }
        }
        Some(out)
    }

    /// Whether the folder may hold thumbnails under the name they had before ([`OLD_EXT`]): it
    /// is there, and neither made by a cache that names them as now (which tags it, [`TAG`])
    /// nor looked through by one ([`TIDIED`]). Cheap: asked when a library opens.
    pub fn needs_tidying(&self) -> bool {
        self.dir.is_dir() && !self.dir.join(TAG).exists() && !self.dir.join(TIDIED).exists()
    }

    /// Take over the thumbnails cached under the name of before: each `<32 hex>.jpg` of the
    /// cache's own shape is renamed (or removed, when the thumbnail is there under the new name
    /// too). After a whole pass the folder is marked as looked through, so that this is done
    /// once, and tagged as a cache if it holds nothing but the cache. Returns how many were
    /// renamed. `stop` is asked for each shard listed and each file renamed; `progress` is told
    /// (done, of) as the old files are gone through.
    ///
    /// This walks the whole folder and renames file by file (a cache of 2 GB is some 100 000
    /// files): it is for a background thread, never for the interface.
    pub fn take_over_old(&self, stop: &dyn Fn() -> bool, progress: &dyn Fn(usize, usize)) -> usize {
        // (listed in full before anything is renamed: a folder that changes while it is listed
        // lists some of its files twice)
        let Some(listed) = self.scan_until(stop) else { return 0 };
        let old: Vec<(PathBuf, u64)> = listed.into_iter().filter(|f| f.0.extension().is_some_and(|ext| ext == OLD_EXT)).map(|f| (f.0, f.1)).collect();
        let (mut taken, mut removed, mut blocked) = (0usize, 0u64, false);
        for (done, (path, len)) in old.iter().enumerate() {
            if stop() {
                self.forget(removed);
                return taken;
            }
            progress(done, old.len());
            let new = path.with_extension(EXT);
            {
                let _writes = self.total.lock().unwrap_or_else(|e| e.into_inner());
                self.note(path);
                self.note(&new);
            }
            match std::fs::symlink_metadata(&new) {
                // there under both names: one and the same thumbnail
                Ok(m) if m.is_file() => {
                    if std::fs::remove_file(path).is_ok() {
                        removed = removed.saturating_add(*len);
                    }
                }
                // something that is no file has the name: not the cache's to move aside
                Ok(_) => blocked = true,
                Err(_) => match std::fs::rename(path, &new) {
                    Ok(()) => taken += 1,
                    Err(_) => blocked = true,
                },
            }
        }
        progress(old.len(), old.len());
        self.forget(removed);
        // done, also when the folder holds other things; not when something could not be taken
        // over (a folder that can't be written: it is tried again at the next open)
        if !blocked {
            let _ = write_fresh(&self.dir.join(TIDIED), b"");
            if self.holds_only_the_cache() {
                let _ = write_fresh(&self.dir.join(TAG), tag_text().as_bytes());
            }
        }
        taken
    }

    /// Take `bytes` that are no longer on disk off the total, when it is known.
    fn forget(&self, bytes: u64) {
        if let Some(total) = self.total.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            *total = total.saturating_sub(bytes);
            self.known.store(*total, Ordering::Relaxed);
        }
    }

    /// Whether everything in the folder is the cache's: its own marks, and shard folders that
    /// hold only its own files under the name they have now. What an operating system leaves in
    /// a folder that was looked at ([`DROPPINGS`]) does not count against it. (A folder with
    /// anything else in it may be somebody's, issue #98.)
    fn holds_only_the_cache(&self) -> bool {
        let dropping = |name: &str| DROPPINGS.contains(&name) || name.starts_with("._");
        let Ok(entries) = std::fs::read_dir(&self.dir) else { return false };
        entries.flatten().all(|e| {
            let name = e.file_name();
            let Some(name) = name.to_str() else { return false };
            if name == TAG || name == TIDIED || dropping(name) {
                return true;
            }
            // (a shard that is a symlink or junction leads somewhere else: not only the cache's)
            if !is_shard_name(name) || !is_real_dir(&e.path()) {
                return false;
            }
            let Ok(inside) = std::fs::read_dir(e.path()) else { return false };
            inside.flatten().all(|f| {
                // a link among the files is not a file the cache wrote
                let link = f.file_type().is_ok_and(|t| t.is_symlink());
                !link && f.file_name().to_str().is_some_and(|f| dropping(f) || (is_cache_file(name, f) && !f.ends_with(&format!(".{OLD_EXT}"))))
            })
        })
    }

    /// Remove least recently used files until the cache is at most 80 % of its budget: by the
    /// date of each file, the ones read in this session later, the ones to keep last
    /// ([`Self::keep_last`]) last of all (a picture's record goes with its picture). A file with
    /// several names goes by the most protected of them, its names one after another, and frees
    /// its bytes with the last. Does nothing while another prune is at work.
    ///
    /// Each name is taken away under the writes' lock, so a write in progress (its temp file) is
    /// left alone and what writes add meanwhile stays in the size.
    pub fn prune(&self) {
        let _one = match self.pruning.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return,
        };
        let _counting = self.counting.lock().unwrap_or_else(PoisonError::into_inner);
        let (mut names, mut left) = self.walk();
        let target = self.budget() / 5 * 4;
        let read = self.read.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let last = self.last.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let rank = |p: &Path| key_of(p).map_or((false, false), |k| (goes_last(&last, k), read.contains(&k)));
        let mut shared = std::collections::HashMap::<(u64, u64), (bool, bool)>::new();
        for n in &names {
            if let Some(file) = n.file {
                let (kept, in_use) = rank(&n.path);
                let of = shared.entry(file).or_default();
                *of = (of.0 || kept, of.1 || in_use);
            }
        }
        names.sort_by_cached_key(|n| {
            let (kept, in_use) = n.file.and_then(|f| shared.get(&f).copied()).unwrap_or_else(|| rank(&n.path));
            (kept, in_use, n.modified, n.file)
        });
        let mut gone = Vec::new();
        for p in names.into_iter().map(|n| n.path) {
            if left <= target {
                break;
            }
            #[cfg(test)]
            match self.deletions_left.load(Ordering::Relaxed) {
                0 => break,
                n => self.deletions_left.store(n - 1, Ordering::Relaxed),
            }
            let mut total = self.total.lock().unwrap_or_else(|e| e.into_inner());
            // (asked now: what is freed is what taking this name away really frees)
            let freed = self.weight(&p);
            if std::fs::remove_file(&p).is_ok() {
                self.note(&p);
                self.recent.forget(&p);
                self.account(&mut total, freed, 0);
                left = left.saturating_sub(freed);
                gone.extend(key_of(&p));
            }
        }
        // (what is gone is no longer "read this session": the set holds only what is there)
        if !gone.is_empty() {
            let mut read = self.read.lock().unwrap_or_else(|e| e.into_inner());
            for key in gone {
                read.remove(&key);
            }
        }
    }

    /// Bytes on disk when they are known without a scan. Never waits (a scan or a write in progress
    /// on another thread): safe on the interface's thread.
    pub fn known_size(&self) -> Option<u64> {
        Some(self.known.load(Ordering::Relaxed)).filter(|b| *b != UNKNOWN)
    }

    /// Claim the one background count of the size: false while another runs. The claimant calls
    /// [`Self::size`] off the interface's thread, then [`Self::count_ended`].
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn claim_count(&self) -> bool {
        !self.sizing.swap(true, Ordering::AcqRel)
    }

    /// The background count claimed by [`Self::claim_count`] ended (or never started).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn count_ended(&self) {
        self.sizing.store(false, Ordering::Release);
    }

    /// The size's lock, held as a write or the first scan of the folder holds it (tests only).
    #[cfg(test)]
    pub(crate) fn hold_count(&self) -> std::sync::MutexGuard<'_, Option<u64>> {
        self.total.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The set read this session, held as a prune looks at it after its scan (tests only).
    #[cfg(test)]
    pub(crate) fn hold_read(&self) -> std::sync::MutexGuard<'_, std::collections::HashSet<u128>> {
        self.read.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Bytes on disk (scans if not yet known: a walk of the whole folder, for a background thread).
    pub fn size(&self) -> u64 {
        if let Some(b) = self.known_size() {
            return b;
        }
        let _one = self.counting.lock().unwrap_or_else(|e| e.into_inner());
        // (counted by the one waited for)
        self.known_size().unwrap_or_else(|| self.walk().1)
    }

    /// When the file of `key` was last written or read (`None`: not on disk).
    pub fn modified(&self, key: Hash128) -> Option<std::time::SystemTime> {
        std::fs::metadata(self.path(key)).ok().filter(|m| m.is_file()).and_then(|m| m.modified().ok())
    }

    /// Delete the file of `key`; returns the bytes freed (`None`: it was not there; `Some(0)`:
    /// the picture stays under another name).
    pub fn remove(&self, key: Hash128) -> Option<u64> {
        let p = self.path(key);
        let mut total = self.total.lock().unwrap_or_else(|e| e.into_inner());
        let m = std::fs::symlink_metadata(&p).ok()?;
        if !m.is_file() {
            return None;
        }
        let freed = self.weight(&p);
        std::fs::remove_file(&p).ok()?;
        self.note(&p);
        self.recent.forget(&p);
        self.account(&mut total, freed, 0);
        Some(freed)
    }

    pub fn clear(&self) {
        // (no prune and no write while the files go: neither's count survives it)
        let _one = self.pruning.lock().unwrap_or_else(PoisonError::into_inner);
        let mut published = self.total.lock().unwrap_or_else(|e| e.into_inner());
        for (p, _, _) in self.scan() {
            self.note(&p);
            let _ = std::fs::remove_file(p);
        }
        self.recent.forget_all();
        self.unsaved.lock().unwrap_or_else(PoisonError::into_inner).clear();
        *published = Some(0);
        self.known.store(0, Ordering::Relaxed);
        drop(published);
    }
}

/// [`DiskCache::known`] before the first scan.
const UNKNOWN: u64 = u64::MAX;

/// Whether a full cache lets `key` go last: it is in the set ([`DiskCache::keep_last`]), or it is the
/// key of the record of a picture that is ([`latest_meta_key`]).
fn goes_last(last: &std::collections::HashSet<u128>, key: u128) -> bool {
    last.contains(&key) || last.contains(&latest_meta_key(Hash128(key)).0)
}

/// The key a cache file is of, by its name.
fn key_of(path: &Path) -> Option<u128> {
    path.file_stem().and_then(|s| s.to_str()).and_then(|hex| u128::from_str_radix(hex, 16).ok())
}

fn is_lower_hex(s: &str) -> bool {
    s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A shard directory name: two lowercase hex digits.
fn is_shard_name(s: &str) -> bool {
    s.len() == 2 && is_lower_hex(s)
}

/// Whether `name` inside shard directory `shard` is a file this cache wrote: `<32 hex>.lcthumb`
/// (whose first two digits are the shard), the `<32 hex>.jpg` it wrote before, a record
/// `<32 hex>.lcdata` ([`DiskCache::put_data`]), or a
/// `<32 hex>.tmp<alphanumeric>` temp file of [`DiskCache::put`]. Anything else in the cache
/// directory belongs to someone else.
pub fn is_cache_file(shard: &str, name: &str) -> bool {
    if !is_shard_name(shard) {
        return false;
    }
    let Some((stem, ext)) = name.split_once('.') else { return false };
    if stem.len() != 32 || !is_lower_hex(stem) || !stem.starts_with(shard) {
        return false;
    }
    ext == EXT
        || ext == OLD_EXT
        || ext == DATA_EXT
        || ext.strip_prefix("tmp").is_some_and(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// Encode a thumbnail as the cache stores it (JPEG, RGB, 4:2:0).
pub fn encode_jpeg(img: &Rgba8) -> Option<Vec<u8>> {
    if img.width == 0 || img.height == 0 || img.width > u16::MAX as usize || img.height > u16::MAX as usize {
        return None;
    }
    let mut rgb = Vec::with_capacity(img.width * img.height * 3);
    for p in &img.data {
        rgb.extend_from_slice(&p[..3]);
    }
    let mut out = Vec::new();
    let mut enc = jpeg_encoder::Encoder::new(&mut out, QUALITY);
    enc.set_sampling_factor(jpeg_encoder::SamplingFactor::R_4_2_0);
    enc.encode(&rgb, img.width as u16, img.height as u16, jpeg_encoder::ColorType::Rgb).ok()?;
    Some(out)
}

/// Longest side of an image the cache keeps: a 1:1 preview is the photo's own size.
pub const MAX_EDGE: usize = 16_384;

/// Most pixels of an image the cache keeps (a 200 MP photo's 1:1 preview). With [`MAX_EDGE`] this
/// bounds what a file planted in the cache folder can cost to read: both are checked from its
/// header, before pixels are allocated (issue #2140).
pub const MAX_PIXELS: usize = 16_384 * 12_288;

/// Whether the cache keeps a `width × height` image.
pub const fn fits_cache(width: usize, height: usize) -> bool {
    width > 0 && height > 0 && width <= MAX_EDGE && height <= MAX_EDGE && matches!(width.checked_mul(height), Some(n) if n <= MAX_PIXELS)
}

/// How much of a cached file [`DiskCache::dims`] reads: the JPEG headers this cache writes come
/// first and are a few hundred bytes.
const HEADER_BYTES: u64 = 64 << 10;

type Decoder<'a> = zune_jpeg::JpegDecoder<zune_core::bytestream::ZCursor<&'a [u8]>>;

/// A decoder that has read the headers of a JPEG the cache may hold, and its (width, height):
/// the one look [`jpeg_dims`] and [`decode_jpeg`] share.
fn headers(bytes: &[u8]) -> Option<(Decoder<'_>, usize, usize)> {
    use zune_core::bytestream::ZCursor;
    use zune_core::colorspace::ColorSpace;
    use zune_core::options::DecoderOptions;
    let opts = DecoderOptions::default().set_max_width(MAX_EDGE).set_max_height(MAX_EDGE).jpeg_set_out_colorspace(ColorSpace::RGB);
    let mut d = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(bytes), opts);
    d.decode_headers().ok()?;
    let info = d.info()?;
    let (w, h) = (usize::from(info.width), usize::from(info.height));
    fits_cache(w, h).then_some((d, w, h))
}

/// Whether a JPEG reaches its end marker: segment by segment, then through the picture data of each scan. A file
/// cut short (or with its end zeroed) does not; bytes after the marker do not matter.
fn is_whole_jpeg(bytes: &[u8]) -> bool {
    if !bytes.starts_with(&[0xFF, 0xD8]) {
        return false;
    }
    let mut at = 2usize;
    let mut in_scan = false;
    while let Some(&[a, marker]) = bytes.get(at..at.saturating_add(2)) {
        match (a, marker) {
            (0xFF, 0xD9) => return true,
            // (a fill byte before a marker)
            (0xFF, 0xFF) => at += 1,
            // (in picture data: a stuffed 0xFF, or a restart marker)
            (0xFF, 0x00 | 0xD0..=0xD7) if in_scan => at += 2,
            (0xFF, _) => {
                let Some(&[hi, lo]) = bytes.get(at.saturating_add(2)..at.saturating_add(4)) else { return false };
                let len = usize::from(u16::from_be_bytes([hi, lo]));
                if len < 2 {
                    return false;
                }
                in_scan = marker == 0xDA;
                at = at.saturating_add(2 + len);
            }
            _ if in_scan => at += 1,
            _ => return false,
        }
    }
    false
}

/// A JPEG's (width, height) from its headers (`None`: not a JPEG, cut short before its frame
/// header, larger than the cache keeps, or one that panics the decoder).
pub fn jpeg_dims(bytes: &[u8]) -> Option<(usize, usize)> {
    std::panic::catch_unwind(|| headers(bytes).map(|(_, w, h)| (w, h))).ok().flatten()
}

/// Decode a cached thumbnail (see [`encode_jpeg`]): `None` for anything else, larger than the cache
/// keeps ([`fits_cache`], from the header, before its pixels are allocated), or that panics the decoder.
pub fn decode_jpeg(bytes: &[u8]) -> Option<Rgba8> {
    std::panic::catch_unwind(|| decode_jpeg_unguarded(bytes)).ok().flatten()
}

fn decode_jpeg_unguarded(bytes: &[u8]) -> Option<Rgba8> {
    let (mut d, w, h) = headers(bytes)?;
    let px = d.decode().ok()?;
    if px.len() < w * h * 3 {
        return None;
    }
    let data = px.as_chunks::<3>().0.iter().take(w * h).map(|c| [c[0], c[1], c[2], 255]).collect();
    Some(Rgba8 { width: w, height: h, data })
}
