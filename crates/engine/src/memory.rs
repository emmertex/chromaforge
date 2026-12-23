//! Memory accounting: what each cache holds (`library.memory`, and `ui.inspect` → `memory` with the
//! frontend's own caches added).
//!
//! The numbers are the caches' own bookkeeping (pixels held), not the process's resident size: the
//! allocator keeps freed pages for reuse and the GPU driver maps device buffers, so `ps`/`time -l`
//! report more. A binary built with a heap profiler installs [`set_heap_stats`] (e.g.
//! the CLI with `--features dhat-heap`) to add live/peak heap bytes.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};

use serde::Serialize;

/// The memory budget: one number from which every cache's share is derived.
///
/// - half for the engine's caches (decoded sources and rendered previews), evicted least recently
///   used *across* them ([`crate::media::MediaCache`]);
/// - a quarter for the working memory of decodes in flight ([`work_gate`]);
/// - an eighth for the GPU renderer's pool of recycled buffers (trimmed when the app is idle).
///
/// The rest is headroom for what isn't cached (renders in progress, textures, the UI). An export
/// batch may, in addition, hold up to twice the budget (or 45 % of the RAM, if more) in photos rendering side by side
/// ([`export_gate`]): transient memory, given back when the batch ends. Default:
/// a quarter of the machine's RAM ([`total_ram`]: a container's or cgroup's memory limit when
/// smaller), at most [`AUTO_MAX`] ([`auto_budget`]; `{ENV_PREFIX}_MEMORY_MB` overrides it, and a
/// budget set by hand may go up to [`max_budget`]).
pub fn default_budget() -> usize {
    if let Some(mb) = lcc_brand::env("MEMORY_MB").and_then(|v| v.trim().parse::<usize>().ok()).filter(|m| *m >= 64) {
        return mb.min(1 << 20).saturating_mul(1 << 20);
    }
    auto_budget(total_ram())
}

/// The most the automatic budget takes. It was 1.5 GiB on every machine, so a 64 GB computer evicted
/// decoded sources and previews almost at once and re-rendered every photo it went back to.
pub const AUTO_MAX: usize = clamp_to_usize(16 << 30);

/// `bytes` as a `usize`, held to `usize::MAX` on 32-bit targets (wasm32).
const fn clamp_to_usize(bytes: u64) -> usize {
    if bytes > usize::MAX as u64 { usize::MAX } else { bytes as usize }
}

/// The share of the RAM the automatic budget takes (1/n). A phone shares its RAM with the GPU, the
/// system and the apps kept in the background, and Android's low-memory killer closes the biggest
/// app when it runs short: a quarter of an 8 GB phone (2 GB of caches, with the GPU's work on top)
/// got the app killed while browsing. An eighth there.
#[cfg(target_os = "android")]
const AUTO_SHARE: usize = 8;
#[cfg(not(target_os = "android"))]
const AUTO_SHARE: usize = 4;

/// The budget when it is unknown how much memory the computer has.
const UNKNOWN_RAM_BUDGET: usize = 3 << 29; // 1.5 GiB

/// The automatic budget for a computer with `ram` bytes: a quarter of it (an eighth on Android, [`AUTO_SHARE`]), at
/// most [`AUTO_MAX`] (8 GB → 2 GB, 32 GB → 8 GB, 64 GB and more → 16 GB). No floor: under a small cgroup limit (128 MiB) a floor above the quarter
/// would let the caches alone outgrow the limit, and the kernel kills the process (upstream #3072); at least a byte,
/// since 0 means "not computed yet" to [`budget`].
pub fn auto_budget(ram: Option<usize>) -> usize {
    match ram {
        Some(ram) => (ram / AUTO_SHARE).clamp(1, AUTO_MAX),
        None => UNKNOWN_RAM_BUDGET,
    }
}

/// The most a budget chosen by hand may be ([`max_budget_of`] this computer's memory).
pub fn max_budget() -> usize {
    max_budget_of(total_ram())
}

/// The most a budget chosen by hand may be on a computer with `ram` bytes: three quarters of it (the
/// rest for the system, the GPU driver, renders in progress and other apps), at least 512 MiB.
/// Unknown memory: 1 TiB.
pub fn max_budget_of(ram: Option<usize>) -> usize {
    match ram {
        Some(ram) => (ram / 4).saturating_mul(3).max(512 << 20),
        None => clamp_to_usize(1 << 40),
    }
}

/// The memory this computer has for the app (bytes; see [`total_ram`]), for the first-run guide's
/// advice on which AI features fit. `None`: the platform didn't say.
pub fn installed_ram() -> Option<usize> {
    total_ram()
}

/// Memory the process may use (bytes), when the platform tells us without native calls: physical
/// RAM, held on Linux to the memory limit of the process's cgroup (a container, a Flatpak, a
/// systemd scope with `MemoryMax`, a CI runner) when that is smaller.
pub(crate) fn total_ram() -> Option<usize> {
    // (read once: on macOS, FreeBSD and Windows it is a process to run, and an export asks for
    // every photo)
    static RAM: OnceLock<Option<usize>> = OnceLock::new();
    *RAM.get_or_init(read_total_ram)
}

/// Smallest [`own_file_limit`], and the figure where the computer's memory isn't known.
pub const OWN_FILE_MIN: u64 = 256 << 20;

/// Largest file of the user's own data (the people list, face training) that is read back whole: a sixteenth of the
/// computer's memory, since parsed JSON takes several times its size. The same figure bounds what is written, so the
/// app never saves a file it would then refuse.
pub(crate) fn own_file_limit() -> u64 {
    own_file_limit_of(total_ram())
}

fn own_file_limit_of(ram: Option<usize>) -> u64 {
    ram.map_or(OWN_FILE_MIN, |ram| (ram as u64 / 16).max(OWN_FILE_MIN))
}

fn read_total_ram() -> Option<usize> {
    lcc_sysmem::total_memory().map(|b| usize::try_from(b).unwrap_or(usize::MAX))
}

/// Physical memory other programs don't hold right now (bytes); `None` where it can't be told.
pub fn free_memory() -> Option<u64> {
    lcc_sysmem::free_memory()
}

/// What work done only ahead of time leaves free for other programs: 4 GB, or an eighth of a larger computer's memory.
pub fn reserve_for_others() -> u64 {
    total_ram().map_or(0, |ram| ram as u64 / 8).max(4 << 30)
}

/// Whether the system says it is short of memory (where it says so at all).
pub fn under_pressure() -> bool {
    lcc_sysmem::pressure().is_some_and(|p| p.level != lcc_sysmem::Pressure::Normal)
}

static BUDGET: AtomicUsize = AtomicUsize::new(0);

