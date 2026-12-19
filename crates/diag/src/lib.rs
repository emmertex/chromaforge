//! Diagnostics recorder (#1363): typed spans and events, a write-ahead in-flight file, a bounded ring and per-name
//! leaf timings, plus a text report. Off by default; writes locally only. See `docs/diagnostics.md`.
//!
//! - **Top spans**: whole steps (a batch's probe, a commit, a stage). Listed in the in-flight file while running, so a
//!   hang, kill or OOM leaves what ran and how far ([`Span::note`]). Completed ones go to the ring.
//! - **Leaf spans**: per-item work (one photo, one probe). Never listed or ringed; only count / failed / total / min /
//!   max per name in the stats file.
//! - **Events**: things that happened (start, panic, rejected config); no duration.
//! - **Ring**: newest [`RING_CAP`] entries. At capacity a newcomer evicts an entry at least as verbose as itself —
//!   most verbose level first, routine success within it, else oldest; if none qualifies the newcomer is dropped.
//!   Every drop is counted.
//!
//! # Levels
//!
//! `critical` < `normal` < `detail` < `trace`; each [`Subsystem`] has a threshold and records calls at or below it
//! (`off` records nothing). An unrecorded call costs one atomic load: no lock, allocation or clock read. `critical`
//! spans/events hit disk before returning; the rest flush from a background thread every ≥250 ms so workers never
//! wait on disk. Panics always record while the recorder is on.
//!
//! `<PREFIX>_DIAG`: comma list of a bare level (sets all) and/or `name=level` overrides — `normal`,
//! `critical,import=trace`, `detail,probe=off`. Case-insensitive; `1/on/true/yes` = `normal`, `0/off/false/no` = off.
//! A list recording nothing leaves the recorder off; unknown entries are ignored and counted in `config_rejected`.
//! Call-site levels: `critical` = once per user action, matters after a kill; `normal` = stages, per-batch steps;
//! `detail` = after every command; `trace` = per-item.
//!
//! Records are typed ([`Subsystem`], [`Outcome`], [`Level`], [`Class`]; field keys `&'static str`); no message string
//! is parsed. Values are numbers, flags, lengths or text ≤[`TEXT_MAX_CHARS`] chars — ids, counts, format names,
//! **never file names, paths or tag values**. Panics record file name (not path), line, column.
//!
//! Recording never fails the diagnosed work: a failed write is counted ([`Snapshot::write_failures`]) and nothing
//! else. Recorder cost is measured ([`Overhead`]).
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]
#![deny(clippy::indexing_slicing)]

use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Once, OnceLock, PoisonError, TryLockError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Ring capacity.
pub const RING_CAP: usize = 512;
/// Longest [`Val::Text`], in characters.
pub const TEXT_MAX_CHARS: usize = 64;
/// Cleanly-ended processes whose files are kept.
const KEEP_CLEAN: usize = 12;
/// Unclean processes (running, hung, killed, crashed) whose files are kept: the evidence this exists for, so more of
/// them, and clean starts never push them out.
const KEEP_UNCLEAN: usize = 24;
/// Writer thread rewrite interval.
const FLUSH_EVERY_MS: u64 = 250;
/// Minimum interval between [`Span::note`] writes per handle (files flush every [`FLUSH_EVERY_MS`] anyway).
const NOTE_MIN_NS: u64 = 50_000_000;
/// Report refuses files larger than this.
const MAX_FILE_BYTES: u64 = 16 << 20;
/// On-disk format version; the report flags mismatches.
const SCHEMA: u32 = 1;

/// Record source. Closed set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Subsystem {
    /// The recorder: start, panics, rejected config.
    App,
    /// Adding files to the library; the import commit of each batch.
    Import,
    /// Reading files before import, reload or recheck (hash, format, metadata).
    Probe,
    /// A Lightroom catalog import commit and its stages.
    Commit,
    /// Persisting the library after a command (persist, flush).
    Catalog,
    /// Reading another app's catalog (Lightroom Classic, Capture One) before its import: one step per table.
    Reader,
    /// The UI thread's frames: each frame's logic and layout, and slow frames.
    Ui,
    /// Requests to the app's control server, from arrival to reply.
    Control,
}

impl Subsystem {
    /// All subsystems, in [`Subsystem::index`] order.
    pub const ALL: [Subsystem; 8] = [
        Subsystem::App,
        Subsystem::Import,
        Subsystem::Probe,
        Subsystem::Commit,
        Subsystem::Catalog,
        Subsystem::Reader,
        Subsystem::Ui,
        Subsystem::Control,
    ];
    pub const COUNT: usize = Self::ALL.len();

    /// Position in [`Subsystem::ALL`]. Exhaustive match: a new variant fails to compile here.
    pub const fn index(self) -> usize {
        match self {
            Subsystem::App => 0,
            Subsystem::Import => 1,
            Subsystem::Probe => 2,
            Subsystem::Commit => 3,
            Subsystem::Catalog => 4,
            Subsystem::Reader => 5,
            Subsystem::Ui => 6,
            Subsystem::Control => 7,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Subsystem::App => "app",
            Subsystem::Import => "import",
            Subsystem::Probe => "probe",
            Subsystem::Commit => "commit",
            Subsystem::Catalog => "catalog",
            Subsystem::Reader => "reader",
            Subsystem::Ui => "ui",
            Subsystem::Control => "control",
        }
    }

    /// Parse a [`Subsystem::as_str`] spelling, any case.
    pub fn parse(name: &str) -> Option<Subsystem> {
        Self::ALL.iter().copied().find(|s| s.as_str().eq_ignore_ascii_case(name))
    }
}

/// Record significance; gates recording. `Critical` is the least verbose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    /// Once per user action, matters after a kill; panics. Written to disk at once.
    Critical = 1,
    /// Stages of a step; per-batch steps.
    Normal = 2,
    /// Work after every command.
    Detail = 3,
    /// Per-item work (one photo, one file).
    Trace = 4,
}

impl Level {
    pub const ALL: [Level; 4] = [Level::Critical, Level::Normal, Level::Detail, Level::Trace];

    pub const fn as_str(self) -> &'static str {
        match self {
            Level::Critical => "critical",
            Level::Normal => "normal",
            Level::Detail => "detail",
            Level::Trace => "trace",
        }
    }

    /// Parse a [`Level::as_str`] spelling, any case.
    pub fn parse(name: &str) -> Option<Level> {
        Self::ALL.iter().copied().find(|l| l.as_str().eq_ignore_ascii_case(name))
    }
}

/// Stored threshold: `0` = off, else a [`Level`] number.
fn threshold_of(level: Option<Level>) -> u8 {
    level.map_or(0, |l| l as u8)
}

fn level_of(threshold: u8) -> Option<Level> {
    Level::ALL.iter().copied().find(|l| *l as u8 == threshold)
}

/// Threshold word, any case: `off/0/false/no`, a level name, or `on/1/true/yes` (= `normal`). The single on/off word
/// list; [`start_from_env`] decides "off" through it too.
fn parse_threshold(word: &str) -> Option<u8> {
    match word.to_ascii_lowercase().as_str() {
        "off" | "0" | "false" | "no" => Some(0),
        "on" | "1" | "true" | "yes" => Some(Level::Normal as u8),
        other => Level::parse(other).map(|l| l as u8),
    }
}

/// Problem with one [`Config`] entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigProblem {
    UnknownLevel,
    UnknownSubsystem,
}

