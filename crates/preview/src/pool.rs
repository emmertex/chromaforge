//! Prioritized job pool with per-slot deduplication (highest priority, newest first).
//! Native: worker threads (with optional fast-lane and background cap); wasm32: [`JobPool::run_inline`].
//! [`JobPool::shutdown`] / Drop discard queued jobs and wait bounded for running ones (#620).
//! A job that panics is logged and sends no [`Done`]; its slot is freed and its worker carries on. A caller
//! that waits for an answer per job catches the panic inside the job.

use std::hash::Hash;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

pub type Job<R> = Box<dyn FnOnce() -> R + Send>;

struct Entry<S, R> {
    slot: S,
    key: u64,
    priority: u32,
    /// The order among jobs of one priority, highest first ([`JobPool::reorder`]); 0 for every job as submitted.
    rank: u32,
    seq: u64,
    /// May start while a job of its slot that is not one of these runs ([`JobPool::submit_overtaking`]).
    overtakes: bool,
    /// Cheap whatever its slot is ([`JobPool::submit_cheap`]): the fast lane takes it.
    cheap: bool,
    job: Job<R>,
}

struct Shared<S, R> {
    queue: Mutex<Vec<Entry<S, R>>>,
    /// Slots with a job running: their next job waits until it ends, so a slot never has two at
    /// once (a slider drag submits faster than renders finish; overlapping renders of one view
    /// were mostly thrown away, and took the GPU from the one that is shown). Locked inside
    /// `queue`. The flag marks an overtaking job ([`JobPool::submit_overtaking`]): one of those
    /// waits only for another of its slot's overtaking jobs.
    busy: Mutex<Vec<(S, bool)>>,
    cv: Condvar,
    shutdown: AtomicBool,
    /// Which slots' jobs are cheap: the fast lane's workers take only those.
    is_fast: Option<fn(&S) -> bool>,
    /// Jobs below priority `.0` are background work; at most `.1` of them run at once
    /// ([`JobPool::cap_background`]).
    background_cap: Mutex<(u32, usize)>,
    /// Background jobs running now (changed under the `queue` lock).
    background_running: AtomicUsize,
    /// The worker threads that have not ended yet, and the signal that one did.
    #[cfg(not(target_arch = "wasm32"))]
    live: Mutex<Vec<std::thread::ThreadId>>,
    #[cfg(not(target_arch = "wasm32"))]
    ended: Condvar,
}

/// Run by every worker thread as it starts (see [`set_worker_start`]).
static WORKER_START: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// Have every job pool worker run `f` first, from now on (the desktop app lowers their priority so
/// renders never starve the desktop). Set once; later calls change nothing and return `false`.
pub fn set_worker_start(f: fn()) -> bool {
    WORKER_START.set(f).is_ok()
}

/// How long dropping a pool waits for the jobs still running (see [`JobPool::shutdown`]).
#[cfg(not(target_arch = "wasm32"))]
const DROP_WAIT: Duration = Duration::from_secs(2);

/// A finished job.
pub struct Done<S, R> {
    pub slot: S,
    /// The key the job was submitted with (to drop stale results).
    pub key: u64,
    pub result: R,
    /// Run time in milliseconds (0 on wasm).
    pub ms: f64,
}

pub struct JobPool<S, R> {
    shared: Arc<Shared<S, R>>,
    tx: Sender<Done<S, R>>,
    rx: Receiver<Done<S, R>>,
    /// A finished job [`Self::wait`] took off the channel, handed out first by [`Self::try_recv`].
    early: Option<Done<S, R>>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    threads: usize,
    /// Of the workers, those on top of `threads` that take only fast jobs ([`JobPool::with_fast_lane`]).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fast_threads: usize,
    started: bool,
    seq: u64,
    #[cfg(not(target_arch = "wasm32"))]
    workers: Vec<std::thread::JoinHandle<()>>,
    /// [`JobPool::shutdown`] ran: dropping the pool doesn't wait a second time.
    stopped: bool,
}