pub fn budget() -> usize {
    match BUDGET.load(Ordering::Relaxed) {
        0 => {
            let b = default_budget();
            BUDGET.store(b, Ordering::Relaxed);
            apply(b);
            b
        }
        b => b,
    }
}

/// Change the budget (bytes, at least 64 MiB) for the process: the decode gate and the GPU pool
/// follow at once; sessions apply their cache share with [`crate::Session::set_memory_budget`].
pub fn set_budget(bytes: usize) -> usize {
    let b = bytes.max(64 << 20);
    BUDGET.store(b, Ordering::Relaxed);
    apply(b);
    b
}

fn apply(b: usize) {
    if let Some(g) = GATE.get() {
        g.set_limit(b / 4);
    }
    if let Some(g) = EXPORT_GATE.get() {
        g.set_limit(export_share(b));
    }
    lcc_gpu::set_pool_limit(shares(b, COMPACT).gpu_pool);
    // (a phone's viewer renders its screen's pixels from a preview several times as big: see `PHONE_VIEW_SOURCE_SHARE`)
    lcc_gpu::set_view_source_share(if COMPACT { PHONE_VIEW_SOURCE_SHARE } else { 0 });
    // (and the colour noise reduction's bands are held to the GPU pool's share of the budget)
    lcc_gpu::set_nr_band_cap(COMPACT.then(|| nr_band_cap(b)));
    // (a 45 MP photo's 1:1 renders need more pooled than that: freeing their buffers stalled the
    // window on NVIDIA's Vulkan driver)
    lcc_gpu::set_pool_vram_share(GPU_POOL_VRAM_SHARE);
    // (but a phone's "card memory" is its RAM: its pool keeps the limit alone)
    lcc_gpu::set_unified_memory(COMPACT);
}

/// On a phone a view keeps its source uploaded on the GPU only when it renders at least half the source's pixels
/// ([`lcc_gpu::set_view_source_share`]): the viewer renders the screen's ~0.8 MP from a 2560 px preview (4.4 MP, a
/// 50 MB float upload), and kept that upload for nothing but the next change of crop or zoom.
pub const PHONE_VIEW_SOURCE_SHARE: usize = 2;

/// The most a phone's joint colour noise reduction bands take besides their output ([`lcc_gpu::set_nr_band_cap`]):
/// the GPU pool's share of the budget (110 MB on a 7 GB phone).
pub fn nr_band_cap(budget: usize) -> usize {
    shares(budget, true).gpu_pool as usize
}

/// A phone: Android, whose GPU takes its memory from the same RAM as the caches, the system and the
/// apps kept in the background, and whose low-memory killer closes the biggest app when it runs short.
/// Its limits are shares of the budget ([`shares`]); a computer's keep their desktop values.
pub const COMPACT: bool = cfg!(target_os = "android");

/// What the frontend's and the GPU's own holdings may be, from one budget (see [`default_budget`]:
/// a share of the RAM). On a phone the GPU's buffers, the stage caches, the zoomed view's tiles and
/// the grid's textures are RAM too, which the caches' half and the decodes' quarter of the budget
/// leave out; together they are an eighth each, so the app's total peak (everything it maps,
/// the GPU driver's memory included) stays near a fifth of the RAM. A computer's values are the
/// ones its caps always had, whatever its RAM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shares {
    /// Recycled GPU buffers kept in the pool while it works (an idle app empties it).
    pub gpu_pool: u64,
    /// What the per-view stage caches (CPU planes and GPU buffers) of what is not on screen may hold.
    pub stage_cache: usize,
    /// How many times [`Shares::stage_cache`] the open photo's own views may hold before they are cut.
    pub stage_hard_factor: usize,
    /// Bytes of tile textures of the zoomed views.
    pub tiles: usize,
    /// The most tiles one zoomed view asks for (all of which fit [`Shares::tiles`]).
    pub max_tiles: usize,
    /// Render workers at most (each holds the float planes of the window it renders).
    pub workers: usize,
    /// Grid thumbnail textures kept.
    pub kept_thumbs: usize,
}

/// An RGBA tile of the zoomed view (256 × 256 px), for [`Shares::max_tiles`].
pub const TILE_BYTES: usize = 256 << 10;
/// One grid thumbnail's texture, about (what a 512 px cell holds, a little less).
const THUMB_BYTES: usize = 700 << 10;
/// What a render worker may count on of the budget on a phone (a window's float planes and its stages).
const WORKER_BYTES: usize = 256 << 20;

/// The limits for `budget` bytes: a phone's (`compact`) are shares of it with floors that keep the
/// app working on a 3 GB phone and ceilings that stop a 16 GB one from growing past what a phone needs.
pub fn shares(budget: usize, compact: bool) -> Shares {
    if !compact {
        return Shares {
            gpu_pool: (budget / 8) as u64,
            stage_cache: budget / 4,
            stage_hard_factor: 4,
            tiles: 384 << 20,
            max_tiles: 512,
            workers: 6,
            kept_thumbs: 600,
        };
    }
    let eighth = budget / 8;
    let tiles = eighth.clamp(48 << 20, 384 << 20);
    Shares {
        gpu_pool: eighth.clamp(64 << 20, 256 << 20) as u64,
        stage_cache: eighth.clamp(64 << 20, 1 << 30),
        stage_hard_factor: 2,
        tiles,
        max_tiles: (tiles / TILE_BYTES).clamp(96, 512),
        workers: (budget / WORKER_BYTES).clamp(2, 6),
        kept_thumbs: (eighth / THUMB_BYTES).clamp(96, 600),
    }
}

/// [`shares`] of the current budget on this build's kind of device.
pub fn limits() -> Shares {
    shares(budget(), COMPACT)
}

/// Each card's GPU buffer pool may hold up to 1/n of the card's memory while it works. A third
/// (4 GB of a 12 GB card) beside the views' stages, the renders in flight and the window's own
/// memory ran the editing card out of memory (2026-11-28); a fifth still holds three working
/// copies of a 45 MP photo.
const GPU_POOL_VRAM_SHARE: u64 = 5;

/// A memory budget under this is small (a phone's): the background build renders one photo at a time and waits
/// while the user edits ([`constrained`]).
pub const CONSTRAINED_BELOW: usize = 4 << 30;

/// Whether the memory budget is small ([`CONSTRAINED_BELOW`]): background work makes way for the photo being edited.
pub fn constrained() -> bool {
    budget() < CONSTRAINED_BELOW
}

/// Bytes a full-size decode of an 8-bit file holds per pixel at its peak: the decoder's RGB bytes, the linear picture
/// (`[f32; 3]`) and the working-space copy made from it, all alive at once.
const DECODE_PEAK_BYTES_PER_PX: u64 = 3 + 12 + 12;