impl ConfigProblem {
    pub const fn as_str(self) -> &'static str {
        match self {
            ConfigProblem::UnknownLevel => "unknown_level",
            ConfigProblem::UnknownSubsystem => "unknown_subsystem",
        }
    }
}

/// An ignored config entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigIssue {
    pub entry: String,
    pub problem: ConfigProblem,
}

/// Per-subsystem recording thresholds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    default: u8,
    per: [Option<u8>; Subsystem::COUNT],
}

impl Default for Config {
    /// All at `normal`.
    fn default() -> Config {
        Config::all(Some(Level::Normal))
    }
}

impl Config {
    /// All at `level` (`None`: off).
    pub fn all(level: Option<Level>) -> Config {
        Config { default: threshold_of(level), per: [None; Subsystem::COUNT] }
    }

    /// Parse `normal,import=trace,probe=off` (see module docs). Returns the config and ignored entries.
    pub fn parse(text: &str) -> (Config, Vec<ConfigIssue>) {
        let mut config = Config::default();
        let mut issues = Vec::new();
        for entry in text.split(',').map(str::trim).filter(|e| !e.is_empty()) {
            let problem = match entry.split_once('=') {
                None => match parse_threshold(entry) {
                    Some(t) => {
                        config.default = t;
                        None
                    }
                    None => Some(ConfigProblem::UnknownLevel),
                },
                Some((name, word)) => match (Subsystem::parse(name.trim()), parse_threshold(word.trim())) {
                    (Some(s), Some(t)) => {
                        if let Some(slot) = config.per.get_mut(s.index()) {
                            *slot = Some(t);
                        }
                        None
                    }
                    (None, _) => Some(ConfigProblem::UnknownSubsystem),
                    (Some(_), None) => Some(ConfigProblem::UnknownLevel),
                },
            };
            if let Some(problem) = problem {
                issues.push(ConfigIssue { entry: entry.to_string(), problem });
            }
        }
        (config, issues)
    }

    /// Most verbose level recorded for `subsystem` (`None`: nothing).
    pub fn level_of(&self, subsystem: Subsystem) -> Option<Level> {
        level_of(self.threshold(subsystem))
    }

    /// Whether any subsystem records; otherwise the recorder stays off.
    pub fn records_anything(&self) -> bool {
        Subsystem::ALL.iter().any(|s| self.threshold(*s) > 0)
    }

    fn threshold(&self, subsystem: Subsystem) -> u8 {
        self.per.get(subsystem.index()).copied().flatten().unwrap_or(self.default)
    }
}

/// How a span ended. `Abandoned`: guard dropped without a result (early return, usually `?`); the enclosing step's
/// outcome carries the error. `Panicked`: dropped while unwinding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Ok,
    Failed,
    Cancelled,
    Panicked,
    Abandoned,
}

impl Outcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Outcome::Ok => "ok",
            Outcome::Failed => "failed",
            Outcome::Cancelled => "cancelled",
            Outcome::Panicked => "panicked",
            Outcome::Abandoned => "abandoned",
        }
    }
}

/// `Top`: a step, listed while running and ringed. `Leaf`: per-item work, counted and timed only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Class {
    Top,
    Leaf,
}

impl Class {
    /// Level [`span`] uses: `normal` for a step, `trace` for per-item work.
    pub const fn default_level(self) -> Level {
        match self {
            Class::Top => Level::Normal,
            Class::Leaf => Level::Trace,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Span,
    Event,
}

/// How a process ended, as far as it could say.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ended {
    /// [`finish`] ran: an orderly exit.
    Clean,
}

/// Field value: a number, flag, byte length or short text — nothing arbitrary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", content = "v", rename_all = "snake_case")]
pub enum Val {
    U64(u64),
    Bool(bool),
    Len(u64),
    Text(String),
}

impl Val {
    /// Short identifier, cut at [`TEXT_MAX_CHARS`] chars on a char boundary.
    pub fn text(s: &str) -> Val {
        Val::Text(s.chars().take(TEXT_MAX_CHARS).collect())
    }

    fn show(&self) -> String {
        match self {
            Val::U64(n) => n.to_string(),
            Val::Bool(b) => b.to_string(),
            Val::Len(n) => format!("{n} B"),
            Val::Text(t) => printable(t),
        }
    }
}

/// One completed span or event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub seq: u64,
    pub ts_ms: u64,
    pub kind: Kind,
    pub subsystem: Subsystem,
    pub level: Level,
    pub op: String,
    pub outcome: Option<Outcome>,
    pub dur_us: Option<u64>,
    pub thread: u64,
    pub fields: Vec<(String, Val)>,
}

/// A top span that has begun and not ended.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpenView {
    pub seq: u64,
    pub ts_ms: u64,
    pub age_ms: u64,
    pub subsystem: Subsystem,
    pub level: Level,
    pub op: String,
    pub thread: u64,
    pub fields: Vec<(String, Val)>,
}

/// Aggregate timing for one leaf name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatRow {
    pub subsystem: Subsystem,
    pub op: String,
    pub count: u64,
    /// Of `count`, those not ending `ok`.
    pub failed: u64,
    pub total_us: u64,
    pub min_us: u64,
    pub max_us: u64,
}

/// Recorder self-cost.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Overhead {
    /// Recorded top spans, events and notes. Leaf spans count in the stats, not here, and are not timed per call
    /// (`examples/bench.rs` measures them).
    pub calls: u64,
    /// Time inside those calls on calling threads, lock waits included, ns.
    pub recorder_ns: u64,
    /// Serialising and writing the files, ns.
    pub writer_ns: u64,
    /// Milliseconds since the recorder started.
    pub uptime_ms: u64,
}

/// One subsystem's threshold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LevelRow {
    pub subsystem: Subsystem,
    /// `None`: off.
    pub level: Option<Level>,
}

/// Everything in memory; for tests and the benchmark.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub pid: u32,
    pub open: Vec<OpenView>,
    pub ring: Vec<Entry>,
    pub stats: Vec<StatRow>,
    pub write_failures: u64,
    pub panics_lost: u64,
    pub evicted: u64,
    pub ended: Option<Ended>,
    pub overhead: Overhead,
    pub levels: Vec<LevelRow>,
}

#[derive(Serialize, Deserialize)]
struct InflightFile {
    schema: u32,
    pid: u32,
    started_ms: u64,
    written_ms: u64,
    write_failures: u64,
    panics_lost: u64,
    ended: Option<Ended>,
    levels: Vec<LevelRow>,
    open: Vec<OpenView>,
}

#[derive(Serialize, Deserialize)]
struct RingFile {
    schema: u32,
    pid: u32,
    written_ms: u64,
    evicted: u64,
    entries: Vec<Entry>,
}

#[derive(Serialize, Deserialize)]
struct StatsFile {
    schema: u32,
    pid: u32,
    written_ms: u64,
    overhead: Overhead,
    stats: Vec<StatRow>,
}

/// The three files a process writes. Sole place their names are made and recognised.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileKind {
    Inflight,
    Ring,
    Stats,
}

impl FileKind {
    const ALL: [FileKind; 3] = [FileKind::Inflight, FileKind::Ring, FileKind::Stats];

