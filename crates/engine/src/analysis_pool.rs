//! A small worker pool for the per-photo analyses an import or a preset starts for every photo at once
//! (Smooth Skin's skin finder, Retouch's teeth finder).
//!
//! Each of those used to start a thread and an activity row of its own the moment a photo asked, so a 748-photo import
//! with Smooth Skin in its preset ran 748 threads (each rendering its photo and running the models, all at once, on the
//! same graphics cards) and listed 748 rows ("748 operations in progress…") that could not be stopped. Now the requests
//! wait in a queue and at most [`MAX_WORKERS`] run at a time; the activity stack shows **one** row for the queue with
//! its count (`docs/background-tasks.md`) and its ✕ (or Stop all) empties the queue. The photo the user is looking at
//! jumps the queue (`urgent`), and a newer request for a photo replaces the one still waiting for it.
//!
//! The pool holds no thread while it has nothing to do: a worker leaves when the queue is empty, and the row goes with
//! the last one. Dropping the pool (the session ends or opens another library) drops what still waits.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::activity::{Activity, Cancel, TaskGuard};

/// Analyses running at once: the models and the renders behind them share the machine's two graphics cards.
pub const MAX_WORKERS: usize = 2;

/// The processor threads an analysis may use (a quarter of the machine, at least two). The models and the renders under
/// them spread over every core through rayon: two analyses running at once took ~15 cores for each photo while the
/// graphics cards sat idle, and the preview build the user asked for waited behind them (2026-12-06).
fn cap() -> usize {
    std::thread::available_parallelism().map_or(2, |n| (n.get() / 4).max(2))
}

/// Run `f` on the analyses' own small thread pool ([`cap`] threads), so the rayon work inside it (`par_iter` in the
/// models, the render) never takes more than that share of the machine. Without a pool (threads could not start) `f`
/// runs as it is.
pub(crate) fn capped<R: Send>(f: impl FnOnce() -> R + Send) -> R {
    static POOL: std::sync::OnceLock<Option<rayon::ThreadPool>> = std::sync::OnceLock::new();
    let pool = POOL.get_or_init(|| rayon::ThreadPoolBuilder::new().num_threads(cap()).thread_name(|i| format!("lc-analysis-{i}")).build().ok());
    match pool {
        Some(p) => p.install(f),
        None => f(),
    }
}

/// Told to a running job: whether the queue was stopped meanwhile (the job may give up between its steps).
pub struct Stop(Arc<AtomicBool>);

