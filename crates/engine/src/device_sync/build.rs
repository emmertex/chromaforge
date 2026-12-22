//! Thumbnails and smart previews made ahead for the devices this one serves.
//!
//! A device that takes a collection at Thumbnails or Previews asks for each photo's proxy, and
//! one built only when asked arrives an exchange later (and one at a time, on one thread, they
//! came at 26-80 a minute). So the device that holds the originals builds them before they are
//! asked for: [`plan`] (from `sync.tick`, at most every [`PLAN_EVERY`] and only when the replica or
//! the catalogue changed) queues each photo whose proxy another device takes and that isn't known
//! to be built yet, and a few workers ([`workers`]) build them at background priority, one photo
//! each at a time. A request for a proxy that isn't there ([`urgent`], from `catalog::locate`)
//! goes to the front of the queue, so building on demand stays as the fallback.
//!
//! The UI thread only looks things up in maps: whether a file on disk is complete and current
//! ([`crate::smart::is_current`]) is the workers' business. A photo planned once is skipped by later
//! plans ([`Lib::planned_ids`]), so planning again costs a lookup per photo and queues nothing, and
//! a target found current or written is remembered for the session ([`Queue::done`]). A file that
//! goes missing later is built again when it is asked for.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use lcc_catalog::{PhotoId, Source};
use lcc_sync::Replica;
use lcc_sync::model::CollectionKind;
use lcc_sync::pill::Depth;

use super::{Lib, lock};
use crate::Session;
use crate::activity::{Activity, Cancel, TaskGuard};
use crate::media::SourceRef;

/// The least time between two plans (a plan also waits for a change of the replica or catalogue).
const PLAN_EVERY: Duration = Duration::from_secs(10);
/// How long a proxy that couldn't be made (its original unreadable: a drive unplugged) is answered
/// "not here" before it is tried again.
const RETRY_FAILED: Duration = Duration::from_secs(600);
/// The most photos one plan makes tasks of (the rest wait for the next tick): a first plan of a large
/// library never holds a frame for long.
const PLAN_CHUNK: usize = 2000;

/// Which proxies a device that takes a collection at `depth` asks for. A device that takes the
/// originals asks for those only, so none is made for it.
pub(crate) fn proxies_for(depth: Depth) -> (bool, bool) {
    (depth == Depth::Thumb, depth == Depth::Preview)
}

/// One photo's proxies to make.
pub(crate) struct Task {
    pub id: PhotoId,
    /// Its original (at the size the largest proxy needs).
    pub source: SourceRef,
    /// What the photo's file content is decoded under ([`crate::media::photo_source_key`]): a proxy is never made from a
    /// still-held decode of the file as it was before a Reload.
    pub content: lcc_preview::Hash128,
    pub thumb: Option<PathBuf>,
    pub smart: Option<PathBuf>,
    /// Whether the photo takes the per-file camera look (a proxy of an older fit is stale).
    pub look: bool,
    /// The smart previews folder was chosen (perhaps on another drive): never recreated.
    pub smart_custom: bool,
}

impl Task {
    fn targets(&self) -> impl Iterator<Item = &PathBuf> {
        self.thumb.iter().chain(self.smart.iter())
    }
}

#[derive(Default)]
struct Queue {
    tasks: VecDeque<Task>,
    /// Targets queued or being made.
    pending: HashSet<PathBuf>,
    /// Targets found complete and current, or written, this session.
    done: HashSet<PathBuf>,
    /// Targets that could not be made (the original unreadable), and when: answered "not here",
    /// and not tried again for [`RETRY_FAILED`].
    failed: HashMap<PathBuf, Instant>,
    /// The activity row of the photos queued since the builder was last idle, with its stop flag (a
    /// fresh one each time, so a stop never outlives the round it was asked in) and the photos
    /// finished and queued in the round.
    round: Option<Round>,
}

/// One stretch of building (from the first photo queued to nothing left), shown as one activity row.
struct Round {
    row: TaskGuard,
    cancel: Arc<AtomicBool>,
    done: u64,
    total: u64,
}

/// The queue and its workers. One per open catalogue ([`Lib::builder`]); dropping the handle stops
/// the workers after the photo each is on.
pub(crate) struct Builder {
    queue: Mutex<Queue>,
    activity: Activity,
    ready: Condvar,
    /// Told when the last pending target is made.
    settled: Condvar,
    closed: AtomicBool,
    /// Workers started (they start on the first task).
    started: AtomicBool,
    workers: usize,
    /// Files written, by kind, and photos that failed.
    pub made_thumbs: AtomicU64,
    pub made_smart: AtomicU64,
    pub failed: AtomicU64,
}

