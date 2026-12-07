//! The render device, and getting it back after a failure.
//!
//! A device that is lost (driver reset, GPU hang, the Windows watchdog) or fails a render outright
//! used to turn the GPU off for the rest of the session: one bad moment during a 571-photo export
//! and every later photo rendered on the CPU. Now the failed render is redone on the CPU (as
//! before), the device is marked lost ([`lose`]), and after a short pause ([`backoff`]) the next
//! render creates a new device and goes on using it. Each step is told in plain words
//! ([`events`]); after [`MAX_RECOVERIES`] failed recoveries, or that many losses within [`STABLE_FOR`] of
//! one another, the GPU stays off until the app is started again. A replacement that then ran for
//! [`STABLE_FOR`] is forgiven (the count of recoveries starts again at the next loss): five hiccups a day
//! apart over a week of uptime are not a broken card.
//!
//! Buffers and cached stages made on a replaced device are never used on its successor: each device
//! has its own generation number ([`crate::ctx::Gpu::generation`]).

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::backend::CreateFailure;
use crate::ctx::Gpu;

/// The most times a lost device is replaced in one run of losses (see [`STABLE_FOR`]).
pub const MAX_RECOVERIES: u32 = 5;

/// How long a replacement must have been in use for the losses before it to be forgiven: a card that fails again
/// within this long of its replacement keeps counting towards [`MAX_RECOVERIES`], one that has worked for it does not.
pub const STABLE_FOR: Duration = Duration::from_secs(10 * 60);

/// What the render device is now.
enum State {
    /// Not created yet.
    NotTried,
    Ready(Arc<Gpu>),
    /// Creating it failed at the start (no adapter, software adapter, …): the CPU renders.
    Failed(CreateFailure),
}

struct Slot {
    state: State,
    /// The device failed and is to be replaced (the GPU is not used meanwhile).
    lost: Option<Lost>,
    /// Devices created after a loss in the current run of losses (forgiven after [`STABLE_FOR`]: see [`forgiven`]).
    recoveries: u32,
    /// When the latest replacement took over.
    recovered_at: Option<Instant>,
}

struct Lost {
    reason: String,
    /// When it failed, or when the last attempt to replace it did.
    at: Instant,
    /// Attempts to replace it that failed.
    attempts: u32,
}

static SLOT: Mutex<Slot> = Mutex::new(Slot { state: State::NotTried, lost: None, recoveries: 0, recovered_at: None });
/// One thread creates a device at a time (the others render on the CPU meanwhile, or wait for the first one).
static CREATING: Mutex<()> = Mutex::new(());

fn slot() -> std::sync::MutexGuard<'static, Slot> {
    SLOT.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The pause before replacing a lost device: longer after each failed attempt (3 s, 6 s, 12 s …).
pub fn backoff(attempts: u32) -> Duration {
    Duration::from_secs(3u64 << attempts.min(6))
}

/// The device if one is ready and not lost; never creates one.
pub(crate) fn current() -> Option<Arc<Gpu>> {
    let s = slot();
    match (&s.state, &s.lost) {
        (State::Ready(g), None) => Some(g.clone()),
        _ => None,
    }
}

/// The device if one has been created, even a lost one (its buffers go back to its own pool).
pub(crate) fn existing() -> Option<Arc<Gpu>> {
    match &slot().state {
        State::Ready(g) => Some(g.clone()),
        _ => None,
    }
}

/// Whether device creation has been tried (whatever came of it).
pub(crate) fn tried() -> bool {
    !matches!(slot().state, State::NotTried)
}

/// Why creating the device failed at the start, if it did.
pub(crate) fn creation_error() -> Option<CreateFailure> {
    match &slot().state {
        State::Failed(e) => Some(e.clone()),
        _ => None,
    }
}

/// Why the device is lost and not replaced yet, if it is.
pub(crate) fn lost_reason() -> Option<String> {
    slot().lost.as_ref().map(|l| l.reason.clone())
}

