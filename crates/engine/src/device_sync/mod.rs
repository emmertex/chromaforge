//! Sync between this app's copies on the local network (Settings ▸ Sync).
//!
//! Three layers:
//!
//! - `lcc-peer` finds the app on other devices, pairs with them and gives an encrypted,
//!   mutually authenticated channel. This module starts its [`lcc_peer::Service`] on demand
//!   (`sync.find`, or at launch when paired devices exist): a session that never asks opens no
//!   sockets.
//! - `lcc-sync` holds what a group of devices shares (the group, its collections with what each
//!   owner allows and each device takes, which photos are in them, each photo's record) and
//!   merges two copies of it. One [`lcc_sync::Replica`] per catalogue, in
//!   `<catalogue>/sync/replica.json` and `replica.log` ([`store`]).
//! - This module ties both to the catalogue: [`catalog`] tells the replica what changed here and
//!   writes what other devices changed; [`wire`] runs the exchange with one device on its own
//!   thread (records first, then the files each side still lacks: smart previews or originals).
//!
//! The exchange threads never touch the catalogue. They ask the session ([`Job`]), which answers
//! from `sync.tick` (the app calls it every second while sync runs), so the catalogue has one
//! writer and a slow network never stalls the window.
//!
//! Design and what is not built yet: `docs/sync.md`.

#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod build;
pub(crate) mod catalog;
mod cleanup;
pub(crate) mod kept;
pub(crate) mod progress;
pub(crate) mod record;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod roll;
pub(crate) mod store;
#[cfg(any(test, feature = "test-support"))]
pub mod testing;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_cleanup;
#[cfg(test)]
mod tests_fp;
#[cfg(test)]
mod tests_log;
#[cfg(test)]
mod tests_opening;
#[cfg(test)]
mod tests_own_values;
#[cfg(test)]
mod tests_pace;
#[cfg(test)]
mod tests_reimport;
mod wire;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use lcc_catalog::PhotoId;
use lcc_sync::model::{CollectionKind, Grant, Mode, Take};
use lcc_sync::pill::{self, Depth, Location, Pill, Status};
use lcc_sync::proto::{Batch, Hello};
use lcc_sync::replica::Outgoing;
use lcc_sync::{Group, Replica};
use serde::Serialize;
use serde_json::{Value, json};

use crate::activity::{Activity, Cancel, TaskGuard};
use crate::{EngineError, Result, Session};

/// How often a device looks in on each device it syncs with when nothing is known to wait.
const EXCHANGE_EVERY: Duration = Duration::from_secs(20);
/// How soon after a change here it is sent.
const SOON: Duration = Duration::from_secs(2);
/// How long changes to the replica may wait to be written.
const SAVE_EVERY: Duration = Duration::from_secs(5);
/// How many opened photos wait for their preview at most ([`Lib::opened`]).
const OPENED_KEEP: usize = 16;
/// How soon a device is tried again for opened photos it hasn't sent yet.
const OPEN_RETRY: Duration = Duration::from_secs(5);
/// A gap between two ticks this long means the app was away (in the background, or the machine asleep).
const AWAY_AFTER: Duration = Duration::from_secs(10);

pub(crate) fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

pub use lcc_peer::{AddressProblem, parse_address};

fn other(e: impl std::fmt::Display) -> EngineError {
    EngineError::Other(e.to_string())
}

/// Where the smart preview of a photo that holds only its thumbnail stands (the editor's badge).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewFetch {
    /// The thumbnail is all there is here; the preview hasn't been asked for.
    Thumbnail,
    /// Asked for from a device that is reachable.
    Fetching,
    /// No device that could send it is reachable (or none has it): edits go on the thumbnail and sync back;
    /// the preview is asked for again when a device is reachable.
    Offline,
}

/// A file the session wants from a device.
#[derive(Clone, Debug)]
pub(crate) struct Want {
    pub key: String,
    pub depth: Depth,
    /// Where it goes when complete.
    pub dest: PathBuf,
}

/// A file here that another device asked for ([`catalog::locate`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Here {
    pub path: PathBuf,
    /// The content hash the catalogue has for an original (`None`: not read yet, or not an original). A file that no
    /// longer is the one its key names is sent only while it is the one the catalogue describes.
    pub content: Option<String>,
}

/// An original that came whole: what its bytes are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Arrived {
    /// Its content hash.
    pub content: String,
    pub size: u64,
    /// The upright size of its picture in pixels, read when the file is no longer the one its key names.
    pub pixels: Option<(u32, u32)>,
}

/// What an exchange thread asks of the session (answered by `sync.tick`).
pub(crate) enum Job {
    /// This device's hello for `peer`.
    Hello { peer: String, reply: Sender<Hello> },
    /// `peer` said hello: an invitation to keep, a device that went elsewhere to note.
    Their { peer: lcc_peer::Peer, hello: Box<Hello> },
    /// What to send `peer` now.
    Prepare { peer: String, reply: Sender<(Batch, Outgoing)> },
    /// `peer` confirmed a batch.
    Confirm { peer: String, out: Outgoing },
    /// Merge what `peer` sent; `Err` when it can't be taken now (asked again next time): [`store::receive`].
    Apply { peer: lcc_peer::Peer, batch: Box<Batch>, reply: Sender<std::result::Result<(), Option<String>>> },
    /// The files to ask `peer` for.
    Wants { peer: String, reply: Sender<Vec<Want>> },
    /// Where the files `peer` asks for are (`None`: not here, or not allowed; `later`: being made).
    Locate { peer: String, wants: Vec<(String, Depth)>, reply: Sender<Vec<std::result::Result<Here, bool>>> },
    /// A file arrived whole and checked (`original`: what an original's bytes are).
    Got { key: String, depth: Depth, original: Option<Arrived> },
    /// `peer` isn't asked for the file for a while: it doesn't have it, what it sent was damaged, or the file can't be
    /// taken in here. `lacks`: the depth asked for, when `peer` answered that it can't supply it.
    Missing { peer: String, key: String, lacks: Option<Depth> },
}

/// How the exchanges with one device go.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Link {
    pub running: bool,
    /// When the last exchange finished (Unix seconds).
    pub last: u64,
    /// What needs a person.
    pub error: Option<String>,
    /// The last exchange was cut off after both hellos (the other app didn't answer in time, or the connection
    /// dropped): sync carries on by itself.
    pub interrupted: bool,
    /// Records sent and taken, files received, in the running exchange or the last one that moved anything.
    pub sent: usize,
    pub received: usize,
    pub files: usize,
    /// Interruptions in a row in which nothing moved.
    #[serde(skip)]
    pub stalls: u8,
    /// Tries in a row in which the other device wasn't heard from.
    pub unheard: u8,
    /// There were so many of those that it is taken to be away.
    #[serde(skip)]
    pub away: bool,
    /// Why the last of those got no connection; `None` when it got one and only no hello.
    #[serde(skip)]
    pub unreached: Option<String>,
    /// `error` only says which files didn't come.
    #[serde(skip)]
    pub note: bool,
    /// It has taken records from this device at some time, maybe before this app was started.
    #[serde(skip)]
    pub known: bool,
}

/// An invitation to a group.
#[derive(Clone, Debug)]
struct Offer {
    peer: lcc_peer::Peer,
    group: Group,
    catalogue: String,
}

/// Why a file another device has isn't here.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Fault {
    /// Its bytes were not those of the file asked for.
    Damaged,
    /// It couldn't be written here.
    Unwritten(String),
    /// The exchange ended in it, before any more of it came, and why.
    BrokenOff(String),
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Fault::Damaged => f.write_str("arrived damaged"),
            Fault::Unwritten(why) => write!(f, "couldn't be written: {why}"),
            Fault::BrokenOff(why) => write!(f, "was broken off ({why})"),
        }
    }
}

/// Shared between the session and the exchange threads.
pub(crate) struct Hub {
    /// This device's id.
    pub me: String,
    pub activity: Activity,
    pub jobs: Mutex<Vec<Job>>,
    /// The devices an exchange goes on with, and the number of the one in charge, started or answered: only that one
    /// says how the device is doing ([`Link`]). An exchange whose connection dropped may end long after a newer one
    /// began. Held while an exchange changes the device's [`Link`], and always taken before `links`.
    running: Mutex<HashMap<String, u64>>,
    /// The number the next exchange gets.
    exchanges: AtomicU64,
    pub links: Mutex<HashMap<String, Link>>,
    /// The photos whose files travel right now.
    pub moving: Mutex<HashSet<String>>,
    /// The files that failed to come and have not come whole since: (device, key) → its name, why, and when.
    failed: Mutex<HashMap<(String, String), (String, Fault, Instant)>>,
    /// The files a dropped connection broke off with not a byte more of them come: (device, key) → how often in a row.
    broken: Mutex<HashMap<(String, String), u32>>,
    offers: Mutex<Vec<Offer>>,
    tried: Mutex<HashMap<String, Instant>>,
    /// When each device's last exchange started by it here began or ended.
    heard: Mutex<HashMap<String, Instant>>,
    /// Called when a job is queued so the app runs `sync.tick` at once, not at its next timer (UI wakes next frame).
    /// `None` (headless, CLI): jobs wait for the next tick.
    waker: Mutex<Option<Waker>>,
    /// A job was queued since the last tick began.
    pending: AtomicBool,
    /// A photo was opened since the files being fetched were planned ([`Session::sync_open`]): the fetch
    /// asks again before its next files, so the photo on screen doesn't wait behind the rest.
    pub replan: AtomicBool,
}

/// App-registered job-queued callback ([`Session::set_sync_waker`]). Runs on exchange threads: keep it cheap; no
/// calls back into the session.
pub type Waker = Arc<dyn Fn() + Send + Sync>;

impl Hub {
    fn new(me: String, activity: Activity, waker: Option<Waker>) -> Hub {
        Hub {
            me,
            activity,
            jobs: Mutex::new(Vec::new()),
            running: Mutex::new(HashMap::new()),
            exchanges: AtomicU64::new(1),
            links: Mutex::new(HashMap::new()),
            moving: Mutex::new(HashSet::new()),
            failed: Mutex::new(HashMap::new()),
            broken: Mutex::new(HashMap::new()),
            offers: Mutex::new(Vec::new()),
            tried: Mutex::new(HashMap::new()),
            heard: Mutex::new(HashMap::new()),
            waker: Mutex::new(waker),
            pending: AtomicBool::new(false),
            replan: AtomicBool::new(false),
        }
    }

