//! Window configuration per display configuration, as plain data: no egui, no windows, an injected clock.
//!
//! A [`Key`] names a set of displays by geometry only (names and ids are not stable across reconnects, scale is left
//! out on purpose). A [`Watch`] tells when the set has changed *and stayed* changed, since the system sends several
//! notifications while a monitor wakes. [`Records`] keeps one value per key, most recently used first, capped.

use crate::backend::DisplayInfo;
use serde::{Deserialize, Serialize};

/// The displays must stay the same this long before a change is acted on.
pub const SETTLE_SECONDS: f64 = 1.0;
/// How many display sets a catalog remembers.
pub const MAX_RECORDS: usize = 16;
/// A display frame beyond this is not a display.
const MAX_COORD: f64 = 1.0e6;

/// One display: `[x, y, width, height, has_menu_bar]`, whole points, origin relative to the main display.
pub type Entry = [i32; 5];

/// A set of displays. Equal sets give equal keys whatever order the system lists them in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Key(Vec<Entry>);

impl Key {
    /// `None` when there is nothing to key on: no displays (asleep, mid-change) or a frame that is no frame.
    pub fn of(displays: &[DisplayInfo]) -> Option<Key> {
        let mut v = Vec::with_capacity(displays.len());
        for d in displays {
            if d.frame.iter().any(|c| !c.is_finite() || c.abs() > MAX_COORD) || d.frame[2] < 1.0 || d.frame[3] < 1.0 {
                return None;
            }
            let [x, y, w, h] = d.frame.map(|c| c.round() as i32);
            v.push([x, y, w, h, d.has_menubar as i32]);
        }
        v.sort_unstable();
        (!v.is_empty()).then_some(Key(v))
    }

    pub fn displays(&self) -> usize {
        self.0.len()
    }
}

/// What a [`Watch`] saw this frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Nothing,
    /// The display list differs from the settled one: nothing is saved from here until it settles.
    Changing,
    /// The list has stayed as it is for [`SETTLE_SECONDS`] and differs from the last settled set (or is the first).
    Settled {
        from: Option<Key>,
        to: Key,
    },
}

/// Tells when the display set has changed and stayed changed.
#[derive(Debug, Default)]
pub struct Watch {
    settled: Option<Key>,
    /// What the list says now, when it is not the settled set, and since when.
    pending: Option<(Option<Key>, f64)>,
}

impl Watch {
    /// A watch that takes `first` as the settled set at once (launch: the displays are what they are).
    pub fn starting_with(first: Option<Key>) -> Watch {
        Watch { settled: first, pending: None }
    }

    pub fn settled(&self) -> Option<&Key> {
        self.settled.as_ref()
    }

    /// Whether the list differs from the settled set: no window move may be saved while this is true.
    pub fn unsettled(&self) -> bool {
        self.pending.is_some()
    }

    /// Feed each frame's key (`None`: no usable list) with the time in seconds.
    pub fn observe(&mut self, now: f64, key: Option<Key>) -> Event {
        if key.is_some() && key == self.settled {
            // back to the settled set: a change that came and went before it settled is not one
            let was = self.pending.take();
            return if was.is_some() { Event::Changing } else { Event::Nothing };
        }
        match &self.pending {
            Some((k, since)) if *k == key => {
                if now - since >= SETTLE_SECONDS
                    && let Some(to) = key
                {
                    let from = self.settled.replace(to.clone());
                    self.pending = None;
                    return Event::Settled { from, to };
                }
                Event::Changing
            }
            _ => {
                self.pending = Some((key, now));
                Event::Changing
            }
        }
    }
}

/// How much of a window's title strip must be on a display for the window to count as reachable.
const GRAB: [f64; 2] = [64.0, 24.0];
/// The strip of a window's top that a person grabs it by.
const STRIP: f64 = 28.0;

fn overlap(a: [f64; 4], b: [f64; 4]) -> [f64; 2] {
    let w = (a[0] + a[2]).min(b[0] + b[2]) - a[0].max(b[0]);
    let h = (a[1] + a[3]).min(b[1] + b[3]) - a[1].max(b[1]);
    [w.max(0.0), h.max(0.0)]
}

fn distance(p: [f64; 2], r: [f64; 4]) -> f64 {
    let dx = (r[0] - p[0]).max(0.0).max(p[0] - (r[0] + r[2]));
    let dy = (r[1] - p[1]).max(0.0).max(p[1] - (r[1] + r[3]));
    dx.hypot(dy)
}