/// The device, created with `create` the first time; after a loss, a new one once the pause is
/// over (`None` meanwhile: render on the CPU). The first one is made on this thread (others wait for it), a
/// replacement on a thread of its own.
pub(crate) fn get(create: fn() -> Result<Gpu, CreateFailure>) -> Option<Arc<Gpu>> {
    {
        let s = slot();
        match (&s.state, &s.lost) {
            (State::Ready(g), None) => return Some(g.clone()),
            (State::Failed(_), None) => return None,
            // lost: the CPU renders until the new device is ready (made on a thread of its own:
            // building the kernels can take tens of seconds, which no render should wait for)
            (_, Some(l)) => {
                if due(l, s.recoveries) {
                    drop(s);
                    start_recovery(create);
                }
                return None;
            }
            (State::NotTried, None) => {}
        }
    }
    // the first device: made here, other renders wait for it (they would otherwise all render on the CPU)
    let _one = CREATING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    match &slot().state {
        State::Ready(g) => return Some(g.clone()),
        State::Failed(_) => return None,
        State::NotTried => {}
    }
    let made = create();
    let mut s = slot();
    match made {
        Ok(g) => {
            let g = Arc::new(g);
            s.state = State::Ready(g.clone());
            Some(g)
        }
        Err(why) => {
            log::warn!("gpu: rendering on the CPU: {why}");
            s.state = State::Failed(why);
            None
        }
    }
}

/// A replacement is being made ([`start_recovery`]).
static RECOVERING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Make a new device for the lost one on a thread of its own (once at a time).
fn start_recovery(create: fn() -> Result<Gpu, CreateFailure>) {
    use std::sync::atomic::Ordering;
    if RECOVERING.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new().name("gpu-recover".into()).spawn(move || {
        // (not once the app is closing: creating a device is a long call into the driver)
        if let Some(_work) = crate::exit::enter() {
            let _one = CREATING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let still_due = {
                let s = slot();
                s.lost.as_ref().is_some_and(|l| due(l, s.recoveries))
            };
            if still_due {
                replace(create());
            }
        }
        RECOVERING.store(false, Ordering::Release);
    });
    if spawned.is_err() {
        RECOVERING.store(false, Ordering::Release);
    }
}

/// Put `made` in place of the device in use (another graphics card was chosen for editing): renders
/// move over to it; the old one goes once the renders on it finish. When it failed, the device in
/// use stays.
pub(crate) fn swap(made: Result<Gpu, CreateFailure>) {
    match made {
        Ok(g) => {
            let mut s = slot();
            s.state = State::Ready(Arc::new(g));
            fresh_start(&mut s);
            drop(s);
            crate::release_kept();
        }
        Err(why) => {
            log::warn!("gpu: the chosen graphics card can't render ({why}); the one in use stays");
            event(
                EventKind::Lost,
                format!("The graphics card chosen for editing can't be used ({}); the one in use stays.", short(&why.to_string())),
            );
        }
    }
}

/// Put a new device in place of the lost one, or count the failed attempt.
fn replace(made: Result<Gpu, CreateFailure>) {
    let mut s = slot();
    match made {
        Ok(g) => {
            s.state = State::Ready(Arc::new(g));
            if let Some(l) = replaced(&mut s, Instant::now()) {
                drop(s);
                // what was kept on the lost device holds its memory until it goes
                crate::release_kept();
                log::warn!("gpu: a new device replaces the lost one ({})", l.reason);
                event(EventKind::Recovered, format!("{} restarted the graphics card and uses it again.", lcc_brand::DISPLAY_NAME));
            }
        }
        Err(why) => {
            let gave_up = failed_attempt(&mut s, Instant::now());
            drop(s);
            log::warn!("gpu: replacing the lost device failed ({why})");
            if gave_up {
                event(EventKind::GaveUp, given_up_text());
            }
        }
    }
}

/// An attempt to replace the lost device failed at `now`: it is counted and the pause starts again. Returns whether that
/// was the last one ([`exhausted`]: the GPU stays off from here), for the "gave up" event; `false` when nothing is lost.
fn failed_attempt(s: &mut Slot, now: Instant) -> bool {
    let recoveries = s.recoveries;
    let Some(l) = s.lost.as_mut() else { return false };
    l.attempts += 1;
    l.at = now;
    exhausted(l, recoveries)
}

/// A card chosen on purpose took over: a fresh start, not a recovery (nothing lost, nothing counted, nothing to forgive).
fn fresh_start(s: &mut Slot) {
    s.lost = None;
    (s.recoveries, s.recovered_at) = (0, None);
}

/// A replacement took over at `now`: it starts its stable stretch, and (when a device was lost) the loss is counted as
/// a recovery. Returns the loss it ended.
fn replaced(s: &mut Slot, now: Instant) -> Option<Lost> {
    s.recovered_at = Some(now);
    let l = s.lost.take()?;
    s.recoveries += 1;
    Some(l)
}

