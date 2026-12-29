use super::*;
use std::sync::Mutex;

fn reading(level: Pressure, trust: Trust) -> Option<PressureReading> {
    Some(PressureReading { level, trust })
}

const TRUSTED_CRITICAL: Option<PressureReading> = Some(PressureReading { level: Pressure::Critical, trust: Trust::Trusted });
const NORMAL: Option<PressureReading> = Some(PressureReading { level: Pressure::Normal, trust: Trust::Trusted });

/// A watch whose readings come from `readings` (the last one repeats), whose sleeps are recorded and cost nothing,
/// and which says what it was told.
struct Rig {
    readings: Mutex<Vec<Option<PressureReading>>>,
    slept: Mutex<Vec<Duration>>,
    notes: Mutex<Vec<Note>>,
    cancel_after_sleeps: Option<usize>,
}

impl Rig {
    fn new(readings: Vec<Option<PressureReading>>) -> Self {
        Self { readings: Mutex::new(readings), slept: Mutex::default(), notes: Mutex::default(), cancel_after_sleeps: None }
    }

    fn run(&self, policy: PressurePolicy, gate: &mut Gate) -> Result<(), Halt> {
        let next = || {
            let mut all = self.readings.lock().unwrap();
            if all.len() > 1 { all.remove(0) } else { all[0] }
        };
        let note = |n| self.notes.lock().unwrap().push(n);
        let cancelled = || self.cancel_after_sleeps.is_some_and(|n| self.slept.lock().unwrap().len() >= n);
        let sleep = |d| self.slept.lock().unwrap().push(d);
        let watch = Watch { policy, reading: &next, note: &note, cancelled: &cancelled, sleep: &sleep };
        checkpoint(gate, &watch)
    }

    fn total_slept(&self) -> Duration {
        self.slept.lock().unwrap().iter().sum()
    }
}

fn policy(pause_ms: u64, stops_job: bool) -> PressurePolicy {
    PressurePolicy { pause: Duration::from_millis(pause_ms), stops_job }
}

#[test]
fn the_shipped_policy_pauses_thirty_seconds_in_all_and_does_not_stop() {
    assert_eq!(PAUSE_BUDGET, Duration::from_secs(30));
    assert_eq!(SLICE, Duration::from_millis(100));
    const { assert!(!CRITICAL_STOPS_JOB, "the stop waits for a measurement that shows a job within its grant can't cause it") };
    assert_eq!(PressurePolicy::here_sync(), PressurePolicy { pause: Duration::ZERO, stops_job: CRITICAL_STOPS_JOB });
    if !cfg!(target_arch = "wasm32") {
        assert_eq!(PressurePolicy::here().pause, PAUSE_BUDGET);
    }
}

#[test]
fn an_unknown_or_normal_reading_does_nothing() {
    for r in [None, reading(Pressure::Normal, Trust::Advisory), NORMAL] {
        let rig = Rig::new(vec![r]);
        let mut gate = Gate::new(policy(300, true));
        assert_eq!(rig.run(policy(300, true), &mut gate), Ok(()));
        assert!(rig.notes.lock().unwrap().is_empty() && rig.slept.lock().unwrap().is_empty(), "{r:?}");
    }
}

#[test]
fn a_warning_is_said_once_and_taken_off_when_it_passes() {
    for trust in [Trust::Trusted, Trust::Advisory] {
        let rig = Rig::new(vec![reading(Pressure::Warn, trust), reading(Pressure::Warn, trust), NORMAL, NORMAL]);
        let mut gate = Gate::new(policy(300, true));
        for _ in 0..4 {
            assert_eq!(rig.run(policy(300, true), &mut gate), Ok(()), "a warning never waits or stops");
        }
        assert_eq!(*rig.notes.lock().unwrap(), [Note::Low, Note::Clear], "{trust:?}");
        assert!(rig.slept.lock().unwrap().is_empty());
    }
}

#[test]
fn an_advisory_critical_reading_is_only_said() {
    let rig = Rig::new(vec![reading(Pressure::Critical, Trust::Advisory)]);
    let mut gate = Gate::new(policy(300, true));
    assert_eq!(rig.run(policy(300, true), &mut gate), Ok(()), "neither pauses nor stops, even with the stop on");
    assert_eq!(*rig.notes.lock().unwrap(), [Note::Low]);
    assert!(rig.slept.lock().unwrap().is_empty());
}