    const fn stem(self) -> &'static str {
        match self {
            FileKind::Inflight => "inflight",
            FileKind::Ring => "ring",
            FileKind::Stats => "stats",
        }
    }

    /// `<stem>-<pid>-<started ms>.json`; the start time stops a pid-reusing process overwriting earlier files.
    fn name(self, run: RunId) -> String {
        format!("{}-{}-{}.json", self.stem(), run.pid, run.started_ms)
    }
}

/// One process run: pid and recorder start time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct RunId {
    pid: u32,
    started_ms: u64,
}

/// Recognise exactly `<stem>-<digits>-<digits>.json` (optionally `.tmp`, an unfinished write); anything else is
/// foreign.
fn parse_name(name: &str) -> Option<(FileKind, RunId)> {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    FileKind::ALL.iter().copied().find_map(|kind| {
        let rest = name.strip_prefix(kind.stem())?.strip_prefix('-')?;
        let rest = rest.strip_suffix(".json.tmp").or_else(|| rest.strip_suffix(".json"))?;
        let (pid, ms) = rest.split_once('-')?;
        (digits(pid) && digits(ms)).then_some(())?;
        Some((kind, RunId { pid: pid.parse().ok()?, started_ms: ms.parse().ok()? }))
    })
}

struct Open {
    seq: u64,
    ts_ms: u64,
    subsystem: Subsystem,
    level: Level,
    op: &'static str,
    thread: u64,
    started: Instant,
    fields: Vec<(String, Val)>,
}

#[derive(Default)]
struct State {
    open: Vec<Open>,
    /// Completed spans and events, in push order.
    ring: VecDeque<Entry>,
    /// Entries pushed out of, or kept out of, a full ring.
    evicted: u64,
    /// Ring entry count per level (index: level - 1); eviction scans only non-empty levels.
    per_level: [usize; 4],
    ended: Option<Ended>,
    /// Bumped per render: files on disk never regress to an older render ([`Diag::put`]).
    generation: u64,
    last_flush: Option<Instant>,
}

/// Stripes per leaf name: a thread writes its number's stripe, so threads rarely share a cache line and memory per
/// name is fixed regardless of thread churn.
const STRIPES: usize = 16;

/// One stripe of a leaf name's totals, on its own cache line.
#[repr(align(128))]
struct AtomicStat {
    count: AtomicU64,
    failed: AtomicU64,
    total_us: AtomicU64,
    min_us: AtomicU64,
    max_us: AtomicU64,
}

impl AtomicStat {
    fn new() -> AtomicStat {
        AtomicStat {
            count: AtomicU64::new(0),
            failed: AtomicU64::new(0),
            total_us: AtomicU64::new(0),
            min_us: AtomicU64::new(u64::MAX),
            max_us: AtomicU64::new(0),
        }
    }

    fn record(&self, us: u64, failed: bool) {
        self.total_us.fetch_add(us, Ordering::Relaxed);
        self.min_us.fetch_min(us, Ordering::Relaxed);
        self.max_us.fetch_max(us, Ordering::Relaxed);
        if failed {
            self.failed.fetch_add(1, Ordering::Relaxed);
        }
        // Last, with Release: a reader that sees the count sees the rest.
        self.count.fetch_add(1, Ordering::Release);
    }
}

/// A leaf name's totals: [`STRIPES`] stripes, summed on read.
struct LeafStats {
    stripes: [AtomicStat; STRIPES],
}

impl LeafStats {
    fn new() -> LeafStats {
        LeafStats { stripes: std::array::from_fn(|_| AtomicStat::new()) }
    }

    fn record(&self, us: u64, failed: bool) {
        let i = (thread_num() as usize) % STRIPES;
        if let Some(stripe) = self.stripes.get(i) {
            stripe.record(us, failed);
        }
    }

    /// (count, failed, total, min, max) over all stripes; min is `u64::MAX` when empty.
    fn totals(&self) -> (u64, u64, u64, u64, u64) {
        self.stripes.iter().fold((0, 0, 0, u64::MAX, 0), |(n, f, t, lo, hi), s| {
            let count = s.count.load(Ordering::Acquire);
            if count == 0 {
                return (n, f, t, lo, hi);
            }
            (
                n.saturating_add(count),
                f.saturating_add(s.failed.load(Ordering::Relaxed)),
                t.saturating_add(s.total_us.load(Ordering::Relaxed)),
                lo.min(s.min_us.load(Ordering::Relaxed)),
                hi.max(s.max_us.load(Ordering::Relaxed)),
            )
        })
    }
}