/// What [`Builder::state`] says of a target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    /// Not known: not queued, not done, not failed.
    Unknown,
    Pending,
    Done,
    Failed,
}

impl Builder {
    pub(crate) fn new(workers: usize, activity: Activity) -> Arc<Builder> {
        Arc::new(Builder {
            queue: Mutex::new(Queue::default()),
            activity,
            ready: Condvar::new(),
            settled: Condvar::new(),
            closed: AtomicBool::new(false),
            started: AtomicBool::new(false),
            workers: workers.max(1),
            made_thumbs: AtomicU64::new(0),
            made_smart: AtomicU64::new(0),
            failed: AtomicU64::new(0),
        })
    }

    pub(crate) fn state(&self, target: &Path) -> State {
        let mut q = lock(&self.queue);
        if q.failed.get(target).is_some_and(|at| at.elapsed() >= RETRY_FAILED) {
            q.failed.remove(target);
        }
        if q.pending.contains(target) {
            State::Pending
        } else if q.failed.contains_key(target) {
            State::Failed
        } else if q.done.contains(target) {
            State::Done
        } else {
            State::Unknown
        }
    }

    /// Whether `target` needs a task: not queued, made, found current or failed this session.
    pub(crate) fn wants(&self, target: &Path) -> bool {
        self.state(target) == State::Unknown
    }

    /// Queue `task` (at the front when `urgent`); its targets already queued, made or failed are
    /// dropped from it, and so is the task when none is left. An urgent task forgets that its targets
    /// were made (the file is asked for and isn't there).
    pub(crate) fn push(self: &Arc<Self>, mut task: Task, urgent: bool) -> bool {
        {
            let mut q = lock(&self.queue);
            if q.round.as_ref().is_some_and(|r| r.cancel.load(Ordering::SeqCst)) {
                // (a stopped round whose last photo is still being made: what is queued now is a new one)
                q.round = None;
            }
            let mut keep = |t: &Option<PathBuf>| {
                t.as_ref().is_some_and(|p| {
                    if urgent {
                        q.done.remove(p);
                    }
                    if q.failed.get(p).is_some_and(|at| at.elapsed() >= RETRY_FAILED) {
                        q.failed.remove(p);
                    }
                    !q.pending.contains(p) && !q.done.contains(p) && !q.failed.contains_key(p)
                })
            };
            if !keep(&task.thumb) {
                task.thumb = None;
            }
            if !keep(&task.smart) {
                task.smart = None;
            }
            if task.thumb.is_none() && task.smart.is_none() {
                return false;
            }
            for t in task.targets() {
                q.pending.insert(t.clone());
            }
            let round = q.round.get_or_insert_with(|| {
                let cancel = Arc::new(AtomicBool::new(false));
                let row = self.activity.start("sync", "Building previews", Cancel::Flag(cancel.clone()));
                Round { row, cancel, done: 0, total: 0 }
            });
            round.total += 1;
            round.row.progress(round.done, round.total);
            if urgent {
                q.tasks.push_front(task);
            } else {
                q.tasks.push_back(task);
            }
        }
        self.start();
        self.ready.notify_one();
        true
    }

    /// Moves the queued task that makes `target` to the front of the queue. `false` when no queued
    /// task makes it (it is being made now, or isn't queued).
    pub(crate) fn promote(&self, target: &Path) -> bool {
        let mut q = lock(&self.queue);
        let Some(i) = q.tasks.iter().position(|t| t.targets().any(|p| p == target)) else { return false };
        if i > 0
            && let Some(t) = q.tasks.remove(i)
        {
            q.tasks.push_front(t);
        }
        true
    }

    /// Nothing queued or being made.
    pub(crate) fn idle(&self) -> bool {
        lock(&self.queue).pending.is_empty()
    }