/// The long edge to decode a `width × height` original at for the window (the loupe zoomed in, a crop, the warm
/// full-size source), when its full size would not fit the memory budget: the largest of a half, a quarter or an
/// eighth of it whose decode fits (a JPEG decodes those straight from its DCT, never at full size first), at least the
/// preview's edge. `None`: the original fits and is decoded whole. A 200 MP phone JPEG decoded whole holds about
/// 5.4 GB, which on a phone ended with the system killing the app; exports still read the original whole.
pub fn interactive_edge_cap(width: u32, height: u32) -> Option<usize> {
    edge_cap_for(budget(), width, height)
}

/// [`interactive_edge_cap`] for a budget of `budget` bytes.
fn edge_cap_for(budget: usize, width: u32, height: u32) -> Option<usize> {
    let (w, h) = (u64::from(width), u64::from(height));
    let fits = |k: u64| (w / k).saturating_mul(h / k).saturating_mul(DECODE_PEAK_BYTES_PER_PX) <= budget as u64;
    if fits(1) {
        return None;
    }
    let long = w.max(h);
    let k = [2, 4].into_iter().find(|&k| fits(k)).unwrap_or(8);
    Some(usize::try_from(long / k).unwrap_or(usize::MAX).max(crate::media::SourceLevel::Preview.max_edge()))
}

/// Share of the budget for the engine's caches.
pub fn cache_share(budget: usize) -> usize {
    budget / 2
}

/// A weighted semaphore over bytes of working memory: [`WorkGate::acquire`] waits while other
/// holders already use the limit (one holder may always proceed, whatever its size).
pub struct WorkGate {
    /// The held bytes, the limit and the waiters' condition (shared with the I/O jobs that hold
    /// or wait for its permits, so abandoning one wakes its waiters at once).
    core: std::sync::Arc<GateCore>,
    /// Acquires that had to wait, and their total wait (ms): what a benchmark reports as memory
    /// holding work back.
    waits: std::sync::atomic::AtomicU64,
    waited_ms: std::sync::atomic::AtomicU64,
}

/// Bytes held from a [`WorkGate`] until dropped.
pub struct Permit<'a> {
    gate: &'a WorkGate,
    bytes: usize,
    /// The I/O job holding it ([`WorkGate::acquire_for_job`]), whose recorded bytes it clears
    /// when dropped.
    job: Option<std::sync::Arc<crate::io_sched::JobState>>,
}

/// Why [`WorkGate::acquire_for_job`] refused a job its memory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GateError {
    /// The scheduler abandoned the job (its volume stopped responding, or the user cancelled):
    /// it ends without reading.
    Abandoned,
    /// The user cancelled while the job waited for memory for an optional last step (a copy's
    /// Copy as DNG): it skips that step and keeps what it has done (the raw copy).
    Skipped,
    /// The request can never fit: reads that are not returning hold memory (the most of it on
    /// `volume`), and the request's bytes don't fit beside it under the limit.
    CannotFit { volume: String },
}

impl std::fmt::Display for GateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GateError::Abandoned => f.write_str("abandoned"),
            GateError::Skipped => f.write_str("skipped: the import was cancelled"),
            GateError::CannotFit { volume } => write!(f, "memory held by a read that is not returning (on {volume})"),
        }
    }
}

/// A [`WorkGate`]'s state and its waiters' condition.
pub(crate) struct GateCore {
    /// Bytes held and the limit. Held is a `u128`: callers weigh work with saturating maths, so a
    /// permit may hold `usize::MAX`, and the exact total of several such permits still fits, so
    /// releasing one in any order leaves the others counted (issue #2576).
    state: Mutex<(u128, usize)>,
    cv: Condvar,
}

impl GateCore {
    fn lock(&self) -> std::sync::MutexGuard<'_, (u128, usize)> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Wake every waiter to look again (an I/O job holding or waiting for a permit was abandoned).
    /// The lock is taken first, so a waiter between its look and its wait can't miss it.
    pub(crate) fn wake(&self) {
        drop(self.lock());
        self.cv.notify_all();
    }
}

/// Whether a request of `bytes` must wait with `held` of `limit` held: never for 0 bytes (they
/// hold nothing) or when nothing is held (one holder may always proceed); else when they don't
/// fit. The one admission rule of [`WorkGate::acquire`] and [`WorkGate::acquire_for_job`].
fn over(held: u128, limit: usize, bytes: usize) -> bool {
    bytes > 0 && held > 0 && held.saturating_add(bytes as u128) > limit as u128
}

/// How long [`WorkGate::acquire_until`] waits between looks at its `stop`.
const STOP_STEP: std::time::Duration = std::time::Duration::from_millis(50);
/// How long [`WorkGate::acquire_for_job`] waits between looks at the stranded memory while
/// abandoned jobs are outstanding (their own clocks run, so it must look again).
const JOB_WAIT_STEP: std::time::Duration = std::time::Duration::from_millis(100);
/// … and while none is: every change it waits for (a permit dropped, a new limit, its own job
/// or a holder abandoned) wakes it at once; this only bounds a wake missed by another gate.
const JOB_IDLE_STEP: std::time::Duration = std::time::Duration::from_secs(1);

impl WorkGate {
    pub fn new(limit: usize) -> WorkGate {
        WorkGate {
            core: std::sync::Arc::new(GateCore { state: Mutex::new((0, limit)), cv: Condvar::new() }),
            waits: Default::default(),
            waited_ms: Default::default(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, (u128, usize)> {
        self.core.lock()
    }

    pub fn set_limit(&self, limit: usize) {
        self.lock().1 = limit;
        self.core.cv.notify_all();
    }

    /// Acquires that waited so far, and their total wait (ms).
    pub fn waits(&self) -> (u64, u64) {
        (self.waits.load(Ordering::Relaxed), self.waited_ms.load(Ordering::Relaxed))
    }

    /// Bytes held now (at most `usize::MAX`) and the limit.
    pub fn usage(&self) -> (usize, usize) {
        let g = self.lock();
        (usize::try_from(g.0).unwrap_or(usize::MAX), g.1)
    }

    /// Hold `bytes`, waiting until they fit (or nothing else is held; 0 bytes never wait). Even
    /// `usize::MAX` bytes on a gate whose limit is `usize::MAX` make the next holder wait.
    pub fn acquire(&self, bytes: usize) -> Permit<'_> {
        let mut g = self.lock();
        let start = over(g.0, g.1, bytes).then(web_time::Instant::now);
        while over(g.0, g.1, bytes) {
            g = self.core.cv.wait(g).unwrap_or_else(|e| e.into_inner());
        }
        if let Some(t) = start {
            self.count_wait(t.elapsed());
        }
        g.0 = g.0.saturating_add(bytes as u128);
        Permit { gate: self, bytes, job: None }
    }

    /// [`WorkGate::acquire`], giving up (`None`) once `limit` has passed without room: for a thread
    /// that must not wait long (the session's).
    pub fn acquire_within(&self, bytes: usize, limit: std::time::Duration) -> Option<Permit<'_>> {
        let mut g = self.lock();
        let start = web_time::Instant::now();
        let waited = over(g.0, g.1, bytes);
        while over(g.0, g.1, bytes) {
            let left = limit.checked_sub(start.elapsed()).filter(|d| !d.is_zero())?;
            g = match self.core.cv.wait_timeout(g, left) {
                Ok((g, _)) => g,
                Err(e) => e.into_inner().0,
            };
        }
        if waited {
            self.count_wait(start.elapsed());
        }
        g.0 = g.0.saturating_add(bytes as u128);
        Some(Permit { gate: self, bytes, job: None })
    }

    /// [`WorkGate::acquire`] that gives up (`None`) once `stop()` says so while it waits (looked at least every
    /// [`STOP_STEP`]); a request that fits at once is granted without asking `stop()`.
    pub fn acquire_until(&self, bytes: usize, stop: &dyn Fn() -> bool) -> Option<Permit<'_>> {
        let mut g = self.lock();
        let start = over(g.0, g.1, bytes).then(web_time::Instant::now);
        let mut granted = true;
        while over(g.0, g.1, bytes) {
            if stop() {
                granted = false;
                break;
            }
            g = match self.core.cv.wait_timeout(g, STOP_STEP) {
                Ok((g, _)) => g,
                Err(e) => e.into_inner().0,
            };
        }
        if let Some(t) = start {
            self.count_wait(t.elapsed());
        }
        if !granted {
            return None;
        }
        g.0 = g.0.saturating_add(bytes as u128);
        Some(Permit { gate: self, bytes, job: None })
    }