impl<S: Copy + Eq + Hash + Send + 'static, R: Send + 'static> JobPool<S, R> {
    /// A pool with `threads` workers (none on wasm; `0` = jobs only run via [`JobPool::run_inline`]).
    pub fn new(threads: usize) -> Self {
        Self::build(threads, 0, None)
    }

    /// A pool with `threads` workers for any job and `fast_threads` more that take only the jobs of
    /// slots `is_fast` names (cheap ones, e.g. a stand-in picture): those always find a worker,
    /// however long the other jobs run. The other workers take fast jobs too, by priority.
    pub fn with_fast_lane(threads: usize, fast_threads: usize, is_fast: fn(&S) -> bool) -> Self {
        Self::build(threads, fast_threads, Some(is_fast))
    }

    fn build(threads: usize, fast_threads: usize, is_fast: Option<fn(&S) -> bool>) -> Self {
        let fast_threads = if is_fast.is_some() { fast_threads } else { 0 };
        let (tx, rx) = channel();
        JobPool {
            shared: Arc::new(Shared {
                queue: Mutex::new(Vec::new()),
                busy: Mutex::new(Vec::new()),
                cv: Condvar::new(),
                shutdown: AtomicBool::new(false),
                is_fast,
                background_cap: Mutex::new((0, usize::MAX)),
                background_running: AtomicUsize::new(0),
                #[cfg(not(target_arch = "wasm32"))]
                live: Mutex::new(Vec::new()),
                #[cfg(not(target_arch = "wasm32"))]
                ended: Condvar::new(),
            }),
            tx,
            rx,
            early: None,
            threads,
            fast_threads,
            started: false,
            seq: 0,
            #[cfg(not(target_arch = "wasm32"))]
            workers: Vec::new(),
            stopped: false,
        }
    }

    /// Workers for this machine: cores − 1, between 2 and 8.
    pub fn default_threads() -> usize {
        #[cfg(not(target_arch = "wasm32"))]
        {
            std::thread::available_parallelism().map(|n| n.get().saturating_sub(1)).unwrap_or(4).clamp(2, 8)
        }
        #[cfg(target_arch = "wasm32")]
        {
            1
        }
    }

    fn start(&mut self) {
        if self.started {
            return;
        }
        self.started = true;
        #[cfg(not(target_arch = "wasm32"))]
        {
            // held while spawning: a worker that ends at once still finds its id listed
            let mut live = self.shared.live.lock().unwrap_or_else(|e| e.into_inner());
            for i in 0..self.threads.saturating_add(self.fast_threads) {
                let shared = self.shared.clone();
                let tx = self.tx.clone();
                let fast_only = i >= self.threads;
                let name = if fast_only { format!("lc-job-fast-{}", i - self.threads) } else { format!("lc-job-{i}") };
                let spawned = std::thread::Builder::new().name(name).spawn(move || {
                    let _ended = Ended(&shared);
                    // Android: the render workers take the big cores from the UI thread while the grid scrolls, so
                    // they run niced. The fast lane (stand-ins a view shows first) stays at normal priority.
                    #[cfg(target_os = "android")]
                    if !fast_only {
                        lcc_sysmem::background_thread_priority();
                    }
                    if let Some(f) = WORKER_START.get() {
                        f();
                    }
                    while let Some((e, background)) = take(&shared, true, fast_only) {
                        let t0 = std::time::Instant::now();
                        // the slot is free again when the job ends, also if it panics
                        let _free = Free(&shared, e.slot, e.overtakes, background);
                        let Some(result) = run(e.job) else { continue };
                        let done = Done { slot: e.slot, key: e.key, result, ms: t0.elapsed().as_secs_f64() * 1000.0 };
                        if tx.send(done).is_err() {
                            break;
                        }
                    }
                });
                match spawned {
                    Ok(h) => {
                        live.push(h.thread().id());
                        self.workers.push(h);
                    }
                    Err(e) => log::error!("job pool: worker {i} could not start: {e}"),
                }
            }
        }
    }