type StatKey = (Subsystem, &'static str);

thread_local! {
    /// Per thread, the shared cell of each leaf name used (keyed by recorder id too: tests run several), so after a
    /// name's first call a leaf span takes no lock.
    static LOCAL: RefCell<HashMap<(u64, Subsystem, &'static str), Arc<LeafStats>>> = RefCell::new(HashMap::new());
    static THREAD: u64 = NEXT_THREAD.fetch_add(1, Ordering::Relaxed);
}

static NEXT_THREAD: AtomicU64 = AtomicU64::new(1);

pub fn unix_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// The recorder's number for the calling thread; `0` once its TLS is gone (never panics).
fn thread_num() -> u64 {
    THREAD.try_with(|id| *id).unwrap_or(0)
}

fn own_fields(fields: &[(&'static str, Val)]) -> Vec<(String, Val)> {
    fields.iter().map(|(k, v)| ((*k).to_string(), v.clone())).collect()
}

fn set_field(fields: &mut Vec<(String, Val)>, key: &str, v: Val) {
    match fields.iter_mut().find(|(k, _)| k == key) {
        Some(slot) => slot.1 = v,
        None => fields.push((key.to_string(), v)),
    }
}

/// Bytes of the three files: made under the state lock, written outside it.
struct Rendered {
    generation: u64,
    files: Vec<(FileKind, Vec<u8>)>,
}

/// The recorder. One process-wide instance ([`start`]); tests build their own.
pub struct Diag {
    id: u64,
    dir: Option<PathBuf>,
    run: RunId,
    started: Instant,
    seq: AtomicU64,
    cap: usize,
    flush_every_ms: u64,
    thresholds: [AtomicU8; Subsystem::COUNT],
    stats: Mutex<HashMap<StatKey, Arc<LeafStats>>>,
    /// Changed since the last render.
    dirty: AtomicBool,
    /// A writer thread runs ([`Diag::tick`]); without one, a change writes inline, rate-limited.
    writer: AtomicBool,
    write_failures: AtomicU64,
    /// Panics the hook could not record: another thread held the state lock.
    panics_lost: AtomicU64,
    calls: AtomicU64,
    recorder_ns: AtomicU64,
    writer_ns: AtomicU64,
    state: Mutex<State>,
    /// Serialises writes; holds the generation currently on disk.
    io: Mutex<u64>,
}

impl Diag {
    /// Recorder keeping every level, writing into `dir` (`None`: memory only, for tests), ring capacity `cap`.
    pub fn new(dir: Option<PathBuf>, cap: usize) -> Diag {
        Diag::with_config(dir, cap, &Config::all(Some(Level::Trace)))
    }

    /// `dir` must exist (see [`start`]); older processes' files there are pruned.
    pub fn with_config(dir: Option<PathBuf>, cap: usize, config: &Config) -> Diag {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let run = RunId { pid: std::process::id(), started_ms: unix_ms() };
        if let Some(d) = &dir {
            prune(d, run);
        }
        Diag {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            dir,
            run,
            started: Instant::now(),
            seq: AtomicU64::new(1),
            cap: cap.max(1),
            flush_every_ms: FLUSH_EVERY_MS,
            thresholds: std::array::from_fn(|i| AtomicU8::new(Subsystem::ALL.get(i).map_or(0, |s| config.threshold(*s)))),
            stats: Mutex::new(HashMap::new()),
            dirty: AtomicBool::new(false),
            writer: AtomicBool::new(false),
            write_failures: AtomicU64::new(0),
            panics_lost: AtomicU64::new(0),
            calls: AtomicU64::new(0),
            recorder_ns: AtomicU64::new(0),
            writer_ns: AtomicU64::new(0),
            state: Mutex::new(State::default()),
            io: Mutex::new(0),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether a call at `level` in `subsystem` is recorded: one atomic load.
    pub fn wants(&self, subsystem: Subsystem, level: Level) -> bool {
        level as u8 <= self.threshold(subsystem)
    }

    /// Current threshold for `subsystem` (`0`: off).
    fn threshold(&self, subsystem: Subsystem) -> u8 {
        self.thresholds.get(subsystem.index()).map_or(0, |t| t.load(Ordering::Relaxed))
    }

    /// Change thresholds while running (`subsystem` `None`: all; `level` `None`: off).
    pub fn set_level(&self, subsystem: Option<Subsystem>, level: Option<Level>) {
        let t = threshold_of(level);
        match subsystem {
            Some(s) => {
                if let Some(a) = self.thresholds.get(s.index()) {
                    a.store(t, Ordering::Relaxed);
                }
            }
            None => self.thresholds.iter().for_each(|a| a.store(t, Ordering::Relaxed)),
        }
    }

    pub fn levels(&self) -> Vec<LevelRow> {
        Subsystem::ALL.iter().map(|s| LevelRow { subsystem: *s, level: level_of(self.threshold(*s)) }).collect()
    }

    /// Count a recorded call and its time.
    fn charge(&self, since: Instant) {
        self.recorder_ns.fetch_add(since.elapsed().as_nanos() as u64, Ordering::Relaxed);
        self.calls.fetch_add(1, Ordering::Relaxed);
    }

    fn mark_dirty(&self) {
        if !self.dirty.load(Ordering::Relaxed) {
            self.dirty.store(true, Ordering::Release);
        }
    }

    /// After a change under `st`: render and write a `Critical` record before returning (state lock released first, so
    /// others never wait on the disk); otherwise defer to the writer thread, or without one write here at most every
    /// [`FLUSH_EVERY_MS`].
    fn after_change(&self, mut st: MutexGuard<'_, State>, level: Level) {
        if self.dir.is_none() {
            return;
        }
        let due = level == Level::Critical
            || (!self.writer.load(Ordering::Relaxed) && st.last_flush.is_none_or(|t| t.elapsed().as_millis() as u64 >= self.flush_every_ms));
        if !due {
            self.mark_dirty();
            return;
        }
        let rendered = self.render(&mut st);
        drop(st);
        self.put(rendered);
    }

    /// Begin a span at [`Class::default_level`]. A [`Class::Leaf`] span times only (fields ignored).
    pub fn span(&self, subsystem: Subsystem, op: &'static str, class: Class, fields: &[(&'static str, Val)]) -> Span<'_> {
        self.span_at(class.default_level(), subsystem, op, class, fields)
    }

    /// Begin a span at `level`; below threshold it records nothing and costs one load. A `Critical` top span is on
    /// disk before this returns.
    pub fn span_at(&self, level: Level, subsystem: Subsystem, op: &'static str, class: Class, fields: &[(&'static str, Val)]) -> Span<'_> {
        if !self.wants(subsystem, level) {
            return Span::none();
        }
        let t0 = Instant::now();
        if class == Class::Leaf {
            // Per-item work: no seq, no lock, one clock read.
            return Span::active(self, 0, subsystem, op, level, class, t0);
        }
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        let mut st = self.lock();
        st.open.push(Open { seq, ts_ms: unix_ms(), subsystem, level, op, thread: thread_num(), started: t0, fields: own_fields(fields) });
        self.after_change(st, level);
        self.charge(t0);
        // Start the span clock after bookkeeping so duration excludes recorder cost.
        Span::active(self, seq, subsystem, op, level, class, Instant::now())
    }

    /// Record an event if `subsystem`'s threshold admits `level`. A `Critical` event is on disk before returning.
    pub fn event_at(&self, level: Level, subsystem: Subsystem, op: &'static str, fields: &[(&'static str, Val)]) {
        if !self.wants(subsystem, level) {
            return;
        }
        let t0 = Instant::now();
        let mut st = self.lock();
        let e = self.event_entry(level, subsystem, op, own_fields(fields));
        self.push_ring(&mut st, e);
        self.after_change(st, level);
        self.charge(t0);
    }

    fn event_entry(&self, level: Level, subsystem: Subsystem, op: &str, fields: Vec<(String, Val)>) -> Entry {
        Entry {
            seq: self.seq.fetch_add(1, Ordering::Relaxed),
            ts_ms: unix_ms(),
            kind: Kind::Event,
            subsystem,
            level,
            op: op.to_string(),
            outcome: None,
            dur_us: None,
            thread: thread_num(),
            fields,
        }
    }

    fn note_seq(&self, seq: u64, key: &'static str, v: Val) {
        let t0 = Instant::now();
        let mut st = self.lock();
        let Some(o) = st.open.iter_mut().find(|o| o.seq == seq) else { return };
        set_field(&mut o.fields, key, v);
        self.after_change(st, Level::Normal);
        self.charge(t0);
    }

    fn end(&self, span: &mut Span<'_>, outcome: Outcome, dur_us: u64) {
        if span.class == Class::Leaf {
            self.record_leaf(span.subsystem, span.op, dur_us, outcome != Outcome::Ok);
            return;
        }
        let t0 = Instant::now();
        let mut st = self.lock();
        let Some(i) = st.open.iter().position(|o| o.seq == span.seq) else { return };
        let o = st.open.remove(i);
        let mut fields = o.fields;
        for (k, v) in std::mem::take(&mut span.extra) {
            set_field(&mut fields, k, v);
        }
        let e = Entry {
            seq: o.seq,
            ts_ms: o.ts_ms,
            kind: Kind::Span,
            subsystem: o.subsystem,
            level: o.level,
            op: o.op.to_string(),
            outcome: Some(outcome),
            dur_us: Some(dur_us),
            thread: o.thread,
            fields,
        };
        self.push_ring(&mut st, e);
        self.after_change(st, span.level);
        self.charge(t0);
    }

    /// Add one leaf duration to the name's shared cell: lock-free after this thread's first call of that name.
    fn record_leaf(&self, subsystem: Subsystem, op: &'static str, dur_us: u64, failed: bool) {
        let key = (self.id, subsystem, op);
        // Via reference: cloning the `Arc` per call would make its count one line every thread writes.
        let recorded = LOCAL
            .try_with(|local| {
                let mut local = local.try_borrow_mut().ok()?;
                local.entry(key).or_insert_with(|| self.cell(subsystem, op)).record(dur_us, failed);
                Some(())
            })
            .ok()
            .flatten();
        if recorded.is_none() {
            self.cell(subsystem, op).record(dur_us, failed);
        }
        // After the update: a tick that sees the flag sees the new totals.
        self.mark_dirty();
    }

    fn cell(&self, subsystem: Subsystem, op: &'static str) -> Arc<LeafStats> {
        let mut map = self.stats.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(map.entry((subsystem, op)).or_insert_with(|| Arc::new(LeafStats::new())))
    }

    /// Make room for `e` (see module docs): evict the most verbose level ≥ `e`, routine success first within it, else
    /// oldest; if nothing is as verbose, drop `e`.
    fn push_ring(&self, st: &mut State, e: Entry) {
        if st.ring.len() >= self.cap {
            let routine = |x: &Entry| x.kind == Kind::Span && x.outcome == Some(Outcome::Ok);
            let present = |st: &State, l: Level| st.per_level.get(l as usize - 1).is_some_and(|n| *n > 0);
            let victim = Level::ALL.iter().rev().filter(|l| **l >= e.level && present(st, **l)).find_map(|l| {
                let at = |x: &&Entry| x.level == *l;
                st.ring.iter().position(|x| at(&x) && routine(x)).or_else(|| st.ring.iter().position(|x| at(&x)))
            });
            st.evicted = st.evicted.saturating_add(1);
            match victim.and_then(|i| st.ring.remove(i)) {
                Some(gone) => {
                    if let Some(n) = st.per_level.get_mut(gone.level as usize - 1) {
                        *n = n.saturating_sub(1);
                    }
                }
                None => return,
            }
        }
        if let Some(n) = st.per_level.get_mut(e.level as usize - 1) {
            *n += 1;
        }
        st.ring.push_back(e);
    }

    pub fn overhead(&self) -> Overhead {
        Overhead {
            calls: self.calls.load(Ordering::Relaxed),
            recorder_ns: self.recorder_ns.load(Ordering::Relaxed),
            writer_ns: self.writer_ns.load(Ordering::Relaxed),
            uptime_ms: self.started.elapsed().as_millis() as u64,
        }
    }

    /// Current memory state (`tail` newest ring entries).
    pub fn snapshot(&self, tail: usize) -> Snapshot {
        let st = self.lock();
        let skip = st.ring.len().saturating_sub(tail);
        Snapshot {
            pid: self.run.pid,
            open: self.open_views(&st),
            ring: st.ring.iter().skip(skip).cloned().collect(),
            stats: self.stat_rows(),
            write_failures: self.write_failures.load(Ordering::Relaxed),
            panics_lost: self.panics_lost.load(Ordering::Relaxed),
            evicted: st.evicted,
            ended: st.ended,
            overhead: self.overhead(),
            levels: self.levels(),
        }
    }

    fn open_views(&self, st: &State) -> Vec<OpenView> {
        st.open
            .iter()
            .map(|o| OpenView {
                seq: o.seq,
                ts_ms: o.ts_ms,
                age_ms: o.started.elapsed().as_millis() as u64,
                subsystem: o.subsystem,
                level: o.level,
                op: o.op.to_string(),
                thread: o.thread,
                fields: o.fields.clone(),
            })
            .collect()
    }

    fn stat_rows(&self) -> Vec<StatRow> {
        let map = self.stats.lock().unwrap_or_else(PoisonError::into_inner);
        let mut rows: Vec<StatRow> = map
            .iter()
            .filter_map(|((subsystem, op), c)| {
                let (count, failed, total_us, min_us, max_us) = c.totals();
                (count > 0).then(|| StatRow { subsystem: *subsystem, op: (*op).to_string(), count, failed, total_us, min_us, max_us })
            })
            .collect();
        rows.sort_by(|a, b| b.total_us.cmp(&a.total_us).then_with(|| a.op.cmp(&b.op)));
        rows
    }

    /// Write every file now, on this thread.
    pub fn flush(&self) {
        let mut st = self.lock();
        let rendered = self.render(&mut st);
        drop(st);
        self.put(rendered);
    }

    /// Mark an orderly end and write every file; the report then says "ended cleanly".
    pub fn finish(&self) {
        let mut st = self.lock();
        st.ended = Some(Ended::Clean);
        let rendered = self.render(&mut st);
        drop(st);
        self.put(rendered);
    }

    /// Writer-thread tick (every `FLUSH_EVERY_MS`): if dirty, render under the lock and write outside it.
    pub fn tick(&self) {
        if !self.dirty.swap(false, Ordering::AcqRel) {
            return;
        }
        let mut st = self.lock();
        let rendered = self.render(&mut st);
        drop(st);
        self.put(rendered);
    }

    /// The three files' bytes under a new generation. A file that fails to serialise counts as a failed write.
    fn render(&self, st: &mut State) -> Rendered {
        let t0 = Instant::now();
        st.generation = st.generation.saturating_add(1);
        st.last_flush = Some(Instant::now());
        let written_ms = unix_ms();
        let pid = self.run.pid;
        let mut files = Vec::with_capacity(3);
        let mut add = |kind: FileKind, bytes: serde_json::Result<Vec<u8>>| match bytes {
            Ok(b) => files.push((kind, b)),
            Err(_) => {
                self.write_failures.fetch_add(1, Ordering::Relaxed);
            }
        };
        let inflight = InflightFile {
            schema: SCHEMA,
            pid,
            started_ms: self.run.started_ms,
            written_ms,
            write_failures: self.write_failures.load(Ordering::Relaxed),
            panics_lost: self.panics_lost.load(Ordering::Relaxed),
            ended: st.ended,
            levels: self.levels(),
            open: self.open_views(st),
        };
        add(FileKind::Inflight, serde_json::to_vec(&inflight));
        let ring = RingFile { schema: SCHEMA, pid, written_ms, evicted: st.evicted, entries: st.ring.iter().cloned().collect() };
        add(FileKind::Ring, serde_json::to_vec(&ring));
        let stats = StatsFile { schema: SCHEMA, pid, written_ms, overhead: self.overhead(), stats: self.stat_rows() };
        add(FileKind::Stats, serde_json::to_vec(&stats));
        self.writer_ns.fetch_add(t0.elapsed().as_nanos() as u64, Ordering::Relaxed);
        Rendered { generation: st.generation, files }
    }

    /// Write rendered files, one writer at a time, never older than disk: a render that lost the race is dropped, so a
    /// critical write or final [`Diag::finish`] is never overwritten by an older tick.
    fn put(&self, rendered: Rendered) {
        let Some(dir) = &self.dir else { return };
        let t0 = Instant::now();
        let mut on_disk = self.io.lock().unwrap_or_else(PoisonError::into_inner);
        if rendered.generation <= *on_disk {
            return;
        }
        for (kind, bytes) in rendered.files {
            if write_atomic(dir, &kind.name(self.run), &bytes).is_err() {
                self.write_failures.fetch_add(1, Ordering::Relaxed);
            }
        }
        *on_disk = rendered.generation;
        drop(on_disk);
        self.writer_ns.fetch_add(t0.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }

    /// Panic hook: record if the state lock is free (poisoned is used as-is); otherwise count it lost rather than wait
    /// (the panicking thread may hold the lock).
    fn panic_event(&self, location: &str) {
        let mut st = match self.state.try_lock() {
            Ok(st) => st,
            Err(TryLockError::Poisoned(p)) => p.into_inner(),
            Err(TryLockError::WouldBlock) => {
                self.panics_lost.fetch_add(1, Ordering::Relaxed);
                self.mark_dirty();
                return;
            }
        };
        let e = self.event_entry(Level::Critical, Subsystem::App, "panic", vec![("location".into(), Val::text(location))]);
        self.push_ring(&mut st, e);
        self.after_change(st, Level::Critical);
    }
}