    /// One acquire that waited `d`: in the gate's counters and this thread's [`gate_wait_nanos`].
    fn count_wait(&self, d: std::time::Duration) {
        self.waits.fetch_add(1, Ordering::Relaxed);
        self.waited_ms.fetch_add(u64::try_from(d.as_millis()).unwrap_or(u64::MAX), Ordering::Relaxed);
        GATE_WAIT.with(|w| w.set(w.get().saturating_add(u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))));
    }

    /// Hold `bytes` for an I/O job of the scheduler ([`crate::io_sched`]): as [`WorkGate::acquire`]
    /// when the thread runs no job; for a job, a wait that can end in an error.
    ///
    /// - Admission is tried first, by `acquire`'s own rule (a request of 0 bytes, or any when
    ///   nothing is held, or one that fits, is admitted at once).
    /// - The job's abandon flag set: [`GateError::Abandoned`] at once (the scheduler wakes the
    ///   gate when it abandons a job that holds or waits for its permits); its skip flag set
    ///   (cancel, at a copy's DNG step): [`GateError::Skipped`], as fast (the request wakes it too).
    /// - Only a request the gate would not admit now is checked for "cannot fit": abandoned jobs
    ///   stalled on their own clocks hold A > 0 bytes and A + B exceeds the limit, so held never
    ///   falls low enough ([`GateError::CannotFit`], naming the volume holding the most). The
    ///   registry is only locked for this while abandoned jobs are outstanding.
    /// - Else it waits however long (a legitimate holder may keep memory for minutes), re-reading
    ///   the limit at every wake ([`set_budget`] may change it), with the job marked "at the gate"
    ///   so its volume's stall clock pauses.
    ///
    /// On a grant the gate adds the bytes, then the job records them; the permit's drop clears
    /// the job's record before the gate subtracts, so A never exceeds what is held. Waits count
    /// in [`WorkGate::waits`] and the thread's [`gate_wait_nanos`] as `acquire`'s do.
    pub fn acquire_for_job(&self, bytes: usize) -> Result<Permit<'_>, GateError> {
        let Some(job) = current_job() else { return Ok(self.acquire(bytes)) };
        if job.is_abandoned() {
            return Err(GateError::Abandoned);
        }
        if job.skip_requested() {
            return Err(GateError::Skipped);
        }
        let need = bytes as u128;
        let mut g = self.lock();
        // (before the abandon flag is read below: an abandon after this finds the gate to wake)
        job.attach_gate(&self.core);
        let shared = job.shared();
        let mut start: Option<web_time::Instant> = None;
        let result = loop {
            if job.is_abandoned() {
                break Err(GateError::Abandoned);
            }
            if job.skip_requested() {
                break Err(GateError::Skipped);
            }
            if !over(g.0, g.1, bytes) {
                g.0 = g.0.saturating_add(need);
                job.permit_add(bytes);
                break Ok(());
            }
            let outstanding = shared.as_ref().is_some_and(|s| s.has_entries());
            if outstanding && let Some(shared) = &shared {
                // (lock order: the gate, then the registry)
                let (stranded, volume) = shared.stranded(job.now());
                if stranded > 0 && stranded.saturating_add(need) > g.1 as u128 {
                    job.record_gate_failure(volume.clone());
                    break Err(GateError::CannotFit { volume: volume.map(|v| v.name().to_string()).unwrap_or_default() });
                }
            }
            if start.is_none() {
                start = Some(web_time::Instant::now());
                job.set_at_gate(true);
            }
            let step = if outstanding { JOB_WAIT_STEP } else { JOB_IDLE_STEP };
            g = match self.core.cv.wait_timeout(g, step) {
                Ok((g, _)) => g,
                Err(e) => e.into_inner().0,
            };
        };
        drop(g);
        if let Some(t) = start {
            job.set_at_gate(false);
            self.count_wait(t.elapsed());
        }
        result.map(|()| Permit { gate: self, bytes, job: Some(job) })
    }

    /// Hold `bytes` without waiting (interactive work): counted, so background work waits for it.
    pub fn acquire_urgent(&self, bytes: usize) -> Permit<'_> {
        let mut g = self.lock();
        g.0 = g.0.saturating_add(bytes as u128);
        Permit { gate: self, bytes, job: None }
    }
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        // (the job's record first, then the gate: what abandoned jobs hold never exceeds what is held)
        if let Some(job) = &self.job {
            job.permit_sub(self.bytes);
        }
        let mut g = self.gate.lock();
        g.0 = g.0.saturating_sub(self.bytes as u128);
        drop(g);
        // (every waiter: which ones fit now depends on each one's size)
        self.gate.core.cv.notify_all();
    }
}

thread_local! {
    static BACKGROUND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static JOB: std::cell::RefCell<Option<std::sync::Arc<crate::io_sched::JobState>>> = const { std::cell::RefCell::new(None) };
    /// Nanoseconds this thread has waited at work gates ([`gate_wait_nanos`]).
    static GATE_WAIT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Run `f` as the I/O job `job` (`None`: as no job), restoring the thread's previous job after,
/// a panic included.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn with_job<R>(job: Option<std::sync::Arc<crate::io_sched::JobState>>, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<std::sync::Arc<crate::io_sched::JobState>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let prev = self.0.take();
            JOB.with(|j| *j.borrow_mut() = prev);
        }
    }
    let prev = JOB.with(|j| j.replace(job));
    let _restore = Restore(prev);
    f()
}