/// Where a window of `frame` (`[x, y, w, h]`, y up, the system's own space) belongs when `areas` (the displays'
/// usable rectangles, in the same space) are all there is: `None` when its title strip is reachable on one of them,
/// else the frame moved onto the nearest, and made no larger than it. The system does not do this when a display
/// goes away: a window stays on the display that is gone.
pub fn clamp_onto(frame: [f64; 4], areas: &[[f64; 4]]) -> Option<[f64; 4]> {
    let ok = |r: &[f64; 4]| r.iter().all(|c| c.is_finite() && c.abs() <= MAX_COORD) && r[2] > 0.0 && r[3] > 0.0;
    if !ok(&frame) || areas.is_empty() || !areas.iter().all(ok) {
        return None;
    }
    let strip = [frame[0], frame[1] + frame[3] - STRIP.min(frame[3]), frame[2], STRIP.min(frame[3])];
    if areas.iter().any(|a| {
        let o = overlap(strip, *a);
        o[0] >= GRAB[0].min(frame[2]) && o[1] >= GRAB[1].min(strip[3])
    }) {
        return None;
    }
    let centre = [frame[0] + frame[2] / 2.0, frame[1] + frame[3] / 2.0];
    let target = areas.iter().min_by(|a, b| distance(centre, **a).total_cmp(&distance(centre, **b)))?;
    let (w, h) = (frame[2].min(target[2]), frame[3].min(target[3]));
    let x = frame[0].clamp(target[0], target[0] + target[2] - w);
    let y = frame[1].clamp(target[1], target[1] + target[3] - h);
    Some([x, y, w, h])
}

/// One value per display set, most recently used first, at most [`MAX_RECORDS`].
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(transparent)]
pub struct Records<T>(Vec<Record<T>>);

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Record<T> {
    pub displays: Key,
    #[serde(flatten)]
    pub value: T,
}

impl<T> Default for Records<T> {
    fn default() -> Self {
        Records(Vec::new())
    }
}

impl<T: Clone> Records<T> {
    pub fn get(&self, key: &Key) -> Option<&T> {
        self.0.iter().find(|r| &r.displays == key).map(|r| &r.value)
    }

    /// The most recently used record, whatever its key.
    pub fn latest(&self) -> Option<&T> {
        self.0.first().map(|r| &r.value)
    }

    /// Sets `key`'s value and makes it the most recently used; the least recently used goes when over the cap.
    pub fn put(&mut self, key: &Key, value: T) {
        self.0.retain(|r| &r.displays != key);
        self.0.insert(0, Record { displays: key.clone(), value });
        self.0.truncate(MAX_RECORDS);
    }