/// Write `name` in `dir` via a fresh temp file (never through a link or file left at that name) and rename into
/// place; remove the temp on failure.
fn write_atomic(dir: &Path, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = dir.join(format!("{name}.tmp"));
    match std::fs::remove_file(&tmp) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let result = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .and_then(|mut f| f.write_all(bytes))
        .and_then(|()| std::fs::rename(&tmp, dir.join(name)));
    if result.is_err() {
        // Best effort: the next write or prune removes it.
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Panic source file name (not path), line, column: `lib.rs:12:5`.
fn panic_location(file: &str, line: u32, column: u32) -> String {
    let name = file.rsplit(['/', '\\']).next().unwrap_or(file);
    format!("{name}:{line}:{column}")
}

/// Read a recorder file, refusing one over [`MAX_FILE_BYTES`].
fn read_capped(path: &Path) -> Result<Vec<u8>, &'static str> {
    let len = std::fs::metadata(path).map_err(|_| "unreadable")?.len();
    if len > MAX_FILE_BYTES {
        return Err("too large");
    }
    std::fs::read(path).map_err(|_| "unreadable")
}

/// Keep the newest [`KEEP_CLEAN`] clean and [`KEEP_UNCLEAN`] unclean processes (a hung process never ended, so it
/// stays however many clean runs follow); never `own`'s. Only files [`parse_name`] recognises are removed.
fn prune(dir: &Path, own: RunId) {
    let Ok(read) = std::fs::read_dir(dir) else { return };
    let mut runs: HashMap<RunId, Vec<PathBuf>> = HashMap::new();
    for entry in read.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some((_, run)) = parse_name(&name)
            && run != own
        {
            runs.entry(run).or_default().push(entry.path());
        }
    }
    let ended_clean = |run: RunId| {
        read_capped(&dir.join(FileKind::Inflight.name(run)))
            .ok()
            .and_then(|b| serde_json::from_slice::<InflightFile>(&b).ok())
            .is_some_and(|f| f.ended == Some(Ended::Clean))
    };
    let (mut clean, mut unclean): (Vec<RunId>, Vec<RunId>) = runs.keys().copied().partition(|r| ended_clean(*r));
    for (list, keep) in [(&mut clean, KEEP_CLEAN), (&mut unclean, KEEP_UNCLEAN)] {
        list.sort_by_key(|r| std::cmp::Reverse((r.started_ms, r.pid)));
        for run in list.iter().skip(keep) {
            for f in runs.get(run).into_iter().flatten() {
                // Best effort: the next process retries.
                let _ = std::fs::remove_file(f);
            }
        }
    }
}