    /// At most `max` jobs below `priority` run at once (background work: a whole folder's
    /// thumbnail renders), so workers stay free for what is on screen. Fast jobs never count.
    pub fn cap_background(&self, priority: u32, max: usize) {
        *self.shared.background_cap.lock().unwrap_or_else(|e| e.into_inner()) = (priority, max.max(1));
        self.shared.cv.notify_all();
    }

    /// Stop the pool: queued jobs are dropped, no new one starts, and the call waits up to
    /// `timeout` for the jobs that are running. Returns whether every worker has ended; one that
    /// hasn't is left to finish on its own. For owners that are about to end the process, where
    /// dropping the pool may come too late or never (`std::process::exit`).
    pub fn shutdown(&mut self, timeout: Duration) -> bool {
        self.stopped = true;
        #[cfg(not(target_arch = "wasm32"))]
        {
            stop(&self.shared, &mut self.workers, timeout)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = timeout;
            close(&self.shared);
            true
        }
    }

    /// Worker threads that have not ended (0 before the first job, and on wasm).
    pub fn live_workers(&self) -> usize {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.shared.live.lock().map(|l| l.len()).unwrap_or(0)
        }
        #[cfg(target_arch = "wasm32")]
        {
            0
        }
    }

    /// Queue `job` for `slot`, replacing a queued (not yet running) job for the same slot.
    pub fn submit(&mut self, slot: S, key: u64, priority: u32, job: Job<R>) {
        self.submit_lane(slot, key, priority, false, false, job);
    }

    /// [`Self::submit`] for a job the caller knows to be cheap although its slot's other jobs are
    /// not (a view whose picture is already cached): the fast lane's workers take it too, so it
    /// never waits behind raw decodes that hold every other worker for seconds, and it is never
    /// held back as background work.
    pub fn submit_cheap(&mut self, slot: S, key: u64, priority: u32, job: Job<R>) {
        self.submit_lane(slot, key, priority, false, true, job);
    }

    /// [`Self::submit`] for a job that need not wait for the job of its slot already running (an
    /// interactive draft of a view, which must not wait seconds behind the view's first full
    /// render). It waits only for another overtaking job of its slot; a job submitted with
    /// [`Self::submit`] still waits for every job of its slot, this one included.
    pub fn submit_overtaking(&mut self, slot: S, key: u64, priority: u32, job: Job<R>) {
        self.submit_lane(slot, key, priority, true, false, job);
    }

    fn submit_lane(&mut self, slot: S, key: u64, priority: u32, overtakes: bool, cheap: bool, job: Job<R>) {
        if self.stopped {
            return; // nothing runs it any more
        }
        self.start();
        self.seq += 1;
        let (lock, cv) = (&self.shared.queue, &self.shared.cv);
        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
        q.retain(|e| e.slot != slot);
        q.push(Entry { slot, key, priority, rank: 0, seq: self.seq, overtakes, cheap, job });
        // (all: a fast-lane worker woken for a job it may not take would leave it waiting)
        cv.notify_all();
    }

    /// Change queued jobs' priorities: `f(slot, priority)` returns the new priority, or `None` to
    /// drop the job. Returns the dropped slots. (A job moved to another priority loses its rank there.)
    pub fn reprioritize(&self, mut f: impl FnMut(&S, u32) -> Option<u32>) -> Vec<S> {
        self.reorder(|s, p, rank| f(s, p).map(|new| (new, if new == p { rank } else { 0 })))
    }

    /// Change queued jobs' priorities and their ranks, the order among jobs of one priority: `f(slot, priority, rank)`
    /// returns the new ones, or `None` to drop the job. Jobs of one priority and rank (0 unless given one here) run
    /// newest first. Returns the dropped slots.
    pub fn reorder(&self, mut f: impl FnMut(&S, u32, u32) -> Option<(u32, u32)>) -> Vec<S> {
        let mut dropped = Vec::new();
        let mut q = self.shared.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.retain_mut(|e| match f(&e.slot, e.priority, e.rank) {
            Some((p, rank)) => {
                e.priority = p;
                e.rank = rank;
                true
            }
            None => {
                dropped.push(e.slot);
                false
            }
        });
        dropped
    }

    /// Queued (not started) jobs.
    pub fn queued(&self) -> usize {
        self.shared.queue.lock().map(|q| q.len()).unwrap_or(0)
    }

    /// Is a job for `slot` queued?
    pub fn is_queued(&self, slot: S) -> bool {
        self.shared.queue.lock().map(|q| q.iter().any(|e| e.slot == slot)).unwrap_or(false)
    }

    /// A finished job, if any.
    pub fn try_recv(&mut self) -> Option<Done<S, R>> {
        self.early.take().or_else(|| self.rx.try_recv().ok())
    }

    /// Wait up to `timeout` for a job to finish; whether one has (it is the next [`Self::try_recv`]).
    pub fn wait(&mut self, timeout: Duration) -> bool {
        if self.early.is_none() {
            self.early = self.rx.recv_timeout(timeout).ok();
        }
        self.early.is_some()
    }

    /// Run up to `n` jobs on the calling thread (wasm, tests). Returns how many ran.
    pub fn run_inline(&mut self, n: usize) -> usize {
        let mut ran = 0;
        while ran < n {
            let Some((e, background)) = take(&self.shared, false, false) else { break };
            let _free = Free(&self.shared, e.slot, e.overtakes, background);
            if let Some(result) = run(e.job) {
                let _ = self.tx.send(Done { slot: e.slot, key: e.key, result, ms: 0.0 });
            }
            ran += 1;
        }
        ran
    }
}

