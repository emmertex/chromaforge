//! How hard the system is pressed for memory.
//!
//! A [`Trust::Trusted`] reading scales what is left of the memory pool when a job is granted its budget (the engine's
//! `grant` takes half of the room at warn and a quarter at critical) and pauses a running job at critical; stopping
//! one is off, by decision (the engine's `CRITICAL_STOPS_JOB`). An [`Trust::Advisory`] reading is only shown. The pool
//! itself is sized from the total, never from this.
//! Unknown is `None`, never a guess; [`try_pressure`] says which kind of unknown it is ([`Unmeasured`]), so a caller
//! can tell "not measured" from "normal".
//!
//! - **macOS:** the memory-pressure dispatch source, which calls back when the level changes. Apple doesn't support
//!   reading the level by `sysctl`; it is read so only for the level at start-up, and to let go of a warning that no
//!   later event took back.
//! - **Linux:** `some avg10` of the pressure-stall file, the process's own cgroup's under a memory limit.
//! - Elsewhere: unknown.
//!
//! Only one reading is trusted: the process's own cgroup v2 file under a memory limit ([`trust_of_linux_file`]). Every
//! other reading is [`Trust::Advisory`]; each constant says what was measured.

#[cfg(any(target_os = "macos", test))]
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Pressure {
    Normal,
    Warn,
    Critical,
}

/// How far a reading may be acted on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trust {
    /// Measured on this kind of system: may shrink a job's budget and pause it at critical (stopping it is a policy
    /// the engine keeps off).
    Trusted,
    /// May only be shown.
    Advisory,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PressureReading {
    pub level: Pressure,
    pub trust: Trust,
}

/// Start listening for pressure events, so that a level is already known when first asked. Only macOS has events to
/// listen for; [`pressure`] starts it too.
pub fn watch_pressure() {
    #[cfg(target_os = "macos")]
    let _ = macos::watching();
}

/// Why there is no pressure reading. Only a reading says "normal": every one of these is "not measured", and the
/// safeguard that scales a budget by pressure is then off, so a caller that cares logs the reason once (or shows it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unmeasured {
    /// This platform has no pressure source at all.
    NoSource,
    /// macOS: the dispatch source could not be created.
    SourceNotStarted,
    /// macOS: the source is listening, but neither the start-up read nor an event has given a level yet.
    NoLevelYet,
    /// Linux: no pressure file applies (a memory limit that is a cgroup v1 one has none, and no cgroup was found).
    NoFile,
    /// Linux: the file could not be opened or read (it is not there: the kernel was built or booted without
    /// pressure-stall information, or the cgroup has no `memory.pressure`; or it vanished).
    Unreadable,
    /// Linux: the file was read, but holds no `some avg10=` figure from 0 to 100 (a format this code does not know).
    Unparseable,
}

/// The system's memory pressure now; `None` where it can't be told (see [`try_pressure`] for why).
pub fn pressure() -> Option<PressureReading> {
    try_pressure().ok()
}

/// [`pressure`] with the reason there is none. Reading it is as cheap as `pressure`; nothing here treats the absence
/// as normal.
pub fn try_pressure() -> Result<PressureReading, Unmeasured> {
    level_now().map(|(level, trust)| PressureReading { level, trust })
}

/// How far the macOS dispatch source may be acted on: **not at all, by decision (2026-12-17)**. Measured on a 16 GB
/// M4 mini (macOS 26.7.1): the events are truthful but late. With the level held at warn by `memory_pressure`, a
/// listener was told 107 s after it began (the kernel first kills idle processes, about 100 of them) and was told it
/// had ended 10 s after. A 4 GiB cache plus an 8 GiB render, which is what an approved print job beside full caches
/// is, never made the system send anything. A job shorter than about two minutes is over before the event. Not
/// measured: critical, a 128 GB Mac, the real renderer.
pub const MACOS_TRUST: Trust = Trust::Advisory;