/// A span in progress. Finish with [`Span::finish`] / [`Span::done`]; dropped otherwise it ends `Abandoned`
/// (`Panicked` while unwinding).
#[must_use = "a span records its outcome when finished or dropped; binding it to _ ends it at once"]
pub struct Span<'a> {
    diag: Option<&'a Diag>,
    seq: u64,
    subsystem: Subsystem,
    op: &'static str,
    level: Level,
    class: Class,
    /// `None` for a span recording nothing (no clock read: `Instant::now` panics on web).
    started: Option<Instant>,
    extra: Vec<(&'static str, Val)>,
    /// Earliest time (since recorder start) a [`Span::note`] from this handle passes on.
    note_next_ns: AtomicU64,
}

impl<'a> Span<'a> {
    /// A span recording nothing: what code gets when diagnostics are off or below threshold.
    pub fn none() -> Span<'a> {
        Span {
            diag: None,
            seq: 0,
            subsystem: Subsystem::App,
            op: "",
            level: Level::Trace,
            class: Class::Leaf,
            started: None,
            extra: Vec::new(),
            note_next_ns: AtomicU64::new(0),
        }
    }

    fn active(diag: &'a Diag, seq: u64, subsystem: Subsystem, op: &'static str, level: Level, class: Class, started: Instant) -> Span<'a> {
        Span { diag: Some(diag), seq, subsystem, op, level, class, started: Some(started), extra: Vec::new(), note_next_ns: AtomicU64::new(0) }
    }

    /// Whether this span is recorded.
    pub fn recording(&self) -> bool {
        self.diag.is_some()
    }
}

impl Span<'_> {
    /// Set a field kept in the ring entry at end (e.g. a final count; [`Span::note`] rate-limits to 50 ms, so the last
    /// noted value may not be the last).
    pub fn set(&mut self, key: &'static str, v: Val) {
        if self.diag.is_some() {
            match self.extra.iter_mut().find(|(k, _)| *k == key) {
                Some(slot) => slot.1 = v,
                None => self.extra.push((key, v)),
            }
        }
    }

    /// Set a field on this open top span from any thread (progress), shown in the in-flight file. Rate-limited to
    /// 50 ms per handle (files flush every 250 ms anyway), so per-item calls are cheap.
    pub fn note(&self, key: &'static str, v: Val) {
        if let (Some(d), Class::Top) = (self.diag, self.class) {
            let now = d.started.elapsed().as_nanos() as u64;
            if now < self.note_next_ns.load(Ordering::Relaxed) {
                return;
            }
            self.note_next_ns.store(now.saturating_add(NOTE_MIN_NS), Ordering::Relaxed);
            d.note_seq(self.seq, key, v);
        }
    }

    pub fn finish(mut self, outcome: Outcome) {
        self.end(outcome);
    }

    /// `Ok` or `Failed` from a `Result`, without consuming it.
    pub fn done<T, E>(self, result: &Result<T, E>) {
        self.finish(if result.is_ok() { Outcome::Ok } else { Outcome::Failed });
    }

    fn end(&mut self, outcome: Outcome) {
        if let Some(d) = self.diag.take() {
            let dur_us = self.started.map_or(0, |s| s.elapsed().as_micros() as u64);
            d.end(self, outcome, dur_us);
        }
    }
}

impl Drop for Span<'_> {
    fn drop(&mut self) {
        if self.diag.is_none() {
            return;
        }
        let outcome = if std::thread::panicking() { Outcome::Panicked } else { Outcome::Abandoned };
        self.end(outcome);
    }
}

/// Times one routine item as a leaf span ending `ok` on drop (`panicked` while unwinding): for a loop body with
/// `continue`s, where an item has no failure of its own.
#[must_use = "the timer measures until it is dropped; binding it to _ ends it at once"]
pub struct ItemTimer<'a>(Span<'a>);

impl Drop for ItemTimer<'_> {
    fn drop(&mut self) {
        let outcome = if std::thread::panicking() { Outcome::Panicked } else { Outcome::Ok };
        self.0.end(outcome);
    }
}