impl Stop {
    pub fn is_set(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// What a request is: which pool it joins, which photo it is for (a newer request for the same one replaces it) and
/// whether it goes first.
pub struct Ask {
    pub kind: &'static str,
    pub label: &'static str,
    pub key: Option<u64>,
    pub urgent: bool,
}

type Run = Box<dyn FnOnce(&Stop) + Send>;
/// Runs instead of the job when it never ran (replaced by a newer request, or the queue was stopped).
type Skipped = Box<dyn FnOnce() + Send>;

struct Job {
    /// What a newer request replaces (a photo).
    key: Option<u64>,
    run: Run,
    skipped: Skipped,
}

#[derive(Default)]
struct State {
    queue: VecDeque<Job>,
    workers: usize,
    /// Finished (or dropped) since the queue was last empty, and asked for since then: the row's count.
    done: u64,
    total: u64,
    row: Option<TaskGuard>,
    /// The row's cancel flag: set by its ✕ (or Stop all); new for each row.
    stop: Arc<AtomicBool>,
}

struct Shared {
    activity: Activity,
    kind: &'static str,
    label: &'static str,
    max_workers: usize,
    /// The owner is gone: what waits is dropped, not run.
    closed: AtomicBool,
    /// The queue was stopped since [`Pools::take_stopped`] last asked.
    stopped: AtomicBool,
    state: Mutex<State>,
    /// Tests: how many ran at once, at most.
    #[cfg(test)]
    running: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    peak: std::sync::atomic::AtomicUsize,
}

fn lock(m: &Mutex<State>) -> MutexGuard<'_, State> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Empty the queue for a stop: every job that waited is told it never ran (outside the lock, by the caller).
fn drain(st: &mut State) -> Vec<Skipped> {
    let n = st.queue.len() as u64;
    let skipped = st.queue.drain(..).map(|j| j.skipped).collect();
    st.done = st.done.saturating_add(n);
    if let Some(row) = &st.row {
        row.progress(st.done, st.total);
    }
    skipped
}

/// The queue of one kind of analysis (one activity row, `label`).
pub(crate) struct Pool {
    shared: Arc<Shared>,
}

impl Pool {
    pub fn new(activity: Activity, kind: &'static str, label: &'static str, max_workers: usize) -> Pool {
        Pool {
            shared: Arc::new(Shared {
                activity,
                kind,
                label,
                max_workers: max_workers.max(1),
                closed: AtomicBool::new(false),
                stopped: AtomicBool::new(false),
                state: Mutex::new(State::default()),
                #[cfg(test)]
                running: Default::default(),
                #[cfg(test)]
                peak: Default::default(),
            }),
        }
    }

    /// Queue `run`; it runs on a pool thread as soon as one is free, after what is queued (`urgent`: before it). A
    /// request with the same `key` as one still waiting replaces it (the replaced one's `skipped` runs). While the queue
    /// is stopping nothing new is taken (`skipped` runs at once). `Err` when no thread could be started (nothing was
    /// queued).
    pub fn submit(
        &self,
        key: Option<u64>,
        urgent: bool,
        run: impl FnOnce(&Stop) + Send + 'static,
        skipped: impl FnOnce() + Send + 'static,
    ) -> Result<(), String> {
        let s = &self.shared;
        let mut told = Vec::new();
        let spawn = {
            let mut st = lock(&s.state);
            if st.row.is_some() && st.stop.load(Ordering::SeqCst) {
                drop(st);
                skipped();
                return Ok(());
            }
            let job = Job { key, run: Box::new(run), skipped: Box::new(skipped) };
            let at = key.and_then(|k| st.queue.iter().position(|j| j.key == Some(k)));
            let old = at.and_then(|i| st.queue.remove(i));
            let replaced = old.is_some();
            match old {
                Some(old) => told.push(old.skipped),
                None => st.total = st.total.saturating_add(1),
            }
            match at {
                _ if urgent => st.queue.push_front(job),
                // a newer look keeps the place the older request had
                Some(i) if replaced => {
                    let len = st.queue.len();
                    st.queue.insert(i.min(len), job)
                }
                _ => st.queue.push_back(job),
            }
            if st.row.is_none() {
                st.stop = Arc::new(AtomicBool::new(false));
                let row = s.activity.start(s.kind, s.label, Cancel::Flag(st.stop.clone()));
                st.row = Some(row);
            }
            if let Some(row) = &st.row {
                row.progress(st.done, st.total);
            }
            let spawn = st.workers < s.max_workers;
            if spawn {
                st.workers += 1;
            }
            spawn
        };
        for t in told {
            t();
        }
        if spawn {
            let shared = s.clone();
            if let Err(e) = std::thread::Builder::new().name("retouch-pool".into()).spawn(move || work_through(&shared)) {
                let mut st = lock(&s.state);
                st.workers = st.workers.saturating_sub(1);
                // another worker will take the item; with none left it would wait for ever
                if st.workers == 0 {
                    let dropped: Vec<Skipped> = st.queue.drain(..).map(|j| j.skipped).collect();
                    st.row = None;
                    st.done = 0;
                    st.total = 0;
                    drop(st);
                    for d in dropped {
                        d();
                    }
                    return Err(format!("could not start the analysis: {e}"));
                }
            }
        }
        Ok(())
    }

    /// Stop the queue now: what waits is dropped (each one's `skipped` runs), what runs finishes its step, and nothing
    /// new is taken until the row is gone. → how many were dropped. The row's ✕ does the same at the next job.
    pub fn cancel_all(&self) -> usize {
        let s = &self.shared;
        let skipped = {
            let mut st = lock(&s.state);
            if st.row.is_none() {
                return 0;
            }
            st.stop.store(true, Ordering::SeqCst);
            s.stopped.store(true, Ordering::SeqCst);
            drain(&mut st)
        };
        let n = skipped.len();
        for t in skipped {
            t();
        }
        n
    }

    /// Waiting and running now (the row's `total − done`).
    #[cfg(test)]
    pub fn outstanding(&self) -> u64 {
        let st = lock(&self.shared.state);
        st.total.saturating_sub(st.done)
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::SeqCst);
        let mut st = lock(&self.shared.state);
        st.queue.clear();
    }
}

/// A pool thread: run what is queued, then go (the last one takes the row with it). A stopped queue (✕ on its row)
/// is emptied here, between two jobs.
fn work_through(s: &Arc<Shared>) {
    loop {
        let (job, stop, dropped) = {
            let mut st = lock(&s.state);
            let mut dropped = Vec::new();
            if !s.closed.load(Ordering::SeqCst) && st.stop.load(Ordering::SeqCst) && !st.queue.is_empty() {
                s.stopped.store(true, Ordering::SeqCst);
                dropped = drain(&mut st);
            }
            let next = if s.closed.load(Ordering::SeqCst) { None } else { st.queue.pop_front() };
            if next.is_none() {
                st.workers = st.workers.saturating_sub(1);
                if st.workers == 0 {
                    st.queue.clear();
                    st.row = None;
                    st.done = 0;
                    st.total = 0;
                }
            }
            (next, Stop(st.stop.clone()), dropped)
        };
        for d in dropped {
            d();
        }
        let Some(job) = job else { return };
        #[cfg(test)]
        {
            let now = s.running.fetch_add(1, Ordering::SeqCst) + 1;
            s.peak.fetch_max(now, Ordering::SeqCst);
        }
        // (a job reports its own failure; a panic must not end the thread with the row still counting it)
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (job.run)(&stop)));
        #[cfg(test)]
        s.running.fetch_sub(1, Ordering::SeqCst);
        let mut st = lock(&s.state);
        st.done = st.done.saturating_add(1);
        if let Some(row) = &st.row {
            row.progress(st.done, st.total);
        }
    }
}