/// How far a Linux stall file may be acted on. Only the process's own cgroup v2 file, which exists only where a
/// memory limit applies, is trusted; the system's `/proc/pressure/memory` stays advisory (it is not measured on a
/// desktop, where file-cache refaults of an unrelated program count as stalls, and no limit is there to protect).
///
/// Measured 2026-12-17 in a 2 GiB cgroup v2 container (kernel 6.12.54, no swap, a Docker Desktop VM; not a
/// desktop; the refaults came from the host's cache, so cheap):
/// - idle, 1 GiB then 1.5 GiB held and touched, with clean file cache filling the rest of the limit: `some avg10`
///   0.00 throughout (a full cache does not read as pressure);
/// - 1.5 GiB held and a 1.5 GiB file read in a loop (68 million refaults in 40 s): 3.3 after 4 s, over 10 after
///   about 8 s, 15.3 at 20 s; with 1.9 GiB held, 21.8 at its highest; back under 10 four seconds after the release,
///   under 5 after 15 s;
/// - memory held until the kernel killed the process: 0.00 until the kill, the whole way. A job that only grows
///   gets no warning from this file; the limit's own headroom is what protects it;
/// - the same with 1 GiB of swap allowed: 27 and then 41 four to seven seconds before the kill.
///
/// So a warning is a real stall, never a full cache; it comes tens of seconds after a stall starts and a critical
/// level comes only moments before a kill. Both fit what they are used for (the next claim's budget is shrunk and a
/// running job pauses at critical; nothing is stopped, see `CRITICAL_STOPS_JOB`).
#[cfg(any(target_os = "linux", test))]
pub const fn trust_of_linux_file(own_cgroup: bool) -> Trust {
    if own_cgroup { Trust::Trusted } else { Trust::Advisory }
}

#[cfg(target_os = "macos")]
fn level_now() -> Result<(Pressure, Trust), Unmeasured> {
    let level = level_of_store(macos::watching(), &macos::STORED, macos::now_ms(), macos::seed)?;
    Ok((level, MACOS_TRUST))
}

/// The level the macOS store stands for: unmeasured while the source is not listening, and while no level has been
/// learned (from the start-up read or an event): not a guess of normal.
#[cfg(any(target_os = "macos", test))]
fn level_of_store(watching: bool, stored: &Stored, now_ms: u64, seed: impl FnOnce() -> Option<Pressure>) -> Result<Pressure, Unmeasured> {
    if !watching {
        return Err(Unmeasured::SourceNotStarted);
    }
    stored.read(now_ms, seed).ok_or(Unmeasured::NoLevelYet)
}

#[cfg(target_os = "linux")]
fn level_now() -> Result<(Pressure, Trust), Unmeasured> {
    reading_of_file(crate::limits::pressure_file())
}

/// What a pressure-stall file (or the lack of one) stands for.
#[cfg(any(target_os = "linux", test))]
fn reading_of_file(file: Option<crate::limits::PressureFile>) -> Result<(Pressure, Trust), Unmeasured> {
    let file = file.ok_or(Unmeasured::NoFile)?;
    let text = crate::limits::read_capped(&file.path, crate::limits::READ_CAP).ok_or(Unmeasured::Unreadable)?;
    reading_of_stall_file(&text.text, file.own_cgroup)
}