/// Run `job`; `None` when it panics (logged), so the thread running it lives on.
fn run<R>(job: Job<R>) -> Option<R> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)) {
        Ok(result) => Some(result),
        Err(panic) => {
            let why = panic.downcast_ref::<&str>().copied().or_else(|| panic.downcast_ref::<String>().map(String::as_str));
            log::error!("job pool: a job failed unexpectedly: {}", why.unwrap_or("no message"));
            None
        }
    }
}

/// Pop the best job (highest priority, then highest rank, newest first; `fast_only`: of the fast slots only). Blocks
/// when `wait` until one is queued or the pool shuts down. The flag says the job counts as
/// background work ([`JobPool::cap_background`]).
fn take<S: PartialEq + Copy, R>(shared: &Shared<S, R>, wait: bool, fast_only: bool) -> Option<(Entry<S, R>, bool)> {
    let mut q = shared.queue.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if shared.shutdown.load(Ordering::Relaxed) {
            return None;
        }
        // (a slot with a job running waits for it: see `Shared::busy`)
        let best = {
            let busy = shared.busy.lock().unwrap_or_else(|e| e.into_inner());
            let cheap = |e: &Entry<S, R>| e.cheap || shared.is_fast.is_some_and(|f| f(&e.slot));
            let (below, max) = *shared.background_cap.lock().unwrap_or_else(|e| e.into_inner());
            let room = shared.background_running.load(Ordering::Relaxed) < max;
            // (a cheap job is never held back as background work)
            let background = |e: &Entry<S, R>| e.priority < below && !cheap(e);
            q.iter()
                .enumerate()
                // (an overtaking job waits only for another overtaking job of its slot)
                .filter(|(_, e)| !busy.iter().any(|(s, o)| *s == e.slot && (*o || !e.overtakes)))
                .filter(|(_, e)| (!fast_only || cheap(e)) && (room || !background(e)))
                .max_by_key(|(_, e)| (e.priority, e.rank, e.seq))
                .map(|(i, e)| (i, background(e)))
        };
        if let Some((i, background)) = best {
            let e = q.swap_remove(i);
            shared.busy.lock().unwrap_or_else(|e| e.into_inner()).push((e.slot, e.overtakes));
            if background {
                shared.background_running.fetch_add(1, Ordering::Relaxed);
            }
            return Some((e, background));
        }
        if !wait {
            return None;
        }
        q = shared.cv.wait(q).unwrap_or_else(|e| e.into_inner());
    }
}

