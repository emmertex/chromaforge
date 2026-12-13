//! The one "a written file has settled" rule for every watched folder: tethered capture (studio
//! sessions), Auto Import, and plug-in watch folders all use it. A file is ready once a look
//! finds it non-empty with the same [`Sig`] the look before found. A copy still growing waits,
//! and so does an empty file waiting for its contents. Callers leave out the files they already
//! took (the library has them, or they were tried at this signature), so a settled file is
//! reported once.
//!
//! Sources: own design (issue #2065 joined three copies of this rule).

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use std::collections::HashMap;
use std::hash::Hash;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// The most files one [`Settle`] remembers between looks (a folder of millions of files can't
/// grow it without bound; files past it wait for a later look).
pub const MAX_TRACKED: usize = 1_000_000;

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
        let modified = modified.and_then(|t| t.duration_since(UNIX_EPOCH).ok()).and_then(|d| u64::try_from(d.as_nanos()).ok());
        Sig { size, modified }
    }
}

/// The signatures the last look saw of files not yet settled.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settle<K: Eq + Hash> {
    last: HashMap<K, Sig>,
}

impl<K: Eq + Hash + Clone> Settle<K> {
    /// One look at the files a folder holds now (without those the caller already took): the
    /// ones that settled since the last look, in listing order. Those are forgotten, as are files
    /// that went away; the others are remembered for the next look.
    pub fn look<I: IntoIterator<Item = (K, Sig)>>(&mut self, listing: I) -> Vec<(K, Sig)> {
        let mut out = Vec::new();
        let mut now = HashMap::new();
        for (key, sig) in listing {
            if sig.size > 0 && self.last.get(&key) == Some(&sig) {
                out.push((key, sig));
            } else if now.len() < MAX_TRACKED {
                now.insert(key, sig);
            }
        }
        self.last = now;
        out
    }

    /// Start `key` over: the next look only remembers it (an import that never ran retries it).
    pub fn forget(&mut self, key: &K) {
        self.last.remove(key);
    }

    /// Whether a file is waiting for a second look (an empty one waits for its contents instead).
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

    #[test]
    fn a_huge_listing_is_capped() {
        let mut s = Settle::default();
        s.look((0..MAX_TRACKED as u64 + 10).map(|i| (i, Sig::sized(1))));
        assert_eq!(s.last.len(), MAX_TRACKED);
    }
}