    fn start(self: &Arc<Self>) {
        if self.started.swap(true, Ordering::SeqCst) {
            return;
        }
        for i in 0..self.workers {
            // each worker is a pool of one thread: the decode's and encode's own parallel parts
            // run on it, at its priority, instead of on the shared pool at normal priority, and
            // two photos never share a thread's stack (see `prep::on_background_pool`)
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(1)
                .thread_name(move |_| format!("lc-sync-build-{i}"))
                .start_handler(|_| {
                    lcc_sysmem::background_thread_priority();
                })
                .build();
            match pool {
                Ok(pool) => {
                    let me = self.clone();
                    // (the pool's thread lives as long as the loop; the pool handle may go)
                    pool.spawn(move || me.work());
                }
                Err(e) => log::warn!("sync: no thread to build previews on: {e}"),
            }
        }
    }

    fn next(&self) -> Option<Task> {
        let mut q = lock(&self.queue);
        loop {
            if self.closed.load(Ordering::SeqCst) {
                return None;
            }
            if q.round.as_ref().is_some_and(|r| r.cancel.load(Ordering::SeqCst)) {
                // (the row's ✕ or `activity.cancel`: what is queued is dropped, and a photo already
                // being made finishes; a device that asks for a file still gets it built)
                Self::stop(&mut q);
                self.settled.notify_all();
            }
            if let Some(t) = q.tasks.pop_front() {
                return Some(t);
            }
            q = self.ready.wait(q).unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    /// Drops what is queued and the round's row: the photos are neither done nor failed, so they stay
    /// unknown to the builder (not queued again by the plan, which has seen them; built when asked for).
    fn stop(q: &mut Queue) {
        for t in q.tasks.drain(..) {
            for p in t.targets() {
                q.pending.remove(p);
            }
        }
        // (targets being made stay pending: their photos finish and are counted)
        if q.pending.is_empty() {
            q.round = None;
        }
    }

    fn work(self: Arc<Self>) {
        while let Some(task) = self.next() {
            // (a decoder that panics fails its photo, not the app: a panic on a pool thread aborts)
            let (made, failed) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| make(&task))).unwrap_or_else(|_| {
                log::warn!("sync: building photo {}'s proxies for other devices failed", task.id.0);
                (Vec::new(), task.targets().cloned().collect())
            });
            // (counted before the target stops being pending, so whoever sees the builder idle sees the counts)
            for t in &made {
                if Some(t) == task.thumb.as_ref() {
                    self.made_thumbs.fetch_add(1, Ordering::Relaxed);
                } else {
                    self.made_smart.fetch_add(1, Ordering::Relaxed);
                }
            }
            if !failed.is_empty() {
                self.failed.fetch_add(1, Ordering::Relaxed);
            }
            let mut q = lock(&self.queue);
            for t in task.targets() {
                q.pending.remove(t);
                if failed.contains(t) {
                    q.failed.insert(t.clone(), Instant::now());
                } else {
                    q.done.insert(t.clone());
                }
            }
            if let Some(r) = q.round.as_mut() {
                r.done += 1;
                r.row.progress(r.done, r.total);
            }
            if q.pending.is_empty() {
                // (the row goes with the last photo)
                q.round = None;
                self.settled.notify_all();
            }
        }
    }

    /// Wait until nothing is queued or being made, at most `limit`. Whether it is so.
    #[cfg(test)]
    pub(crate) fn wait_idle(&self, limit: Duration) -> bool {
        let q = lock(&self.queue);
        let (q, _) = self.settled.wait_timeout_while(q, limit, |q| !q.pending.is_empty()).unwrap_or_else(std::sync::PoisonError::into_inner);
        q.pending.is_empty()
    }

    /// Stop the workers (after the photo each is on) and drop what is queued.
    pub(crate) fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        let mut q = lock(&self.queue);
        q.tasks.clear();
        q.round = None;
        drop(q);
        self.ready.notify_all();
    }
}

/// How many photos are built at once: half the cores, at most 4 (2 on Android), each decoding one
/// photo at preview size.
pub(crate) fn workers() -> usize {
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    let most = if cfg!(target_os = "android") { 2 } else { 4 };
    (cores / 2).clamp(1, most)
}

