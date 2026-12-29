//! Whether the internet is reachable, learned from the outcome of real requests.
//!
//! Nothing here sends traffic or asks the OS: features report how their own requests ended
//! ([`report`]) and any feature may read the answer ([`status`]) without waiting for the network.
//! "Connected to a router" is not "can reach the server", and the web build has no OS answer at
//! all, so request outcomes are the signal. An outcome is trusted for [`FRESH`]; after that the
//! answer is [`Reach::Unknown`] again, so a feature that was told "unreachable" tries once more
//! instead of staying away for good.

use crate::NetError;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long an outcome is believed.
pub const FRESH: Duration = Duration::from_secs(2 * 60);

/// What recent requests say about the network.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// A recent request got an answer from a server (whatever the answer was).
    Reachable,
    /// A recent request could not get through, and nothing has since.
    Unreachable,
    /// No request has said, or the last outcome is too old to go by.
    Unknown,
}

/// Whether a failed request says the network is down: the connection could not be made (a host that
/// refuses connections looks the same, so one dead host can read as the network being down until the
/// answer expires), or the server stopped answering. A bad answer, a cancel or a local file error says
/// nothing (`None`); a server that answered with an error status was reached.
pub fn network_down(e: &NetError) -> Option<bool> {
    match e {
        NetError::Connect(_) | NetError::Stalled => Some(true),
        NetError::Tls(_)
        | NetError::TlsAlert(_)
        | NetError::UntrustedCertificate { .. }
        | NetError::Protocol(_)
        | NetError::Status { .. }
        | NetError::Redirect(_)
        | NetError::TooLarge(_) => Some(false),
        NetError::BadUrl(_) | NetError::BadHeader(_) | NetError::Cancelled | NetError::Json(_) | NetError::Verify(_) | NetError::Io(_) => None,
    }
}

/// The latest outcome and when it came. Tests make their own; the app uses the one behind
/// [`report`] and [`status`].
#[derive(Debug, Default)]
pub struct Tracker {
    last: Mutex<Option<(Instant, bool)>>,
}

impl Tracker {
    /// Notes that a request at `now` got through (`reached`) or couldn't.
    pub fn note_at(&self, now: Instant, reached: bool) {
        *self.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((now, reached));
    }

    /// The answer at `now`.
    pub fn status_at(&self, now: Instant) -> Reach {
        match *self.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner) {
            Some((at, reached)) if now.saturating_duration_since(at) < FRESH => {
                if reached {
                    Reach::Reachable
                } else {
                    Reach::Unreachable
                }
            }
            _ => Reach::Unknown,
        }
    }
}

static GLOBAL: Tracker = Tracker { last: Mutex::new(None) };

/// Reports how a request ended: `Ok` reached a server; an error counts as [`network_down`] says.
pub fn report<T>(outcome: &Result<T, NetError>) {
    let reached = match outcome {
        Ok(_) => true,
        Err(e) => match network_down(e) {
            Some(down) => !down,
            None => return,
        },
    };
    GLOBAL.note_at(Instant::now(), reached);
}

/// What recent requests of any feature say.
pub fn status() -> Reach {
    GLOBAL.status_at(Instant::now())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_answer_follows_the_latest_outcome_and_an_old_one_is_forgotten() {
        let t = Tracker::default();
        let start = Instant::now();
        assert_eq!(t.status_at(start), Reach::Unknown, "nothing reported yet");
        t.note_at(start, false);
        assert_eq!(t.status_at(start + Duration::from_secs(1)), Reach::Unreachable);
        t.note_at(start + Duration::from_secs(2), true);
        assert_eq!(t.status_at(start + Duration::from_secs(3)), Reach::Reachable, "a later success replaces the failure");
        assert_eq!(t.status_at(start + Duration::from_secs(2) + FRESH), Reach::Unknown, "an outcome expires");
        t.note_at(start, false);
        assert_eq!(t.status_at(start + FRESH), Reach::Unknown, "a failure expires too, so the next try goes out");
    }

    #[test]
    fn only_failures_that_say_something_about_the_network_count() {
        assert_eq!(network_down(&NetError::Connect("dns".into())), Some(true));
        assert_eq!(network_down(&NetError::Stalled), Some(true));
        assert_eq!(network_down(&NetError::Status { code: 503, reason: "x".into() }), Some(false), "a server answered");
        assert_eq!(network_down(&NetError::Cancelled), None);
        assert_eq!(network_down(&NetError::Io("disk full".into())), None);
    }
}