/// What a pressure-stall file's text and whose file it is stand for.
#[cfg(any(target_os = "linux", test))]
fn reading_of_stall_file(text: &str, own_cgroup: bool) -> Result<(Pressure, Trust), Unmeasured> {
    parse_psi(text).map(|v| (level_from_psi(v), trust_of_linux_file(own_cgroup))).ok_or(Unmeasured::Unparseable)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn level_now() -> Result<(Pressure, Trust), Unmeasured> {
    Err(Unmeasured::NoSource)
}

/// `some avg10` of a pressure-stall file: the percentage of the last ten seconds in which some task waited for memory.
/// `None` without such a line, or for anything but a number from 0 to 100. With two `some` lines the first counts.
pub fn parse_psi(text: &str) -> Option<f64> {
    let line = text.lines().find(|l| l.split_whitespace().next() == Some("some"))?;
    let value: f64 = line.split_whitespace().find_map(|w| w.strip_prefix("avg10="))?.parse().ok()?;
    // (`nan` and `inf` parse as numbers: the range refuses both)
    (0.0..=100.0).contains(&value).then_some(value)
}

/// The level a stall percentage stands for. Warn at 10 and critical at 40 stand as set before measuring: the
/// measurements under [`trust_of_linux_file`] put sustained real stalls at 15 to 22 (warn), and 40 only just before a
/// kill (critical). The thresholds are the same for the system's file; there they are unmeasured.
pub fn level_from_psi(avg10: f64) -> Pressure {
    const WARN: f64 = 10.0;
    const CRITICAL: f64 = 40.0;
    if avg10 >= CRITICAL {
        Pressure::Critical
    } else if avg10 >= WARN {
        Pressure::Warn
    } else {
        Pressure::Normal
    }
}

/// The level a macOS event's flags stand for: the highest of normal (1), warn (2) and critical (4) set; `None` when
/// none of the three is.
pub fn level_from_mask(mask: u64) -> Option<Pressure> {
    if mask & 4 != 0 {
        Some(Pressure::Critical)
    } else if mask & 2 != 0 {
        Some(Pressure::Warn)
    } else if mask & 1 != 0 {
        Some(Pressure::Normal)
    } else {
        None
    }
}

/// The level `kern.memorystatus_vm_pressure_level` stands for: 1, 2 or 4, anything else unknown.
pub fn seed_level(value: i32) -> Option<Pressure> {
    match value {
        1 => Some(Pressure::Normal),
        2 => Some(Pressure::Warn),
        4 => Some(Pressure::Critical),
        _ => None,
    }
}

/// How long a warning or critical level stands before it is checked again: macOS may not send the event that takes it
/// back.
#[cfg(any(target_os = "macos", test))]
const STALE_MS: u64 = 60_000;

/// The last level and when it was set, in one word so that an event and a reader never see half of each other: two
/// bits of level (the fourth value: none learned yet), the rest milliseconds since the process's first reading.
#[cfg(any(target_os = "macos", test))]
struct Stored(AtomicU64);

#[cfg(any(target_os = "macos", test))]
impl Stored {
    /// A store that already knows the level is normal.
    #[cfg(test)]
    const fn normal() -> Self {
        Self(AtomicU64::new(0))
    }

    /// A store that has learned no level yet: [`Stored::read`] says `None` until one is set.
    #[cfg(any(target_os = "macos", test))]
    const fn unset() -> Self {
        Self(AtomicU64::new(Self::UNSET))
    }

    /// The level bits of a store that has learned nothing.
    const UNSET: u64 = 3;

    fn pack(level: Pressure, ms: u64) -> u64 {
        let code = match level {
            Pressure::Normal => 0,
            Pressure::Warn => 1,
            Pressure::Critical => 2,
        };
        (ms.min(u64::MAX >> 2) << 2) | code
    }

    fn unpack(word: u64) -> (Option<Pressure>, u64) {
        let level = match word & 3 {
            0 => Some(Pressure::Normal),
            1 => Some(Pressure::Warn),
            2 => Some(Pressure::Critical),
            _ => None,
        };
        (level, word >> 2)
    }

    fn set(&self, level: Pressure, now_ms: u64) {
        self.0.store(Self::pack(level, now_ms), Ordering::SeqCst);
    }

    /// The level at `now_ms`; `None` while none has been learned. A warning or critical level older than
    /// [`STALE_MS`] is checked with `seed`: it stays, as if just set, if the system still says pressed, and becomes
    /// normal otherwise. An event that arrives meanwhile wins.
    fn read(&self, now_ms: u64, seed: impl FnOnce() -> Option<Pressure>) -> Option<Pressure> {
        let old = self.0.load(Ordering::SeqCst);
        let (level, set_at) = Self::unpack(old);
        let level = level?;
        if level == Pressure::Normal || now_ms.saturating_sub(set_at) <= STALE_MS {
            return Some(level);
        }
        let kept = match seed() {
            Some(Pressure::Warn | Pressure::Critical) => level,
            Some(Pressure::Normal) | None => Pressure::Normal,
        };
        match self.0.compare_exchange(old, Self::pack(kept, now_ms), Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => Some(kept),
            Err(newer) => Self::unpack(newer).0,
        }
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos {
    use std::ffi::{c_char, c_int, c_void};
    use std::sync::OnceLock;
    use std::time::Instant;

    use super::{Pressure, Stored, level_from_mask, seed_level};

    /// `DISPATCH_MEMORYPRESSURE_NORMAL | _WARN | _CRITICAL` (dispatch/source.h).
    const ALL_LEVELS: usize = 0x1 | 0x2 | 0x4;

    pub static STORED: Stored = Stored::unset();

    unsafe extern "C" {
        /// `DISPATCH_SOURCE_TYPE_MEMORYPRESSURE` is this symbol's address; its contents are never read.
        static _dispatch_source_type_memorypressure: u8;
        fn dispatch_queue_create(label: *const c_char, attr: *const c_void) -> *mut c_void;
        fn dispatch_source_create(kind: *const c_void, handle: usize, mask: usize, queue: *mut c_void) -> *mut c_void;
        fn dispatch_source_set_event_handler_f(source: *mut c_void, handler: extern "C" fn(*mut c_void));
        fn dispatch_set_context(object: *mut c_void, context: *mut c_void);
        fn dispatch_source_get_data(source: *mut c_void) -> usize;
        fn dispatch_resume(object: *mut c_void);
        fn sysctlbyname(name: *const c_char, old: *mut c_void, old_len: *mut usize, new: *mut c_void, new_len: usize) -> c_int;
    }

    pub fn now_ms() -> u64 {
        static ORIGIN: OnceLock<Instant> = OnceLock::new();
        u64::try_from(ORIGIN.get_or_init(Instant::now).elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// The level the system reports now, for the start and for a stale warning.
    pub fn seed() -> Option<Pressure> {
        let mut value: c_int = 0;
        let mut len = std::mem::size_of::<c_int>();
        // SAFETY: the name is a NUL-terminated literal; `value` and `len` are live locals, `len` holds `value`'s
        // size so the call writes no further, and no new value is passed (null, 0).
        let failed =
            unsafe { sysctlbyname(c"kern.memorystatus_vm_pressure_level".as_ptr(), (&raw mut value).cast(), &mut len, std::ptr::null_mut(), 0) };
        if failed != 0 || len != std::mem::size_of::<c_int>() {
            return None;
        }
        seed_level(value)
    }

    extern "C" fn on_event(source: *mut c_void) {
        // SAFETY: the context of this handler is the source itself (set below), which is never released.
        let mask = unsafe { dispatch_source_get_data(source) };
        if let Some(level) = level_from_mask(mask as u64) {
            STORED.set(level, now_ms());
        }
    }

    /// Whether events are being listened for; the first call starts it. The queue and the source live as long as the
    /// process.
    pub fn watching() -> bool {
        static WATCHING: OnceLock<bool> = OnceLock::new();
        *WATCHING.get_or_init(|| {
            // SAFETY: the label is a NUL-terminated literal and a null attribute asks for a serial queue. The type
            // is the address libdispatch names the source by. The source and queue are checked for null and never
            // released, so the handler's context stays valid; `on_event` has the signature of a
            // `dispatch_function_t`, and everything is set before the source is resumed.
            unsafe {
                let queue = dispatch_queue_create(c"sysmem.pressure".as_ptr(), std::ptr::null());
                if queue.is_null() {
                    return false;
                }
                let kind = (&raw const _dispatch_source_type_memorypressure).cast::<c_void>();
                let source = dispatch_source_create(kind, 0, ALL_LEVELS, queue);
                if source.is_null() {
                    return false;
                }
                dispatch_set_context(source, source);
                dispatch_source_set_event_handler_f(source, on_event);
                // (registering may not report the level there already is)
                if let Some(level) = seed() {
                    STORED.set(level, now_ms());
                }
                dispatch_resume(source);
            }
            true
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stall_file_gives_a_percentage_or_nothing() {
        let file = |avg10: &str| format!("some avg10={avg10} avg60=0.00 avg300=0.00 total=0\nfull avg10=99.00 avg60=0.00 avg300=0.00 total=0\n");
        for (text, value) in [("0.00", 0.0), ("9.99", 9.99), ("100.00", 100.0)] {
            assert_eq!(parse_psi(&file(text)), Some(value), "{text}");
        }
        for text in ["100.01", "-0.01", "nan", "inf", "-inf", "1e999", "", "x"] {
            assert_eq!(parse_psi(&file(text)), None, "{text:?}");
        }
        assert_eq!(parse_psi("some avg10=1.00\nsome avg10=50.00\n"), Some(1.0), "the first `some` line");
        for text in ["", "full avg10=5.00", "somewhat avg10=5.00", "some avg60=5.00", "some avg100=5.00"] {
            assert_eq!(parse_psi(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_stall_percentage_stands_for_a_level() {
        for (avg10, level) in
            [(0.0, Pressure::Normal), (9.99, Pressure::Normal), (10.0, Pressure::Warn), (39.99, Pressure::Warn), (40.0, Pressure::Critical)]
        {
            assert_eq!(level_from_psi(avg10), level, "{avg10}");
        }
    }

    #[test]
    fn event_flags_and_the_reported_level() {
        use Pressure::{Critical, Normal, Warn};
        let expected =
            [(0, None), (1, Some(Normal)), (2, Some(Warn)), (3, Some(Warn)), (4, Some(Critical)), (5, Some(Critical)), (6, Some(Critical))];
        for (mask, level) in expected.into_iter().chain([(7, Some(Critical)), (8, None), (10, Some(Warn)), (12, Some(Critical))]) {
            assert_eq!(level_from_mask(mask), level, "{mask}");
        }
        assert_eq!([1, 2, 4].map(seed_level), [Some(Normal), Some(Warn), Some(Critical)]);
        for bad in [0, 3, 5, 8, -1, i32::MAX] {
            assert_eq!(seed_level(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_warning_is_checked_again_after_a_minute() {
        let stored = Stored::normal();
        let unasked = || panic!("not stale");
        assert_eq!(stored.read(u64::MAX, unasked), Some(Pressure::Normal), "normal is never stale");
        stored.set(Pressure::Critical, 1_000);
        assert_eq!(stored.read(60_999, unasked), Some(Pressure::Critical), "59.999 s");
        assert_eq!(stored.read(61_000, unasked), Some(Pressure::Critical), "60 s");
        // still pressed: it stays, and is not asked about again for another minute
        assert_eq!(stored.read(61_001, || Some(Pressure::Warn)), Some(Pressure::Critical));
        assert_eq!(stored.read(121_001, unasked), Some(Pressure::Critical));
        assert_eq!(stored.read(121_002, || Some(Pressure::Normal)), Some(Pressure::Normal));
        assert_eq!(stored.read(u64::MAX, unasked), Some(Pressure::Normal));
        stored.set(Pressure::Warn, 0);
        assert_eq!(stored.read(60_001, || None), Some(Pressure::Normal), "a level that can't be checked is let go");
    }

    #[test]
    fn an_event_during_the_check_wins() {
        let stored = Stored::normal();
        stored.set(Pressure::Warn, 0);
        let level = stored.read(100_000, || {
            stored.set(Pressure::Critical, 100_000);
            Some(Pressure::Normal)
        });
        assert_eq!(level, Some(Pressure::Critical));
    }

    /// Where the start-up read failed no level is known: that is `None`, not a guess of normal. The first event (or
    /// read) that does know sets it.
    #[test]
    fn a_store_that_has_learned_nothing_is_unknown() {
        let unasked = || panic!("nothing to check");
        let stored = Stored::unset();
        assert_eq!(stored.read(0, unasked), None);
        assert_eq!(stored.read(u64::MAX, unasked), None, "it does not age into normal");
        stored.set(Pressure::Normal, 5);
        assert_eq!(stored.read(5, unasked), Some(Pressure::Normal));
        // a store that knows normal is not unknown
        assert_eq!(Stored::normal().read(0, unasked), Some(Pressure::Normal));
    }

    #[test]
    fn a_stored_word_keeps_every_level_and_saturates_a_huge_time() {
        for level in [Pressure::Normal, Pressure::Warn, Pressure::Critical] {
            assert_eq!(Stored::unpack(Stored::pack(level, 121_002)), (Some(level), 121_002), "{level:?}");
        }
        // past 62 bits the time saturates; it must not wrap round to 0 (which would look just set)
        let (level, ms) = Stored::unpack(Stored::pack(Pressure::Warn, 1 << 62));
        assert_eq!(level, Some(Pressure::Warn));
        assert_eq!(ms, (1 << 62) - 1);
        assert_eq!(Stored::unpack(Stored::pack(Pressure::Critical, u64::MAX)), (Some(Pressure::Critical), u64::MAX >> 2));
    }

    /// A stall file's reading carries whose file it is: only the process's own cgroup's is trusted.
    #[test]
    fn a_stall_file_reading_carries_its_trust() {
        let warn = "some avg10=12.00 avg60=0.00 avg300=0.00 total=0\n";
        assert_eq!(reading_of_stall_file(warn, true), Ok((Pressure::Warn, Trust::Trusted)));
        assert_eq!(reading_of_stall_file(warn, false), Ok((Pressure::Warn, Trust::Advisory)));
        assert_eq!(reading_of_stall_file("some avg10=3.00\n", true), Ok((Pressure::Normal, Trust::Trusted)));
        assert_eq!(reading_of_stall_file("some avg10=40.00\n", false), Ok((Pressure::Critical, Trust::Advisory)));
    }

    /// A scratch file removed on drop.
    struct Scratch(std::path::PathBuf);

    impl Scratch {
        fn with(name: &str, text: Option<&str>) -> Scratch {
            let path = std::env::temp_dir().join(format!("lcc-sysmem-pressure-{}-{name}", std::process::id()));
            let _ = std::fs::remove_file(&path);
            if let Some(text) = text {
                std::fs::write(&path, text).expect("a scratch file");
            }
            Scratch(path)
        }

        fn file(&self, own_cgroup: bool) -> Option<crate::limits::PressureFile> {
            Some(crate::limits::PressureFile { path: self.0.clone(), own_cgroup })
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    /// Every way a Linux reading can be missing says which way it was, and none of them is a level: the consumer
    /// must not be able to read "not measured" as "normal".
    #[test]
    fn a_missing_stall_reading_says_why_it_is_missing() {
        // no file applies (a cgroup v1 limit has none)
        assert_eq!(reading_of_file(None), Err(Unmeasured::NoFile));
        // the file is not there (pressure-stall information off in the kernel, a cgroup without `memory.pressure`)
        let gone = Scratch::with("gone", None);
        assert_eq!(reading_of_file(gone.file(true)), Err(Unmeasured::Unreadable));
        // a folder where the file should be cannot be read as text either
        let folder = std::env::temp_dir();
        assert_eq!(reading_of_file(Some(crate::limits::PressureFile { path: folder, own_cgroup: true })), Err(Unmeasured::Unreadable));
        // the file is there but is not the format this code knows: no `some` line, no `avg10=`, not a number, out of range
        for (i, text) in ["", "full avg10=5.00\n", "some avg60=5.00\n", "some avg10=lots\n", "some avg10=101.00\n"].into_iter().enumerate() {
            let bad = Scratch::with(&format!("bad{i}"), Some(text));
            assert_eq!(reading_of_file(bad.file(true)), Err(Unmeasured::Unparseable), "{text:?}");
        }
        // and a good file is a reading, with its trust
        let good = Scratch::with("good", Some("some avg10=12.00 avg60=0.00 avg300=0.00 total=0\n"));
        assert_eq!(reading_of_file(good.file(true)), Ok((Pressure::Warn, Trust::Trusted)));
        assert_eq!(reading_of_file(good.file(false)), Ok((Pressure::Warn, Trust::Advisory)));
    }

    /// The macOS reading: not listening and nothing learned are each their own "unmeasured", and only a learned level
    /// is a reading (a store that guessed normal would hide the first two).
    #[test]
    fn a_store_gives_a_level_only_when_it_is_listening_and_has_learned_one() {
        let unasked = || panic!("nothing to check");
        let blank = Stored::unset();
        assert_eq!(level_of_store(false, &blank, 0, unasked), Err(Unmeasured::SourceNotStarted));
        assert_eq!(level_of_store(true, &blank, 0, unasked), Err(Unmeasured::NoLevelYet));
        let learned = Stored::unset();
        learned.set(Pressure::Warn, 10);
        assert_eq!(level_of_store(true, &learned, 10, unasked), Ok(Pressure::Warn));
        // not listening wins over a level that is there: the source is the thing that is missing
        assert_eq!(level_of_store(false, &learned, 10, unasked), Err(Unmeasured::SourceNotStarted));
        // a store that was set to normal on purpose is a reading
        assert_eq!(level_of_store(true, &Stored::normal(), 0, unasked), Ok(Pressure::Normal));
    }

    #[test]
    fn only_a_limited_cgroups_own_file_is_trusted() {
        assert_eq!(trust_of_linux_file(true), Trust::Trusted);
        assert_eq!(trust_of_linux_file(false), Trust::Advisory, "the system's file");
    }

    /// The decision of 2026-12-17: macOS events come about two minutes late, so they are only ever shown. A change
    /// to `Trusted` needs the measurements the decision asks for, not just this line.
    #[test]
    fn a_mac_reading_is_never_acted_on() {
        assert_ne!(MACOS_TRUST, Trust::Trusted);
    }

    /// Lines read from the 2 GiB container on 2026-12-17 (`tools/x3-pressure` in the lab repo): a full clean cache,
    /// the first seconds of a refault storm, a sustained one, and the last sample before the kernel killed a process
    /// that had swap to use.
    #[test]
    fn the_levels_of_the_measured_stalls() {
        let file = |avg10: &str, full: &str| {
            format!("some avg10={avg10} avg60=0.61 avg300=0.00 total=8392\nfull avg10={full} avg60=0.61 avg300=0.00 total=8392\n")
        };
        for (some, full, level) in [
            ("0.00", "0.00", Pressure::Normal),
            ("3.27", "3.27", Pressure::Normal),
            ("11.79", "11.79", Pressure::Warn),
            ("21.78", "21.78", Pressure::Warn),
            ("27.23", "27.05", Pressure::Warn),
            ("41.46", "41.34", Pressure::Critical),
        ] {
            let value = parse_psi(&file(some, full)).expect("a number");
            assert_eq!(level_from_psi(value), level, "{some}");
        }
    }

    /// The wiring, not just the store: the real macOS store starts with no level learned, so before the source has
    /// been started the answer is "unmeasured", never a guessed normal; once started, the start-up read fills it and
    /// the reading is advisory. This test is the only one in this binary that starts the source, so what it sees
    /// first is the store as it was built.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_mac_has_no_level_until_it_has_learned_one_and_then_a_reading() {
        let unasked = || panic!("nothing to check");
        assert_eq!(macos::STORED.read(0, unasked), None, "the store the source writes to starts with no level");
        watch_pressure();
        assert!(macos::watching(), "the source is created");
        // (the level itself is the host's; whether the system answers the start-up read is the host's too)
        if macos::seed().is_some() {
            let reading = try_pressure().expect("a level was learned at start-up");
            assert_eq!(reading.trust, MACOS_TRUST);
            assert!(pressure().is_some());
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    #[test]
    fn elsewhere_there_is_no_reading() {
        watch_pressure();
        assert_eq!(pressure(), None);
    }
}