/// An [`ItemTimer`] at `trace` (one load when not recorded).
pub fn item_timer(subsystem: Subsystem, op: &'static str) -> ItemTimer<'static> {
    ItemTimer(span(subsystem, op, Class::Leaf, &[]))
}

/// Run `f` in a top span ending with `f`'s outcome: `Ok`, or `on_error(e)` (`Failed`, `Cancelled`). Every return path,
/// `?` included, ends the span with its real outcome.
pub fn traced<T, E>(
    level: Level,
    subsystem: Subsystem,
    op: &'static str,
    fields: &[(&'static str, Val)],
    on_error: impl FnOnce(&E) -> Outcome,
    f: impl FnOnce(&Span<'static>) -> Result<T, E>,
) -> Result<T, E> {
    end_traced(span_at(level, subsystem, op, Class::Top, fields), on_error, f)
}

fn end_traced<'a, T, E>(span: Span<'a>, on_error: impl FnOnce(&E) -> Outcome, f: impl FnOnce(&Span<'a>) -> Result<T, E>) -> Result<T, E> {
    let r = f(&span);
    let outcome = match &r {
        Ok(_) => Outcome::Ok,
        Err(e) => on_error(e),
    };
    span.finish(outcome);
    r
}

static GLOBAL: OnceLock<Diag> = OnceLock::new();

/// What [`start`] / [`start_from_env`] did; the host logs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartStatus {
    /// `<PREFIX>_DIAG` unset, empty, or recording nothing.
    Off,
    /// Recording into this folder.
    Started(PathBuf),
    /// No folder to write to (`<PREFIX>_DIAG_DIR` empty, or this run keeps no settings).
    NoFolder,
    /// The folder can't be created.
    FolderUnavailable(PathBuf, std::io::ErrorKind),
    /// A recorder already runs in this process.
    AlreadyRunning,
    /// Not on this platform (web: no clock, threads or files).
    Unsupported,
}

/// Start the process-wide recorder in `dir` (created if needed) with `config`: install the panic hook after the
/// existing one, start the writer thread, record a `start` event.
pub fn start(dir: PathBuf, config: &Config) -> StartStatus {
    if cfg!(target_arch = "wasm32") {
        return StartStatus::Unsupported;
    }
    if GLOBAL.get().is_some() {
        return StartStatus::AlreadyRunning;
    }
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return StartStatus::FolderUnavailable(dir, e.kind());
    }
    if GLOBAL.set(Diag::with_config(Some(dir.clone()), RING_CAP, config)).is_err() {
        return StartStatus::AlreadyRunning;
    }
    install_panic_hook();
    let writer = GLOBAL.get().is_some_and(|d| {
        let ok = std::thread::Builder::new().name("lcc-diag-writer".into()).spawn(writer_loop).is_ok();
        d.writer.store(ok, Ordering::Relaxed);
        ok
    });
    event_at(Level::Critical, Subsystem::App, "start", &[("pid", Val::U64(u64::from(std::process::id()))), ("writer_thread", Val::Bool(writer))]);
    StartStatus::Started(dir)
}

fn writer_loop() {
    loop {
        let Some(d) = GLOBAL.get() else { return };
        d.tick();
        std::thread::sleep(Duration::from_millis(d.flush_every_ms.max(10)));
    }
}

/// Resolve `<PREFIX>_DIAG` and `<PREFIX>_DIAG_DIR`: config, ignored entries, folder; or why nothing starts. `diag` is
/// the `<PREFIX>_DIAG` value, `dir_override` the `<PREFIX>_DIAG_DIR` value (empty: no folder), `default_dir` the
/// host's folder for this run (`None` when the run keeps no settings).
fn plan_start(
    diag: Option<&str>,
    dir_override: Option<&std::ffi::OsStr>,
    default_dir: Option<PathBuf>,
) -> Result<(Config, Vec<ConfigIssue>, PathBuf), StartStatus> {
    let value = diag.map(str::trim).filter(|v| !v.is_empty()).ok_or(StartStatus::Off)?;
    let (config, issues) = Config::parse(value);
    if !config.records_anything() {
        return Err(StartStatus::Off);
    }
    let dir = match dir_override {
        Some(d) if d.is_empty() => None,
        Some(d) => Some(PathBuf::from(d)),
        None => default_dir,
    };
    let dir = dir.ok_or(StartStatus::NoFolder)?;
    Ok((config, issues, dir))
}

/// [`start`] per `<PREFIX>_DIAG` (a [`Config`] string) into `<PREFIX>_DIAG_DIR` or else `default_dir` (the settings
/// folder's `diag/`; `None` for a run keeping no settings: `--memory`, `<PREFIX>_NO_PREFS`). Ignored entries are
/// counted in a `config_rejected` event. The host logs the returned status.
pub fn start_from_env(default_dir: Option<PathBuf>) -> StartStatus {
    let diag = lcc_brand::env("DIAG");
    let dir_override = lcc_brand::env_os("DIAG_DIR");
    let (config, issues, dir) = match plan_start(diag.as_deref(), dir_override.as_deref(), default_dir) {
        Ok(plan) => plan,
        Err(status) => return status,
    };
    let status = start(dir, &config);
    if matches!(status, StartStatus::Started(_))
        && let Some(first) = issues.first()
    {
        event_at(
            Level::Critical,
            Subsystem::App,
            "config_rejected",
            &[("entries", Val::U64(issues.len() as u64)), ("first_problem", Val::text(first.problem.as_str()))],
        );
    }
    status
}

/// Whether a call at `level` in `subsystem` would record now; false when off.
pub fn wants(subsystem: Subsystem, level: Level) -> bool {
    GLOBAL.get().is_some_and(|d| d.wants(subsystem, level))
}

pub fn span(subsystem: Subsystem, op: &'static str, class: Class, fields: &[(&'static str, Val)]) -> Span<'static> {
    span_at(class.default_level(), subsystem, op, class, fields)
}

pub fn span_at(level: Level, subsystem: Subsystem, op: &'static str, class: Class, fields: &[(&'static str, Val)]) -> Span<'static> {
    match GLOBAL.get() {
        Some(d) => d.span_at(level, subsystem, op, class, fields),
        None => Span::none(),
    }
}

pub fn event_at(level: Level, subsystem: Subsystem, op: &'static str, fields: &[(&'static str, Val)]) {
    if let Some(d) = GLOBAL.get() {
        d.event_at(level, subsystem, op, fields);
    }
}

pub fn snapshot(tail: usize) -> Option<Snapshot> {
    GLOBAL.get().map(|d| d.snapshot(tail))
}

/// Write every file now (no-op when off).
pub fn flush() {
    if let Some(d) = GLOBAL.get() {
        d.flush();
    }
}

/// Orderly end: mark it and write every file (no-op when off). Call on every orderly exit, including
/// `std::process::exit`.
pub fn finish() {
    if let Some(d) = GLOBAL.get() {
        d.finish();
    }
}

fn install_panic_hook() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            // Existing hooks first (stderr, panic log, log file).
            previous(info);
            if let Some(d) = GLOBAL.get() {
                let at = info.location().map_or_else(|| "unknown".to_string(), |l| panic_location(l.file(), l.line(), l.column()));
                d.panic_event(&at);
            }
        }));
    });
}

/// Whether process `pid` runs (`ps -p`; `None` if unaskable or `ps` fails).
pub fn is_running(pid: u32) -> Option<bool> {
    if !cfg!(unix) {
        return None;
    }
    let out = std::process::Command::new("ps").args(["-p", &pid.to_string(), "-o", "pid="]).output().ok()?;
    let listed = String::from_utf8_lossy(&out.stdout).trim() == pid.to_string();
    // `ps -p` exits 1 when the pid is absent; any other exit with nothing listed means `ps` failed.
    match (listed, out.status.code()) {
        (true, _) => Some(true),
        (false, Some(0 | 1)) => Some(false),
        _ => None,
    }
}

/// `text` with control chars as `?`, so a damaged or foreign file can't break report lines or drive the terminal.
fn printable(text: &str) -> String {
    text.chars().map(|c| if c.is_control() { '?' } else { c }).collect()
}