/// The device failed at `now`: forgive the recoveries of a replacement that held for [`STABLE_FOR`], then record the
/// loss. Returns the recoveries left before the GPU stays off.
fn begin_loss(s: &mut Slot, reason: &str, now: Instant) -> u32 {
    s.recoveries = forgiven(s.recoveries, s.recovered_at, now);
    s.lost = Some(Lost { reason: reason.to_string(), at: now, attempts: 0 });
    remaining(s.recoveries, 0)
}

/// `recoveries` as the next loss counts them: none when the latest replacement (`recovered_at`) has been in use for
/// [`STABLE_FOR`] by `now`, else as they were. Without it the count of successful replacements only grew, and the
/// sixth loss of a week-long session left the GPU off for good, however far apart they were.
fn forgiven(recoveries: u32, recovered_at: Option<Instant>, now: Instant) -> u32 {
    match recovered_at {
        Some(at) if now.saturating_duration_since(at) >= STABLE_FOR => 0,
        _ => recoveries,
    }
}

/// How many more replacements may be tried after `recoveries` of this run of losses and `attempts` that failed since: the
/// one place [`MAX_RECOVERIES`] is counted down (the count [`exhausted`], [`due`], [`stopped_for_good`] and the loss
/// report all stop at).
fn remaining(recoveries: u32, attempts: u32) -> u32 {
    MAX_RECOVERIES.saturating_sub(recoveries.saturating_add(attempts))
}

/// Whether the recoveries of this run of losses and the attempts that failed since reached [`MAX_RECOVERIES`]: no
/// further attempt is made ([`due`]), and the GPU stays off until the app is started again.
fn exhausted(l: &Lost, recoveries: u32) -> bool {
    remaining(recoveries, l.attempts) == 0
}

fn due(l: &Lost, recoveries: u32) -> bool {
    !exhausted(l, recoveries) && l.at.elapsed() >= backoff(l.attempts)
}

/// The device is lost and will not be replaced again (the same count [`due`] stops at), as opposed to lost and waiting
/// out its pause.
pub(crate) fn stopped_for_good() -> bool {
    stopped(&slot())
}

fn stopped(s: &Slot) -> bool {
    s.lost.as_ref().is_some_and(|l| exhausted(l, s.recoveries))
}

fn given_up_text() -> String {
    format!(
        "The graphics card failed {MAX_RECOVERIES} times; {} renders on the processor until it is started again. Exports go on, more slowly.",
        lcc_brand::DISPLAY_NAME
    )
}

/// The device of generation `generation` failed (`generation` 0: whichever is in use): stop using
/// it, and replace it after a pause. Reported once per device.
pub(crate) fn lose(generation: u64, reason: &str) {
    let mut s = slot();
    let State::Ready(g) = &s.state else { return };
    if generation != 0 && g.generation != generation {
        return; // a device already replaced
    }
    if s.lost.is_some() {
        return;
    }
    let left = begin_loss(&mut s, reason, Instant::now());
    *LAST_LOSS.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(reason.to_string());
    drop(s);
    log::error!("gpu: device failure, rendering on the CPU until it is replaced: {reason}");
    event(
        EventKind::Lost,
        if left == 0 {
            given_up_text()
        } else {
            format!(
                "The graphics card stopped responding ({}). The photos it was working on are made on the processor instead; {} restarts the graphics card in a few seconds.",
                short(reason),
                lcc_brand::DISPLAY_NAME
            )
        },
    );
}

/// The first line of a driver message, at most 160 characters.
fn short(reason: &str) -> String {
    let line = reason.lines().next().unwrap_or("").trim();
    match line.char_indices().nth(160) {
        Some((i, _)) => format!("{}…", line.get(..i).unwrap_or(line)),
        None => line.to_string(),
    }
}

/// The latest device failure in this session, even one a new device has replaced since.
static LAST_LOSS: Mutex<Option<String>> = Mutex::new(None);