/// The session's pools, one per analysis (each has its own row and label).
#[derive(Default)]
pub(crate) struct Pools {
    pools: Vec<(&'static str, Pool)>,
}

impl Pools {
    /// Queue `run` on the pool for `label` (made on first use, its row `kind` / `label`); see [`Pool::submit`].
    pub fn submit(
        &mut self,
        activity: &Activity,
        ask: Ask,
        run: impl FnOnce(&Stop) + Send + 'static,
        skipped: impl FnOnce() + Send + 'static,
    ) -> Result<(), String> {
        let Ask { kind, label, key, urgent } = ask;
        let at = match self.pools.iter().position(|(l, _)| *l == label) {
            Some(i) => i,
            None => {
                self.pools.push((label, Pool::new(activity.clone(), kind, label, MAX_WORKERS)));
                self.pools.len() - 1
            }
        };
        match self.pools.get(at) {
            Some((_, p)) => p.submit(key, urgent, run, skipped),
            None => Err("no analysis queue".to_string()),
        }
    }

    /// Stop every queue now (Stop all): → how many waiting requests were dropped.
    pub fn cancel_all(&self) -> usize {
        self.pools.iter().map(|(_, p)| p.cancel_all()).sum()
    }

    /// Whether some queue was stopped (by Stop all or its row's ✕) since this was last asked; asking clears it.
    pub fn take_stopped(&self) -> bool {
        self.pools.iter().fold(false, |any, (_, p)| p.shared.stopped.swap(false, Ordering::SeqCst) || any)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use super::*;

    fn wait_until(mut f: impl FnMut() -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(20);
        while Instant::now() < end {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    /// A job that waits for `gate`, then notes its number.
    fn gated(gate: &Arc<AtomicBool>, order: &Arc<Mutex<Vec<usize>>>, i: usize) -> impl FnOnce(&Stop) + Send + 'static {
        let (gate, order) = (gate.clone(), order.clone());
        move |_| {
            while !gate.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(1));
            }
            if let Ok(mut o) = order.lock() {
                o.push(i);
            }
        }
    }

