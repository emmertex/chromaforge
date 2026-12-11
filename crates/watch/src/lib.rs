//! The one "a written file has settled" rule for every watched folder: tethered capture (studio
//! sessions), Auto Import, and plug-in watch folders all use it. A file is ready once a look
//! finds it non-empty with the same [`Sig`] (size and modification time) the look before found,
//! and its modification time is at least [`QUIET`] from the clock (a file written in the last
//! moments waits, so two looks made back to back, a copier whose writes stall for a moment, or a
//! file system with coarse times can't settle a file mid-copy). A copy still growing waits, and
//! so does an empty file waiting for its contents. Callers pass every listed file's size and
//! modification time ([`Sig::new`]) and leave out the files they already took (the library has
//! them, or they were tried at this signature), so a settled file is reported once.
//!
//! Sources: own design (issue #2065 joined three copies of this rule).

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use std::collections::HashMap;
use std::hash::Hash;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// The most files one [`Settle`] remembers between looks (a folder of millions of files can't
/// grow it without bound; files past it wait for a later look).
pub const MAX_TRACKED: usize = 1_000_000;

/// How long a file must have been left alone (its modification time this far from the clock of the
/// look, either side) before it can settle. A file whose time is unknown can't be waited for.
pub const QUIET: Duration = Duration::from_secs(2);

const QUIET_NANOS: u64 = QUIET.as_secs() * 1_000_000_000;

/// Nanoseconds since 1970; a time before 1970 or past `u64` nanoseconds is unknown.
fn nanos(t: SystemTime) -> Option<u64> {
    t.duration_since(UNIX_EPOCH).ok().and_then(|d| u64::try_from(d.as_nanos()).ok())
}

/// What a look sees of a file: its size, and its modification time (nanoseconds since 1970)
/// where the lister knows it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Sig {
    pub size: u64,
    pub modified: Option<u64>,
}

impl Sig {
    /// A size alone (a listing that only knows sizes).
    pub fn sized(size: u64) -> Sig {
        Sig { size, modified: None }
    }

    /// A size and a modification time (one before 1970 or past `u64` nanoseconds counts as unknown).
    pub fn new(size: u64, modified: Option<SystemTime>) -> Sig {
        Sig { size, modified: modified.and_then(nanos) }
    }

    /// Whether the file has been left alone for [`QUIET`] as of `now`. A time less than [`QUIET`]
    /// from `now` (a write just made, or a clock a moment ahead) is not quiet; one further ahead
    /// than that (a share or camera with a wrong clock) is, since waiting for it could take hours;
    /// an unknown time is, since nothing can be waited for.
    pub fn quiet_at(&self, now: SystemTime) -> bool {
        match (self.modified, nanos(now)) {
            (Some(m), Some(n)) => m.abs_diff(n) >= QUIET_NANOS,
            _ => true,
        }
    }
}

/// The signatures the last look saw of files not yet settled.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settle<K: Eq + Hash> {
    last: HashMap<K, Sig>,
}

impl<K: Eq + Hash + Clone> Settle<K> {
    /// One look, now, at the files a folder holds (without those the caller already took): the
    /// ones that settled since the last look, in listing order. Those are forgotten, as are files
    /// that went away; the others are remembered for the next look.
    pub fn look<I: IntoIterator<Item = (K, Sig)>>(&mut self, listing: I) -> Vec<(K, Sig)> {
        self.look_at(listing, SystemTime::now())
    }

    /// [`Settle::look`] as of `now` (the clock the files' modification times are held against).
    pub fn look_at<I: IntoIterator<Item = (K, Sig)>>(&mut self, listing: I, now: SystemTime) -> Vec<(K, Sig)> {
        let mut out = Vec::new();
        let mut next = HashMap::new();
        for (key, sig) in listing {
            if sig.size > 0 && self.last.get(&key) == Some(&sig) && sig.quiet_at(now) {
                out.push((key, sig));
            } else if next.len() < MAX_TRACKED {
                next.insert(key, sig);
            }
        }
        self.last = next;
        out
    }

    /// Start `key` over: the next look only remembers it (an import that never ran retries it).
    pub fn forget(&mut self, key: &K) {
        self.last.remove(key);
    }