    pub(crate) fn ask(&self, job: Job) {
        lock(&self.jobs).push(job);
        self.pending.store(true, Ordering::SeqCst);
        // (outside the lock: the waker may be slow or re-enter)
        let waker = lock(&self.waker).clone();
        if let Some(w) = waker {
            w();
        }
    }

    /// `name`, the file of photo `key`, didn't come from `device`.
    fn came_not(&self, device: &str, key: &str, name: String, why: Fault) {
        lock(&self.failed).insert((device.to_string(), key.to_string()), (name, why, Instant::now()));
    }

    /// A file of photo `key` came whole (from any device).
    fn came_whole(&self, key: &str) {
        lock(&self.failed).retain(|(_, k), _| k != key);
        lock(&self.broken).retain(|(_, k), _| k != key);
    }

    /// A dropped connection broke off the file of photo `key` from `device` with nothing more of it come: whether that
    /// happened to it before. Once may be the connection alone; a file the sender can't read halfway looks the same,
    /// and does it again.
    fn broke_again(&self, device: &str, key: &str) -> bool {
        let mut broken = lock(&self.broken);
        let times = broken.entry((device.to_string(), key.to_string())).or_default();
        *times = times.saturating_add(1);
        *times > 1
    }

    /// The file got further before it broke off: it is not stuck.
    fn got_further(&self, device: &str, key: &str) {
        lock(&self.broken).remove(&(device.to_string(), key.to_string()));
    }

    /// What to say of the files that failed to come from `device` within the last `within`, and have not come since.
    fn failed_from(&self, device: &str, within: Duration) -> Option<String> {
        let mut failed = lock(&self.failed);
        failed.retain(|_, (_, _, at)| at.elapsed() < within);
        let files: Vec<(&String, &Fault)> = failed.iter().filter(|((d, _), _)| d == device).map(|(_, (name, why, _))| (name, why)).collect();
        let (first, why) = files.iter().min_by_key(|(name, _)| *name)?;
        Some(match files.len() {
            1 => format!("`{first}` {why}; it is asked for again later"),
            n => format!("{n} files didn't come (`{first}` {why}); they are asked for again later"),
        })
    }
}

/// The open catalogue's side of sync.
pub(crate) struct Lib {
    pub dir: PathBuf,
    pub replica: Replica,
    /// The catalogue's revision the replica was last told of.
    pub revision: Option<u64>,
    pub keys: HashMap<String, PhotoId>,
    pub ids: HashMap<PhotoId, String>,
    /// The replica entries of photos removed in this session, with their keys: put back if the removal is undone
    /// (`catalog::forget_removed`). Memory only.
    pub removed: HashMap<PhotoId, (String, lcc_sync::replica::PhotoEntry)>,
    /// Content-hash keys of photos known here by SHA-1 (another device may not have hashed them yet).
    pub alias: HashMap<String, String>,
    /// SHA-1 keys another device uses for a photo here that isn't hashed yet (a hint until this
    /// device's own hash is done) → this catalogue's key for it.
    pub hints: HashMap<String, String>,
    /// The Immich accounts (user ids) shown as collections on this device.
    pub immich_here: BTreeSet<String>,
    /// Photos added to (true) or taken out of (false) Immich collections here, still to send to
    /// the server: (collection, key, in).
    pub immich_out: Vec<(String, String, bool)>,
    /// The Immich connections this device shares with the group (user ids, and each with its
    /// key, read once from the key store). Memory only: never in the replica file.
    pub share_out: Option<(Vec<String>, Vec<lcc_sync::proto::SharedAccount>)>,
    /// The devices already sent them in this session.
    pub share_sent: HashSet<String>,
    /// The devices the user was already told send changes dated in the future (once a session).
    pub held_told: HashSet<String>,
    /// Connections other devices of the group shared, to store (`immich::collections::tick`).
    pub share_in: Vec<lcc_sync::proto::SharedAccount>,
    /// The camera-roll folder's watch.
    #[cfg(not(target_arch = "wasm32"))]
    pub roll: roll::RollWatch,
    /// Each shared collection's photos as the catalogue had them when last looked at.
    pub base: HashMap<String, BTreeSet<String>>,
    /// The photos this device should hold more of than it does.
    pub wanting: BTreeSet<String>,
    /// Photos opened in the editor while only their thumbnail is here, most recent first (at most
    /// [`OPENED_KEEP`]): each is wanted at a smart preview, whatever the collection takes, and
    /// fetched ahead of the rest ([`Session::sync_open`]). Memory only; a photo leaves it once the
    /// preview (or better) is held.
    pub opened: Vec<String>,
    /// The devices of the group that were reachable at the last tick.
    pub online: Vec<String>,
    /// Files a device said it doesn't have (not asked again for a while).
    pub missing: HashMap<(String, String), Instant>,
    /// What each device answered it can't supply, by (device, key): the depth it was asked for. It stays when the file
    /// is asked again, until the file comes: "being made" doesn't end it, as a device that couldn't make a file tries
    /// once more after a while and says so first. Memory only: the first exchanges after a start learn it again.
    pub lacking: HashMap<(String, String), Depth>,
    pub dirty: bool,
    /// What of the replica is on disk ([`store`]).
    pub saved: store::Saved,
    saved_at: Instant,
    /// Counts up whenever what the pills show may have changed.
    pub generation: u64,
    /// Catalogue revision and [`Lib::generation`] at the last `catalog::reconcile`; an empty exchange with both
    /// unchanged has nothing to reconcile.
    pub reconciled: Option<(u64, u64)>,
    /// When something last changed here that a device is owed.
    pub changed_at: Option<Instant>,
    /// Each collection's size and a sum of its photo ids when last compared (a cheap "did it change").
    pub album_sig: HashMap<u64, (usize, u64)>,
    pub unfiled_at: Option<Instant>,
    /// What [`cleanup::run`] last looked at: it looks again only when this changed.
    cleaned: Option<cleanup::Mark>,
    pills: Mutex<(u64, HashMap<PhotoId, Option<Pill>>, HashMap<u64, Option<Pill>>)>,
    /// What this device holds against what it wants (see [`progress`]), for the Sync screen.
    progress: Mutex<progress::Progress>,
    /// The catalogue's revision and its photo count and unkeyed count at that revision: what the
    /// status shows without walking the catalogue on every call.
    catalogue_counts: Mutex<Option<(u64, usize, usize)>>,
    /// Builds the thumbnails and smart previews other devices take ([`build`]); started on first use.
    #[cfg(not(target_arch = "wasm32"))]
    pub builder: Option<Arc<build::Builder>>,
    /// The [`Lib::generation`] and catalogue revision the builder's last plan was made at, and when.
    pub planned: Option<((u64, u64), Instant)>,
    /// The builder's count of smart previews written when the catalogue last listed them.
    pub smart_listed: u64,
    /// The proxies (thumbnail, smart preview) each photo was planned for, so planning again skips it.
    pub planned_ids: HashMap<PhotoId, (bool, bool)>,
    /// The smart previews held only because their photos were opened, under a disk budget ([`kept`]).
    pub kept: kept::Kept,
    /// How often the whole library was walked (tests: what a step costs doesn't depend on its size).
    #[cfg(test)]
    pub walks: Walks,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Walks {
    /// `catalog::index`.
    pub index: u64,
    /// `catalog::reconcile`.
    pub reconcile: u64,
}

impl Drop for Lib {
    fn drop(&mut self) {
        // (another catalogue opens, or sync stops: its queue goes, the workers end)
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(b) = &self.builder {
            b.close();
        }
    }
}

impl Lib {
    /// How much of photo `key` this device should hold: what its collections take, and a smart preview
    /// for a photo opened in the editor ([`Lib::opened`]).
    pub(crate) fn depth_wanted(&self, key: &str) -> Depth {
        let d = self.replica.depth_wanted(key);
        if self.opened.iter().any(|k| k == key) { d.max(Depth::Preview) } else { d }
    }

    /// [`Lib::depth_wanted`] of what other devices send (not Immich).
    pub(crate) fn depth_from_peers(&self, key: &str) -> Depth {
        let d = self.replica.depth_from_peers(key);
        if d >= Depth::Thumb && self.opened.iter().any(|k| k == key) { d.max(Depth::Preview) } else { d }
    }

    /// `key` was opened: first of [`Lib::opened`], which keeps the latest [`OPENED_KEEP`].
    pub(crate) fn push_opened(&mut self, key: &str) {
        self.opened.retain(|k| k != key);
        self.opened.insert(0, key.to_string());
        self.opened.truncate(OPENED_KEEP);
    }

    /// Makes a change that `catalog::reconcile` has nothing to do for (a file came, a device confirmed a batch): the
    /// pills and counts may show something else, so [`Lib::generation`] may count up, but a catalogue that was in line
    /// with the replica still is, and the next round doesn't walk the library to find that out.
    fn keeping_in_line(&mut self, change: impl FnOnce(&mut Lib)) {
        let in_line = self.reconciled.is_some_and(|(_, at)| at == self.generation);
        change(self);
        if in_line && let Some((_, at)) = &mut self.reconciled {
            *at = self.generation;
        }
    }

    /// Whether an opened photo is still to be asked of `peer` (not held, and `peer` hasn't said it lacks it).
    fn open_pending(&self, peer: &str) -> bool {
        self.opened.iter().any(|k| self.wanting.contains(k) && !self.missing.contains_key(&(peer.to_string(), k.clone())))
    }

