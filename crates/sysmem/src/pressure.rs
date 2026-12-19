//! How hard the system is pressed for memory.
//!
//! A reading only ever holds a job back or warns about it: budgets are sized from the total, never from this.
//! Unknown is `None`, never a guess.
//!
//! - **macOS:** the memory-pressure dispatch source, which calls back when the level changes. Apple doesn't support
//!   reading the level by `sysctl`; it is read so only for the level at start-up, and to let go of a warning that no
//!   later event took back.
//! - **Linux:** `some avg10` of the pressure-stall file, the process's own cgroup's under a memory limit.
//! - Elsewhere: unknown.
//!
//! No platform's reading is trusted yet: each is [`Trust::Advisory`] until measured under load.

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
    /// Measured on this kind of system: may shrink a job's budget or stop it.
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

/// The system's memory pressure now; `None` where it can't be told.
pub fn pressure() -> Option<PressureReading> {
    level_now().map(|level| PressureReading { level, trust: Trust::Advisory })
}

#[cfg(target_os = "macos")]
fn level_now() -> Option<Pressure> {
    macos::watching().then(|| macos::STORED.read(macos::now_ms(), macos::seed))
}

#[cfg(target_os = "linux")]
fn level_now() -> Option<Pressure> {
    let file = crate::limits::pressure_file()?;
    let text = crate::limits::read_capped(&file, crate::limits::READ_CAP)?;
    parse_psi(&text.text).map(level_from_psi)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn level_now() -> Option<Pressure> {
    None
}

/// `some avg10` of a pressure-stall file: the percentage of the last ten seconds in which some task waited for memory.
/// `None` without such a line, or for anything but a number from 0 to 100. With two `some` lines the first counts.
pub fn parse_psi(text: &str) -> Option<f64> {
    let line = text.lines().find(|l| l.split_whitespace().next() == Some("some"))?;
    let value: f64 = line.split_whitespace().find_map(|w| w.strip_prefix("avg10="))?.parse().ok()?;
    // (`nan` and `inf` parse as numbers: the range refuses both)
    (0.0..=100.0).contains(&value).then_some(value)
}

/// The level a stall percentage stands for. The thresholds are provisional until measured.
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
/// bits of level, the rest milliseconds since the process's first reading.
#[cfg(any(target_os = "macos", test))]
struct Stored(AtomicU64);

#[cfg(any(target_os = "macos", test))]
impl Stored {
    const fn normal() -> Self {
        Self(AtomicU64::new(0))
    }

    fn pack(level: Pressure, ms: u64) -> u64 {
        let code = match level {
            Pressure::Normal => 0,
            Pressure::Warn => 1,
            Pressure::Critical => 2,
        };
        (ms.min(u64::MAX >> 2) << 2) | code
    }

    fn unpack(word: u64) -> (Pressure, u64) {
        let level = match word & 3 {
            1 => Pressure::Warn,
            2 => Pressure::Critical,
            _ => Pressure::Normal,
        };
        (level, word >> 2)
    }

    fn set(&self, level: Pressure, now_ms: u64) {
        self.0.store(Self::pack(level, now_ms), Ordering::SeqCst);
    }

    /// The level at `now_ms`. A warning or critical level older than [`STALE_MS`] is checked with `seed`: it stays,
    /// as if just set, if the system still says pressed, and becomes normal otherwise. An event that arrives
    /// meanwhile wins.
    fn read(&self, now_ms: u64, seed: impl FnOnce() -> Option<Pressure>) -> Pressure {
        let old = self.0.load(Ordering::SeqCst);
        let (level, set_at) = Self::unpack(old);
        if level == Pressure::Normal || now_ms.saturating_sub(set_at) <= STALE_MS {
            return level;
        }
        let kept = match seed() {
            Some(Pressure::Warn | Pressure::Critical) => level,
            Some(Pressure::Normal) | None => Pressure::Normal,
        };
        match self.0.compare_exchange(old, Self::pack(kept, now_ms), Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => kept,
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

    pub static STORED: Stored = Stored::normal();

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
        assert_eq!(stored.read(u64::MAX, unasked), Pressure::Normal, "normal is never stale");
        stored.set(Pressure::Critical, 1_000);
        assert_eq!(stored.read(60_999, unasked), Pressure::Critical, "59.999 s");
        assert_eq!(stored.read(61_000, unasked), Pressure::Critical, "60 s");
        // still pressed: it stays, and is not asked about again for another minute
        assert_eq!(stored.read(61_001, || Some(Pressure::Warn)), Pressure::Critical);
        assert_eq!(stored.read(121_001, unasked), Pressure::Critical);
        assert_eq!(stored.read(121_002, || Some(Pressure::Normal)), Pressure::Normal);
        assert_eq!(stored.read(u64::MAX, unasked), Pressure::Normal);
        stored.set(Pressure::Warn, 0);
        assert_eq!(stored.read(60_001, || None), Pressure::Normal, "a level that can't be checked is let go");
    }

    #[test]
    fn an_event_during_the_check_wins() {
        let stored = Stored::normal();
        stored.set(Pressure::Warn, 0);
        let level = stored.read(100_000, || {
            stored.set(Pressure::Critical, 100_000);
            Some(Pressure::Normal)
        });
        assert_eq!(level, Pressure::Critical);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_mac_has_a_reading() {
        watch_pressure();
        let reading = pressure().expect("the source is created");
        assert_eq!(reading.trust, Trust::Advisory);
        assert!(macos::seed().is_some(), "the system reports a level");
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    #[test]
    fn elsewhere_there_is_no_reading() {
        watch_pressure();
        assert_eq!(pressure(), None);
    }
}