/// Build what `task` asks for that isn't complete and current on disk: the source is decoded once,
/// at the size the largest proxy needs. Says which targets were written and which failed.
fn make(task: &Task) -> (Vec<PathBuf>, Vec<PathBuf>) {
    // (an older flat smart preview beside the sharded place counts: `smart::resolve`)
    let thumb = task.thumb.as_ref().filter(|p| !crate::smart::is_current(&crate::smart::resolve(p), task.look));
    let smart = task.smart.as_ref().filter(|p| !crate::smart::is_current(&crate::smart::resolve(p), task.look));
    if thumb.is_none() && smart.is_none() {
        return (Vec::new(), Vec::new());
    }
    let mut source = task.source.clone();
    if smart.is_none()
        && let SourceRef::File { max_edge, .. } = &mut source
    {
        // a thumbnail only: decoded no larger than it needs (a raw decodes faster at a smaller size)
        *max_edge = (*max_edge).min(crate::smart::THUMB.long_edge.unwrap_or(usize::MAX));
    }
    let all: Vec<PathBuf> = thumb.into_iter().chain(smart).cloned().collect();
    let src = match source.load_source_of(Some(task.content)) {
        Ok(s) => s,
        Err(e) => {
            log::info!("sync: no proxy of photo {} for other devices: {e}", task.id.0);
            return (Vec::new(), all);
        }
    };
    let info = src.info_or(Default::default());
    let (mut made, mut failed) = (Vec::new(), Vec::new());
    for (path, kind, custom) in [(smart, &crate::smart::SMART, task.smart_custom), (thumb, &crate::smart::THUMB, false)] {
        let Some(path) = path else { continue };
        let r = crate::smart::encode_as(&src.image, Some(&info), kind).and_then(|b| write(path, &b, custom));
        match r {
            Ok(()) => made.push(path.clone()),
            Err(e) => {
                log::info!("sync: photo {}'s proxy for other devices: {e}", task.id.0);
                failed.push(path.clone());
            }
        }
    }
    (made, failed)
}

/// Write a proxy atomically into its shard, creating the shard (and, unless the folder was
/// `custom`, the folder) as needed: a chosen folder on an unplugged drive is never recreated.
fn write(path: &Path, bytes: &[u8], custom: bool) -> Result<(), String> {
    let shard = path.parent().ok_or_else(|| format!("{}: no parent folder", path.display()))?;
    if !shard.is_dir() {
        let root = shard.parent().ok_or_else(|| format!("{}: no parent folder", shard.display()))?;
        if custom {
            crate::smart::check_writable(root)?;
        } else {
            std::fs::create_dir_all(root).map_err(|e| format!("{}: {e}", root.display()))?;
        }
        std::fs::create_dir(shard).or_else(|e| if shard.is_dir() { Ok(()) } else { Err(e) }).map_err(|e| format!("{}: {e}", shard.display()))?;
    }
    lcc_catalog::safe_file::write_atomic(path, bytes).map_err(|e| format!("{}: {e}", path.display()))
}

/// The proxies another device takes of each photo this one holds the original of: photo key →
/// (thumbnail, smart preview), from the depth each other device of the group takes each shared
/// collection at ([`proxies_for`]). Immich albums are left out (their files come from the server).
pub(crate) fn wanted(r: &Replica) -> Vec<(&String, (bool, bool))> {
    let me = r.device.as_str();
    let Some(g) = r.group.as_ref().filter(|g| g.has(me)) else { return Vec::new() };
    let others: Vec<&String> = g.members().map(|(id, _)| id).filter(|id| id.as_str() != me).collect();
    let mut by_key: std::collections::HashMap<&String, (bool, bool)> = std::collections::HashMap::new();
    for (id, e) in &r.collections {
        let c = &e.c;
        if c.gone() || c.kind == CollectionKind::Set || c.is_immich() {
            continue;
        }
        let (mut thumb, mut smart) = (false, false);
        for d in others.iter().filter(|d| ***d != c.owner) {
            let (t, s) = proxies_for(c.depth_for(d));
            thumb |= t;
            smart |= s;
        }
        if !thumb && !smart {
            continue;
        }
        for key in r.members_of(id) {
            if r.photos.get(key).is_some_and(|p| p.have >= Depth::Full && p.ghost.is_none()) {
                let w = by_key.entry(key).or_default();
                w.0 |= thumb;
                w.1 |= smart;
            }
        }
    }
    let mut out: Vec<(&String, (bool, bool))> = by_key.into_iter().collect();
    // (in key order: a plan is the same whichever way the map iterates)
    out.sort();
    out
}