pub(crate) fn last_loss() -> Option<String> {
    LAST_LOSS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

/// Devices created after a loss in the current run of losses: a replacement that then worked for [`STABLE_FOR`] is
/// forgiven when the next device fails, and the count starts again there (until that next loss this still shows the
/// old run's count).
pub(crate) fn recoveries() -> u32 {
    slot().recoveries
}

/// What happened to the GPU, in plain words for the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GpuEvent {
    /// Its number in the session (1, 2, …): new events have higher numbers.
    pub seq: u64,
    pub kind: EventKind,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventKind {
    /// The device failed: renders go to the CPU until it is replaced.
    Lost,
    /// A new device replaced the lost one.
    Recovered,
    /// No more attempts: the CPU renders for the rest of the session.
    GaveUp,
}

static EVENTS: Mutex<(u64, Vec<GpuEvent>)> = Mutex::new((0, Vec::new()));
/// Events kept (the oldest go).
const EVENTS_KEPT: usize = 32;

pub(crate) fn event(kind: EventKind, text: String) {
    let mut e = EVENTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    e.0 += 1;
    let seq = e.0;
    e.1.push(GpuEvent { seq, kind, text });
    if e.1.len() > EVENTS_KEPT {
        e.1.remove(0);
    }
}

/// The events after number `after` (0: all that are kept).
pub(crate) fn events_after(after: u64) -> Vec<GpuEvent> {
    EVENTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).1.iter().filter(|e| e.seq > after).cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pause_grows_and_is_bounded() {
        assert_eq!(backoff(0), Duration::from_secs(3));
        assert_eq!(backoff(1), Duration::from_secs(6));
        assert_eq!(backoff(100), Duration::from_secs(3 << 6));
    }

    /// Losses far apart are not a run of failures: a replacement that held for `STABLE_FOR` is forgiven, one that
    /// failed again sooner still counts, and the count never forgives by itself (no replacement yet: nothing to forgive).
    #[test]
    fn a_replacement_that_held_is_forgiven_at_the_next_loss() {
        let now = Instant::now();
        let before = |d: Duration| now.checked_sub(d).expect("an instant that far back");
        assert_eq!(forgiven(4, Some(before(STABLE_FOR)), now), 0, "held for exactly STABLE_FOR");
        assert_eq!(forgiven(4, Some(before(STABLE_FOR + Duration::from_secs(1))), now), 0);
        assert_eq!(forgiven(4, Some(before(STABLE_FOR - Duration::from_millis(1))), now), 4, "a moment short of it");
        assert_eq!(forgiven(4, Some(now), now), 4, "failed again at once");
        assert_eq!(forgiven(4, None, now), 4, "no replacement has run");
        assert_eq!(forgiven(0, Some(before(STABLE_FOR)), now), 0);
        // five quick losses are still the end of it, one stable stretch in between starts the count again
        // (`held[i]`: how long the replacement before loss `i` had been in use when it failed; the first loss has none)
        let run = |held: &[Duration]| {
            let mut n = 0u32;
            for (i, gap) in held.iter().enumerate() {
                let since = (i > 0).then(|| before(*gap));
                n = forgiven(n, since, now);
                n += 1; // the loss and its replacement
            }
            n
        };
        let quick = Duration::from_secs(5);
        assert_eq!(run(&[quick; 5]), 5, "five losses within moments of each other: the cap");
        assert_eq!(run(&[quick, quick, quick, quick, STABLE_FOR]), 1, "a stable stretch before the fifth: the count had started again");
        assert_eq!(run(&[quick, quick, STABLE_FOR, quick, quick]), 3, "and the quick ones after it count from there");
    }

    fn empty_slot() -> Slot {
        Slot { state: State::NotTried, lost: None, recoveries: 0, recovered_at: None }
    }

    /// The slot's wiring, driven through the same helpers `lose`/`replace`/`swap` use, with a clock of the test's own:
    /// `at(n)` is `n` seconds after the start.
    #[test]
    fn a_loss_after_a_stable_stretch_starts_the_count_again_and_a_quick_one_does_not() {
        let t0 = Instant::now();
        let at = |secs: u64| t0 + Duration::from_secs(secs);
        let mut s = empty_slot();
        // four quick failures: lose, replace, lose, replace ...
        let mut now = 0;
        for n in 1..=4 {
            assert_eq!(begin_loss(&mut s, "x", at(now)), MAX_RECOVERIES - (n - 1), "loss {n} counts the recoveries before it");
            now += 5;
            assert!(replaced(&mut s, at(now)).is_some());
            now += 5; // the replacement fails again 5 s after it took over
        }
        assert_eq!(s.recoveries, 4);
        // a fifth quick loss: one recovery left, and then the cap: the GPU stays off
        assert_eq!(begin_loss(&mut s, "x", at(now)), 1);
        assert!(replaced(&mut s, at(now + 1)).is_some());
        assert_eq!(s.recoveries, MAX_RECOVERIES);
        assert_eq!(begin_loss(&mut s, "x", at(now + 2)), 0, "five recoveries within STABLE_FOR of each other: the cap");
        assert!(!due(s.lost.as_ref().expect("lost"), s.recoveries), "and no further attempt is due");

        // the same history, but the last replacement held for STABLE_FOR: the next loss starts the count again
        let mut s = empty_slot();
        for k in 0..4u64 {
            begin_loss(&mut s, "x", at(k * 10));
            replaced(&mut s, at(k * 10 + 5));
        }
        assert_eq!(s.recoveries, 4);
        let stable = at(30 + 5) + STABLE_FOR;
        assert_eq!(begin_loss(&mut s, "x", stable), MAX_RECOVERIES, "forgiven: all recoveries are back");
        assert_eq!(s.recoveries, 0);
        // ... and a loss a moment short of STABLE_FOR is not forgiven
        let mut s = empty_slot();
        begin_loss(&mut s, "x", at(0));
        replaced(&mut s, at(1));
        assert_eq!(begin_loss(&mut s, "x", at(1) + STABLE_FOR - Duration::from_millis(1)), MAX_RECOVERIES - 1);
        assert_eq!(s.recoveries, 1);
    }

    #[test]
    fn a_replacement_records_when_it_took_over_and_a_chosen_card_starts_afresh() {
        let t0 = Instant::now();
        let mut s = empty_slot();
        begin_loss(&mut s, "x", t0);
        assert_eq!(s.recovered_at, None, "nothing has taken over yet");
        let ended = replaced(&mut s, t0 + Duration::from_secs(7)).expect("the loss it ended");
        assert_eq!(ended.reason, "x");
        assert_eq!(s.recovered_at, Some(t0 + Duration::from_secs(7)), "the stable stretch starts when it took over");
        assert_eq!((s.recoveries, s.lost.is_none()), (1, true));
        // a replacement made when nothing was lost (the loss was already cleared) is not a recovery, but it is a start
        assert!(replaced(&mut s, t0 + Duration::from_secs(9)).is_none());
        assert_eq!((s.recoveries, s.recovered_at), (1, Some(t0 + Duration::from_secs(9))));
        // a chosen card: nothing counted, nothing to forgive, no loss pending
        begin_loss(&mut s, "y", t0 + Duration::from_secs(10));
        fresh_start(&mut s);
        assert_eq!((s.recoveries, s.recovered_at, s.lost.is_none()), (0, None, true));
    }

    /// "Stopped" and "paused" are told by the count `due` stops at: the recoveries of this run plus the attempts that
    /// failed, not the recoveries alone (a card whose fifth replacement attempt failed was shown as paused for ever).
    #[test]
    fn the_cap_counts_recoveries_and_failed_attempts_together() {
        let lost = |attempts: u32, ago: Duration| Lost {
            reason: "x".into(),
            at: Instant::now().checked_sub(ago).expect("an instant that far back"),
            attempts,
        };
        let long_ago = Duration::from_secs(3600);
        for (recoveries, attempts, stops) in
            [(0, 0, false), (4, 0, false), (3, 1, false), (3, 2, true), (4, 1, true), (5, 0, true), (0, 5, true), (u32::MAX, u32::MAX, true)]
        {
            let l = lost(attempts, long_ago);
            assert_eq!(exhausted(&l, recoveries), stops, "{recoveries} recoveries + {attempts} failed attempts");
            // an hour after the failure the pause is over, so only the cap decides whether another attempt is due
            assert_eq!(due(&l, recoveries), !stops, "{recoveries} + {attempts}");
        }
        assert!(!due(&lost(0, Duration::ZERO), 0), "the pause is not over");
    }

    /// How many replacements are left is one count, down from [`MAX_RECOVERIES`] by the recoveries and the failed attempts
    /// together, and never below none.
    #[test]
    fn the_replacements_left_count_down_from_the_cap() {
        assert_eq!(MAX_RECOVERIES, 5, "the cap the prose says (`the_gpu_recovery_prose_follows_the_constants`, in the engine)");
        for (recoveries, attempts, left) in
            [(0, 0, 5), (1, 0, 4), (0, 1, 4), (2, 2, 1), (3, 1, 1), (4, 1, 0), (3, 2, 0), (5, 0, 0), (u32::MAX, 1, 0), (0, u32::MAX, 0)]
        {
            assert_eq!(remaining(recoveries, attempts), left, "{recoveries} recoveries, {attempts} failed attempts");
        }
    }

    /// A loss reports the replacements left from the recoveries alone (no attempt has failed yet): the last one is told
    /// as the end of it.
    #[test]
    fn a_loss_reports_what_is_left_from_the_recoveries() {
        for recoveries in 0..=7u32 {
            let mut s = Slot { recoveries, ..empty_slot() };
            assert_eq!(begin_loss(&mut s, "x", Instant::now()), 5u32.saturating_sub(recoveries), "{recoveries} recoveries");
        }
    }

    /// `stopped_for_good` (what "stopped" and "paused" are told by) counts the recoveries of the run as well as the failed
    /// attempts, and only for a device that is lost.
    #[test]
    fn the_slot_is_stopped_for_good_by_recoveries_and_attempts_together() {
        let lost = |attempts: u32| Some(Lost { reason: "x".into(), at: Instant::now(), attempts });
        for (recoveries, attempts, stopped_for_good) in
            [(0, 0, false), (4, 0, false), (5, 0, true), (4, 1, true), (3, 1, false), (0, 4, false), (0, 5, true)]
        {
            let s = Slot { recoveries, lost: lost(attempts), ..empty_slot() };
            assert_eq!(stopped(&s), stopped_for_good, "{recoveries} recoveries, {attempts} failed attempts");
        }
        assert!(!stopped(&Slot { recoveries: 9, ..empty_slot() }), "nothing lost: nothing stopped");
    }

    /// A failed attempt to replace the device is counted, starts the pause again, and is the last one exactly when the
    /// recoveries and the failed attempts reach the cap (the "gave up" event is told then, and not a moment before).
    #[test]
    fn a_failed_attempt_is_counted_and_the_last_one_is_told() {
        let t0 = Instant::now();
        for recoveries in 0..MAX_RECOVERIES {
            let mut s = Slot { recoveries, ..empty_slot() };
            begin_loss(&mut s, "x", t0);
            let last = MAX_RECOVERIES - recoveries;
            for attempt in 1..=last {
                let now = t0 + Duration::from_secs(u64::from(attempt));
                assert_eq!(failed_attempt(&mut s, now), attempt == last, "{recoveries} recoveries, attempt {attempt} of {last}");
                let l = s.lost.as_ref().expect("still lost");
                assert_eq!((l.attempts, l.at), (attempt, now), "counted, and the pause starts from it");
            }
            assert!(stopped(&s));
        }
        assert!(!failed_attempt(&mut empty_slot(), t0), "nothing lost: nothing to count");
    }

    /// The forgiveness is ten minutes of use, not "STABLE_FOR" whatever it is: 9 min 59 s is not forgiven, 10 min is.
    #[test]
    fn a_replacement_is_forgiven_after_ten_minutes_exactly() {
        let now = Instant::now();
        let ago = |secs: u64| now.checked_sub(Duration::from_secs(secs)).expect("an instant that far back");
        assert_eq!(STABLE_FOR, Duration::from_secs(600), "the ten minutes the prose says");
        assert_eq!(forgiven(3, Some(ago(599)), now), 3, "9 min 59 s: not forgiven");
        assert_eq!(forgiven(3, Some(ago(600)), now), 0, "10 min: forgiven");
        assert_eq!(forgiven(3, Some(ago(601)), now), 0);
        let mut s = empty_slot();
        begin_loss(&mut s, "x", ago(1000));
        replaced(&mut s, ago(600));
        assert_eq!(begin_loss(&mut s, "x", now), 5, "through the loss itself: a replacement of 10 min is forgiven");
        let mut s = empty_slot();
        begin_loss(&mut s, "x", ago(1000));
        replaced(&mut s, ago(599));
        assert_eq!(begin_loss(&mut s, "x", now), 4, "and one of 9 min 59 s is not");
    }

    #[test]
    fn a_long_driver_message_is_cut_to_one_line() {
        assert_eq!(short("device lost\nmore detail"), "device lost");
        let long = "x".repeat(400);
        assert_eq!(short(&long).chars().count(), 161);
        assert_eq!(short("é".repeat(200).as_str()).chars().count(), 161, "cut at a character boundary");
    }

    #[test]
    fn events_are_numbered_and_the_oldest_go() {
        let before = events_after(0).last().map_or(0, |e| e.seq);
        for i in 0..40 {
            event(EventKind::Recovered, format!("test {i}"));
        }
        let mine = events_after(before);
        assert!(mine.len() <= EVENTS_KEPT && !mine.is_empty());
        assert!(mine.windows(2).all(|w| w[0].seq < w[1].seq));
        assert_eq!(mine.last().map(|e| e.text.as_str()), Some("test 39"));
    }
}