/// The I/O job this thread runs, if any.
pub(crate) fn current_job() -> Option<std::sync::Arc<crate::io_sched::JobState>> {
    JOB.with(|j| j.borrow().clone())
}

/// Nanoseconds this thread has spent waiting at work gates ([`WorkGate::acquire`],
/// [`WorkGate::acquire_for_job`]); the scheduler reads it before and after a job.
pub fn gate_wait_nanos() -> u64 {
    GATE_WAIT.with(|w| w.get())
}

/// While held, the thread's I/O job counts as computing (pure CPU: its volume's stall clock
/// pauses, up to ten stall times). Hold it only around CPU work, never around a filesystem call.
pub(crate) struct Computing(Option<std::sync::Arc<crate::io_sched::JobState>>);

/// Mark the thread's I/O job computing until the guard drops (no-op without a job, or inside an
/// outer guard).
pub(crate) fn computing() -> Computing {
    Computing(current_job().filter(|j| j.begin_computing()))
}

/// While held, the thread's I/O job is flushing a file it wrote to disk (`sync_all`): the time
/// the device takes to write what the page cache holds, which no byte counter sees. Its volumes'
/// stall clocks pause as for [`computing`], and as there only up to ten stall times, so a flush
/// that never returns still ends in a stall. (Not in the I/O spec, which counts written bytes
/// only: a large file written into a big page cache moves its bytes in moments and then spends
/// size ÷ device speed in the flush, e.g. 66 s for 2 GB at 30 MB/s.)
pub(crate) fn flushing() -> Computing {
    computing()
}

/// Run `flush` (a file's `sync_all`/`sync_data`) as [`flushing`]: the one way an I/O job flushes
/// what it wrote (a copy's file, Copy as DNG's temp file), so every such flush pauses the stall
/// clock alike.
pub(crate) fn while_flushing<T>(flush: impl FnOnce() -> T) -> T {
    let _flushing = flushing();
    flush()
}

impl Drop for Computing {
    fn drop(&mut self) {
        if let Some(j) = &self.0 {
            j.end_computing();
        }
    }
}

/// Run `f` as background work (grid thumbnails, neighbour prefetch): its decodes wait at the
/// [`work_gate`] while interactive work holds the memory.
pub fn in_background<R>(f: impl FnOnce() -> R) -> R {
    let was = BACKGROUND.with(|b| b.replace(true));
    let r = f();
    BACKGROUND.with(|b| b.set(was));
    r
}

/// Is this thread running background work ([`in_background`])?
pub fn is_background() -> bool {
    BACKGROUND.with(|b| b.get())
}

/// Interactive loads running now ([`in_foreground`]), and the condition [`yield_to_foreground`] waits on.
static FOREGROUND: (Mutex<usize>, Condvar) = (Mutex::new(0), Condvar::new());

/// The longest a background load waits for interactive ones ([`yield_to_foreground`]): a loupe being re-rendered
/// for minutes on end (a slider held) still lets the grid's thumbnails through now and then.
pub const FOREGROUND_YIELD_MAX: std::time::Duration = std::time::Duration::from_secs(3);

/// Run `f` as the load of the photo the user is looking at (the loupe's own render): background loads that start
/// meanwhile wait for it ([`yield_to_foreground`]), so a photo opened in Develop decodes at full speed while a batch
/// prepares others (#1355).
pub fn in_foreground<R>(f: impl FnOnce() -> R) -> R {
    struct Held;
    impl Drop for Held {
        fn drop(&mut self) {
            let mut n = FOREGROUND.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            *n = n.saturating_sub(1);
            drop(n);
            FOREGROUND.1.notify_all();
        }
    }
    {
        let mut n = FOREGROUND.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        *n = n.saturating_add(1);
    }
    let _held = Held;
    let was = IN_FOREGROUND.with(|b| b.replace(true));
    let r = f();
    IN_FOREGROUND.with(|b| b.set(was));
    r
}

thread_local! {
    /// This thread runs an interactive load ([`in_foreground`]): background work it starts itself never waits for it.
    static IN_FOREGROUND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether an interactive load ([`in_foreground`]) is running.
pub fn foreground_busy() -> bool {
    *FOREGROUND.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner) > 0
}

/// On a background thread ([`in_background`]): wait while an interactive load runs, at most `max`. Elsewhere, and
/// inside an interactive load itself, it returns at once. Returns whether it waited.
pub fn yield_to_foreground(max: std::time::Duration) -> bool {
    if !is_background() || IN_FOREGROUND.with(|b| b.get()) {
        return false;
    }
    let start = web_time::Instant::now();
    let mut n = FOREGROUND.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let waited = *n > 0;
    while *n > 0 {
        let left = max.saturating_sub(start.elapsed());
        if left.is_zero() {
            break;
        }
        n = match FOREGROUND.1.wait_timeout(n, left) {
            Ok((g, _)) => g,
            Err(e) => e.into_inner().0,
        };
    }
    waited
}

/// The process-wide gate for decodes and import probes (limit: a quarter of the budget).
pub fn work_gate() -> &'static WorkGate {
    GATE.get_or_init(|| WorkGate::new(budget() / 4))
}

static GATE: OnceLock<WorkGate> = OnceLock::new();

/// The process-wide gate for the photos of an export batch rendering side by side
/// ([`crate::export::run_batch`]; limit: twice the budget). Separate from [`work_gate`], which the
/// decodes inside each export take: one gate held across the other's acquire could deadlock.
pub fn export_gate() -> &'static WorkGate {
    EXPORT_GATE.get_or_init(|| WorkGate::new(export_share(budget())))
}

fn export_share(budget: usize) -> usize {
    export_share_of(budget, total_ram())
}

/// Twice the budget, or (when the computer's memory `ram` is known) [`EXPORT_RAM_PERCENT`] of it
/// if that is more: the budget is the caches', and an export's photos are transient (a 45 MP gain
/// map export holds ~4 GB of working memory each).
fn export_share_of(budget: usize, ram: Option<usize>) -> usize {
    let by_ram = ram.map_or(0, |r| r / 100 * EXPORT_RAM_PERCENT);
    budget.saturating_mul(2).max(by_ram)
}

/// Share of the computer's memory an export batch may hold in photos side by side.
const EXPORT_RAM_PERCENT: usize = 45;

#[cfg(test)]
mod edge_cap_tests {
    use super::edge_cap_for;