    /// 748 photos asking at once: at most [`MAX_WORKERS`] run, the stack lists one row counting them, the order is the
    /// order asked in, and the row and the threads are gone when the queue is empty.
    #[test]
    fn a_flood_of_requests_runs_a_few_at_a_time_behind_one_row() {
        let activity = Activity::default();
        let pool = Pool::new(activity.clone(), "retouch", "Finding skin", MAX_WORKERS);
        let order = Arc::new(Mutex::new(Vec::new()));
        // held back until everything is queued, so the queue is full when the rows are counted
        let gate = Arc::new(AtomicBool::new(false));
        for i in 0..748usize {
            pool.submit(Some(i as u64), false, gated(&gate, &order, i), || {}).unwrap();
        }
        let rows = activity.list();
        assert_eq!(rows.len(), 1, "one row for 748 photos, not one each: {rows:?}");
        assert_eq!((rows[0].kind, rows[0].label.as_str(), rows[0].total), ("retouch", "Finding skin", 748));
        assert!(rows[0].cancellable, "the row has a working ✕");
        assert!(pool.outstanding() == 748);
        gate.store(true, Ordering::SeqCst);
        assert!(wait_until(|| order.lock().map(|o| o.len()).unwrap_or(0) == 748), "all ran");
        assert!(pool.shared.peak.load(Ordering::SeqCst) <= MAX_WORKERS, "peak {}", pool.shared.peak.load(Ordering::SeqCst));
        assert!(wait_until(|| activity.list().is_empty()), "the row goes with the last worker");
        assert!(wait_until(|| lock(&pool.shared.state).workers == 0), "no thread is kept while idle");
        // two workers interleave, but the first two asked ran first
        let order = order.lock().unwrap().clone();
        assert!(order.iter().take(2).all(|i| *i < 4), "{:?}", &order[..4.min(order.len())]);
        // and the pool serves a second flood the same way
        pool.submit(None, false, |_| {}, || {}).unwrap();
        assert!(wait_until(|| activity.list().is_empty() && lock(&pool.shared.state).workers == 0));
    }

    /// The photo on screen is analysed next, not after the 700 behind it.
    #[test]
    fn an_urgent_request_jumps_the_queue() {
        let activity = Activity::default();
        let pool = Pool::new(activity.clone(), "retouch", "Finding skin", 1);
        let gate = Arc::new(AtomicBool::new(false));
        let order = Arc::new(Mutex::new(Vec::new()));
        for i in 0..5usize {
            pool.submit(None, i == 4, gated(&gate, &order, i), || {}).unwrap();
            if i == 0 {
                // the worker has taken the first one, so the urgent one finds it running, not waiting
                assert!(wait_until(|| lock(&pool.shared.state).queue.is_empty()));
            }
        }
        gate.store(true, Ordering::SeqCst);
        assert!(wait_until(|| order.lock().unwrap().len() == 5));
        let order = order.lock().unwrap().clone();
        // 0 was already running when 4 came; 4 runs before 1, 2 and 3
        assert_eq!(order, vec![0, 4, 1, 2, 3]);
    }

    /// A look change asks again for a photo that still waits: the new request replaces the old (it keeps the place),
    /// the old one is told, and the row's count does not grow.
    #[test]
    fn a_newer_request_for_a_waiting_photo_replaces_it() {
        let activity = Activity::default();
        let pool = Pool::new(activity.clone(), "retouch", "Finding skin", 1);
        let gate = Arc::new(AtomicBool::new(false));
        let order = Arc::new(Mutex::new(Vec::new()));
        let told = Arc::new(AtomicUsize::new(0));
        // photo 0 runs (and holds the only worker); photos 1..=4 wait
        for i in 0..5usize {
            pool.submit(Some(i as u64), false, gated(&gate, &order, i), || {}).unwrap();
        }
        assert!(wait_until(|| pool.shared.running.load(Ordering::SeqCst) == 1));
        // three more look changes for photo 2: each replaces the one before
        for round in 0..3usize {
            let t = told.clone();
            pool.submit(Some(2), false, gated(&gate, &order, 20 + round), move || {
                t.fetch_add(1, Ordering::SeqCst);
            })
            .unwrap();
        }
        assert_eq!(pool.outstanding(), 5, "five photos, however often photo 2 asked");
        gate.store(true, Ordering::SeqCst);
        assert!(wait_until(|| order.lock().unwrap().len() == 5));
        // photo 2's slot ran its newest request, in its place; the two before it were told they never ran
        assert_eq!(order.lock().unwrap().clone(), vec![0, 1, 22, 3, 4]);
        assert_eq!(told.load(Ordering::SeqCst), 2);
        assert!(wait_until(|| activity.list().is_empty()));
    }