    /// Makes `key`'s record the most recently used without changing it.
    pub fn touch(&mut self, key: &Key) {
        if let Some(i) = self.0.iter().position(|r| &r.displays == key) {
            let r = self.0.remove(i);
            self.0.insert(0, r);
        }
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl<T: Clone> Records<T> {
    /// Reads what a file holds, a record at a time with `read` for its value: a record that is not one (a hand edit,
    /// another version) is skipped and the others load; anything that is not a list reads as no records.
    pub fn lenient(v: &serde_json::Value, read: impl Fn(&serde_json::Value) -> Option<T>) -> Records<T> {
        let mut out = Records(Vec::new());
        for r in v.as_array().into_iter().flatten() {
            let displays = r.get("displays").and_then(|d| serde_json::from_value::<Key>(d.clone()).ok()).filter(|k| !k.0.is_empty());
            if let (Some(displays), Some(value)) = (displays, read(r))
                && !out.0.iter().any(|o| o.displays == displays)
            {
                out.0.push(Record { displays, value });
            }
        }
        out.0.truncate(MAX_RECORDS);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn d(x: f64, y: f64, w: f64, h: f64, menubar: bool) -> DisplayInfo {
        DisplayInfo { frame: [x, y, w, h], has_menubar: menubar, ..Default::default() }
    }

    fn three() -> Vec<DisplayInfo> {
        vec![d(0.0, 0.0, 1512.0, 982.0, true), d(1512.0, 0.0, 2560.0, 1440.0, true), d(-1920.0, 100.0, 1920.0, 1080.0, false)]
    }

    #[test]
    fn the_same_displays_in_any_order_are_one_key() {
        let a = three();
        let mut b = a.clone();
        b.reverse();
        b.swap(0, 1);
        assert_eq!(Key::of(&a), Key::of(&b));
        assert_eq!(Key::of(&a).map(|k| k.displays()), Some(3));
    }

    #[test]
    fn a_change_of_size_origin_or_menu_bar_is_another_key() {
        let base = Key::of(&three());
        let mut size = three();
        size[1].frame[2] = 2561.0;
        let mut origin = three();
        origin[2].frame[1] = 101.0;
        let mut bar = three();
        bar[2].has_menubar = true;
        for (name, other) in [("size", size), ("origin", origin), ("menu bar", bar)] {
            assert_ne!(Key::of(&other), base, "{name} must change the key");
        }
        assert_ne!(Key::of(&three()[..2]), base, "a display fewer is another set");
    }

    #[test]
    fn what_is_not_a_display_has_no_key() {
        assert_eq!(Key::of(&[]), None, "asleep or mid-change: no displays");
        for bad in [f64::NAN, f64::INFINITY, 1.0e12, -1.0e12] {
            assert_eq!(Key::of(&[d(bad, 0.0, 100.0, 100.0, true)]), None, "{bad}");
        }
        assert_eq!(Key::of(&[d(0.0, 0.0, 0.0, 100.0, true)]), None, "a zero-sized display");
    }

    #[test]
    fn scale_and_names_are_not_in_the_key() {
        let mut a = three();
        let mut b = three();
        a[0].dock_on = true;
        b[0].cutout = 32.0;
        assert_eq!(Key::of(&a), Key::of(&b));
    }

    fn key(n: usize) -> Option<Key> {
        Key::of(&three()[..n])
    }

    #[test]
    fn a_change_is_acted_on_only_after_the_displays_stay_changed() {
        let mut w = Watch::starting_with(key(3));
        assert_eq!(w.observe(0.0, key(3)), Event::Nothing);
        assert_eq!(w.observe(1.0, key(2)), Event::Changing, "the first notification");
        assert!(w.unsettled());
        assert_eq!(w.observe(1.6, key(2)), Event::Changing, "not yet");
        assert_eq!(w.observe(2.1, key(2)), Event::Settled { from: key(3), to: key(2).expect("key") });
        assert!(!w.unsettled());
        assert_eq!(w.observe(2.2, key(2)), Event::Nothing, "and only once");
    }

    #[test]
    fn a_wake_that_flickers_restarts_the_wait_and_a_return_cancels_it() {
        let mut w = Watch::starting_with(key(3));
        assert_eq!(w.observe(0.0, None), Event::Changing, "asleep: no list");
        assert_eq!(w.observe(0.5, key(1)), Event::Changing, "waking: one display first");
        assert_eq!(w.observe(1.2, key(1)), Event::Changing, "that is only 0.7 s of one display");
        assert_eq!(w.observe(1.4, key(3)), Event::Changing, "back to the settled set before it settled");
        assert!(!w.unsettled(), "nothing to act on: the same set it was");
        assert_eq!(w.observe(5.0, key(3)), Event::Nothing);
    }

    #[test]
    fn no_list_never_settles() {
        let mut w = Watch::starting_with(key(3));
        for t in [0.0, 2.0, 10.0] {
            assert_eq!(w.observe(t, None), Event::Changing);
        }
        assert!(w.unsettled(), "an empty list is not a display set to restore for");
    }

    #[test]
    fn the_first_set_seen_settles_with_no_from() {
        let mut w = Watch::default();
        assert_eq!(w.observe(0.0, key(2)), Event::Changing);
        assert_eq!(w.observe(1.5, key(2)), Event::Settled { from: None, to: key(2).expect("key") });
    }

    const MAIN: [f64; 4] = [0.0, 0.0, 1512.0, 950.0];
    const RIGHT: [f64; 4] = [1512.0, 0.0, 2560.0, 1440.0];

    #[test]
    fn a_window_on_a_display_that_is_gone_moves_to_the_nearest() {
        let gone = [3000.0, 200.0, 960.0, 628.0];
        let moved = clamp_onto(gone, &[MAIN, RIGHT]).map(|_| ());
        assert_eq!(moved, None, "still on RIGHT: nothing to do");
        let moved = clamp_onto(gone, &[MAIN]).expect("MAIN is all there is");
        assert!(moved[0] >= 0.0 && moved[0] + moved[2] <= 1512.0 && moved[1] >= 0.0 && moved[1] + moved[3] <= 950.0, "{moved:?} must lie on MAIN");
        assert_eq!([moved[2], moved[3]], [960.0, 628.0], "a window that fits keeps its size");
        let far = clamp_onto([755.0, 982.0, 960.0, 628.0], &[[-1805.0, 982.0, 2560.0, 1440.0], MAIN]).expect("off MAIN, above it");
        assert!(far[1] < 982.0, "it came down to the nearest display, not across to a far one: {far:?}");
    }

    #[test]
    fn a_reachable_window_is_left_alone_even_when_mostly_offscreen() {
        assert_eq!(clamp_onto([-800.0, 100.0, 960.0, 628.0], &[MAIN]), None, "160 points of the title strip show: it can be grabbed");
        assert!(clamp_onto([-900.0, 100.0, 960.0, 628.0], &[MAIN]).is_some(), "60 points is less than a person can grab");
    }

    #[test]
    fn a_window_whose_strip_is_unreachable_is_moved_though_its_body_shows() {
        // its top is above the display's top: only the body is on screen, there is nothing to grab
        let r = clamp_onto([100.0, 500.0, 600.0, 800.0], &[MAIN]).expect("strip is above the display");
        assert!(r[1] + r[3] <= 950.0, "{r:?}");
    }

    #[test]
    fn a_window_larger_than_its_display_is_made_to_fit() {
        let r = clamp_onto([5000.0, 5000.0, 4000.0, 3000.0], &[MAIN]).expect("offscreen and too big");
        assert_eq!(r, [0.0, 0.0, 1512.0, 950.0]);
    }

    #[test]
    fn hostile_frames_and_no_displays_change_nothing() {
        assert_eq!(clamp_onto([f64::NAN, 0.0, 100.0, 100.0], &[MAIN]), None);
        assert_eq!(clamp_onto([0.0, 0.0, 100.0, 100.0], &[]), None);
        assert_eq!(clamp_onto([9000.0, 0.0, 100.0, 100.0], &[[f64::INFINITY, 0.0, 10.0, 10.0]]), None);
        assert_eq!(clamp_onto([9000.0, 0.0, 0.0, 100.0], &[MAIN]), None);
    }

    #[test]
    fn records_keep_the_sixteen_most_recently_used() {
        let mut r: Records<u32> = Records::default();
        let keys: Vec<Key> = (0..17).map(|i| Key::of(&[d(0.0, 0.0, 800.0 + i as f64, 600.0, true)]).expect("key")).collect();
        for (i, k) in keys.iter().enumerate() {
            r.put(k, i as u32);
        }
        assert_eq!(r.len(), MAX_RECORDS);
        assert_eq!(r.get(&keys[0]), None, "the least recently used goes first");
        assert_eq!(r.get(&keys[16]), Some(&16));
        r.touch(&keys[1]);
        r.put(&Key::of(&[d(0.0, 0.0, 1.0, 1.0, true)]).expect("key"), 99);
        assert_eq!(r.get(&keys[1]), Some(&1), "using a record keeps it past the next eviction");
        assert_eq!(r.get(&keys[2]), None, "the next least recently used went instead");
        r.put(&keys[1], 7);
        assert_eq!(r.latest(), Some(&7));
        assert_eq!(r.len(), MAX_RECORDS, "putting an existing key adds none");
    }

    #[test]
    fn a_hostile_record_is_skipped_and_the_rest_load() {
        let good = |w: u32| json!({"displays": [[0, 0, w, 600, 1]], "n": w});
        #[derive(Clone, Debug, PartialEq)]
        struct V {
            n: u32,
        }
        let read = |v: &serde_json::Value| v.get("n").and_then(serde_json::Value::as_u64).map(|n| V { n: n as u32 });
        let v = json!([good(800), 5, {"displays": "x", "n": 1}, {"displays": [[0, 0, 1]], "n": 2}, {"displays": [], "n": 3}, good(900), good(800)]);
        let r: Records<V> = Records::lenient(&v, read);
        assert_eq!(r.len(), 2, "only the two good, distinct records");
        assert_eq!(r.latest(), Some(&V { n: 800 }));
        let none: Records<V> = Records::lenient(&json!({"not": "a list"}), read);
        assert!(none.is_empty());
    }
}