/// The task that builds `want` (thumbnail, smart preview) of photo `id`, its targets left out when
/// the builder already knows them, or `None` when nothing is left (or no proxy can be made of it).
fn task(s: &mut Session, b: &Builder, id: PhotoId, want: (bool, bool), urgent: bool) -> Option<Task> {
    let p = s.catalog.photo(id)?;
    let Source::File { path } = &p.source else { return None };
    if path.is_empty() || crate::remote::is_link_only(p) {
        return None;
    }
    let fresh = |t: &PathBuf| urgent || b.wants(t);
    let thumb = want.0.then(|| s.media.thumb_dir.as_ref().map(|d| crate::smart::sharded_file_path(d, p))).flatten().filter(fresh);
    let smart = want.1.then(|| s.media.smart_dir.as_ref().map(|d| crate::smart::sharded_file_path(d, p))).flatten().filter(fresh);
    if thumb.is_none() && smart.is_none() {
        return None;
    }
    let look = crate::cmd::previews::preview_fitted_look(p);
    let p = p.clone();
    let level = crate::media::SourceLevel::Preview;
    let source = if p.kind == lcc_catalog::MediaKind::Video {
        // (a video's proxy is made from its poster frame)
        s.media.source_ref_uncached(&p, level)
    } else {
        let mut r = s.media.origin_ref(&p.source, level.max_edge());
        if let SourceRef::File { options, .. } = &mut r {
            *options = crate::media::LoadOptions::for_photo(&p);
        }
        r
    };
    Some(Task { id, source, content: crate::media::photo_source_key(&p), thumb, smart, look, smart_custom: s.smart_previews_dir.is_some() })
}

/// The builder of the open catalogue, started on first use.
fn builder(lib: &mut Lib, activity: &Activity) -> Arc<Builder> {
    lib.builder.get_or_insert_with(|| Builder::new(workers(), activity.clone())).clone()
}

/// Queue the proxies other devices take that aren't known to be built, when the replica or the
/// catalogue changed since the last plan and [`PLAN_EVERY`] has passed. Says how many photos were
/// queued. Also lists the smart previews again once a batch of them is written, so the catalogue
/// knows which photos have one.
pub(crate) fn tick(s: &mut Session, lib: &mut Lib) -> usize {
    if let Some(b) = lib.builder.clone() {
        let made = b.made_smart.load(Ordering::Relaxed);
        if made != lib.smart_listed && b.idle() {
            lib.smart_listed = made;
            s.start_smart_scan();
        }
    }
    let now = (lib.generation, s.catalog.revision);
    let due = match lib.planned {
        None => true,
        Some((at, when)) => at != now && when.elapsed() >= PLAN_EVERY,
    };
    if !due {
        return 0;
    }
    lib.planned = Some((now, Instant::now()));
    let (queued, more) = plan(s, lib);
    if more {
        // (the rest at the next tick)
        lib.planned = None;
    }
    queued
}

/// Queue the proxies another device takes that the builder doesn't know of yet ([`wanted`]), for at
/// most [`PLAN_CHUNK`] photos not planned before. Says how many photos were queued, and whether some
/// are left for the next plan.
pub(crate) fn plan(s: &mut Session, lib: &mut Lib) -> (usize, bool) {
    if s.media.smart_dir.is_none() && s.media.thumb_dir.is_none() {
        return (0, false);
    }
    let wanted: Vec<(PhotoId, (bool, bool))> =
        wanted(&lib.replica).into_iter().filter_map(|(k, w)| lib.keys.get(k.as_str()).map(|id| (*id, w))).collect();
    if wanted.is_empty() {
        return (0, false);
    }
    let b = builder(lib, &s.activity);
    let (mut queued, mut looked) = (0, 0);
    for (id, w) in wanted {
        // (a photo planned before for as much is the builder's business now: no paths to make again)
        let had = lib.planned_ids.get(&id).copied().unwrap_or_default();
        if (had.0 || !w.0) && (had.1 || !w.1) {
            continue;
        }
        if looked == PLAN_CHUNK {
            log::info!("sync: {queued} photos queued for thumbnails and previews other devices take, more to plan");
            return (queued, true);
        }
        looked += 1;
        lib.planned_ids.insert(id, (had.0 || w.0, had.1 || w.1));
        if let Some(t) = task(s, &b, id, w, false)
            && b.push(t, false)
        {
            queued += 1;
        }
    }
    if queued > 0 {
        log::info!("sync: {queued} photos queued for thumbnails and previews other devices take");
    }
    (queued, false)
}