    /// A huge original is decoded for the window at a DCT step that fits the budget; one that fits is left whole.
    #[test]
    fn a_huge_original_is_decoded_smaller_for_the_window() {
        let gb = 1usize << 30;
        // a 24 MP raw on a 1.5 GiB budget, a 200 MP JPEG on a 64 GB computer's 16 GB: whole
        assert_eq!(edge_cap_for(3 * gb / 2, 6000, 4000), None);
        assert_eq!(edge_cap_for(16 * gb, 12240, 16320), None);
        // the 200 MP JPEG on a phone's 1.5 GiB: at a half or less, and never past what fits
        let cap = edge_cap_for(3 * gb / 2, 12240, 16320).unwrap();
        assert!(cap <= 16320 / 2, "{cap}");
        let (w, h) = (12240 * cap / 16320, cap);
        assert!(w * h * 27 <= 3 * gb / 2);
        // a tiny budget: an eighth, but never below the preview
        assert_eq!(edge_cap_for(1 << 20, 24480, 32640), Some(32640 / 8));
        assert_eq!(edge_cap_for(1 << 20, 12240, 16320), Some(2560));
        assert_eq!(edge_cap_for(0, u32::MAX, u32::MAX).map(|e| e > 0), Some(true), "no overflow");
    }
}

#[cfg(test)]
mod export_share_tests {
    use super::export_share_of;

    /// The export gate follows the computer's memory, not only the caches' budget.
    #[test]
    fn exports_may_use_a_share_of_the_ram() {
        let gb = 1usize << 30;
        assert_eq!(export_share_of(3 * gb / 2, Some(64 * gb)), 64 * gb / 100 * 45);
        // a large budget still counts double
        assert_eq!(export_share_of(20 * gb, Some(64 * gb)), 40 * gb);
        // memory unknown: twice the budget
        assert_eq!(export_share_of(gb, None), 2 * gb);
        assert_eq!(export_share_of(usize::MAX, Some(usize::MAX)), usize::MAX, "no overflow");
    }
}

static EXPORT_GATE: OnceLock<WorkGate> = OnceLock::new();

/// Entries and bytes held by one cache.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Usage {
    pub count: usize,
    pub bytes: usize,
}

impl Usage {
    pub fn new(count: usize, bytes: usize) -> Usage {
        Usage { count, bytes }
    }
}

/// Heap bytes as counted by an instrumented allocator.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HeapUsage {
    /// Live heap bytes now.
    pub current: u64,
    /// Highest live heap bytes so far.
    pub peak: u64,
}

/// Device buffers of the GPU renderer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuUsage {
    /// Every device buffer that exists.
    pub allocated: u64,
    /// Of which recycled buffers waiting in the free pool.
    pub pooled: u64,
    /// Of which buffers released since their thread's last submit.
    pub retired: u64,
}

/// What the engine's caches hold.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryReport {
    /// Decoded thumbnail-level sources (≤ 512 px, linear float).
    pub thumb_sources: Usage,
    /// Decoded preview-level sources (≤ 2560 px, linear float) of the current and prefetched photos.
    pub preview_sources: Usage,
    /// The last full-resolution original (exports, 1:1).
    pub full_source: Usage,
    /// Rendered thumbnails and view renders (8-bit) in memory.
    pub rendered: Usage,
    /// Sum of the above.
    pub engine_bytes: usize,
    pub gpu: GpuUsage,
    /// The memory budget (see [`budget`]) and the engine caches' share of it.
    pub budget: usize,
    pub cache_budget: usize,
    /// The automatic budget on this computer ([`default_budget`]) and the most one set by hand may be
    /// ([`max_budget`]).
    pub auto_budget: usize,
    pub max_budget: usize,
    /// Working memory of decodes / probes in flight and its limit ([`work_gate`]).
    pub work_bytes: usize,
    pub work_limit: usize,
    /// Live/peak heap when the binary counts allocations.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heap: Option<HeapUsage>,
}

static HEAP: OnceLock<fn() -> HeapUsage> = OnceLock::new();
static RELEASE: OnceLock<fn()> = OnceLock::new();

/// Install a hook that hands memory the allocator keeps after frees back to the system (first
/// call wins). The macOS allocator keeps freed large blocks resident (reusable, but counted in
/// the resident size) until the system runs short, and glibc keeps the free pages of each thread's
/// arena; the apps install `lcc_sysmem::release_free_memory` (`malloc_zone_pressure_relief`,
/// `malloc_trim`) so the resident size follows what is actually held.
pub fn set_release_hook(f: fn()) {
    let _ = RELEASE.set(f);
}

/// Return freed memory to the system now (after large temporaries were dropped: a decode, an
/// import). No-op without a hook, and on a thread running [`holding_freed_memory`] (an export lane),
/// which releases once when it ends instead.
pub fn release() {
    if HOLDING.with(std::cell::Cell::get) {
        return;
    }
    if let Some(f) = RELEASE.get() {
        f();
    }
}

/// Give back what is only being held: the GPU renderer's recycled buffers (and the staging and shared
/// source buffers behind them) and the allocator's free pages. Safe on any thread, and cheap when there
/// is nothing: the system asked the app for memory (Android's `onTrimMemory`), possibly from a thread
/// that is no frame's.
pub fn trim_now() {
    crate::gpu::trim_pool(0);
    release();
}

static TRIMMING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// [`trim_now`] on a thread of its own, for callers that must not wait (Android's `onTrimMemory` arrives on the
/// activity's UI thread, and the allocator's purge can take a while). A trim already running covers this one: it is
/// skipped. Returns whether a trim was started.
pub fn trim_in_background() -> bool {
    run_exclusive_in_background(&TRIMMING, "memory-trim", trim_now)
}

/// Run `job` on a new thread unless `busy` says one is running already (then `false`); `busy` clears when it ends,
/// panic or not, and when the thread could not be started.
fn run_exclusive_in_background(busy: &'static std::sync::atomic::AtomicBool, name: &str, job: impl FnOnce() + Send + 'static) -> bool {
    if busy.swap(true, Ordering::AcqRel) {
        return false;
    }
    struct Clear(&'static std::sync::atomic::AtomicBool);
    impl Drop for Clear {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release);
        }
    }
    let guard = Clear(busy);
    match std::thread::Builder::new().name(name.into()).spawn(move || {
        let _guard = guard;
        job();
    }) {
        Ok(_) => true,
        Err(e) => {
            // (the closure, and the guard in it, is dropped: `busy` is clear again)
            log::warn!("could not start the memory trim: {e}");
            false
        }
    }
}