    fn new(dir: PathBuf, replica: Replica) -> Lib {
        Lib {
            dir,
            replica,
            revision: None,
            keys: HashMap::new(),
            ids: HashMap::new(),
            removed: HashMap::new(),
            alias: HashMap::new(),
            hints: HashMap::new(),
            immich_here: BTreeSet::new(),
            immich_out: Vec::new(),
            share_out: None,
            share_sent: HashSet::new(),
            held_told: HashSet::new(),
            share_in: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            roll: Default::default(),
            base: HashMap::new(),
            wanting: BTreeSet::new(),
            opened: Vec::new(),
            online: Vec::new(),
            missing: HashMap::new(),
            lacking: HashMap::new(),
            dirty: false,
            saved: store::Saved::default(),
            saved_at: Instant::now(),
            generation: 1,
            reconciled: None,
            changed_at: None,
            album_sig: HashMap::new(),
            unfiled_at: None,
            cleaned: None,
            pills: Mutex::new((0, HashMap::new(), HashMap::new())),
            progress: Mutex::new(progress::Progress::default()),
            catalogue_counts: Mutex::new(None),
            #[cfg(not(target_arch = "wasm32"))]
            builder: None,
            planned: None,
            smart_listed: 0,
            planned_ids: HashMap::new(),
            kept: kept::Kept::default(),
            #[cfg(test)]
            walks: Walks::default(),
        }
    }
}

/// The session's sync state.
#[derive(Default)]
pub struct State {
    /// The open library's replica can't be read just now ([`store::load`]).
    pub(crate) unread: Option<store::Unread>,
    /// `<settings>/sync/peers.json`; `None` keeps the feature off (tests, `--memory`).
    pub store_path: Option<PathBuf>,
    /// Who can reach the service: 127.0.0.1 only unless [`Session::with_default_peers`] (the app)
    /// asked for the local network, so a test never opens a listener a firewall asks about.
    pub reach: lcc_peer::Reach,
    /// The multicast DNS port; `None` = [`lcc_peer::beacon::PORT`] (5353; tests use their own).
    pub port: Option<u16>,
    /// How often exchanges start; `None` = [`EXCHANGE_EVERY`] (tests go faster).
    pub exchange_every: Option<Duration>,
    /// When the last tick ran, on both clocks (the monotonic one stands still while the machine sleeps).
    ticked: Option<(Instant, SystemTime)>,
    service: Option<Arc<lcc_peer::Service>>,
    /// The activity row while looking for devices, and its cancel flag.
    finding: Option<(TaskGuard, Arc<AtomicBool>)>,
    hub: Option<Arc<Hub>>,
    /// Notified when an exchange queues a job (kept for a hub started later).
    waker: Option<Waker>,
    pub(crate) lib: Option<Lib>,
    /// The open library's replica while it is being read ([`opening`]).
    pub(crate) opening: Option<Opening>,
    /// From how many photos on it is read off the UI thread; `None` = [`OPEN_APART`] (tests: fewer).
    pub(crate) open_apart: Option<usize>,
    /// The photo the loupe shows and since when (the frame clock, seconds): [`Session::sync_view`].
    pub(crate) viewing: Option<(PhotoId, f64)>,
    /// MB the previews fetched on open may take (0: automatic, [`kept::automatic_bytes`]).
    pub(crate) keep_mb: u32,
}

impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("State").field("store_path", &self.store_path).field("running", &self.service.is_some()).finish_non_exhaustive()
    }
}

/// What a new device is called: the computer's name where the system says it, else the platform.
pub fn default_device_name() -> String {
    let host = std::env::var("COMPUTERNAME")
        .ok()
        .or_else(|| std::env::var("HOSTNAME").ok())
        .or_else(|| lcc_readcap::read_text(Path::new("/etc/hostname"), 4096, lcc_readcap::Follow::Links).ok())
        .map(|h| h.trim().to_string())
        .filter(|h| !h.is_empty() && h != "localhost");
    host.unwrap_or_else(|| {
        if cfg!(target_os = "android") {
            "Android device".into()
        } else if cfg!(target_os = "macos") {
            "Mac".into()
        } else if cfg!(windows) {
            "Windows PC".into()
        } else {
            "Computer".into()
        }
    })
}

impl State {
    /// Sets (`None` removes) the waker called when a job is queued.
    pub fn set_waker(&mut self, waker: Option<Waker>) {
        if let Some(h) = &self.hub {
            *lock(&h.waker) = waker.clone();
        }
        self.waker = waker;
    }

    /// Registered waker, if any.
    pub fn waker(&self) -> Option<Waker> {
        self.waker.clone()
    }

    /// An exchange queued a job no `sync.tick` has answered yet.
    pub fn jobs_pending(&self) -> bool {
        self.hub.as_ref().is_some_and(|h| h.pending.load(Ordering::SeqCst))
    }

    /// The service, started if needed (with the hub answering paired devices).
    fn ensure(&mut self, activity: &Activity) -> Result<&Arc<lcc_peer::Service>> {
        if self.service.is_none() {
            let path = self.store_path.clone().ok_or_else(|| EngineError::Other("sync needs a settings folder".into()))?;
            let port = self.port.unwrap_or(lcc_peer::beacon::PORT);
            let svc = Arc::new(lcc_peer::Service::start(path, &default_device_name(), port, self.reach).map_err(other)?);
            let hub = Arc::new(Hub::new(svc.device_id(), activity.clone(), self.waker.clone()));
            let h = hub.clone();
            svc.set_hello_handler(Arc::new(move |peer, ch| wire::answer(&h, peer, ch)));
            self.hub = Some(hub);
            self.service = Some(svc);
        }
        self.service.as_ref().ok_or_else(|| EngineError::Other("sync isn't running".into()))
    }

    /// Stops looking for devices if the activity row was cancelled.
    fn reconcile(&mut self) {
        let cancelled = self.finding.as_ref().is_some_and(|(_, flag)| flag.load(Ordering::Relaxed));
        if cancelled {
            self.finding = None;
            if let Some(s) = &self.service {
                s.set_finding(false);
            }
        }
    }

    /// The stored identity and paired devices without starting anything.
    fn stored(&self) -> Option<lcc_peer::Store> {
        let path = self.store_path.as_ref()?;
        path.is_file().then(|| lcc_peer::Store::load_or_create(path, "").ok()).flatten()
    }

    fn device_id(&self) -> Option<String> {
        self.service.as_ref().map(|s| s.device_id()).or_else(|| self.stored().map(|s| s.identity.device_id))
    }

    pub(crate) fn device_name(&self) -> String {
        self.service.as_ref().map(|s| s.status().name).or_else(|| self.stored().map(|s| s.identity.name)).unwrap_or_else(default_device_name)
    }

    fn paired(&self, device: &str) -> Option<lcc_peer::Peer> {
        self.stored().and_then(|st| st.peer(device).cloned())
    }
}

impl Session {
    /// Keep the sync identity and paired devices in `<settings>/sync/peers.json`, and find other
    /// devices on the local network.
    pub fn with_default_peers(mut self) -> Self {
        self.device_sync.reach = lcc_peer::Reach::Lan;
        self.device_sync.store_path = crate::config::config_dir().map(|d| d.join("sync").join("peers.json"));
        self
    }

    /// The pill of photo `id`: `None` when it isn't in a shared collection.
    pub fn sync_pill(&self, id: PhotoId) -> Option<Pill> {
        let lib = self.device_sync.lib.as_ref()?;
        lib.replica.group.as_ref()?;
        let mut cache = lock(&lib.pills);
        if cache.0 != lib.generation {
            *cache = (lib.generation, HashMap::new(), HashMap::new());
        }
        if let Some(p) = cache.1.get(&id) {
            return with_moving(*p, self.device_sync.hub.as_deref(), lib.ids.get(&id));
        }
        let p = lib.ids.get(&id).and_then(|key| photo_pill(&lib.replica, key));
        cache.1.insert(id, p);
        with_moving(p, self.device_sync.hub.as_deref(), lib.ids.get(&id))
    }

    /// How much of photo `id` device sync brought here and holds: [`Depth::Thumb`] for a photo that has
    /// only a thumbnail (device sync's Thumbnails; it renders and edits from that), `None` when the
    /// photo isn't in a shared collection. Cheap (a map lookup): for the grid and the editor, to
    /// tell a thumbnail-only photo apart (and later fetch more of it when it is opened).
    pub fn sync_holds(&self, id: PhotoId) -> Option<Depth> {
        let lib = self.device_sync.lib.as_ref()?;
        let key = lib.ids.get(&id)?;
        lib.replica.photos.get(key).map(|e| e.have)
    }

    /// Whether photo `id` holds only a thumbnail from another device ([`Session::sync_holds`]).
    pub fn sync_thumbnail_only(&self, id: PhotoId) -> bool {
        self.sync_holds(id) == Some(Depth::Thumb)
    }

    /// Photo `id` was opened in the editor. When this device holds only its thumbnail, a smart preview
    /// is wanted from a device that has it, ahead of the bulk transfer and whatever the collection
    /// takes (not written to the collection's take or the replica), and an exchange is started now. Up to
    /// [`OPENED_KEEP`] such photos wait, the latest first. Cheap (map lookups) and safe to call every
    /// frame: a photo already first, or not thumbnail-only, changes nothing.
    pub fn sync_open(&mut self, id: PhotoId) {
        let Some(lib) = self.device_sync.lib.as_mut() else { return };
        let Some(key) = open_candidate(lib, id) else { return };
        lib.push_opened(&key);
        // (asked afresh: what a device said it lacked is tried again)
        lib.missing.retain(|(_, k), _| *k != key);
        lib.wanting.insert(key);
        lib.generation = lib.generation.wrapping_add(1);
        // a fetch under way asks again before its next files: this photo goes first
        if let Some(h) = &self.device_sync.hub {
            h.replan.store(true, Ordering::SeqCst);
        }
        sync_now(self);
    }

    /// Photo `id` is the one the loupe shows, called every frame with the frame clock `now` (seconds).
    /// Its smart preview is asked for ([`Session::sync_open`]) once it has been on screen for `after`
    /// without a break, or at once when it is `zoomed` in: a photo swiped past sooner is never fetched.
    /// Says how long is left to wait, when the photo waits for that (the app draws a frame then); `None`
    /// when there is nothing to wait for. The photo becomes the most recently viewed of the previews kept
    /// on open ([`kept`]). Cheap (map lookups).
    pub fn sync_view(&mut self, id: PhotoId, zoomed: bool, after: Duration, now: f64) -> Option<Duration> {
        let since = match self.device_sync.viewing {
            Some((v, at)) if v == id && at <= now => at,
            _ => {
                self.device_sync.viewing = Some((id, now));
                if let Some(lib) = self.device_sync.lib.as_mut()
                    && let Some(key) = lib.ids.get(&id)
                {
                    lib.kept.viewed(key, now_ms());
                }
                now
            }
        };
        let lib = self.device_sync.lib.as_ref()?;
        open_candidate(lib, id)?;
        let waited = Duration::from_secs_f64((now - since).max(0.0));
        if zoomed || waited >= after {
            self.sync_open(id);
            None
        } else {
            Some(after - waited)
        }
    }