    /// Stop all: what waits is dropped at once and told, what runs finishes its step, nothing new is taken until the row
    /// is gone, and the stop is remembered for the finish that asked for these.
    #[test]
    fn stopping_the_queue_drops_what_waits_and_refuses_new_requests() {
        let activity = Activity::default();
        let pools = std::sync::Mutex::new(Pools::default());
        let skipped = Arc::new(AtomicUsize::new(0));
        let ran = Arc::new(AtomicUsize::new(0));
        let started = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(AtomicBool::new(false));
        let submit = |i: u64| {
            let (g, r, k, st) = (gate.clone(), ran.clone(), skipped.clone(), started.clone());
            pools
                .lock()
                .unwrap()
                .submit(
                    &activity,
                    Ask { kind: "retouch", label: "Finding skin", key: Some(i), urgent: false },
                    move |_| {
                        st.fetch_add(1, Ordering::SeqCst);
                        while !g.load(Ordering::SeqCst) {
                            std::thread::sleep(Duration::from_millis(1));
                        }
                        r.fetch_add(1, Ordering::SeqCst);
                    },
                    move || {
                        k.fetch_add(1, Ordering::SeqCst);
                    },
                )
                .unwrap();
        };
        for i in 0..748 {
            submit(i);
        }
        // (both workers hold a job: the stop leaves those to finish)
        assert!(wait_until(|| started.load(Ordering::SeqCst) == MAX_WORKERS));
        let t0 = Instant::now();
        let dropped = pools.lock().unwrap().cancel_all();
        assert!(t0.elapsed() < Duration::from_secs(1), "stopped within a second: {:?}", t0.elapsed());
        assert_eq!(dropped, 748 - MAX_WORKERS, "the two running ones are not dropped: {dropped}");
        assert_eq!(skipped.load(Ordering::SeqCst), dropped);
        assert!(pools.lock().unwrap().take_stopped());
        assert!(!pools.lock().unwrap().take_stopped(), "asked once");
        // a request while the row is still there is turned away
        submit(9999);
        assert_eq!(skipped.load(Ordering::SeqCst), dropped + 1);
        gate.store(true, Ordering::SeqCst);
        assert!(wait_until(|| activity.list().is_empty()), "the row goes once the running ones finish");
        assert_eq!(ran.load(Ordering::SeqCst), MAX_WORKERS, "only what was already running finished");
        // and a new burst after the row is gone works again
        submit(1);
        assert!(wait_until(|| ran.load(Ordering::SeqCst) == MAX_WORKERS + 1));
    }

    /// The row's own ✕ (the registry's cancel) empties the queue at the next job.
    #[test]
    fn the_rows_cross_stops_the_queue() {
        let activity = Activity::default();
        let pool = Pool::new(activity.clone(), "retouch", "Finding skin", 1);
        let gate = Arc::new(AtomicBool::new(false));
        let order = Arc::new(Mutex::new(Vec::new()));
        let skipped = Arc::new(AtomicUsize::new(0));
        for i in 0..20usize {
            let k = skipped.clone();
            pool.submit(None, false, gated(&gate, &order, i), move || {
                k.fetch_add(1, Ordering::SeqCst);
            })
            .unwrap();
        }
        assert!(wait_until(|| pool.shared.running.load(Ordering::SeqCst) == 1));
        let row = activity.list().remove(0);
        activity.cancel(row.id).unwrap();
        gate.store(true, Ordering::SeqCst);
        assert!(wait_until(|| activity.list().is_empty()));
        assert_eq!(order.lock().unwrap().clone(), vec![0], "only the one that was running finished");
        assert_eq!(skipped.load(Ordering::SeqCst), 19);
        assert!(pool.shared.stopped.load(Ordering::SeqCst));
    }

    #[test]
    fn a_panicking_job_does_not_stop_the_queue_or_leave_the_row() {
        let activity = Activity::default();
        let pool = Pool::new(activity.clone(), "retouch", "Finding skin", 1);
        let ran = Arc::new(AtomicUsize::new(0));
        pool.submit(None, false, |_| panic!("model failed"), || {}).unwrap();
        let r = ran.clone();
        pool.submit(
            None,
            false,
            move |_| {
                r.fetch_add(1, Ordering::SeqCst);
            },
            || {},
        )
        .unwrap();
        assert!(wait_until(|| ran.load(Ordering::SeqCst) == 1));
        assert!(wait_until(|| activity.list().is_empty()));
    }

    #[test]
    fn dropping_the_pool_drops_what_waits() {
        let activity = Activity::default();
        let pool = Pool::new(activity.clone(), "retouch", "Finding skin", 1);
        let gate = Arc::new(AtomicBool::new(false));
        let order = Arc::new(Mutex::new(Vec::new()));
        for i in 0..10usize {
            pool.submit(None, false, gated(&gate, &order, i), || {}).unwrap();
        }
        drop(pool);
        gate.store(true, Ordering::SeqCst);
        assert!(wait_until(|| activity.list().is_empty()), "the row goes");
        assert!(order.lock().unwrap().len() <= 1, "only the one already running finished: {:?}", order.lock().unwrap());
    }
}