thread_local! {
    /// This thread keeps freed memory for its next photo ([`holding_freed_memory`]).
    static HOLDING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Run `f` keeping the memory it frees for the process to reuse: its [`release`] calls do nothing, and one release
/// follows at the end. For an export lane (#1416): giving the pages back after every photo's decode only made
/// the next photo fault them all in again, about a tenth of a batch export's processor time in system calls and
/// page faults (measured on 500 and 7,504 raws), without lowering its peak memory.
pub fn holding_freed_memory<R>(f: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            HOLDING.with(|h| h.set(self.0));
            if !self.0 {
                release();
            }
        }
    }
    let _restore = Restore(HOLDING.with(|h| h.replace(true)));
    f()
}

/// Install the heap counter of an instrumented binary (first call wins).
pub fn set_heap_stats(f: fn() -> HeapUsage) {
    let _ = HEAP.set(f);
}

/// Live/peak heap bytes, when the binary installed a counter.
pub fn heap_stats() -> Option<HeapUsage> {
    HEAP.get().map(|f| f())
}

/// The GPU renderer's device buffers.
pub fn gpu_usage() -> GpuUsage {
    let g = lcc_gpu::memory();
    GpuUsage { allocated: g.allocated, pooled: g.pooled, retired: g.retired }
}

impl crate::Session {
    /// What the engine's caches hold now.
    pub fn memory_report(&self) -> MemoryReport {
        let (thumb_sources, preview_sources, full_source) = self.media.usage();
        let (n, b) = self.media.rendered.mem_usage();
        let rendered = Usage::new(n, b);
        MemoryReport {
            thumb_sources,
            preview_sources,
            full_source,
            rendered,
            engine_bytes: thumb_sources.bytes + preview_sources.bytes + full_source.bytes + rendered.bytes,
            gpu: gpu_usage(),
            budget: budget(),
            cache_budget: self.media.budget(),
            auto_budget: default_budget(),
            max_budget: max_budget(),
            work_bytes: work_gate().usage().0,
            work_limit: work_gate().usage().1,
            heap: heap_stats(),
        }
    }

    /// Set the memory budget (bytes; process-wide) and apply this session's cache share.
    pub fn set_memory_budget(&mut self, bytes: usize) -> usize {
        let b = set_budget(bytes.min(max_budget()));
        self.media.set_budget(cache_share(b));
        b
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn the_own_file_limit_is_a_sixteenth_of_memory_and_never_under_its_floor() {
        let floor = OWN_FILE_MIN;
        let at = usize::try_from(floor * 16).unwrap();
        assert_eq!(own_file_limit_of(None), floor);
        assert_eq!(own_file_limit_of(Some(0)), floor);
        assert_eq!(own_file_limit_of(Some(at - 16)), floor);
        assert_eq!(own_file_limit_of(Some(at)), floor);
        assert_eq!(own_file_limit_of(Some(at + 16)), floor + 1);
    }

    /// A second job is skipped while the first runs, and runs once the first has ended.
    #[test]
    fn a_background_job_is_skipped_while_one_is_running() {
        static BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let (release, held) = std::sync::mpsc::channel::<()>();
        let (started_tx, started) = std::sync::mpsc::channel::<()>();
        assert!(run_exclusive_in_background(&BUSY, "test-job", move || {
            let _ = started_tx.send(());
            let _ = held.recv();
        }));
        started.recv_timeout(std::time::Duration::from_secs(10)).expect("the job started");
        assert!(!run_exclusive_in_background(&BUSY, "test-job", || {}), "skipped while the first runs");
        drop(release);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while BUSY.load(Ordering::Acquire) {
            assert!(std::time::Instant::now() < deadline, "the job ended");
            std::thread::yield_now();
        }
        assert!(run_exclusive_in_background(&BUSY, "test-job", || {}), "runs again once the first ended");
    }

    /// A phone's limits scale with its RAM (3 to 16 GB), and what they add up to stays near a fifth of it; a
    /// computer's are the old caps. Prints the table (`cargo test -p lcc-engine the_limits_follow -- --nocapture`).
    #[test]
    fn the_limits_follow_the_devices_ram() {
        let mb = |b: u64| b >> 20;
        println!("RAM GB | budget | caches | gate | gpu pool | stages (x hard) | tiles (n) | workers | thumbs | sum | RAM/5");
        let mut last: Option<Shares> = None;
        for gb in [3usize, 4, 6, 8, 12, 16] {
            let ram = gb << 30;
            // (a phone's automatic budget: an eighth of its RAM, `AUTO_SHARE` on Android)
            let b = ram / 8;
            if cfg!(target_os = "android") {
                assert_eq!(auto_budget(Some(ram)), b, "{gb} GB: an eighth on a phone");
            }
            let s = shares(b, true);
            // what the app may hold at its peak: caches, decodes in flight, then the shares above (thumbnails as textures)
            let sum = cache_share(b) + b / 4 + s.gpu_pool as usize + s.stage_cache + s.tiles + s.kept_thumbs * THUMB_BYTES;
            println!(
                "{gb:>6} | {:>6} | {:>6} | {:>4} | {:>8} | {:>6} (x{}) | {:>4} ({}) | {:>7} | {:>6} | {:>4} | {:>5}",
                mb(b as u64),
                mb(cache_share(b) as u64),
                mb(b as u64 / 4),
                mb(s.gpu_pool),
                mb(s.stage_cache as u64),
                s.stage_hard_factor,
                mb(s.tiles as u64),
                s.max_tiles,
                s.workers,
                s.kept_thumbs,
                mb(sum as u64),
                mb(ram as u64 / 5)
            );
            assert!(sum <= ram / 5, "{gb} GB: {} MB of {} MB", mb(sum as u64), mb(ram as u64 / 5));
            assert!(s.max_tiles * TILE_BYTES <= s.tiles, "a view's own tiles fit its budget");
            assert!(s.workers >= 2, "the stand-in workers are on top of these");
            if let Some(p) = last {
                assert!(
                    s.gpu_pool >= p.gpu_pool && s.tiles >= p.tiles && s.stage_cache >= p.stage_cache && s.workers >= p.workers,
                    "never less on a bigger phone"
                );
            }
            last = Some(s);
        }
        // a computer keeps the caps it had, whatever its RAM
        for gb in [8usize, 16, 64] {
            let b = auto_budget(Some(gb << 30));
            let s = shares(b, false);
            assert_eq!(
                (s.gpu_pool, s.stage_cache, s.stage_hard_factor, s.tiles, s.max_tiles, s.workers, s.kept_thumbs),
                ((b / 8) as u64, b / 4, 4, 384 << 20, 512, 6, 600)
            );
            println!(
                "desktop {gb:>2} GB | budget {} | pool {} | stages {} (x4) | tiles {} (512) | workers 6",
                mb(b as u64),
                mb(s.gpu_pool),
                mb(s.stage_cache as u64),
                mb(s.tiles as u64)
            );
        }
    }

    thread_local! {
        static RELEASED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }

    /// Inside [`holding_freed_memory`] a release waits for the end: one release for the whole run, nested or not
    /// (#1416); outside it each release happens.
    #[test]
    fn an_export_lane_releases_once_at_the_end() {
        set_release_hook(|| RELEASED.with(|n| n.set(n.get() + 1)));
        let count = || RELEASED.with(std::cell::Cell::get);
        // (another test's hook may have won: then this thread's count never moves and there is nothing to check)
        release();
        if count() == 0 {
            return;
        }
        let before = count();
        holding_freed_memory(|| {
            release();
            release();
            holding_freed_memory(release);
            assert_eq!(count(), before, "nothing given back while the lane works");
        });
        assert_eq!(count(), before + 1, "once at the end");
        release();
        assert_eq!(count(), before + 2);
    }

    /// A bounded acquire gives up when the gate stays full, and gets in once there is room.
    #[test]
    fn a_bounded_acquire_gives_up_on_a_full_gate() {
        use std::time::Duration;
        let gate = WorkGate::new(10);
        let held = gate.acquire(10);
        let t = web_time::Instant::now();
        assert!(gate.acquire_within(5, Duration::from_millis(50)).is_none(), "the gate stays full");
        assert!(t.elapsed() < Duration::from_secs(5), "and it didn't wait on");
        drop(held);
        let p = gate.acquire_within(5, Duration::from_millis(50)).expect("room now");
        assert_eq!(gate.usage().0, 5);
        drop(p);
        assert!(gate.acquire_within(0, Duration::ZERO).is_some(), "nothing to hold never waits");
    }

    /// A background load waits while the photo on screen loads (#1355), at most the cap; the interactive load itself,
    /// and background work it starts on its own thread, never wait.
    #[test]
    fn background_loads_wait_for_the_photo_on_screen() {
        use std::time::Duration;
        assert!(!yield_to_foreground(Duration::from_secs(5)), "not background: no wait");
        let (started, finish) = (std::sync::mpsc::channel::<()>(), std::sync::mpsc::channel::<()>());
        let fg = std::thread::spawn(move || {
            in_foreground(|| {
                assert!(!in_background(|| yield_to_foreground(Duration::from_secs(5))), "its own background work");
                started.0.send(()).unwrap();
                finish.1.recv().unwrap();
            })
        });
        started.1.recv().unwrap();
        assert!(foreground_busy());
        let t = std::time::Instant::now();
        assert!(in_background(|| yield_to_foreground(Duration::from_millis(150))), "waited");
        assert!(t.elapsed() >= Duration::from_millis(140), "at most the cap, then on");
        let waiter = std::thread::spawn(|| in_background(|| yield_to_foreground(Duration::from_secs(30))));
        std::thread::sleep(Duration::from_millis(50));
        finish.0.send(()).unwrap();
        fg.join().unwrap();
        let t = std::time::Instant::now();
        assert!(waiter.join().unwrap());
        assert!(t.elapsed() < Duration::from_secs(10), "released when the load ends");
        assert!(!foreground_busy());
    }

    /// Inside a container or a systemd scope with `MemoryMax`, the budget is sized from the limit,
    /// not the machine's RAM (#3072).
    #[test]
    fn total_ram_honours_the_cgroup_limit() {
        let ram = total_ram().unwrap();
        let info = std::fs::read_to_string("/proc/meminfo").unwrap();
        let physical = lcc_sysmem::limits::meminfo_bytes(&info, "MemTotal").unwrap();
        assert!(ram as u64 <= physical);
        let Some(limit) = lcc_sysmem::limits::cgroup_memory().limit else {
            lcc_testkit::skip!(System, "no cgroup memory limit on this process (run it under `systemd-run --user --scope -p MemoryMax=2G`)");
            return;
        };
        assert!(ram as u64 <= limit, "total_ram {ram} above the cgroup limit {limit}");
    }
}

#[cfg(test)]
mod budget_tests {
    use super::{AUTO_MAX, auto_budget, max_budget_of};