    /// The most the previews fetched on open may take, in MB (0: automatic, a share of the drive). A
    /// lower one removes previews at once. Cheap when unchanged: the app calls it every frame.
    pub fn set_sync_preview_keep_mb(&mut self, mb: u32) {
        if self.device_sync.keep_mb == mb {
            return;
        }
        self.device_sync.keep_mb = mb;
        kept::evict(self);
    }

    /// The previews fetched on open: (bytes they take, the budget, what Automatic would make it). `None`
    /// when no catalogue syncs.
    pub fn sync_previews_kept(&mut self) -> Option<(u64, u64, u64)> {
        let mut lib = self.device_sync.lib.take()?;
        let out = kept::usage(self, &mut lib);
        self.device_sync.lib = Some(lib);
        Some(out)
    }

    /// What photo `id` is waiting for, when this device holds only its thumbnail ([`PreviewFetch`]); `None`
    /// for any other photo. Cheap (map lookups): for the editor's badge.
    pub fn sync_preview_state(&self, id: PhotoId) -> Option<PreviewFetch> {
        let lib = self.device_sync.lib.as_ref()?;
        let key = lib.ids.get(&id)?;
        if lib.replica.photos.get(key)?.have != Depth::Thumb {
            return None;
        }
        if !lib.opened.contains(key) {
            return Some(PreviewFetch::Thumbnail);
        }
        let asked = |peer: &String| !lib.missing.contains_key(&(peer.clone(), key.clone()));
        Some(if lib.online.iter().any(asked) { PreviewFetch::Fetching } else { PreviewFetch::Offline })
    }

    /// The pill of the catalogue's collection `album`: `None` when it isn't shared.
    pub fn sync_collection_pill(&self, album: lcc_catalog::AlbumId) -> Option<Pill> {
        let lib = self.device_sync.lib.as_ref()?;
        lib.replica.group.as_ref()?;
        let mut cache = lock(&lib.pills);
        if cache.0 != lib.generation {
            *cache = (lib.generation, HashMap::new(), HashMap::new());
        }
        if let Some(p) = cache.2.get(&album.0) {
            return *p;
        }
        let p = lib.replica.collection_of_album(album.0).and_then(|id| collection_pill(lib, id, self.device_sync.hub.as_deref()));
        cache.2.insert(album.0, p);
        p
    }
}

/// The key of photo `id` when opening it would ask for its preview: it holds only its thumbnail, a device
/// sends it, and it isn't the latest opened already.
fn open_candidate(lib: &Lib, id: PhotoId) -> Option<String> {
    let key = lib.ids.get(&id)?;
    if lib.opened.first() == Some(key) || lib.replica.photos.get(key).map(|e| e.have) != Some(Depth::Thumb) {
        return None;
    }
    (lib.replica.depth_from_peers(key) >= Depth::Thumb).then(|| key.clone())
}

fn with_moving(p: Option<Pill>, hub: Option<&Hub>, key: Option<&String>) -> Option<Pill> {
    let mut p = p?;
    if let (Some(h), Some(k)) = (hub, key) {
        p.syncing = lock(&h.moving).contains(k);
    }
    Some(p)
}

fn photo_pill(r: &Replica, key: &str) -> Option<Pill> {
    let (location, mut depth) = pill::of_photo(r.collections_of(key), &r.device)?;
    let have = r.photos.get(key).map_or(Depth::None, |e| e.have);
    // a photo from elsewhere shows what this device holds if that is more than the collection takes (a
    // preview fetched on open); here the depth is the grant, which is not what is held
    if location != Location::Local {
        depth = depth.max(have);
    }
    let status = if have < r.depth_wanted(key) {
        Status::RemoteAhead
    } else if r.photo_ahead(key) {
        Status::LocalAhead
    } else {
        Status::Synced
    };
    Some(Pill { location, depth, status, syncing: false })
}

fn collection_pill(lib: &Lib, id: &str, hub: Option<&Hub>) -> Option<Pill> {
    let r = &lib.replica;
    let c = r.collection(id)?;
    let (location, depth) = pill::of_collection(c, &r.device);
    if location == Location::Local && depth == Depth::None {
        // not shared with anyone: nothing to say
        return None;
    }
    let behind = r.members_of(id).any(|k| lib.wanting.contains(k));
    let status = if behind {
        Status::RemoteAhead
    } else if r.collection_ahead(id) {
        Status::LocalAhead
    } else {
        Status::Synced
    };
    let syncing = status != Status::Synced && hub.is_some_and(|h| !lock(&h.running).is_empty());
    Some(Pill { location, depth, status, syncing })
}

// ── the service: finding, pairing ──────────────────────────────────────────────────────────

