//! What a long render does when the system runs short of memory (the memory-budget spec, 3.3).
//!
//! Between batches of renders the job asks [`lcc_sysmem::pressure`]. What the answer does depends on whether the
//! reading is trusted (only a limited Linux cgroup's own is; see `lcc_sysmem::trust_of_linux_file`):
//!
//! - **normal, or not known:** nothing; a note from before is taken off the row.
//! - **warn, or any level of an advisory reading:** the row says memory is low. Nothing else changes: the budget of
//!   the next job is what holds it back, not this one.
//! - **trusted critical:** the job pauses, up to [`PAUSE_BUDGET`] in all (never given again once spent, however many
//!   times memory runs short), cancel polled every [`SLICE`]. Then it goes on, or stops with nothing written when
//!   [`PressurePolicy::stops_job`] is set ([`CRITICAL_STOPS_JOB`] says whether it is).
//!
//! The decisions are the pure [`Gate`]; [`checkpoint`] runs them against a clock-free [`Watch`] whose reading and
//! sleep are injected, so a test sets both.

use lcc_sysmem::{Pressure, PressureReading, Trust};
use std::time::Duration;

/// Whether memory still running critical after the pause stops the job. **Off, by decision** (the memory-budget
/// spec, step 2c): on the only trusted reading, critical arrives seconds before the kernel kills a process (and not
/// at all when memory only grows), so a stop would come too late to save anything and could stop a job that was
/// within its grant.
pub const CRITICAL_STOPS_JOB: bool = false;

/// The most a job pauses for critical memory, in all.
pub const PAUSE_BUDGET: Duration = Duration::from_secs(30);

/// How long a pause sleeps between looking at the reading and at the cancel.
pub const SLICE: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PressurePolicy {
    /// The most the job pauses for, in all. Zero for a caller that must not block (one on the UI thread).
    pub pause: Duration,
    pub stops_job: bool,
}

impl PressurePolicy {
    /// For a job on a worker with a row to show the pause and a ✕ to end it.
    pub const fn here() -> Self {
        Self { pause: if cfg!(target_arch = "wasm32") { Duration::ZERO } else { PAUSE_BUDGET }, stops_job: CRITICAL_STOPS_JOB }
    }

    /// For a caller that runs on the calling thread: it never pauses.
    pub const fn here_sync() -> Self {
        Self { pause: Duration::ZERO, stops_job: CRITICAL_STOPS_JOB }
    }
}

/// What the row says. English text, translated by the frontend like any row's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Note {
    Low,
    Paused,
    Continuing,
    /// Take the note off.
    Clear,
}

impl Note {
    pub const fn text(self) -> &'static str {
        match self {
            Self::Low => "Low memory on this computer",
            Self::Paused => "Paused: low memory",
            Self::Continuing => "Low memory: carrying on",
            Self::Clear => "",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Go,
    /// Sleep this long, then ask again.
    Wait(Duration),
    Stop,
}

/// One job's dealings with memory pressure.
#[derive(Debug)]
pub struct Gate {
    stops_job: bool,
    left: Duration,
    shown: Option<Note>,
}

impl Gate {
    pub fn new(policy: PressurePolicy) -> Self {
        Self { stops_job: policy.stops_job, left: policy.pause, shown: None }
    }

    /// The pause still to give.
    pub fn left(&self) -> Duration {
        self.left
    }

    /// What to say (only when it changed) and what to do, for `reading`.
    pub fn step(&mut self, reading: Option<PressureReading>) -> (Option<Note>, Step) {
        let Some(PressureReading { level, trust }) = reading else { return (self.clear(), Step::Go) };
        match (level, trust) {
            (Pressure::Normal, _) => (self.clear(), Step::Go),
            (Pressure::Warn, _) | (Pressure::Critical, Trust::Advisory) => (self.show(Note::Low), Step::Go),
            (Pressure::Critical, Trust::Trusted) if !self.left.is_zero() => (self.show(Note::Paused), Step::Wait(self.left.min(SLICE))),
            (Pressure::Critical, Trust::Trusted) if self.stops_job => (None, Step::Stop),
            (Pressure::Critical, Trust::Trusted) => (self.show(Note::Continuing), Step::Go),
        }
    }

    /// Takes `slept` off the pause.
    pub fn waited(&mut self, slept: Duration) {
        self.left = self.left.saturating_sub(slept);
    }

    fn show(&mut self, note: Note) -> Option<Note> {
        (self.shown != Some(note)).then(|| {
            self.shown = Some(note);
            note
        })
    }

    fn clear(&mut self) -> Option<Note> {
        self.shown.take().map(|_| Note::Clear)
    }
}

/// Why a checkpoint ended the job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Halt {
    Cancelled,
    Pressure,
}

/// What a job looks at, and says to, at a checkpoint.
pub struct Watch<'a> {
    pub policy: PressurePolicy,
    pub reading: &'a (dyn Fn() -> Option<PressureReading> + Sync),
    pub note: &'a (dyn Fn(Note) + Sync),
    pub cancelled: &'a (dyn Fn() -> bool + Sync),
    pub sleep: &'a (dyn Fn(Duration) + Sync),
}

fn read_system() -> Option<PressureReading> {
    crate::job_memory::system_pressure()
}

fn sleep_here(slept: Duration) {
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::sleep(slept);
    #[cfg(target_arch = "wasm32")]
    let _ = slept;
}

impl Watch<'static> {
    /// For a caller on the calling thread: reads the system, never pauses, says nothing, can't be cancelled here.
    pub fn sync() -> Self {
        Self { policy: PressurePolicy::here_sync(), reading: &read_system, note: &|_| {}, cancelled: &|| false, sleep: &sleep_here }
    }
}

impl<'a> Watch<'a> {
    /// Say that memory is no longer a worry: the note left on the row by the last look at memory is stale.
    pub fn clear(&self) {
        (self.note)(Note::Clear);
    }

    /// For a job on a worker with a row: it pauses for critical memory, says so through `note`, and `cancelled`
    /// ends the pause.
    pub fn with_row(note: &'a (dyn Fn(Note) + Sync), cancelled: &'a (dyn Fn() -> bool + Sync)) -> Self {
        Self { policy: PressurePolicy::here(), reading: &read_system, note, cancelled, sleep: &sleep_here }
    }
}

/// Asked between batches of renders: pauses for critical memory as `gate` says, polling for cancel, and ends the
/// job when told to.
pub fn checkpoint(gate: &mut Gate, watch: &Watch<'_>) -> Result<(), Halt> {
    loop {
        if (watch.cancelled)() {
            return Err(Halt::Cancelled);
        }
        let (note, step) = gate.step((watch.reading)());
        if let Some(note) = note {
            (watch.note)(note);
        }
        match step {
            Step::Go => return Ok(()),
            Step::Stop => return Err(Halt::Pressure),
            Step::Wait(slept) => {
                (watch.sleep)(slept);
                gate.waited(slept);
            }
        }
    }
}

#[cfg(test)]
#[path = "tests_pressure_watch.rs"]
mod tests;