/// A device asked for photo `id`'s proxy at `depth` and it isn't there: build it first. `Ok(())`
/// when it is (being) made, `Err(())` when it can't be (it failed in the last [`RETRY_FAILED`], or
/// there is no folder for it).
pub(crate) fn urgent(s: &mut Session, lib: &mut Lib, id: PhotoId, depth: Depth) -> Result<(), ()> {
    let b = builder(lib, &s.activity);
    let want = (depth == Depth::Thumb, depth == Depth::Preview);
    let target = s.catalog.photo(id).and_then(|p| {
        let dir = if want.0 { s.media.thumb_dir.as_ref() } else { s.media.smart_dir.as_ref() };
        dir.map(|d| crate::smart::sharded_file_path(d, p))
    });
    let Some(target) = target else { return Err(()) };
    match b.state(&target) {
        // (planned ahead and still waiting its turn: the device is waiting for it now)
        State::Pending => {
            b.promote(&target);
            return Ok(());
        }
        State::Failed => return Err(()),
        State::Done | State::Unknown => {}
    }
    let t = task(s, &b, id, want, true).ok_or(())?;
    if b.push(t, true) || b.state(&target) == State::Pending { Ok(()) } else { Err(()) }
}

#[cfg(test)]
mod tests {
    use lcc_sync::Mode;
    use lcc_sync::clock::{Lww, Stamp};
    use lcc_sync::model::{Collection, DeviceInfo, Grant, Group, ImmichRef, Take};
    use lcc_sync::replica::{CollEntry, MemberEntry, PhotoEntry};

    use super::*;

    #[test]
    fn each_depth_asks_for_its_own_proxy_only() {
        assert_eq!(proxies_for(Depth::None), (false, false));
        assert_eq!(proxies_for(Depth::Thumb), (true, false));
        assert_eq!(proxies_for(Depth::Preview), (false, true));
        assert_eq!(proxies_for(Depth::Full), (false, false), "a device that takes the originals asks for those");
    }

    /// The keeper `me` in a group with a phone, a tablet and a device that left; collections taken
    /// at each depth.
    fn replica() -> Replica {
        let mut r = Replica::new("me");
        let mut g = Group { id: "g".into(), mode: Mode::Catalogue, keeper: Some("me".into()), devices: Default::default() };
        for (d, left) in [("me", false), ("phone", false), ("tablet", false), ("gone", true)] {
            g.devices.insert(d.into(), Lww::new(DeviceInfo { name: d.into(), left }, Stamp::ZERO));
        }
        r.group = Some(g);
        let mut add = |id: &str, owner: &str, takes: &[(&str, Take)], keys: &[&str]| {
            let mut c = Collection::new(id, owner, CollectionKind::Album, id, None, Grant::Sync, Stamp::ZERO);
            for (d, t) in takes {
                c.takes.insert((*d).into(), Lww::new(*t, Stamp::ZERO));
            }
            if id == "immich" {
                c.owner = "immich:u".into();
                c.immich = Some(ImmichRef { account: "u".into(), album: "a".into() });
            }
            r.collections.insert(id.into(), CollEntry { c, seq: 0, via: None });
            for k in keys {
                r.members.entry(id.into()).or_default().insert((*k).into(), MemberEntry { on: Lww::new(true, Stamp::ZERO), seq: 0, via: None });
            }
        };
        add("thumbs", "me", &[("phone", Take::Thumbnails)], &["k1", "k2"]);
        add("previews", "me", &[("tablet", Take::Previews), ("phone", Take::Thumbnails)], &["k2", "k3"]);
        add("full", "me", &[("phone", Take::FullQuality)], &["k4"]);
        add("left", "me", &[("gone", Take::Previews)], &["k5"]);
        add("immich", "me", &[("phone", Take::Previews)], &["k6"]);
        // the phone's camera roll, which the tablet takes as thumbnails and this device in full
        add("roll", "phone", &[("tablet", Take::Thumbnails), ("me", Take::FullQuality)], &["k7", "k8"]);
        let have = |d| PhotoEntry { have: d, ..Default::default() };
        for k in ["k1", "k2", "k3", "k4", "k5", "k6", "k7"] {
            r.photos.insert(k.into(), have(Depth::Full));
        }
        // (k8: the original hasn't arrived here yet)
        r.photos.insert("k8".into(), have(Depth::None));
        r
    }