    /// The automatic budget grows with the computer's memory (it stopped at 1.5 GiB), up to a safe
    /// ceiling; a budget set by hand may go further, but never past three quarters of it.
    #[test]
    fn the_budget_scales_with_the_memory_up_to_a_safe_ceiling() {
        let gb = 1usize << 30;
        assert!(auto_budget(Some(32 * gb)) > auto_budget(Some(8 * gb)));
        assert_eq!(auto_budget(Some(512 * gb)), AUTO_MAX, "a safe ceiling");
        // no floor: under a small cgroup limit the caches must not outgrow the limit (upstream #3072)
        assert_eq!(auto_budget(Some(128 << 20)), 32 << 20, "a quarter of a 128 MiB limit");
        assert_eq!(auto_budget(Some(0)), 1, "never the 0 that means not computed");
        assert!(max_budget_of(Some(64 * gb)) < 64 * gb);
        assert!(max_budget_of(Some(64 * gb)) > auto_budget(Some(64 * gb)));
        assert!(max_budget_of(Some(usize::MAX)) < usize::MAX, "no overflow");
        assert!(max_budget_of(None) >= 64 * gb);
    }
}

#[cfg(test)]
mod acquire_until_tests {
    use super::WorkGate;

    /// A request waits only when it doesn't fit beside what is held: exactly the room left is granted at once
    /// without asking `stop`, one byte more waits and gives up when `stop` says so (and holds nothing then), and
    /// the permits are counted until dropped.
    #[test]
    fn acquire_until_waits_only_past_the_room_left_and_gives_up_on_stop() {
        let gate = WorkGate::new(100);
        let never = || -> bool { panic!("asked to stop though the request fits") };
        let first = gate.acquire_until(60, &never).expect("fits an empty gate");
        let exact = gate.acquire_until(40, &never).expect("exactly the room left fits");
        assert_eq!(gate.usage().0, 100);
        assert!(gate.acquire_until(1, &|| true).is_none(), "one byte over waits, and gives up when asked");
        assert_eq!(gate.usage().0, 100, "a request that gave up holds nothing");
        // it asks again while it waits: gives up at the third look, not the first
        let looks = std::cell::Cell::new(0);
        assert!(
            gate.acquire_until(1, &|| {
                looks.set(looks.get() + 1);
                looks.get() >= 3
            })
            .is_none()
        );
        assert_eq!(looks.get(), 3);
        drop(exact);
        let one_over = gate.acquire_until(41, &|| true);
        assert!(one_over.is_none(), "60 held: 41 does not fit");
        assert!(gate.acquire_until(40, &never).is_some(), "40 does, once the room is back");
        drop(first);
        assert_eq!(gate.usage().0, 0);
        // nothing held: any request goes ahead, however large; no bytes never wait
        assert!(gate.acquire_until(usize::MAX, &never).is_some());
        assert!(gate.acquire_until(0, &never).is_some());
    }
}