pub(crate) fn status(s: &mut Session) -> Result<Value> {
    let mut v = base_status(s)?;
    let online: HashSet<String> =
        s.device_sync.service.as_ref().map(|svc| svc.online_peers().into_iter().map(|p| p.device_id).collect()).unwrap_or_default();
    let paired: Vec<lcc_peer::Peer> = s.device_sync.stored().map(|st| st.peers).unwrap_or_default();
    let offers: Vec<Value> = s
        .device_sync
        .hub
        .as_ref()
        .map(|h| {
            lock(&h.offers)
                .iter()
                .map(|o| {
                    let me = s.device_sync.device_id().unwrap_or_default();
                    json!({
                        "deviceId": o.peer.device_id,
                        "name": o.peer.name,
                        "catalogue": o.catalogue,
                        "mode": o.group.mode,
                        "keeper": o.group.keeper,
                        // a shared catalogue starts from the keeper's: every other device begins with an empty one
                        "needsEmptyCatalogue": o.group.mode == Mode::Catalogue && o.group.keeper.as_deref() != Some(me.as_str()),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let links = s.device_sync.hub.as_ref().map(|h| shown_links(&lock(&h.links), &online)).unwrap_or_else(|| json!({}));
    let catalogue = catalogue_status(s, &online, &paired);
    if let Some(o) = v.as_object_mut() {
        o.insert("offers".into(), json!(offers));
        o.insert("links".into(), links);
        o.insert("catalogue".into(), catalogue);
    }
    Ok(v)
}

/// `links` of `sync.status`. A device that is away, still shows as online and takes no connection is there but can't be
/// reached (a firewall, say): that is an error, with the reason the last try gave. One that takes the connection and
/// says nothing is an app in the background, and no error.
fn shown_links(links: &HashMap<String, Link>, online: &HashSet<String>) -> Value {
    let mut links = links.clone();
    for (id, l) in &mut links {
        if l.away && online.contains(id) {
            l.error = l.unreached.clone();
        }
    }
    serde_json::to_value(links).unwrap_or(Value::Null)
}

fn catalogue_status(s: &Session, online: &HashSet<String>, paired: &[lcc_peer::Peer]) -> Value {
    let Some(l) = s.library.as_ref().filter(|l| l.on_disk) else { return Value::Null };
    let name = library_name(&l.dir);
    let Some(lib) = s.device_sync.lib.as_ref() else {
        let mut v = json!({"name": name, "group": null, "collections": [], "undecided": [], "photos": s.catalog.photos().count()});
        // (not a catalogue that was never set up: what says so can't be read just now)
        if let Some(u) = s.device_sync.unread.as_ref().filter(|u| u.dir == l.dir) {
            v["error"] = json!(u.why);
        }
        if s.device_sync.opening.is_some() {
            v["opening"] = json!(true);
        }
        return v;
    };
    let r = &lib.replica;
    let me = r.device.as_str();
    let group = r.group.as_ref().filter(|g| g.has(me)).map(|g| {
        let devices: Vec<Value> = g
            .devices
            .iter()
            .map(|(id, d)| {
                json!({
                    "deviceId": id, "name": d.v.name, "left": d.v.left, "me": id == me,
                    "online": online.contains(id), "paired": paired.iter().any(|p| p.device_id == *id),
                })
            })
            .collect();
        json!({"id": g.id, "mode": g.mode, "keeper": g.keeper, "devices": devices, "invited": r.invited})
    });
    let mut collections = Vec::new();
    // (counted once per replica change, not per call)
    let progress = progress::current(lib);
    if let Some(g) = r.group.as_ref().filter(|g| g.has(me)) {
        for (id, e) in &r.collections {
            let c = &e.c;
            if c.gone() || !c.listed_for(me, g.mode) || (g.mode == Mode::Collections && c.owner != me && c.grant.v == Grant::None) {
                continue;
            }
            let (location, depth) = pill::of_collection(c, me);
            let takes: serde_json::Map<String, Value> = c.takes.iter().map(|(d, t)| (d.clone(), json!(t.v.within(c.grant.v)))).collect();
            collections.push(json!({
                "id": id,
                "album": r.albums.get(id),
                "name": c.meta.v.name,
                "parent": c.meta.v.parent,
                "kind": c.kind,
                "owner": c.owner,
                "ownerName": g.name_of(&c.owner),
                "mine": c.owner == me,
                "immich": c.is_immich(),
                "grant": c.grant.v,
                "take": c.take_of(me),
                // (an Immich album is taken up to full quality: its files come from the server)
                "most": if c.is_immich() { c.grant.v.most().min(Take::FullQuality) } else { c.grant.v.most() },
                "private": r.is_private(c),
                "takes": takes,
                // its level was picked here: it stays, whatever is kept of everything from its device
                "byHand": r.by_hand.contains(id),
                "photos": progress.colls.get(id).map_or(0, |n| n.photos),
                "progress": progress.colls.get(id).map_or_else(|| json!([]), progress::Counts::json),
                "details": progress.colls.get(id).copied().unwrap_or_default().details(),
                "letters": format!("{}{}", location.letter(), depth.letter()),
                "pill": collection_pill(lib, id, s.device_sync.hub.as_deref()),
            }));
        }
    }
    // how much everything of each other device is kept at
    let everything: serde_json::Map<String, Value> =
        r.group.iter().flat_map(|g| g.members()).filter(|(id, _)| *id != me).map(|(id, _)| (id.clone(), json!(r.everything_from(id)))).collect();
    let (total, details) = (progress.total.json(), progress.total.details());
    let lacks = progress.lacks_json();
    drop(progress);
    let (photos, unkeyed) = catalogue_counts(s, lib);
    json!({
        "name": name,
        "group": group,
        "collections": collections,
        "everything": everything,
        // the devices a level for everything is stored for: only their new collections are taken by themselves
        "everythingChosen": r.everything.keys().collect::<Vec<_>>(),
        "undecided": catalog::undecided(s, lib),
        "unkeyed": unkeyed,
        "cameraRoll": r.camera_roll,
        "photos": photos,
        // what this device takes of other devices' collections: held / wanted at each depth
        "progress": total,
        // of those photos, the ones whose record has arrived / all of them
        "details": details,
        // by device, the photos it answered it can't supply, by the depth asked for
        "lacks": lacks,
    })
}

/// The catalogue's photo count and how many can't sync yet, recounted only when the catalogue changed.
fn catalogue_counts(s: &Session, lib: &Lib) -> (usize, usize) {
    let mut c = lock(&lib.catalogue_counts);
    match *c {
        Some((rev, photos, unkeyed)) if rev == s.catalog.revision => (photos, unkeyed),
        _ => {
            let (photos, unkeyed) = (s.catalog.photos().count(), catalog::unkeyed(s));
            *c = Some((s.catalog.revision, photos, unkeyed));
            (photos, unkeyed)
        }
    }
}

fn base_status(s: &mut Session) -> Result<Value> {
    let st = &mut s.device_sync;
    st.reconcile();
    if let Some(svc) = &st.service {
        let mut v = serde_json::to_value(svc.status()).map_err(other)?;
        if let Some(o) = v.as_object_mut() {
            o.insert("running".into(), json!(true));
            o.insert("available".into(), json!(true));
        }
        return Ok(v);
    }
    let stored = st.stored();
    Ok(json!({
        "running": false,
        "available": st.store_path.is_some(),
        "deviceId": stored.as_ref().map(|s| s.identity.device_id.clone()),
        "name": stored.as_ref().map_or_else(default_device_name, |s| s.identity.name.clone()),
        "finding": false,
        "found": [],
        "paired": stored.map(|s| s.peers.iter().map(|p| json!({"deviceId": p.device_id, "name": p.name, "online": false, "pairedAt": p.paired_at, "address": p.address})).collect::<Vec<_>>()).unwrap_or_default(),
        "pairing": null,
        "port": null,
        "addresses": [],
    }))
}

pub(crate) fn find(s: &mut Session, on: bool) -> Result<Value> {
    let activity = s.activity.clone();
    let st = &mut s.device_sync;
    if on {
        st.ensure(&activity)?.set_finding(true);
        if st.finding.is_none() {
            let flag = Arc::new(AtomicBool::new(false));
            let guard = activity.start("sync", "Looking for devices", Cancel::Flag(flag.clone()));
            st.finding = Some((guard, flag));
        }
    } else {
        st.finding = None;
        if let Some(svc) = &st.service {
            svc.set_finding(false);
        }
    }
    status(s)
}

/// Starts the service when paired devices exist (at launch), so they can find each other.
pub(crate) fn start(s: &mut Session) -> Result<Value> {
    let activity = s.activity.clone();
    let st = &mut s.device_sync;
    if st.service.is_none() && st.stored().is_some_and(|store| !store.peers.is_empty()) {
        st.ensure(&activity)?;
    }
    Ok(json!({"running": st.service.is_some()}))
}

pub(crate) fn pair(s: &mut Session, device: &str) -> Result<Value> {
    let a = s.activity.clone();
    s.device_sync.ensure(&a)?.pair(device).map_err(other)?;
    status(s)
}

/// Pairs with the device at a typed address ("host:port"), for one the network doesn't announce.
pub(crate) fn pair_address(s: &mut Session, typed: &str) -> Result<Value> {
    let a = s.activity.clone();
    s.device_sync.ensure(&a)?.pair_address(typed).map_err(other)?;
    status(s)
}

pub(crate) fn confirm(s: &mut Session, accept: bool) -> Result<Value> {
    let a = s.activity.clone();
    s.device_sync.ensure(&a)?.confirm(accept).map_err(other)?;
    status(s)
}

pub(crate) fn clear_pairing(s: &mut Session) -> Result<Value> {
    if let Some(svc) = &s.device_sync.service {
        svc.clear_pairing();
    }
    status(s)
}

/// Ends the pairing in progress at any stage (the other device is told) → status.
pub(crate) fn cancel_pairing(s: &mut Session) -> Result<Value> {
    if let Some(svc) = &s.device_sync.service {
        svc.cancel_pairing();
    }
    status(s)
}

/// Removes a paired device: it also leaves the group of the open catalogue (the others learn it).
pub(crate) fn unpair(s: &mut Session, device: &str) -> Result<Value> {
    ensure_lib(s);
    if let Some(lib) = &mut s.device_sync.lib
        && lib.replica.group.as_ref().is_some_and(|g| g.devices.contains_key(device))
    {
        let _ = lib.replica.leave(device, now_ms());
        touched(lib);
        store::save_now(s);
    }
    let removed = match &s.device_sync.service {
        Some(svc) => svc.unpair(device).map_err(other)?,
        None => {
            let path = s.device_sync.store_path.clone().ok_or_else(|| EngineError::Other("sync needs a settings folder".into()))?;
            let mut store = s.device_sync.stored().ok_or_else(|| EngineError::Other("no device is paired".into()))?;
            let removed = store.remove_peer(device);
            if removed {
                store.save(&path).map_err(other)?;
            }
            removed
        }
    };
    if !removed {
        return Err(EngineError::Other(format!("no paired device `{device}`")));
    }
    if let Some(h) = &s.device_sync.hub {
        lock(&h.offers).retain(|o| o.peer.device_id != device);
        lock(&h.links).remove(device);
        lock(&h.failed).retain(|(d, _), _| d != device);
        lock(&h.broken).retain(|(d, _), _| d != device);
    }
    status(s)
}

/// The address ("host:port") a paired device is tried at when the network doesn't announce it, as typed (empty
/// clears it). Refused if it isn't a host and a port from 1 to 65535.
pub(crate) fn set_address(s: &mut Session, device: &str, typed: &str) -> Result<Value> {
    let address = lcc_peer::parse_address(typed).map_err(other)?;
    match &s.device_sync.service {
        Some(svc) => svc.set_address(device, address).map_err(other)?,
        None => {
            let path = s.device_sync.store_path.clone().ok_or_else(|| EngineError::Other("sync needs a settings folder".into()))?;
            let mut store = s.device_sync.stored().ok_or_else(|| EngineError::Other("no device is paired".into()))?;
            if !store.set_address(device, address) {
                return Err(EngineError::Other(format!("no paired device `{device}`")));
            }
            store.save_merged(&path, None).map_err(other)?;
        }
    }
    status(s)
}

/// This device's name: what other devices show, unique among the devices it syncs with.
pub(crate) fn rename(s: &mut Session, name: &str) -> Result<Value> {
    ensure_lib(s);
    let name = lcc_peer::identity::clean_name(name, "");
    if name.is_empty() {
        return Err(EngineError::Other("the name is empty".into()));
    }
    let taken = s.device_sync.stored().is_some_and(|st| st.peers.iter().any(|p| p.name.trim().to_lowercase() == name.to_lowercase()));
    if taken {
        return Err(EngineError::Other(format!("another device is already called `{name}`; give this one another name")));
    }
    if let Some(lib) = &mut s.device_sync.lib {
        lib.replica.rename_me(&name, now_ms()).map_err(other)?;
        touched(lib);
        store::save_now(s);
    }
    let a = s.activity.clone();
    s.device_sync.ensure(&a)?.rename(&name).map_err(other)?;
    #[cfg(not(target_arch = "wasm32"))]
    roll::renamed(s, &name);
    status(s)
}

// ── the open catalogue ─────────────────────────────────────────────────────────────────────

/// The open catalogue, if it is a folder on disk.
fn library_dir(s: &Session) -> Option<PathBuf> {
    s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.clone())
}

/// Whether the open catalogue is, or was, shared with another device: its develop settings can then have been
/// changed there, which leaves no History here.
pub(crate) fn library_syncs(s: &Session) -> bool {
    let Some(dir) = library_dir(s) else { return false };
    if let Some(lib) = s.device_sync.lib.as_ref().filter(|l| l.dir == dir) {
        return lib.replica.group.is_some();
    }
    let path = replica_path(&dir);
    // (one that is there and can't be read counts: it may name a group)
    path.exists() && !matches!(read_replica(&path, MAX_REPLICA), Ok(Some(r)) if r.group.is_none())
}

fn library_name(dir: &Path) -> String {
    dir.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "Catalogue".into())
}

fn replica_path(dir: &Path) -> PathBuf {
    dir.join(lcc_catalog::library_files::DEVICE_SYNC_DIR).join("replica.json")
}

/// The largest replica file read (about 400 bytes a photo: room for well over a million).
const MAX_REPLICA: u64 = 1 << 30;

/// The replica kept in `path` of at most `max` bytes (a FIFO or a device in its place is not opened, and a file past the
/// limit is not read). `Ok(None)`: it was read and is no replica.
fn read_replica(path: &Path, max: u64) -> std::result::Result<Option<Replica>, lcc_readcap::ReadError> {
    Ok(serde_json::from_slice(&lcc_readcap::read(path, max)?).ok())
}

/// The replica of the catalogue in `dir`, a new one if it has none. `Err`: the file is there and can't be read just now.
fn load_replica(dir: &Path, device: &str) -> std::result::Result<Replica, String> {
    let path = replica_path(dir);
    #[cfg(test)]
    lcc_catalog::fault::io("sync.read").map_err(|e| store::cant_read(&path, lcc_readcap::ReadError::Io(e)))?;
    match read_replica(&path, MAX_REPLICA) {
        // (a catalogue copied to another device starts over there: its cursors are the other device's)
        Ok(Some(mut r)) if r.device == device => {
            r.rebuild();
            Ok(r)
        }
        Ok(Some(_)) => Ok(Replica::new(device)),
        Ok(None) => {
            // no replica: kept aside, and sync starts over (the catalogue itself is untouched)
            let _ = std::fs::rename(&path, path.with_extension("json.damaged"));
            log::warn!("sync: {} couldn't be understood; it was set aside and sync starts over", path.display());
            Ok(Replica::new(device))
        }
        Err(lcc_readcap::ReadError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => Ok(Replica::new(device)),
        Err(e) => Err(store::cant_read(&path, e)),
    }
}

/// Something changed that a device may be owed and the pills may show.
pub(crate) fn touched(lib: &mut Lib) {
    lib.dirty = true;
    lib.generation = lib.generation.wrapping_add(1);
    lib.changed_at = Some(Instant::now());
}

/// Loads the open catalogue's replica when the catalogue changed (and saves the one left).
pub(crate) fn ensure_lib(s: &mut Session) {
    let dir = library_dir(s);
    if s.device_sync.lib.as_ref().map(|l| &l.dir) == dir.as_ref() {
        return;
    }
    // (the one left was written as this library opened, [`store::library_opening`])
    if let Some(mut old) = s.device_sync.lib.take() {
        old.kept.save(&old.dir);
    }
    if let Some(h) = &s.device_sync.hub {
        // (they were files and exchanges of the catalogue that is left)
        lock(&h.links).clear();
        lock(&h.failed).clear();
        lock(&h.broken).clear();
    }
    let (Some(dir), Some(device)) = (dir, s.device_sync.device_id()) else { return };
    let opened = s.library.as_ref().map_or(0, |l| l.opened_seq);
    let seq = match &s.device_sync.unread {
        Some(u) if u.dir == dir && u.at.elapsed() < SAVE_EVERY => return,
        Some(u) if u.dir == dir => u.seq,
        _ => opened,
    };
    // (asked for while it is being read: waited for; not this library's: let go)
    let begun = s.device_sync.opening.take().filter(|o| o.dir == dir && o.seq == seq).and_then(|o| o.thread.join().ok());
    let mut lib = match begun.unwrap_or_else(|| read_lib(&s.catalog, &dir, &device, seq, false)) {
        Ok(lib) => lib,
        Err(why) => {
            s.device_sync.unread = Some(store::Unread { dir, seq, at: Instant::now(), why });
            return;
        }
    };
    s.device_sync.unread = None;
    // the previews fetched on open: listed as the replica says, and back under their budget
    lib.kept = kept::Kept::load(&lib.dir);
    kept::sweep(s, &mut lib);
    s.device_sync.lib = Some(lib);
    kept::evict(s);
}

/// A library's replica being read off the UI thread.
pub(crate) struct Opening {
    dir: PathBuf,
    seq: u64,
    thread: std::thread::JoinHandle<std::result::Result<Lib, String>>,
}

/// Fewer photos than this are looked through at once: it takes no time that is noticed.
const OPEN_APART: usize = 5000;

/// The replica of the library in `dir`, with its photos found in `cat`. `look`: compared with it as well.
fn read_lib(cat: &lcc_catalog::Catalog, dir: &Path, device: &str, seq: u64, look: bool) -> std::result::Result<Lib, String> {
    let (replica, saved) = store::load(dir, device, seq)?;
    let mut lib = Lib::new(dir.to_path_buf(), replica);
    lib.saved = saved;
    if look {
        catalog::first_look(cat, &mut lib);
    } else {
        catalog::index_photos(cat, &mut lib);
    }
    Ok(lib)
}

/// For the tick: whether the open library's replica is still being read. That and the first look at the photos take
/// seconds in a large library, so they are done on a thread, with a copy of the catalogue (its photos are shared, not
/// copied), and the library can be used meanwhile. Until they are done nothing is sent and nothing taken in; what is
/// changed here meanwhile is found by the next look. Anything else that needs the replica waits for it ([`ensure_lib`]).
fn opening(s: &mut Session) -> bool {
    let Some(dir) = library_dir(s) else { return false };
    if s.device_sync.lib.as_ref().is_some_and(|l| l.dir == dir) {
        return false;
    }
    let seq = s.library.as_ref().map_or(0, |l| l.opened_seq);
    if let Some(o) = s.device_sync.opening.as_ref().filter(|o| o.dir == dir && o.seq == seq) {
        // (done: `ensure_lib` takes it)
        return !o.thread.is_finished();
    }
    if cfg!(target_arch = "wasm32") || s.device_sync.unread.is_some() || s.catalog.len() < s.device_sync.open_apart.unwrap_or(OPEN_APART) {
        return false;
    }
    let Some(device) = s.device_sync.device_id() else { return false };
    let (cat, at, waker) = (s.catalog.clone(), dir.clone(), s.device_sync.waker());
    // (it only reads: cut off by a quit, it is done again at the next start)
    let row = s.activity.start("sync", "Reading photo records", Cancel::Drop("nothing is written; read again at the next start"));
    let thread = std::thread::Builder::new().name("sync-open".into()).spawn(move || {
        let _row = row;
        let lib = read_lib(&cat, &at, &device, seq, true);
        if let Some(w) = waker {
            w();
        }
        lib
    });
    match thread {
        Ok(thread) => {
            s.device_sync.opening = Some(Opening { dir, seq, thread });
            true
        }
        Err(e) => {
            log::warn!("sync: no thread to read the replica on: {e}");
            false
        }
    }
}

/// Writes the replica now (the catalogue is being closed, its changes written, or the app quits).
pub(crate) fn flush(s: &mut Session) {
    if let Some(mut lib) = s.device_sync.lib.take() {
        store::close(s, &mut lib);
        s.device_sync.lib = Some(lib);
    }
}

/// Lets the replica in memory go without writing it (its catalog was left half changed by an internal error): the next
/// use reads the one on disk, as after a crash. Kept, it would take what the reopened library lacks for changes made here.
pub(crate) fn drop_replica(s: &mut Session) {
    (s.device_sync.lib, s.device_sync.opening) = (None, None);
}

fn group_err(lib: Option<&Lib>) -> EngineError {
    match lib {
        None => EngineError::Other("only a catalogue on disk can sync, and this device needs a paired device first".into()),
        Some(_) => other(lcc_sync::replica::Refused::NoGroup),
    }
}

/// Starts syncing the open catalogue with a paired device, or asks one more device into the
/// group it already syncs with. `mode` and `keeper` only count for a new group; with
/// `keeper` = the other device, this catalogue must be empty (it is filled from theirs).
pub(crate) fn setup(s: &mut Session, device: &str, mode: Mode, keep_mine: bool) -> Result<Value> {
    let peer = s.device_sync.paired(device).ok_or_else(|| EngineError::Other(format!("not paired with `{device}`")))?;
    let a = s.activity.clone();
    s.device_sync.ensure(&a)?;
    ensure_lib(s);
    let name = s.device_sync.device_name();
    let photos = s.catalog.photos().count();
    let Some(mut lib) = s.device_sync.lib.take() else { return Err(group_err(None)) };
    let me = lib.replica.device.clone();
    let out = (|| -> Result<()> {
        if !lib.replica.group.as_ref().is_some_and(|g| g.has(&me)) {
            if name.trim().to_lowercase() == peer.name.trim().to_lowercase() {
                return Err(other(lcc_sync::replica::Refused::NameTaken(name.clone())));
            }
            if mode == Mode::Catalogue && !keep_mine && photos > 0 {
                return Err(EngineError::Other(
                    "to take over the other device's catalogue this one must be empty: make a new catalogue first (File ▸ New Catalogue), then start the sync from it".into(),
                ));
            }
            let id = lcc_peer::identity::random_id().map_err(other)?;
            let keeper = (mode == Mode::Catalogue).then(|| if keep_mine { me.clone() } else { device.to_string() });
            lib.replica.start_group(&id, mode, keeper, &name, now_ms()).map_err(other)?;
            catalog::register_all(s, &mut lib);
        }
        if !lib.replica.in_group_with(device) {
            lib.replica.invited.insert(device.to_string());
        }
        Ok(())
    })();
    touched(&mut lib);
    lib.revision = None;
    s.device_sync.lib = Some(lib);
    store::save_now(s);
    out?;
    sync_now(s);
    status(s)
}

/// Joins the group a paired device invited this catalogue to, or turns the invitation down.
pub(crate) fn answer(s: &mut Session, device: &str, accept: bool) -> Result<Value> {
    let hub = s.device_sync.hub.clone().ok_or_else(|| EngineError::Other("no device asked to sync".into()))?;
    let offer = lock(&hub.offers)
        .iter()
        .find(|o| o.peer.device_id == device)
        .cloned()
        .ok_or_else(|| EngineError::Other("that device didn't ask to sync".into()))?;
    if !accept {
        lock(&hub.offers).retain(|o| o.peer.device_id != device);
        return status(s);
    }
    ensure_lib(s);
    let name = s.device_sync.device_name();
    let photos = s.catalog.photos().count();
    let Some(mut lib) = s.device_sync.lib.take() else { return Err(group_err(None)) };
    let me = lib.replica.device.clone();
    let out = (|| -> Result<()> {
        let keeper = offer.group.keeper.as_deref() == Some(me.as_str());
        if offer.group.mode == Mode::Catalogue && !keeper && photos > 0 {
            return Err(EngineError::Other(
                "this sync shares one catalogue, which starts from the other device's: make a new, empty catalogue first (File ▸ New Catalogue), then join from it".into(),
            ));
        }
        lib.replica.join_group(&offer.group, &name, now_ms()).map_err(other)?;
        catalog::register_all(s, &mut lib);
        Ok(())
    })();
    touched(&mut lib);
    lib.revision = None;
    s.device_sync.lib = Some(lib);
    store::save_now(s);
    out?;
    lock(&hub.offers).retain(|o| o.peer.device_id != device);
    sync_now(s);
    status(s)
}

/// Stops syncing the open catalogue: this device leaves the group. Nothing is deleted.
pub(crate) fn leave(s: &mut Session) -> Result<Value> {
    ensure_lib(s);
    let Some(lib) = &mut s.device_sync.lib else { return Err(group_err(None)) };
    let me = lib.replica.device.clone();
    lib.replica.leave(&me, now_ms()).map_err(other)?;
    touched(lib);
    store::save_now(s);
    if let Some(h) = &s.device_sync.hub {
        lock(&h.links).clear();
    }
    sync_now(s);
    status(s)
}

/// The shared id of a collection named by its shared id or by the catalogue's album id.
fn collection_id(lib: &Lib, p: &Value) -> Option<String> {
    if let Some(id) = p.get("collection").and_then(Value::as_str) {
        return lib.replica.collection(id).map(|_| id.to_string());
    }
    let album = p.get("album").and_then(Value::as_u64)?;
    lib.replica.collection_of_album(album).map(str::to_string)
}

/// What the other devices may have of a collection this device owns (`album`: a collection of
/// the catalogue, shared from now on; `"unfiled"`: the photos in no collection).
pub(crate) fn set_grant(s: &mut Session, p: &Value, grant: Grant) -> Result<Value> {
    ensure_lib(s);
    let Some(mut lib) = s.device_sync.lib.take() else { return Err(group_err(None)) };
    let me = lib.replica.device.clone();
    let out = (|| -> Result<()> {
        if !lib.replica.group.as_ref().is_some_and(|g| g.has(&me)) {
            return Err(group_err(Some(&lib)));
        }
        let now = now_ms();
        let id = if p.get("unfiled").and_then(Value::as_bool) == Some(true) {
            let id = format!("unfiled:{me}");
            if lib.replica.collection(&id).is_none() {
                lib.replica.add_collection(&id, CollectionKind::Unfiled, "Not in a collection", None, Grant::None, None, now);
            }
            id
        } else {
            match collection_id(&lib, p) {
                Some(id) => id,
                None => {
                    let album = p.get("album").and_then(Value::as_u64).ok_or_else(|| EngineError::Other("missing `album` or `collection`".into()))?;
                    catalog::register(&s.catalog, &mut lib, lcc_catalog::AlbumId(album)).map_err(EngineError::Other)?
                }
            }
        };
        if let Some(a) = lib.replica.albums.get(&id).copied() {
            lib.replica.asked.insert(a);
        }
        lib.replica.set_grant(&id, grant, now).map_err(other)?;
        Ok(())
    })();
    touched(&mut lib);
    lib.revision = None;
    s.device_sync.lib = Some(lib);
    store::save_now(s);
    out?;
    status(s)
}

/// What this device takes of a collection another device (or Immich) owns, or (`from`) of everything of a device.
pub(crate) fn set_take(s: &mut Session, p: &Value, take: Take) -> Result<Value> {
    ensure_lib(s);
    let Some(mut lib) = s.device_sync.lib.take() else { return Err(group_err(None)) };
    let _ = store::ready(s, &mut lib);
    let at = s.pending_log.len();
    let out = (|| -> Result<()> {
        if let Some(owner) = p.get("from").and_then(Value::as_str) {
            return lib.replica.take_everything(owner, take, now_ms()).map_err(other);
        }
        let id = collection_id(&lib, p).ok_or_else(|| other(lcc_sync::replica::Refused::NoCollection))?;
        if p.get("same").and_then(Value::as_bool) == Some(true) {
            return lib.replica.take_same(&id, now_ms()).map_err(other);
        }
        lib.replica.set_take(&id, take, now_ms()).map_err(other)?;
        Ok(())
    })();
    touched(&mut lib);
    catalog::reconcile(s, &mut lib);
    store::one_record(s, at);
    store::now(s, &mut lib);
    s.device_sync.lib = Some(lib);
    out?;
    sync_now(s);
    status(s)
}

/// A new collection of the catalogue stays this device's alone (the person was asked).
pub(crate) fn skip(s: &mut Session, album: u64) -> Result<Value> {
    ensure_lib(s);
    if let Some(lib) = &mut s.device_sync.lib {
        lib.replica.asked.insert(album);
        lib.dirty = true;
    }
    status(s)
}

/// Exchange with every device now, not when it is next due.
pub(crate) fn sync_now(s: &mut Session) {
    if let Some(h) = &s.device_sync.hub {
        all_due(h);
    }
    if let Some(lib) = &mut s.device_sync.lib {
        lib.changed_at = Some(Instant::now() - SOON);
    }
}

/// Every device is due for an exchange.
fn all_due(hub: &Hub) {
    lock(&hub.tried).clear();
    lock(&hub.heard).clear();
}

/// Whether the app was away since the tick at `last` ([`AWAY_AFTER`]).
fn was_away(last: (Instant, SystemTime), now: (Instant, SystemTime)) -> bool {
    let asleep = now.1.duration_since(last.1).unwrap_or_default();
    now.0.saturating_duration_since(last.0).max(asleep) > AWAY_AFTER
}

/// The pills of some photos (`null` for a photo that isn't shared).
pub(crate) fn pills(s: &mut Session, ids: &[u64]) -> Value {
    let map: serde_json::Map<String, Value> = ids
        .iter()
        .take(10_000)
        .map(|id| (id.to_string(), s.sync_pill(PhotoId(*id)).map_or(Value::Null, |p| json!({"text": p.text(), "pill": p}))))
        .collect();
    Value::Object(map)
}

// ── the tick ───────────────────────────────────────────────────────────────────────────────

/// `sync.tick`, every second or so while sync runs: tells the replica what changed in the
/// catalogue, answers the exchange threads, and starts the exchanges that are due.
pub(crate) fn tick(s: &mut Session) -> Result<Value> {
    let (Some(svc), Some(hub)) = (s.device_sync.service.clone(), s.device_sync.hub.clone()) else { return Ok(json!({"running": false})) };
    if opening(s) {
        // (what other devices ask waits in the queue)
        return Ok(json!({"running": true, "jobs": 0, "started": 0}));
    }
    ensure_lib(s);
    // back after a while: an exchange may have been cut off, and what was known of who is reachable is old
    let now = (Instant::now(), SystemTime::now());
    if s.device_sync.ticked.replace(now).is_some_and(|last| was_away(last, now)) {
        svc.check_addresses_now();
        all_due(&hub);
    }
    if let Some(mut lib) = s.device_sync.lib.take() {
        if catalog::scan(s, &mut lib) {
            touched(&mut lib);
        }
        let moving = lock(&hub.moving).clone();
        cleanup::run(s, &mut lib, &moving);
        if !lib.saved.off {
            s.device_sync.lib = Some(lib);
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    roll::tick(s);
    // (cleared before taking, so a job queued meanwhile re-sets it)
    hub.pending.store(false, Ordering::SeqCst);
    let jobs = std::mem::take(&mut *lock(&hub.jobs));
    let mut handled = 0;
    for job in jobs {
        handled += 1;
        answer_job(s, &hub, job);
    }
    // the proxies other devices take, built ahead of their asking
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(mut lib) = s.device_sync.lib.take() {
        build::tick(s, &mut lib);
        s.device_sync.lib = Some(lib);
    }
    let me = svc.device_id();
    let every = s.device_sync.exchange_every.unwrap_or(EXCHANGE_EVERY);
    let soon = s.device_sync.exchange_every.map_or(SOON, |e| e.min(SOON));
    let mut started = 0;
    let online = svc.online_peers();
    if let Some(lib) = &mut s.device_sync.lib {
        let ids: Vec<String> = online.iter().filter(|p| lib.replica.in_group_with(&p.device_id)).map(|p| p.device_id.clone()).collect();
        if ids != lib.online {
            lib.online = ids;
            // (the editor's badge reads it)
            lib.generation = lib.generation.wrapping_add(1);
        }
    }
    if let Some(u) = &s.device_sync.unread {
        let mut links = lock(&hub.links);
        for peer in &online {
            links.entry(peer.device_id.clone()).or_default().error = Some(u.why.clone());
        }
    }
    for peer in online {
        let Some(lib) = &s.device_sync.lib else { break };
        let r = &lib.replica;
        let member = r.in_group_with(&peer.device_id);
        let relevant = member || r.invited.contains(&peer.device_id) || r.group.as_ref().is_some_and(|g| g.devices.contains_key(&peer.device_id));
        if lock(&hub.running).contains_key(&peer.device_id) {
            continue;
        }
        // one side looks in regularly (also when its catalogue shares nothing: the other may invite it);
        // either side starts at once when it has something for the other; the other side looks in too once
        // two rounds pass without the first calling (it may have no way to reach this one)
        let owes = relevant
            && lib.changed_at.is_some_and(|t| t.elapsed() >= soon)
            && (r.has_outgoing(&peer.device_id) || r.invited.contains(&peer.device_id) || (member && !lib.wanting.is_empty()));
        // photos opened in the editor wait for their preview: asked at once, and again whenever a device is reachable
        let opened = member && lib.open_pending(&peer.device_id);
        let since = lock(&hub.tried).get(&peer.device_id).map(Instant::elapsed);
        let heard = lock(&hub.heard).get(&peer.device_id).map(Instant::elapsed);
        let silent = me > peer.device_id && since.into_iter().chain(heard).min().is_none_or(|t| t >= every.saturating_mul(2));
        let due = silent
            || match since {
                None => me < peer.device_id || owes || opened,
                Some(t) => (me < peer.device_id && t >= every) || (owes && t >= soon.max(Duration::from_millis(500))) || (opened && t >= OPEN_RETRY),
            };
        if !due {
            continue;
        }
        lock(&hub.tried).insert(peer.device_id.clone(), Instant::now());
        let known = member && r.cursors.get(&peer.device_id).is_some_and(|c| c.acked > 0);
        // (none if the device's own exchange began since it was looked at above)
        let Some(n) = wire::starts(&hub, &peer.device_id, known) else { continue };
        let (svc2, hub2) = (svc.clone(), hub.clone());
        let id = peer.device_id.clone();
        let spawned = std::thread::Builder::new().name("sync-exchange".into()).spawn(move || wire::start(&svc2, &hub2, peer, n));
        match spawned {
            Ok(_) => started += 1,
            Err(e) => {
                log::warn!("sync: no thread for an exchange: {e}");
                wire::not_started(&hub, &id, n);
            }
        }
    }
    if let Some(mut lib) = s.device_sync.lib.take() {
        // nothing left to owe: the next change starts the clock again
        if lib.changed_at.is_some_and(|t| t.elapsed() > every.max(Duration::from_secs(60))) {
            lib.changed_at = None;
        }
        if (lib.dirty || lib.kept.dirty) && lib.saved_at.elapsed() >= SAVE_EVERY {
            store::periodic(s, &mut lib);
        }
        s.device_sync.lib = Some(lib);
    }
    Ok(json!({"running": true, "jobs": handled, "started": started}))
}

/// A thumbnail, smart preview or original of `p` came from another device: the cache of what is there learns of it at
/// once (not at its next look), and the decoded sources of a photo that were made from what stood in for it go, so the
/// open editor renders from the better (or newer) file (`old`: what the photo held; `depth`: what came).
///
/// Nothing kept is deleted: what was kept of the photo's views was made from the file that stood in, and is under the key
/// of that file's version ([`crate::media::KeyTerms::stand_in_file`]), which the new file does not have. The photo's
/// next request is made without what a render had reported of it (the arrival moves its [`crate::media::Basis`]), so it
/// asks under the file as the files say, finds none, and renders from the new file.
pub(crate) fn arrived_file(media: &mut crate::media::MediaCache, p: &lcc_catalog::Photo, old: Depth, depth: Depth) {
    let found = match depth {
        Depth::Thumb => media.thumb_dir.as_ref().map(|dir| crate::smart::sharded_file_path(dir, p)),
        Depth::Preview => media.smart_dir.as_ref().map(|dir| crate::smart::sharded_file_path(dir, p)),
        // (the original is written to the photo's own path: the file that was missing is there)
        Depth::Full => match &p.source {
            lcc_catalog::Source::File { path } => Some(std::path::PathBuf::from(path)),
            lcc_catalog::Source::Demo { .. } => None,
        },
        _ => None,
    };
    if let Some(file) = found {
        media.availability.found(&file.to_string_lossy());
    }
    if replaces_held_sources(old, depth) {
        media.forget(p.id);
    }
}

/// Whether a file of `depth` arriving where the photo held `old` outdates the decoded sources held of it: the original
/// came (whatever stood in for it before), a better stand-in came than the thumbnail held, or the same kind of file came
/// again (a thumbnail sent over a thumbnail, a smart preview made again). One that is no better than what is held (a
/// thumbnail while the smart preview is held) changes what stands in for nothing.
fn replaces_held_sources(old: Depth, depth: Depth) -> bool {
    depth == Depth::Full || depth == old || (old == Depth::Thumb && depth >= Depth::Preview)
}

fn answer_job(s: &mut Session, hub: &Arc<Hub>, job: Job) {
    let name = s.device_sync.device_name();
    let catalogue = library_dir(s).map(|d| library_name(&d)).unwrap_or_default();
    match job {
        Job::Hello { peer, reply } => {
            // (no answer: saying "no group" would have the other device take this one off its list)
            if s.device_sync.unread.is_some() {
                return;
            }
            let (group, invite) = match &s.device_sync.lib {
                Some(lib) => {
                    let r = &lib.replica;
                    let mine = r.group.as_ref().filter(|g| g.has(&r.device));
                    (mine.map(|g| g.id.clone()), mine.filter(|_| r.invited.contains(&peer) && !r.in_group_with(&peer)).cloned())
                }
                None => (None, None),
            };
            let _ = reply.send(Hello {
                proto: lcc_sync::proto::VERSION,
                app: lcc_catalog::APP_VERSION.to_string(),
                name,
                now_ms: now_ms(),
                group,
                catalogue,
                invite,
            });
        }
        Job::Their { peer, hello } => {
            let mut offers = lock(&hub.offers);
            offers.retain(|o| o.peer.device_id != peer.device_id);
            let Some(lib) = &mut s.device_sync.lib else {
                if let Some(g) = hello.invite {
                    offers.push(Offer { peer, group: g, catalogue: hello.catalogue });
                }
                return;
            };
            let r = &mut lib.replica;
            let mine = r.group.as_ref().filter(|g| g.has(&r.device)).map(|g| g.id.clone());
            match hello.invite {
                Some(g) if mine.as_deref() != Some(g.id.as_str()) || !r.in_group_with(&peer.device_id) => {
                    if mine.as_deref() == Some(g.id.as_str()) {
                        // asked into the group this catalogue is already in (both asked each other): joined
                        return;
                    }
                    offers.push(Offer { peer, group: g, catalogue: hello.catalogue });
                }
                _ => {
                    // a device this catalogue lists that now syncs something else (or nothing) has left
                    if mine.is_some() && hello.group != mine && r.in_group_with(&peer.device_id) && !r.invited.contains(&peer.device_id) {
                        let _ = r.leave(&peer.device_id, now_ms());
                        touched(lib);
                    }
                }
            }
        }
        Job::Prepare { peer, reply } => {
            let out = match &s.device_sync.lib {
                Some(lib) => catalog::prepare(s, lib, &peer),
                None => (Batch::default(), Outgoing::default()),
            };
            if !out.0.accounts.is_empty()
                && let Some(lib) = &mut s.device_sync.lib
            {
                lib.share_sent.insert(peer.clone());
            }
            let _ = reply.send(out);
        }
        Job::Confirm { peer, out } => {
            if let Some(lib) = &mut s.device_sync.lib {
                // (an empty batch confirmed, as every round of files has: nothing to save or show again)
                let nothing = out.resent.is_empty() && lib.replica.cursors.get(&peer).is_some_and(|c| c.acked >= out.upto);
                if !nothing {
                    lib.keeping_in_line(|lib| {
                        lib.replica.confirmed(&peer, &out);
                        lib.dirty = true;
                        lib.generation = lib.generation.wrapping_add(1);
                    });
                }
            }
        }
        Job::Apply { peer, batch, reply } => {
            let Some(mut lib) = s.device_sync.lib.take() else {
                let _ = reply.send(Err(None));
                return;
            };
            // on disk before it is answered, which confirms it to the sender
            let r = store::receive(s, &mut lib, &peer, &batch);
            if !lib.saved.off {
                s.device_sync.lib = Some(lib);
            }
            let _ = reply.send(r);
        }
        Job::Wants { peer, reply } => {
            let wants = match &mut s.device_sync.lib {
                // (not for a batch that isn't on disk yet)
                Some(lib) if lib.replica.in_group_with(&peer) && !lib.saved.failed => {
                    let mut lib = s.device_sync.lib.take();
                    let w = lib.as_mut().map(|l| catalog::wants(s, l, &peer)).unwrap_or_default();
                    s.device_sync.lib = lib;
                    w
                }
                _ => Vec::new(),
            };
            // (the list is planned now: a photo opened from here on asks for another)
            hub.replan.store(false, Ordering::SeqCst);
            let _ = reply.send(wants);
        }
        Job::Locate { peer, wants, reply } => {
            let found = match s.device_sync.lib.take() {
                Some(mut lib) => {
                    let f = catalog::locate(s, &mut lib, &peer, &wants);
                    s.device_sync.lib = Some(lib);
                    f
                }
                None => wants.iter().map(|_| Err(false)).collect(),
            };
            let _ = reply.send(found);
        }
        Job::Got { key, depth, original } => {
            let mut on_open = false;
            if let Some(mut lib) = s.device_sync.lib.take() {
                // (it can be had after all: what was counted as not to be had is counted afresh)
                let lacked = lib.lacking.len();
                lib.lacking.retain(|(_, k), _| *k != key);
                if lib.lacking.len() != lacked {
                    lib.generation = lib.generation.wrapping_add(1);
                }
                lib.keeping_in_line(|lib| {
                    let old = lib.replica.photos.get(&key).map_or(Depth::None, |e| e.have);
                    let have = old.max(depth);
                    lib.replica.set_have(&key, have);
                    // (an opened photo's preview is held now: it stays, and the photo is no longer waited for)
                    if have >= Depth::Preview {
                        lib.opened.retain(|k| *k != key);
                    }
                    if have >= lib.depth_wanted(&key) {
                        lib.wanting.remove(&key);
                    }
                    // a grid cell that failed while the preview (or the original) was not there asks again
                    if let Some(id) = lib.keys.get(&key).copied() {
                        // (first: what follows goes by the file the photo has now)
                        if let Some(file) = &original {
                            // (its content hash may change now: the name it had with it is kept)
                            catalog::keep_was(s, lib, &key, &Value::Null);
                            catalog::original_arrived(s, id, file);
                        }
                        s.media.note_arrived(id);
                        if let Some(p) = s.catalog.photo(id) {
                            arrived_file(&mut s.media, p, old, depth);
                        }
                    }
                    // (what the replica holds: it may not know the photo)
                    let held = lib.replica.photos.get(&key).map_or(Depth::None, |e| e.have);
                    progress::got(lib, &key, old, held);
                    // a preview no collection takes (the photo was opened): kept under the budget for those
                    on_open = depth == Depth::Preview && kept::arrived(s, lib, &key);
                });
                s.device_sync.lib = Some(lib);
            }
            if on_open {
                kept::evict(s);
            }
        }
        Job::Missing { peer, key, lacks } => {
            if let Some(lib) = &mut s.device_sync.lib {
                lib.missing.insert((peer.clone(), key.clone()), Instant::now());
                set_lacking(lib, peer, key, lacks);
            }
        }
    }
}

/// `peer` can't supply `key` at depth `lacks` (`None`: nothing says so any more).
fn set_lacking(lib: &mut Lib, peer: String, key: String, lacks: Option<Depth>) {
    let at = (peer, key);
    let was = match lacks {
        Some(d) => lib.lacking.insert(at, d),
        None => lib.lacking.remove(&at),
    };
    // (the counts the Sync screen shows)
    if was != lacks {
        lib.generation = lib.generation.wrapping_add(1);
    }
}

#[cfg(test)]
mod tests_hostile_reads {
    use super::*;

    #[test]
    fn a_fifo_for_the_replica_is_not_opened_nor_moved() {
        let dir = lcc_testkit::TempDir::new("lc-sync-replica-fifo");
        std::fs::create_dir_all(dir.join("sync")).unwrap();
        let path = replica_path(&dir);
        if !lcc_testkit::make_fifo(&path) {
            lcc_testkit::skip!(System, "mkfifo is not available");
            return;
        }
        let d = dir.to_path_buf();
        let read = lcc_testkit::within(10, move || load_replica(&d, "dev-a").map(drop)).expect("a FIFO must not be opened");
        assert!(read.is_err_and(|why| why.contains("replica.json")), "nothing is started in its place");
        assert!(std::fs::symlink_metadata(&path).is_ok(), "not a plain file: left where it is, not set aside");
    }

    #[test]
    fn a_replica_is_read_at_the_limit_and_not_one_byte_past_it() {
        let dir = lcc_testkit::TempDir::new("lc-sync-replica-cap");
        let file = dir.join("replica.json");
        let json = serde_json::to_string(&Replica::new("dev-a")).unwrap();
        let max = u64::try_from(json.len()).unwrap();
        for (len, read) in [(max, true), (max + 1, false)] {
            let mut text = json.clone();
            text.push_str(&" ".repeat(usize::try_from(len - max).unwrap()));
            std::fs::write(&file, text).unwrap();
            assert_eq!(read_replica(&file, max).is_ok_and(|r| r.is_some()), read, "{len} bytes under a limit of {max}");
        }
        assert!(read_replica(&file, max + 1).is_ok_and(|r| r.is_some()), "one above the file's size");
        assert!(read_replica(&dir.join("none.json"), max).is_err());
    }
}