#[test]
fn trusted_critical_pauses_by_the_slice_up_to_the_budget_then_goes_on() {
    // at the budget (3 slices), 50 ms short of it and 50 ms over it
    for (budget_ms, slices) in [(300u64, vec![100u64, 100, 100]), (250, vec![100, 100, 50]), (350, vec![100, 100, 100, 50])] {
        let rig = Rig::new(vec![TRUSTED_CRITICAL]);
        let mut gate = Gate::new(policy(budget_ms, false));
        assert_eq!(rig.run(policy(budget_ms, false), &mut gate), Ok(()), "{budget_ms}");
        let slept: Vec<u64> = rig.slept.lock().unwrap().iter().map(|d| d.as_millis() as u64).collect();
        assert_eq!(slept, slices, "{budget_ms}");
        assert_eq!(rig.total_slept(), Duration::from_millis(budget_ms), "never more than the budget");
        assert_eq!(*rig.notes.lock().unwrap(), [Note::Paused, Note::Continuing]);
        assert!(gate.left().is_zero());
    }
}

#[test]
fn the_pause_budget_is_for_the_whole_job() {
    let rig = Rig::new(vec![TRUSTED_CRITICAL, TRUSTED_CRITICAL, TRUSTED_CRITICAL, NORMAL, TRUSTED_CRITICAL]);
    let mut gate = Gate::new(policy(200, false));
    assert_eq!(rig.run(policy(200, false), &mut gate), Ok(()), "pauses the 200 ms");
    assert_eq!(rig.total_slept(), Duration::from_millis(200));
    assert_eq!(rig.run(policy(200, false), &mut gate), Ok(()), "memory back to normal");
    assert_eq!(rig.run(policy(200, false), &mut gate), Ok(()), "critical again: no second pause");
    assert_eq!(rig.total_slept(), Duration::from_millis(200), "the budget is not given again");
}

#[test]
fn a_pause_ends_when_memory_recovers() {
    let rig = Rig::new(vec![TRUSTED_CRITICAL, TRUSTED_CRITICAL, NORMAL]);
    let mut gate = Gate::new(policy(30_000, true));
    assert_eq!(rig.run(policy(30_000, true), &mut gate), Ok(()), "even with the stop on");
    assert_eq!(rig.total_slept(), Duration::from_millis(200));
    assert_eq!(*rig.notes.lock().unwrap(), [Note::Paused, Note::Clear]);
}

#[test]
fn cancel_ends_a_pause_within_a_slice() {
    let mut rig = Rig::new(vec![TRUSTED_CRITICAL]);
    rig.cancel_after_sleeps = Some(2);
    let mut gate = Gate::new(policy(30_000, false));
    assert_eq!(rig.run(policy(30_000, false), &mut gate), Err(Halt::Cancelled));
    assert_eq!(rig.total_slept(), Duration::from_millis(200), "two slices, then the cancel is seen before a third");
    // and before the first look at the reading
    let mut rig = Rig::new(vec![TRUSTED_CRITICAL]);
    rig.cancel_after_sleeps = Some(0);
    assert_eq!(rig.run(policy(30_000, false), &mut Gate::new(policy(30_000, false))), Err(Halt::Cancelled));
    assert!(rig.notes.lock().unwrap().is_empty());
}

#[test]
fn the_stop_comes_after_the_pause_or_at_once_for_a_caller_that_never_pauses() {
    let rig = Rig::new(vec![TRUSTED_CRITICAL]);
    let mut gate = Gate::new(policy(250, true));
    assert_eq!(rig.run(policy(250, true), &mut gate), Err(Halt::Pressure), "still critical when the pause is spent");
    assert_eq!(rig.total_slept(), Duration::from_millis(250));
    assert_eq!(*rig.notes.lock().unwrap(), [Note::Paused]);

    let rig = Rig::new(vec![TRUSTED_CRITICAL]);
    assert_eq!(rig.run(policy(0, true), &mut Gate::new(policy(0, true))), Err(Halt::Pressure), "a synchronous caller fails fast");
    assert!(rig.slept.lock().unwrap().is_empty());

    let rig = Rig::new(vec![TRUSTED_CRITICAL]);
    assert_eq!(rig.run(policy(0, false), &mut Gate::new(policy(0, false))), Ok(()), "with the stop off it simply goes on");
    assert!(rig.slept.lock().unwrap().is_empty());
}

#[test]
fn a_note_is_text_and_clear_is_empty() {
    for n in [Note::Low, Note::Paused, Note::Continuing] {
        assert!(!n.text().is_empty());
    }
    assert_eq!(Note::Clear.text(), "");
}