    /// Whether a file is waiting for a later look (an empty one waits for its contents instead).
    pub fn pending(&self) -> bool {
        self.last.values().any(|s| s.size > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn look(s: &mut Settle<&'static str>, l: &[(&'static str, u64)]) -> Vec<&'static str> {
        s.look(l.iter().map(|(k, n)| (*k, Sig::sized(*n)))).into_iter().map(|(k, _)| k).collect()
    }

    #[test]
    fn a_file_settles_once_two_looks_agree_and_is_not_empty() {
        let mut s = Settle::default();
        assert!(look(&mut s, &[("a", 100)]).is_empty(), "first sight");
        assert!(look(&mut s, &[("a", 200)]).is_empty(), "still growing");
        assert_eq!(look(&mut s, &[("a", 200), ("b", 0)]), vec!["a"]);
        assert!(!s.pending(), "an empty file waits without a second look being due");
        assert!(look(&mut s, &[("b", 0)]).is_empty(), "empty never settles");
        assert!(look(&mut s, &[("b", 5)]).is_empty());
        assert!(s.pending());
        assert_eq!(look(&mut s, &[("b", 5)]), vec!["b"]);
    }

    #[test]
    fn the_time_counts_and_gone_or_forgotten_files_start_over() {
        let t = |n| Some(UNIX_EPOCH + std::time::Duration::from_secs(n));
        let mut s = Settle::default();
        assert!(s.look([("a", Sig::new(9, t(1)))]).is_empty());
        assert!(s.look([("a", Sig::new(9, t(2)))]).is_empty(), "same size, rewritten");
        s.forget(&"a");
        assert!(s.look([("a", Sig::new(9, t(2)))]).is_empty(), "forgotten: seen afresh");
        assert!(s.look(Vec::new()).is_empty());
        assert!(s.look([("a", Sig::new(9, t(2)))]).is_empty(), "went away and came back");
        assert_eq!(s.look([("a", Sig::new(9, t(2)))]).len(), 1);
        // a time before 1970 is unknown, never a panic
        assert_eq!(Sig::new(1, UNIX_EPOCH.checked_sub(std::time::Duration::from_secs(5))).modified, None);
    }

    fn at(secs: u64, extra_nanos: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(secs) + Duration::from_nanos(extra_nanos)
    }

    /// The window is `>= QUIET`: a file modified `QUIET` before the look is quiet, a nanosecond
    /// less is not, and the same on the other side of the clock; far ahead (a wrong clock) or
    /// unknown can't be waited for.
    #[test]
    fn quiet_is_at_least_the_window_from_the_clock_either_side() {
        let now = at(1_000, 0);
        let q = QUIET.as_nanos() as u64;
        let sig = |m: Option<SystemTime>| Sig::new(5, m);
        assert!(!sig(Some(now)).quiet_at(now), "just written");
        assert!(!sig(Some(now - Duration::from_nanos(q - 1))).quiet_at(now), "just below the window");
        assert!(sig(Some(now - Duration::from_nanos(q))).quiet_at(now), "at the window");
        assert!(sig(Some(now - Duration::from_nanos(q + 1))).quiet_at(now), "just above");
        assert!(!sig(Some(now + Duration::from_nanos(q - 1))).quiet_at(now), "a clock a moment ahead");
        assert!(sig(Some(now + Duration::from_nanos(q))).quiet_at(now), "far ahead: a wrong clock is not waited for");
        assert!(sig(None).quiet_at(now), "unknown");
        assert!(Sig::sized(5).quiet_at(now));
    }

    /// Two looks that agree are not enough while the file was written in the last moments (two
    /// scans back to back, a copy that stalls, a file system with coarse times); the first look
    /// after the window settles it, and a file modified again starts over.
    #[test]
    fn a_file_written_moments_ago_waits_for_the_window() {
        let mut s = Settle::default();
        let written = at(500, 0);
        let sig = Sig::new(100, Some(written));
        assert!(s.look_at([("a", sig)], written).is_empty(), "first sight");
        assert!(s.look_at([("a", sig)], written).is_empty(), "a second look at once: written just now");
        assert!(s.pending(), "still waiting");
        assert!(s.look_at([("a", sig)], written + QUIET - Duration::from_nanos(1)).is_empty(), "a nanosecond short");
        assert_eq!(s.look_at([("a", sig)], written + QUIET).len(), 1, "quiet for the whole window");
        assert!(!s.pending());
        // written again while it waited: the new time is a new signature
        let mut s = Settle::default();
        s.look_at([("a", sig)], written);
        let again = Sig::new(100, Some(written + Duration::from_secs(1)));
        assert!(s.look_at([("a", again)], written + QUIET).is_empty(), "same size, new time: seen afresh");
        assert_eq!(s.look_at([("a", again)], written + QUIET * 2).len(), 1);
    }

    /// A settled file that stays in the listing is reported again two looks later: the callers
    /// leave out what they took, the rule doesn't remember it.
    #[test]
    fn a_settled_file_that_stays_listed_is_reported_again_unless_the_caller_leaves_it_out() {
        let mut s = Settle::default();
        assert!(look(&mut s, &[("a", 9)]).is_empty());
        assert_eq!(look(&mut s, &[("a", 9)]), vec!["a"]);
        assert!(look(&mut s, &[("a", 9)]).is_empty());
        assert_eq!(look(&mut s, &[("a", 9)]), vec!["a"], "offered again");
        assert!(look(&mut s, &[]).is_empty());
    }

    /// A time past `u64` nanoseconds (year 2554) is unknown, like one before 1970.
    #[test]
    fn a_time_too_far_ahead_is_unknown() {
        let far = UNIX_EPOCH + Duration::from_secs(u64::MAX / 1_000_000_000 + 10);
        assert_eq!(Sig::new(1, Some(far)).modified, None);
    }

    #[test]
    fn a_huge_listing_is_capped() {
        let mut s = Settle::default();
        s.look((0..MAX_TRACKED as u64 + 10).map(|i| (i, Sig::sized(1))));
        assert_eq!(s.last.len(), MAX_TRACKED);
    }
}