    /// Thumbnails for what any other device takes as thumbnails, smart previews for what it takes as
    /// previews, of the photos whose originals are here; nothing for originals, devices that left,
    /// or Immich albums.
    #[test]
    fn the_plan_takes_what_each_other_device_takes() {
        let r = replica();
        let w: Vec<(&str, (bool, bool))> = wanted(&r).into_iter().map(|(k, w)| (k.as_str(), w)).collect();
        assert_eq!(w, vec![("k1", (true, false)), ("k2", (true, true)), ("k3", (true, true)), ("k7", (true, false))]);
        let mut alone = r.clone();
        alone.group = None;
        assert!(wanted(&alone).is_empty(), "no group, nothing for anyone");
    }

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lcc-sync-build-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn demo(id: u64, w: usize, h: usize) -> Task {
        let scene = Box::new(lcc_scenes::demo_library()[0].clone());
        Task {
            id: PhotoId(id),
            source: SourceRef::Demo { scene, max_edge: w.max(h) },
            content: lcc_preview::Hash128(0),
            thumb: None,
            smart: None,
            look: false,
            smart_custom: false,
        }
    }

    /// The builder makes what is missing, leaves what is complete and current (and never looks at a
    /// target again in the session), drops what is already queued, and rebuilds an asked-for file
    /// that went missing.
    #[test]
    fn the_builder_makes_what_is_missing_once() {
        let dir = temp("make");
        let b = Builder::new(2, Activity::default());
        let thumb = dir.join("Thumbnails").join("ab").join("ab1.lcsp");
        let smart = dir.join("Smart Previews").join("ab").join("ab1.lcsp");
        assert!(b.push(Task { thumb: Some(thumb.clone()), smart: Some(smart.clone()), ..demo(1, 3000, 2000) }, false));
        assert!(!b.push(Task { thumb: Some(thumb.clone()), ..demo(1, 3000, 2000) }, false), "already queued");
        assert!(b.wait_idle(Duration::from_secs(60)));
        assert!(crate::smart::is_current(&thumb, false) && crate::smart::is_current(&smart, false));
        assert_eq!(crate::smart::load(&thumb).unwrap().image.width, 512);
        assert!(crate::smart::load(&smart).unwrap().image.width > 512);
        assert_eq!((b.made_thumbs.load(Ordering::Relaxed), b.made_smart.load(Ordering::Relaxed)), (1, 1));
        assert_eq!(b.state(&thumb), State::Done);
        assert!(!b.push(Task { thumb: Some(thumb.clone()), ..demo(1, 3000, 2000) }, false), "done this session: not queued again");
        // a current file made elsewhere (a target the builder hasn't seen) is checked, not rewritten
        let other = dir.join("Thumbnails").join("cd").join("cd2.lcsp");
        std::fs::create_dir_all(other.parent().unwrap()).unwrap();
        std::fs::write(&other, crate::smart::encode_as(&lcc_scenes::demo_library()[0].render(64, 40), None, &crate::smart::THUMB).unwrap()).unwrap();
        let before = std::fs::read(&other).unwrap();
        assert!(b.push(Task { thumb: Some(other.clone()), ..demo(2, 3000, 2000) }, false));
        assert!(b.wait_idle(Duration::from_secs(60)));
        assert_eq!(std::fs::read(&other).unwrap(), before, "a current proxy is left as it is");
        assert_eq!(b.made_thumbs.load(Ordering::Relaxed), 1);
        // asked for and gone: built again, first
        std::fs::remove_file(&thumb).unwrap();
        assert!(b.push(Task { thumb: Some(thumb.clone()), ..demo(1, 3000, 2000) }, true));
        assert!(b.wait_idle(Duration::from_secs(60)));
        assert!(crate::smart::is_current(&thumb, false));
        b.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A device asking for a file planned ahead but still waiting its turn moves it to the front
    /// (the phone waits for it now; the plan's order could take an hour to reach it).
    #[test]
    fn asking_for_a_planned_file_moves_it_to_the_front() {
        let b = Builder::new(1, Activity::default());
        let path = |n: u64| PathBuf::from(format!("/nowhere/Thumbnails/ab/ab{n}.lcsp"));
        {
            // (queued straight in, so no worker takes them meanwhile)
            let mut q = lock(&b.queue);
            for n in 1..=4 {
                q.pending.insert(path(n));
                q.tasks.push_back(Task { thumb: Some(path(n)), ..demo(n, 10, 10) });
            }
        }
        assert_eq!(b.state(&path(3)), State::Pending);
        assert!(b.promote(&path(3)));
        let order: Vec<u64> = lock(&b.queue).tasks.iter().map(|t| t.id.0).collect();
        assert_eq!(order, [3, 1, 2, 4]);
        assert!(b.promote(&path(3)), "already first");
        assert!(!b.promote(&path(9)), "not queued");
        assert_eq!(lock(&b.queue).tasks.len(), 4);
        lock(&b.queue).tasks.clear();
        b.close();
    }

    /// A photo whose source can't be read fails, and is neither planned nor built on request again
    /// for a while (it is answered "not here").
    #[test]
    fn a_photo_that_cant_be_read_fails_and_is_not_retried_by_the_plan() {
        let dir = temp("fail");
        let b = Builder::new(1, Activity::default());
        let thumb = dir.join("Thumbnails").join("ef").join("ef3.lcsp");
        let missing = SourceRef::File {
            path: dir.join("gone.jpg").to_string_lossy().into_owned(),
            max_edge: 2560,
            loader: None,
            fallback: None,
            fallback_fit: false,
            denoise: None,
            options: Default::default(),
            reduced: None,
        };
        assert!(b.push(Task { source: missing, thumb: Some(thumb.clone()), ..demo(3, 10, 10) }, false));
        assert!(b.wait_idle(Duration::from_secs(60)));
        assert_eq!(b.state(&thumb), State::Failed);
        assert_eq!(b.failed.load(Ordering::Relaxed), 1);
        assert!(!b.wants(&thumb));
        assert!(!b.push(Task { thumb: Some(thumb.clone()), ..demo(3, 10, 10) }, true), "not even when asked for");
        assert!(!thumb.exists());
        b.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The row's ✕ (`activity.cancel`) stops the build: what is queued is dropped, the photo being made
    /// finishes, the row goes, and a file asked for afterwards is built again.
    #[test]
    fn cancelling_the_build_row_stops_the_queue() {
        let dir = temp("cancel");
        let activity = Activity::default();
        let b = Builder::new(1, activity.clone());
        let total = 300u64;
        let path = |n: u64| dir.join("Thumbnails").join("ab").join(format!("ab{n}.lcsp"));
        for n in 0..total {
            assert!(b.push(Task { thumb: Some(path(n)), ..demo(n, 3000, 2000) }, false));
        }
        let rows = activity.list();
        let [row] = rows.as_slice() else { panic!("one row for the whole build: {rows:?}") };
        assert_eq!((row.kind, row.label.as_str(), row.cancellable, row.total), ("sync", "Building previews", true, total));
        activity.cancel(row.id).unwrap();
        assert!(b.wait_idle(Duration::from_secs(60)), "the queue is dropped, not worked through");
        let made = b.made_thumbs.load(Ordering::Relaxed);
        assert!(made < total / 2, "stopped after {made} of {total}");
        assert!(activity.list().is_empty(), "the row is gone");
        assert!(lock(&b.queue).tasks.is_empty());
        // a photo asked for after the stop is built, under a new row
        let again = path(total + 1);
        assert!(b.push(Task { thumb: Some(again.clone()), ..demo(total + 1, 3000, 2000) }, true));
        assert!(b.wait_idle(Duration::from_secs(60)));
        assert!(crate::smart::is_current(&again, false));
        assert!(b.made_thumbs.load(Ordering::Relaxed) > made);
        assert!(activity.list().is_empty());
        b.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A proxy for other devices is made from a decode of the photo's file content (review 6439, F05): the decode a
    /// render of the same content holds is the one it takes, and after a Reload a still-held decode of the file as it
    /// was is not.
    #[test]
    fn a_proxy_is_made_from_a_decode_of_the_photos_file_content() {
        let (mut s, probe) = crate::tests_source_key::probe_session();
        let dir = temp("content");
        // (a smart preview: a thumbnail alone is decoded at a smaller size, which no render holds)
        s.media.smart_dir = Some(dir.join("Smart Previews"));
        let b = Builder::new(1, Activity::default());
        let id = probe.id;
        crate::tests_source_key::assert_decodes_for_the_photos_content(
            "device sync proxy",
            &mut s,
            &probe,
            |s| task(s, &b, id, (false, true), true).expect("a task for a photo on disk").source,
            |s| {
                let t = task(s, &b, id, (false, true), true).expect("a task for a photo on disk");
                // (made again: the proxy of an earlier call is current and is never decoded for)
                for target in t.targets() {
                    let _ = std::fs::remove_file(target);
                }
                let (made, failed) = make(&t);
                assert!(failed.is_empty() && made.len() == 1, "made {made:?}, failed {failed:?}");
            },
        );
        b.close();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