/// The job for `slot` ended (`background`: it counted as background work): a job queued for it
/// may start.
fn finished<S: PartialEq, R>(shared: &Shared<S, R>, slot: &S, overtakes: bool, background: bool) {
    {
        // under the queue lock: a worker is either before its look at `busy` or waiting
        let _q = shared.queue.lock().unwrap_or_else(|e| e.into_inner());
        if background {
            let n = shared.background_running.load(Ordering::Relaxed);
            shared.background_running.store(n.saturating_sub(1), Ordering::Relaxed);
        }
        let mut busy = shared.busy.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = busy.iter().position(|(s, o)| s == slot && *o == overtakes) {
            busy.swap_remove(i);
        }
    }
    shared.cv.notify_all();
}

/// Frees a job's slot when the job ends (see [`finished`]).
struct Free<'a, S: PartialEq, R>(&'a Shared<S, R>, S, bool, bool);

impl<S: PartialEq, R> Drop for Free<'_, S, R> {
    fn drop(&mut self) {
        finished(self.0, &self.1, self.2, self.3);
    }
}

/// Takes a worker off the live list when its thread ends (also when it unwinds).
#[cfg(not(target_arch = "wasm32"))]
struct Ended<'a, S, R>(&'a Shared<S, R>);

#[cfg(not(target_arch = "wasm32"))]
impl<S, R> Drop for Ended<'_, S, R> {
    fn drop(&mut self) {
        let me = std::thread::current().id();
        self.0.live.lock().unwrap_or_else(|e| e.into_inner()).retain(|id| *id != me);
        self.0.ended.notify_all();
    }
}

/// Tell the workers to stop and take the queued jobs away from them.
fn close<S, R>(shared: &Shared<S, R>) {
    // the flag changes under the queue lock: a worker is either before its check or waiting
    let queued = {
        let mut q = shared.queue.lock().unwrap_or_else(|e| e.into_inner());
        shared.shutdown.store(true, Ordering::Relaxed);
        std::mem::take(&mut *q)
    };
    shared.cv.notify_all();
    drop(queued); // outside the lock: a job may own a lot
}

/// [`JobPool::shutdown`]: wait up to `timeout` for the workers to end, without holding the queue
/// lock, and never for the calling thread (a pool dropped by one of its own jobs).
#[cfg(not(target_arch = "wasm32"))]
fn stop<S, R>(shared: &Shared<S, R>, workers: &mut Vec<std::thread::JoinHandle<()>>, timeout: Duration) -> bool {
    close(shared);
    let me = std::thread::current().id();
    let t0 = std::time::Instant::now();
    let mut live = shared.live.lock().unwrap_or_else(|e| e.into_inner());
    while live.iter().any(|id| *id != me) {
        let Some(left) = timeout.checked_sub(t0.elapsed()).filter(|d| !d.is_zero()) else { break };
        live = shared.ended.wait_timeout(live, left).unwrap_or_else(|e| e.into_inner()).0;
    }
    let running: Vec<std::thread::ThreadId> = live.iter().copied().filter(|id| *id != me).collect();
    drop(live);
    for h in workers.drain(..) {
        let id = h.thread().id();
        // a worker off the list is past its last job: joining it only waits for the thread to unwind
        if id != me && !running.contains(&id) {
            let _ = h.join();
        }
    }
    if !running.is_empty() {
        log::warn!("job pool: {} job(s) still running after {timeout:?}; not waiting for them", running.len());
    }
    running.is_empty()
}

impl<S, R> Drop for JobPool<S, R> {
    fn drop(&mut self) {
        if self.stopped {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        stop(&self.shared, &mut self.workers, DROP_WAIT);
        #[cfg(target_arch = "wasm32")]
        close(&self.shared);
    }
}
