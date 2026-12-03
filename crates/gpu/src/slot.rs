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
    Failed(String),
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
pub(crate) fn creation_error() -> Option<String> {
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
pub(crate) fn get(create: fn() -> Result<Gpu, String>) -> Option<Arc<Gpu>> {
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
fn start_recovery(create: fn() -> Result<Gpu, String>) {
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
pub(crate) fn swap(made: Result<Gpu, String>) {
    match made {
        Ok(g) => {
            let mut s = slot();
            s.state = State::Ready(Arc::new(g));
            s.lost = None;
            // (a card chosen on purpose is a fresh start, not a recovery)
            (s.recoveries, s.recovered_at) = (0, None);
        }
        Err(why) => {
            log::warn!("gpu: the chosen graphics card can't render ({why}); the one in use stays");
            event(EventKind::Lost, format!("The graphics card chosen for editing can't be used ({}); the one in use stays.", short(&why)));
        }
    }
}

/// Put a new device in place of the lost one, or count the failed attempt.
fn replace(made: Result<Gpu, String>) {
    let mut s = slot();
    match made {
        Ok(g) => {
            s.state = State::Ready(Arc::new(g));
            s.recovered_at = Some(Instant::now());
            if let Some(l) = s.lost.take() {
                s.recoveries += 1;
                drop(s);
                log::warn!("gpu: a new device replaces the lost one ({})", l.reason);
                event(EventKind::Recovered, format!("{} restarted the graphics card and uses it again.", lcc_brand::DISPLAY_NAME));
            }
        }
        Err(why) => {
            if let Some(l) = s.lost.as_mut() {
                l.attempts += 1;
                l.at = Instant::now();
            }
            let tried = s.recoveries.saturating_add(s.lost.as_ref().map_or(0, |l| l.attempts));
            drop(s);
            log::warn!("gpu: replacing the lost device failed ({why})");
            if tried >= MAX_RECOVERIES {
                event(EventKind::GaveUp, given_up_text());
            }
        }
    }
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

fn due(l: &Lost, recoveries: u32) -> bool {
    recoveries.saturating_add(l.attempts) < MAX_RECOVERIES && l.at.elapsed() >= backoff(l.attempts)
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
    s.recoveries = forgiven(s.recoveries, s.recovered_at, Instant::now());
    s.lost = Some(Lost { reason: reason.to_string(), at: Instant::now(), attempts: 0 });
    *LAST_LOSS.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(reason.to_string());
    let left = MAX_RECOVERIES.saturating_sub(s.recoveries);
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

/// Devices created after a loss so far in this session.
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