fn show_fields(fields: &[(String, Val)]) -> String {
    fields.iter().map(|(k, v)| format!("{}={}", printable(k), v.show())).collect::<Vec<_>>().join(" ")
}

fn show_us(us: u64) -> String {
    if us >= 1_000_000 {
        format!("{:.2} s", us as f64 / 1e6)
    } else if us >= 1000 {
        format!("{:.1} ms", us as f64 / 1e3)
    } else {
        format!("{us} µs")
    }
}

/// `all others critical, import trace, probe off`: effective thresholds with the commonest folded to "all others".
fn show_levels(levels: &[LevelRow]) -> String {
    let word = |l: Option<Level>| l.map_or("off", Level::as_str);
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for r in levels {
        match counts.iter_mut().find(|(w, _)| *w == word(r.level)) {
            Some(slot) => slot.1 += 1,
            None => counts.push((word(r.level), 1)),
        }
    }
    let common = counts.iter().max_by_key(|&&(w, n)| (n, std::cmp::Reverse(w))).map(|&(w, _)| w);
    let mut parts: Vec<String> = common.map(|w| format!("all others {w}")).into_iter().collect();
    parts.extend(levels.iter().filter(|r| Some(word(r.level)) != common).map(|r| format!("{} {}", r.subsystem.as_str(), word(r.level))));
    parts.join(", ")
}

/// Parse a recorder file, or say why not.
fn read_file<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, String> {
    let bytes = read_capped(path)?;
    match serde_json::from_slice::<T>(&bytes) {
        Ok(v) => Ok(v),
        Err(_) => {
            let schema = serde_json::from_slice::<serde_json::Value>(&bytes).ok().and_then(|v| v.get("schema").and_then(serde_json::Value::as_u64));
            Err(match schema {
                Some(s) if s != u64::from(SCHEMA) => format!("written by another version (format {s}; this one reads {SCHEMA})"),
                _ => "damaged".to_string(),
            })
        }
    }
}

/// Ring and stat rows the report prints per process.
const REPORT_ENTRIES: usize = 15;
const REPORT_STATS: usize = 10;

/// Text report for every process with files in `dir`, newest first: running/ended state, what was open, what ran
/// last, where time went, recorder cost. Unreadable files are named, not skipped.
pub fn report(dir: &Path) -> String {
    let read = match std::fs::read_dir(dir) {
        Ok(r) => r,
        Err(e) => return format!("can't read {}: {e}\n", dir.display()),
    };
    let mut runs: Vec<RunId> = Vec::new();
    for e in read.flatten() {
        if let Some((FileKind::Inflight, run)) = parse_name(&e.file_name().to_string_lossy())
            && e.file_name().to_string_lossy().ends_with(".json")
        {
            runs.push(run);
        }
    }
    runs.sort_by_key(|r| std::cmp::Reverse((r.started_ms, r.pid)));
    if runs.is_empty() {
        return format!("no diagnostics files in {}\n", dir.display());
    }
    let mut out = String::new();
    for run in runs {
        let name = FileKind::Inflight.name(run);
        let p = match read_file::<InflightFile>(&dir.join(&name)) {
            Ok(p) => p,
            Err(why) => {
                out.push_str(&format!("process {} (started {} ms): {name} is {why}\n", run.pid, run.started_ms));
                continue;
            }
        };
        let state = match (p.ended, is_running(p.pid)) {
            (Some(Ended::Clean), _) => "ended cleanly",
            (None, Some(true)) => "running (or hung)",
            (None, Some(false)) => "ended without a clean exit (killed, crashed, or hung and stopped)",
            (None, None) => "did not end cleanly; whether it is still running is unknown here",
        };
        out.push_str(&format!(
            "process {}: {state}; started {} ms, last written {} ms ago (clock difference to now)\n",
            p.pid,
            p.started_ms,
            unix_ms().saturating_sub(p.written_ms)
        ));
        if p.schema != SCHEMA {
            out.push_str(&format!("  written in format {}; this report reads {SCHEMA}\n", p.schema));
        }
        out.push_str(&format!("  levels: {}\n", show_levels(&p.levels)));
        if p.write_failures > 0 {
            out.push_str(&format!("  {} diagnostics writes failed\n", p.write_failures));
        }
        if p.panics_lost > 0 {
            out.push_str(&format!("  {} panics could not be recorded (the recorder was busy)\n", p.panics_lost));
        }
        if p.open.is_empty() {
            out.push_str("  nothing was in flight\n");
        }
        for o in &p.open {
            out.push_str(&format!(
                "  IN FLIGHT {}:{} ({}) thread {} open {} at last write  {}\n",
                o.subsystem.as_str(),
                printable(&o.op),
                o.level.as_str(),
                o.thread,
                show_us(o.age_ms.saturating_mul(1000)),
                show_fields(&o.fields)
            ));
        }
        match read_file::<RingFile>(&dir.join(FileKind::Ring.name(run))) {
            Ok(r) => {
                let shown = r.entries.len().min(REPORT_ENTRIES);
                let hidden = r.entries.len().saturating_sub(shown);
                out.push_str("  last entries (oldest first):\n");
                if hidden > 0 || r.evicted > 0 {
                    out.push_str(&format!("    ({hidden} earlier entries not shown; {} pushed out of the full ring)\n", r.evicted));
                }
                for e in r.entries.iter().skip(hidden) {
                    let what = match e.kind {
                        Kind::Span => format!("{} in {}", e.outcome.map_or("?", Outcome::as_str), show_us(e.dur_us.unwrap_or(0))),
                        Kind::Event => "event".to_string(),
                    };
                    out.push_str(&format!("    {}:{} {what}  {}\n", e.subsystem.as_str(), printable(&e.op), show_fields(&e.fields)));
                }
            }
            Err(why) => out.push_str(&format!("  ring file {why}\n")),
        }
        match read_file::<StatsFile>(&dir.join(FileKind::Stats.name(run))) {
            Ok(s) => {
                if !s.stats.is_empty() {
                    out.push_str("  where the time went (leaf spans):\n");
                }
                for r in s.stats.iter().take(REPORT_STATS) {
                    out.push_str(&format!(
                        "    {}:{}  {} calls ({} not ok), total {}, mean {}, min {}, max {}\n",
                        r.subsystem.as_str(),
                        printable(&r.op),
                        r.count,
                        r.failed,
                        show_us(r.total_us),
                        show_us(r.total_us / r.count.max(1)),
                        show_us(if r.min_us == u64::MAX { 0 } else { r.min_us }),
                        show_us(r.max_us)
                    ));
                }
                let more = s.stats.len().saturating_sub(REPORT_STATS);
                if more > 0 {
                    out.push_str(&format!("    ({more} more names not shown)\n"));
                }
                let o = &s.overhead;
                if o.calls > 0 {
                    let share = o.recorder_ns as f64 / (o.uptime_ms.max(1) as f64 * 1e6) * 100.0;
                    out.push_str(&format!(
                        "  the recorder's own cost: {} recorded steps, events and notes took {} on the working threads (about {share:.3}% of one core over {}); rendering and writing {}\n",
                        o.calls,
                        show_us(o.recorder_ns / 1000),
                        show_us(o.uptime_ms.saturating_mul(1000)),
                        show_us(o.writer_ns / 1000)
                    ));
                }
            }
            Err(why) => out.push_str(&format!("  stats file {why}\n")),
        }
    }
    out
}

#[cfg(test)]
mod tests;
