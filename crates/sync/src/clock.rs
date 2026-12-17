use serde::{Deserialize, Serialize};

pub const MAX_SKEW_MS: u64 = 5 * 60 * 1000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Stamp {
    pub t: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub c: u32,
    #[serde(default)]
    pub d: u32,
}

fn is_zero(c: &u32) -> bool {
    *c == 0
}

impl Stamp {
    pub const ZERO: Stamp = Stamp { t: 0, c: 0, d: 0 };

    pub fn ahead_of(&self, now_ms: u64) -> bool {
        self.t > now_ms.saturating_add(MAX_SKEW_MS)
    }
}

pub fn device_tag(device_id: &str) -> u32 {
    let h = crate::fnv64(device_id.as_bytes());
    (h ^ (h >> 32)) as u32
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Clock {
    last: Stamp,
}

impl Clock {
    pub fn tick(&mut self, now_ms: u64, device_id: &str) -> Stamp {
        let t = now_ms.max(self.last.t);
        let c = if t == self.last.t { self.last.c.saturating_add(1) } else { 0 };
        self.last = Stamp { t, c, d: device_tag(device_id) };
        self.last
    }

    pub fn observe(&mut self, s: Stamp) {
        if s > self.last {
            self.last = s;
        }
    }

    pub fn observe_at(&mut self, s: Stamp, now_ms: u64) -> bool {
        if s.ahead_of(now_ms) {
            return false;
        }
        self.observe(s);
        true
    }

    pub fn last(&self) -> Stamp {
        self.last
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lww<T> {
    pub v: T,
    pub s: Stamp,
}

impl<T: Serialize + PartialEq + Clone> Lww<T> {
    pub fn new(v: T, s: Stamp) -> Lww<T> {
        Lww { v, s }
    }

    pub fn loses_to(&self, other: &Lww<T>) -> bool {
        match other.s.cmp(&self.s) {
            std::cmp::Ordering::Greater => true,
            std::cmp::Ordering::Less => false,
            std::cmp::Ordering::Equal => other.v != self.v && text(&other.v) > text(&self.v),
        }
    }

    pub fn merge(&mut self, other: &Lww<T>) -> bool {
        let take = self.loses_to(other);
        if take {
            *self = other.clone();
        }
        take
    }
}

fn text<T: Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamps_never_repeat_or_run_backwards() {
        let mut c = Clock::default();
        let a = c.tick(1000, "a");
        let b = c.tick(1000, "a");
        let back = c.tick(500, "a");
        assert!(a < b && b < back, "{a:?} {b:?} {back:?}");
        c.observe(Stamp { t: 9000, c: 3, d: 1 });
        assert!(c.tick(2000, "a") > Stamp { t: 9000, c: 3, d: 1 });
    }

    #[test]
    fn far_future_stamps_are_not_observed() {
        let now = 1_000_000_000;
        let mut c = Clock::default();
        let day = Stamp { t: now + 24 * 3600 * 1000, c: 0, d: 7 };
        assert!(!c.observe_at(day, now));
        assert!(c.tick(now, "a") < day);
        assert!(c.observe_at(Stamp { t: now + MAX_SKEW_MS, c: 0, d: 7 }, now));
        let end = Stamp { t: u64::MAX, c: u32::MAX, d: u32::MAX };
        assert!(!c.observe_at(end, now));
        assert!(!end.ahead_of(u64::MAX));
        c.observe(end);
        let _ = c.tick(u64::MAX, "a");
    }

    #[test]
    fn the_later_write_wins_whatever_the_order_of_merging() {
        let old = Lww::new("old".to_string(), Stamp { t: 1, c: 0, d: 1 });
        let new = Lww::new("new".to_string(), Stamp { t: 2, c: 0, d: 2 });
        let (mut x, mut y) = (old.clone(), new.clone());
        assert!(x.merge(&new));
        assert!(!y.merge(&old));
        assert_eq!(x, y);
        let (p, q) = (Lww::new(1, Stamp::ZERO), Lww::new(2, Stamp::ZERO));
        let (mut a, mut b) = (p.clone(), q.clone());
        a.merge(&q);
        b.merge(&p);
        assert_eq!(a, b);
    }
}
