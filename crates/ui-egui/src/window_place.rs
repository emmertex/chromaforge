use serde::{Deserialize, Serialize};

pub const DEFAULT_SIZE: [f32; 2] = [1600.0, 1000.0];

pub const MIN_SIZE: [f32; 2] = [900.0, 560.0];
/// The smallest the Secondary Display's window gets.
pub const SECOND_MIN_SIZE: [f32; 2] = [480.0, 320.0];
/// No window is wider or taller than this: a larger number in the settings is not a size.
const MAX_SIDE: f32 = 16_384.0;

const SETTLED_SECONDS: f64 = 0.5;

const SETTLED_AT_EXIT_SECONDS: f64 = 0.15;

const SAME_WITHIN: f32 = 1.5;

const SCREEN_KEPT_DOWN: f32 = 240.0;

const LOOK_AGAIN_MARGIN_SECONDS: f64 = 0.05;

const AFTER_FULL_SCREEN_SECONDS: f64 = 1.0;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowPlace {

    pub size: [f32; 2],

    #[serde(default)]
    pub zoomed: bool,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<[f32; 2]>,
}

fn size_is_one(size: [f32; 2]) -> bool {
    size.iter().all(|s| s.is_finite() && (1.0..=MAX_SIDE).contains(s))
}

/// `size`, or the smallest the window gets where it is smaller (a window manager that does not
/// keep to the minimum, a script): what is remembered is always a size the window opens at.
fn at_least(size: [f32; 2], min: [f32; 2]) -> [f32; 2] {
    [size[0].max(min[0]), size[1].max(min[1])]
}

fn position_is_one(pos: [f32; 2]) -> bool {
    pos.iter().all(|p| p.is_finite() && (-MAX_SIDE..=MAX_SIDE).contains(p))
}

fn same(a: [f32; 2], b: [f32; 2]) -> bool {
    (a[0] - b[0]).abs() <= SAME_WITHIN && (a[1] - b[1]).abs() <= SAME_WITHIN
}

fn fills(size: [f32; 2], screen: [f32; 2]) -> bool {
    size[0] >= screen[0] - SAME_WITHIN && size[1] >= screen[1] - SCREEN_KEPT_DOWN
}

fn covers(size: [f32; 2], screen: [f32; 2]) -> bool {
    size[0] >= screen[0] - SAME_WITHIN && size[1] >= screen[1] - SAME_WITHIN
}

impl WindowPlace {

    pub fn checked(self) -> Option<WindowPlace> {
        self.checked_at_least(MIN_SIZE)
    }

    /// As [`WindowPlace::checked`], for a window whose smallest is `min` (the Secondary Display's).
    pub fn checked_at_least(self, min: [f32; 2]) -> Option<WindowPlace> {
        size_is_one(self.size).then(|| WindowPlace {
            size: at_least(self.size, min),
            zoomed: self.zoomed,
            position: self.position.filter(|p| position_is_one(*p)),
        })
    }

    pub fn lenient<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<WindowPlace>, D::Error> {
        let value = serde_json::Value::deserialize(d)?;
        Ok(serde_json::from_value::<Option<WindowPlace>>(value).ok().flatten().and_then(WindowPlace::checked))
    }

    /// [`WindowPlace::lenient`] for the Secondary Display's window, which may be smaller.
    pub fn lenient_second<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<WindowPlace>, D::Error> {
        let value = serde_json::Value::deserialize(d)?;
        Ok(serde_json::from_value::<Option<WindowPlace>>(value).ok().flatten().and_then(|p| p.checked_at_least(SECOND_MIN_SIZE)))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Seen {

    pub size: Option<[f32; 2]>,

    pub screen: Option<[f32; 2]>,

    pub position: Option<[f32; 2]>,

    pub zoomed: bool,
    pub full_screen: bool,
    pub minimized: bool,
    /// Not on screen though not minimized: the app hidden (⌘H), or the window wholly covered.
    /// Nothing seen then is taken (a system may report a hidden window somewhere it is not).
    pub hidden: bool,
}

impl Seen {

    pub fn of(info: &egui::ViewportInfo, content: egui::Rect, zoom: f32) -> Seen {
        let zoom = if zoom.is_finite() && zoom > 0.0 { zoom } else { 1.0 };
        let scaled = |v: egui::Vec2| [v.x * zoom, v.y * zoom];
        Seen {
            size: Some(scaled(content.size())).filter(|s| size_is_one(*s)),
            screen: info.monitor_size.map(scaled).filter(|s| size_is_one(*s)),
            position: info.outer_rect.map(|r| scaled(r.min.to_vec2())).filter(|p| position_is_one(*p)),
            zoomed: info.maximized == Some(true),
            full_screen: info.fullscreen == Some(true),
            minimized: info.minimized == Some(true),
            hidden: info.occluded == Some(true),
        }
    }
}

#[derive(Debug)]
pub struct WindowWatch {

    resting: Option<(WindowPlace, f64)>,

    told_live: bool,

    unsaid: Unsaid,

    full_screen: bool,

    back_from_full_screen: Option<f64>,
    /// The smallest the window gets: a smaller size seen is remembered as this.
    min: [f32; 2],
}

#[derive(Debug, Default)]
struct Unsaid {

    said: bool,
    taken: Taken,
}

#[derive(Clone, Copy, Debug, Default)]
enum Taken {

    #[default]
    Unseen,

    Window { size: [f32; 2] },

    Zoomed { size: [f32; 2], since: f64, screen: Option<[f32; 2]>, rested: bool },
}

impl Default for WindowWatch {
    fn default() -> Self {
        WindowWatch::told_live(!cfg!(target_os = "macos"))
    }
}

impl WindowWatch {

    pub fn told_live(told_live: bool) -> WindowWatch {
        WindowWatch { resting: None, told_live, unsaid: Unsaid::default(), full_screen: false, back_from_full_screen: None, min: MIN_SIZE }
    }

    /// The watch for a window whose smallest is `min` (the Secondary Display's).
    pub fn at_least(self, min: [f32; 2]) -> WindowWatch {
        WindowWatch { min, ..self }
    }

    /// The window is `seen` at time `now` (seconds), and `remembered` is what the settings hold:
    /// returns what they should hold from now on. Whether the window is zoomed is taken at
    /// once; a size only once the window has rested at it for a moment. A minimized, hidden or
    /// full-screen window changes nothing, nor does one that has only just left full screen.
    pub fn note(&mut self, remembered: Option<WindowPlace>, seen: &Seen, now: f64) -> Option<WindowPlace> {
        if seen.full_screen {
            self.full_screen = true;
            self.back_from_full_screen = None;
            self.let_go();
            return remembered;
        }
        if std::mem::take(&mut self.full_screen) {
            self.back_from_full_screen = Some(now + AFTER_FULL_SCREEN_SECONDS);
        }
        if seen.minimized || seen.hidden {
            self.back_from_full_screen = None;
            self.let_go();
            return remembered;
        }
        if self.back_from_full_screen.is_some_and(|until| now < until) {
            self.let_go();
            return remembered;
        }
        self.back_from_full_screen = None;
        let zoomed = if self.told_live { seen.zoomed } else { self.taken_for_zoomed(seen, now) };
        if zoomed {

            self.resting = None;
            return Some(WindowPlace {
                size: remembered.map_or(DEFAULT_SIZE, |r| r.size),
                zoomed: true,
                position: remembered.and_then(|r| r.position),
            });
        }
        let Some(size) = seen.size else {
            self.resting = None;
            return remembered;
        };
        if seen.screen.is_some_and(|screen| covers(size, screen)) {

            self.resting = None;
            return remembered;
        }

        let position = seen.position.or_else(|| remembered.and_then(|r| r.position));
        let place = WindowPlace { size: at_least(size, self.min), zoomed: false, position };
        if Some(place) == remembered {
            self.resting = None;
            return remembered;
        }
        match self.resting {
            Some((resting, since)) if resting == place => {
                if now - since >= SETTLED_SECONDS {
                    self.resting = None;
                    return Some(place);
                }
            }
            _ => self.resting = Some((place, now)),
        }

        remembered.map(|r| WindowPlace { zoomed: false, ..r })
    }

    fn let_go(&mut self) {
        self.resting = None;
        if let Taken::Zoomed { rested, .. } = &mut self.unsaid.taken {
            *rested = true;
        }
    }

    fn taken_for_zoomed(&mut self, seen: &Seen, now: f64) -> bool {
        let Some(size) = seen.size else {

            self.let_go();
            return match self.unsaid.taken {
                Taken::Unseen => seen.zoomed,
                taken => matches!(taken, Taken::Zoomed { .. }),
            };
        };
        let zoomed_now = Taken::Zoomed { size, since: now, screen: seen.screen, rested: false };
        let fills_its_screen = |size: [f32; 2]| seen.screen.is_some_and(|screen| fills(size, screen));
        self.unsaid.taken = if matches!(self.unsaid.taken, Taken::Unseen) || seen.zoomed != self.unsaid.said {
            if seen.zoomed { zoomed_now } else { Taken::Window { size } }
        } else {
            match self.unsaid.taken {

                Taken::Window { size: was } if fills_its_screen(size) && !fills_its_screen(was) => zoomed_now,
                Taken::Window { .. } | Taken::Unseen => Taken::Window { size },
                Taken::Zoomed { size: at, since, screen, rested } => {

                    let rested = rested || now - since >= SETTLED_SECONDS;
                    let other_screen = seen.screen.is_some() && screen != seen.screen;
                    if same(at, size) && (!other_screen || fills_its_screen(size)) {

                        Taken::Zoomed { size: at, since, screen, rested }
                    } else if !rested && !other_screen && size[0] >= at[0] - SAME_WITHIN && size[1] >= at[1] - SAME_WITHIN {

                        Taken::Zoomed { size: [size[0].max(at[0]), size[1].max(at[1])], since: now, screen, rested: false }
                    } else if rested && other_screen && fills_its_screen(size) {

                        zoomed_now
                    } else {

                        Taken::Window { size }
                    }
                }
            }
        };
        self.unsaid.said = seen.zoomed;
        matches!(self.unsaid.taken, Taken::Zoomed { .. })
    }

    pub fn waits(&self, now: f64) -> Option<std::time::Duration> {
        let (since, wait) = match (self.back_from_full_screen, self.resting, self.unsaid.taken) {
            (Some(until), _, _) => (until - AFTER_FULL_SCREEN_SECONDS, AFTER_FULL_SCREEN_SECONDS),
            (None, Some((_, since)), _) | (None, None, Taken::Zoomed { since, rested: false, .. }) => (since, SETTLED_SECONDS),
            _ => return None,
        };
        let left = (wait - (now - since)).clamp(0.0, wait) + LOOK_AGAIN_MARGIN_SECONDS;
        Some(std::time::Duration::try_from_secs_f64(left).unwrap_or(std::time::Duration::from_secs(1)))
    }

    pub fn at_exit(&mut self, remembered: Option<WindowPlace>, now: f64) -> Option<WindowPlace> {
        match self.resting.take() {
            Some((place, since)) if now - since >= SETTLED_AT_EXIT_SECONDS => Some(place),
            _ => remembered,
        }
    }
}

const MAXIMIZE_AFTER_SECONDS: f64 = 0.1;

const MAXIMIZE_CHECK_SECONDS: f64 = 0.6;

const MAXIMIZED_ACROSS: f32 = 0.9;
const MAXIMIZED_DOWN: f32 = 0.75;

const FIT_TO_SCREEN: f32 = 0.9;

const PLACE_WITHIN_SECONDS: f64 = 5.0;

#[derive(Debug)]
pub struct StartPlace {

    maximize: bool,

    asked: Option<f64>,
    retried: bool,

    shown: Option<f64>,
    first_step: Option<f64>,
    done: bool,
}

impl StartPlace {

    pub fn new(maximize_after: bool) -> StartPlace {
        StartPlace { maximize: maximize_after, asked: None, retried: false, shown: None, first_step: None, done: false }
    }

    pub fn done(&self) -> bool {
        self.done
    }

    pub fn step(&mut self, seen: &Seen, now: f64, zoom: f32) -> Vec<egui::ViewportCommand> {
        if self.done {
            return Vec::new();
        }

        let first = *self.first_step.get_or_insert(now);
        if now - first > PLACE_WITHIN_SECONDS {
            self.done = true;
            return Vec::new();
        }
        if seen.full_screen || seen.minimized {
            return Vec::new();
        }
        let (Some(size), Some(screen)) = (seen.size, seen.screen) else { return Vec::new() };
        let shown = *self.shown.get_or_insert(now);
        if !self.maximize {
            self.done = true;

            if !seen.zoomed && (size[0] > screen[0] + SAME_WITHIN || size[1] > screen[1] + SAME_WITHIN) {
                let fit = [(screen[0] * FIT_TO_SCREEN).max(MIN_SIZE[0]), (screen[1] * FIT_TO_SCREEN).max(MIN_SIZE[1])];

                let zoom = if zoom.is_finite() && zoom > 0.0 { zoom } else { 1.0 };
                return vec![egui::ViewportCommand::InnerSize(egui::vec2(fit[0] / zoom, fit[1] / zoom))];
            }
            return Vec::new();
        }
        let fills = size[0] >= screen[0] * MAXIMIZED_ACROSS && size[1] >= screen[1] * MAXIMIZED_DOWN;
        match self.asked {
            None if now - shown >= MAXIMIZE_AFTER_SECONDS => {
                self.asked = Some(now);
                vec![egui::ViewportCommand::Maximized(true)]
            }
            None => Vec::new(),
            Some(at) if now - at < MAXIMIZE_CHECK_SECONDS => Vec::new(),
            Some(_) if seen.zoomed && fills => {
                self.done = true;
                Vec::new()
            }
            Some(_) if !self.retried => {

                self.retried = true;
                self.asked = Some(now);
                vec![egui::ViewportCommand::Maximized(false), egui::ViewportCommand::Maximized(true)]
            }
            Some(_) => {
                self.done = true;
                Vec::new()
            }
        }
    }

    pub fn waits(&self) -> Option<std::time::Duration> {
        (!self.done).then(|| std::time::Duration::from_millis(100))
    }
}

/// What moves a window to `place` (in the system's points; the commands are in the interface's,
/// zoomed by `zoom`): out of a zoom first, then its place, then its size, then zoomed if the place
/// is (so a zoomed place keeps its frame to go back to).
pub fn moved_to(place: WindowPlace, zoomed_now: bool, zoom: f32) -> Vec<egui::ViewportCommand> {
    let zoom = if zoom.is_finite() && zoom > 0.0 { zoom } else { 1.0 };
    let mut out = Vec::new();
    // (a zoomed window takes no frame: it is un-zoomed first, and zoomed again from the frame
    // it is given, which is then the one it goes back to)
    if zoomed_now {
        out.push(egui::ViewportCommand::Maximized(false));
    }
    if let Some([x, y]) = place.position {
        out.push(egui::ViewportCommand::OuterPosition(egui::pos2(x / zoom, y / zoom)));
    }
    out.push(egui::ViewportCommand::InnerSize(egui::vec2(place.size[0] / zoom, place.size[1] / zoom)));
    if place.zoomed {
        out.push(egui::ViewportCommand::Maximized(true));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: [f32; 2] = [2560.0, 1440.0];

    fn window(size: [f32; 2]) -> Seen {
        Seen { size: Some(size), screen: Some(SCREEN), ..Default::default() }
    }

    fn place(size: [f32; 2], zoomed: bool) -> WindowPlace {
        WindowPlace { size, zoomed, position: None }
    }

    #[test]
    fn a_window_is_remembered_at_the_size_it_comes_to_rest_at() {
        for live in [true, false] {
            let mut watch = WindowWatch::told_live(live);
            let mut remembered = None;
            for (i, width) in [1000.0, 1100.0, 1200.0, 1300.0].into_iter().enumerate() {
                remembered = watch.note(remembered, &window([width, 800.0]), i as f64 * 0.1);
                assert_eq!(remembered, None, "passing through {width}");
                assert!(watch.waits(i as f64 * 0.1).is_some(), "and the app looks again");
            }
            remembered = watch.note(remembered, &window([1300.0, 800.0]), 0.5);
            assert_eq!(remembered, None, "not yet at rest");

            let wait = watch.waits(0.5).map(|w| w.as_secs_f64()).unwrap();
            assert!((wait - 0.35).abs() < 1e-6, "{wait}");
            remembered = watch.note(remembered, &window([1300.0, 800.0]), 0.9);
            assert_eq!(remembered, Some(place([1300.0, 800.0], false)));
            assert!(watch.waits(0.9).is_none());

            assert_eq!(watch.note(remembered, &window([1300.0, 800.0]), 5.0), remembered);
            assert!(watch.waits(5.0).is_none());
        }
    }

    #[test]
    fn a_zoomed_window_keeps_the_size_it_goes_back_to() {
        let mut watch = WindowWatch::told_live(true);
        let rest = place([1300.0, 800.0], false);
        let mut remembered = Some(rest);
        for (i, width) in [1600.0, 2000.0, 2400.0].into_iter().enumerate() {
            remembered = watch.note(remembered, &window([width, 1300.0]), 10.0 + i as f64 * 0.05);
            assert_eq!(remembered, Some(rest));
        }
        let zoomed = Seen { zoomed: true, ..window([2560.0, 1412.0]) };
        remembered = watch.note(remembered, &zoomed, 10.2);
        assert_eq!(remembered, Some(place([1300.0, 800.0], true)));
        assert_eq!(watch.note(remembered, &zoomed, 30.0), Some(place([1300.0, 800.0], true)), "however long it stays zoomed");
        assert!(watch.waits(30.0).is_none());
        remembered = watch.note(remembered, &window([2000.0, 1100.0]), 31.0);
        assert_eq!(remembered, Some(rest), "no longer zoomed, and the size it had");
        assert_eq!(watch.note(remembered, &window([1300.0, 800.0]), 31.2), Some(rest));

        assert_eq!(WindowWatch::told_live(true).note(None, &zoomed, 0.0), Some(place(DEFAULT_SIZE, true)));

        assert_eq!(WindowWatch::told_live(true).note(Some(rest), &window([2560.0, 1335.0]), 0.0).map(|p| p.zoomed), Some(false));
    }

    #[test]
    fn a_zoomed_window_resized_by_its_edge_is_a_window_again_where_the_system_does_not_say() {
        let mut watch = WindowWatch::told_live(false);
        let rest = place([1300.0, 800.0], true);
        let zoomed = Seen { zoomed: true, ..window([2560.0, 1335.0]) };
        let mut remembered = watch.note(Some(rest), &zoomed, 0.0);
        assert_eq!(remembered, Some(rest));
        assert!(watch.waits(0.0).is_some(), "the size it is zoomed at is still to be seen at rest");
        remembered = watch.note(remembered, &zoomed, 0.6);
        assert_eq!(remembered, Some(rest));
        assert!(watch.waits(0.6).is_none());
        assert_eq!(watch.note(remembered, &zoomed, 60.0), Some(rest), "however long it stays zoomed");

        assert_eq!(watch.note(remembered, &Seen { zoomed: true, ..window([2559.0, 1336.0]) }, 60.5), Some(rest));

        let dragged = Seen { zoomed: true, ..window([2500.0, 1335.0]) };
        remembered = watch.note(remembered, &dragged, 61.0);
        assert_eq!(remembered, Some(place([1300.0, 800.0], false)), "not zoomed any more");
        remembered = watch.note(remembered, &dragged, 61.6);
        assert_eq!(remembered, Some(place([2500.0, 1335.0], false)), "and at the size it was given");
        assert!(watch.waits(61.6).is_none());

        assert_eq!(watch.note(remembered, &zoomed, 70.0), Some(place([2500.0, 1335.0], true)));
    }

    #[test]
    fn a_window_the_app_zooms_is_zoomed_at_once_where_the_system_does_not_say() {
        let mut watch = WindowWatch::told_live(false);
        let rest = place([1300.0, 800.0], false);
        let mut remembered = watch.note(Some(rest), &window([1300.0, 800.0]), 0.0);

        for (i, width) in [1300.0, 1700.0, 2100.0, 2410.0].into_iter().enumerate() {
            remembered = watch.note(remembered, &Seen { zoomed: true, ..window([width, 1415.0]) }, 1.0 + i as f64 * 0.05);
            assert_eq!(remembered, Some(place([1300.0, 800.0], true)), "growing through {width}");
        }
        remembered = watch.note(remembered, &Seen { zoomed: true, ..window([2410.0, 1415.0]) }, 2.0);
        assert_eq!(remembered, Some(place([1300.0, 800.0], true)));
        assert!(watch.waits(2.0).is_none());
        for (i, width) in [2100.0, 1700.0, 1300.0].into_iter().enumerate() {
            remembered = watch.note(remembered, &window([width, 800.0]), 3.0 + i as f64 * 0.05);
            assert_eq!(remembered, Some(rest), "shrinking through {width}");
        }
        assert!(watch.waits(3.1).is_none(), "back at the size it had: nothing to wait for");
    }

    #[test]
    fn a_window_that_comes_to_fill_its_screen_is_zoomed_where_the_system_does_not_say() {
        let rest = place([1300.0, 800.0], false);

        let zoomed_on = |screen: [f32; 2], size: [f32; 2]| {
            let mut watch = WindowWatch::told_live(false);
            let seen = |size: [f32; 2]| Seen { size: Some(size), screen: Some(screen), ..Default::default() };
            watch.note(Some(rest), &seen([1300.0, 800.0]), 0.0);
            watch.note(Some(rest), &seen(size), 0.2).map(|p| p.zoomed)
        };

        for (screen, size) in [
            ([2560.0, 1440.0], [2560.0, 1415.0]),
            ([2560.0, 1440.0], [2560.0, 1335.0]),
            ([2560.0, 1440.0], [2559.0, 1335.0]),
            ([1728.0, 1117.0], [1728.0, 1084.0]),
            ([1512.0, 982.0], [1512.0, 794.0]),
        ] {
            assert_eq!(zoomed_on(screen, size), Some(true), "{size:?} on {screen:?}");
        }

        for (screen, size) in [
            ([1728.0, 1117.0], DEFAULT_SIZE),
            ([1710.0, 1107.0], DEFAULT_SIZE),
            ([1512.0, 982.0], [1400.0, 820.0]),
            ([1470.0, 956.0], [1340.0, 780.0]),
            ([2560.0, 1440.0], [2430.0, 1270.0]),
            ([2560.0, 1440.0], [2300.0, 1200.0]),
            ([2560.0, 1440.0], [2550.0, 1415.0]),
            ([2560.0, 1440.0], [2560.0, 1190.0]),
        ] {
            assert_eq!(zoomed_on(screen, size), Some(false), "{size:?} on {screen:?}");
        }
        let mut watch = WindowWatch::told_live(false);
        let filling = window([2560.0, 1335.0]);
        let mut remembered = watch.note(Some(rest), &window([1300.0, 800.0]), 0.0);
        remembered = watch.note(remembered, &window([2000.0, 1100.0]), 0.9);
        remembered = watch.note(remembered, &filling, 1.0);
        assert_eq!(remembered, Some(place([1300.0, 800.0], true)));
        assert_eq!(watch.note(remembered, &filling, 9.0), remembered, "and its own size is not written over");
        remembered = watch.note(remembered, &window([1900.0, 1000.0]), 10.0);
        assert_eq!(remembered, Some(rest), "zoomed back: a window, at the size it had");
        assert_eq!(watch.note(remembered, &window([1300.0, 800.0]), 10.2), Some(rest));
        assert!(watch.waits(10.2).is_none());

        let mut watch = WindowWatch::told_live(false);
        let beside_a_dock = window([2410.0, 1415.0]);
        watch.note(Some(rest), &window([1300.0, 800.0]), 0.0);
        watch.note(Some(rest), &beside_a_dock, 0.3);
        assert_eq!(watch.note(Some(rest), &beside_a_dock, 0.9), Some(place([2410.0, 1415.0], false)));

        let no_screen = Seen { size: Some([2560.0, 1335.0]), screen: None, zoomed: true, ..Default::default() };
        assert_eq!(WindowWatch::told_live(false).note(Some(rest), &no_screen, 0.0), Some(place([1300.0, 800.0], true)));
    }

    #[test]
    fn a_window_that_opens_as_wide_as_its_screen_is_a_window_where_the_system_does_not_say() {
        for (screen, size) in [([1728.0, 1117.0], [1728.0, 1054.0]), ([1512.0, 982.0], [1512.0, 760.0]), ([3440.0, 1440.0], [3440.0, 1200.0])] {
            let left = place(size, false);
            let seen = |size: [f32; 2]| Seen { size: Some(size), screen: Some(screen), ..Default::default() };
            let mut watch = WindowWatch::told_live(false);
            for frame in 0..5 {
                assert_eq!(watch.note(Some(left), &seen(size), f64::from(frame) * 0.3), Some(left), "{size:?} on {screen:?}");
            }
            let shorter = [size[0], size[1] - 20.0];
            watch.note(Some(left), &seen(shorter), 2.0);
            assert_eq!(watch.note(Some(left), &seen(shorter), 2.6), Some(place(shorter, false)));
        }

        let mut watch = WindowWatch::told_live(false);
        let screen = [1728.0, 1117.0];
        let left = place([1728.0, 1054.0], false);
        watch.note(Some(left), &Seen { size: Some(left.size), screen: Some(screen), zoomed: true, ..Default::default() }, 0.0);
        watch.note(Some(left), &Seen { size: Some(left.size), screen: Some(screen), zoomed: true, ..Default::default() }, 1.0);

        let unsaid = Seen { size: Some(left.size), screen: Some(screen), zoomed: false, ..Default::default() };
        assert_eq!(watch.note(Some(left), &unsaid, 2.0), Some(left));
        assert_eq!(watch.note(Some(left), &unsaid, 9.0), Some(left));
    }

    #[test]
    fn a_window_zoomed_back_at_once_is_a_window_where_the_system_does_not_say() {
        let mut watch = WindowWatch::told_live(false);
        let rest = place([1240.0, 820.0], true);
        let mut remembered = watch.note(Some(rest), &Seen { zoomed: true, ..window([2560.0, 1415.0]) }, 0.0);
        assert_eq!(remembered, Some(rest));
        for (i, width) in [2200.0, 1700.0, 1240.0, 1240.0, 1240.0].into_iter().enumerate() {
            remembered = watch.note(remembered, &Seen { zoomed: true, ..window([width, 820.0]) }, 0.3 + i as f64 * 0.05);
            assert_eq!(remembered, Some(place([1240.0, 820.0], false)), "{width}");
        }
        assert_eq!(watch.note(remembered, &Seen { zoomed: true, ..window([1240.0, 820.0]) }, 60.0), Some(place([1240.0, 820.0], false)));
        assert!(watch.waits(60.0).is_none());
    }

    #[test]
    fn a_zoomed_window_is_still_zoomed_on_another_screen_where_the_system_does_not_say() {
        for said in [true, false] {
            let rest = place([1240.0, 820.0], false);
            let on = |screen: [f32; 2], size: [f32; 2]| Seen { size: Some(size), screen: Some(screen), zoomed: said, ..Default::default() };
            let mut watch = WindowWatch::told_live(false);
            let mut remembered = watch.note(Some(rest), &on([2560.0, 1440.0], [1240.0, 820.0]), 0.0);
            if said {

                remembered = watch.note(remembered, &Seen { zoomed: false, ..on([2560.0, 1440.0], [1240.0, 820.0]) }, 0.0);
            }
            for now in [1.0, 2.0] {
                remembered = watch.note(remembered, &on([2560.0, 1440.0], [2560.0, 1415.0]), now);
            }
            assert_eq!(remembered, Some(place([1240.0, 820.0], true)), "said: {said}");
            for now in [10.0, 10.6, 60.0] {
                remembered = watch.note(remembered, &on([1728.0, 1117.0], [1728.0, 1084.0]), now);
                assert_eq!(remembered, Some(place([1240.0, 820.0], true)), "on the smaller screen at {now}, said: {said}");
            }
            assert!(watch.waits(60.0).is_none());

            remembered = watch.note(remembered, &on([3440.0, 1440.0], [1728.0, 1084.0]), 70.0);
            assert_eq!(remembered.map(|p| p.zoomed), Some(false), "said: {said}");
        }

        let mut watch = WindowWatch::told_live(false);
        let rest = place([1240.0, 820.0], true);
        watch.note(Some(rest), &Seen { zoomed: true, ..window([2560.0, 1415.0]) }, 0.0);
        let fitted = Seen { size: Some([1728.0, 1084.0]), screen: Some([1728.0, 1117.0]), zoomed: true, ..Default::default() };
        assert_eq!(watch.note(Some(rest), &fitted, 5.0), Some(rest));
    }

    #[test]
    fn nothing_waits_while_the_window_is_full_screen_or_minimized() {
        let rest = place([1300.0, 800.0], false);
        for live in [true, false] {
            for away in [
                Seen { full_screen: true, ..window(SCREEN) },
                Seen { minimized: true, ..window([160.0, 28.0]) },
                Seen { size: None, ..window(SCREEN) },
            ] {
                let mut watch = WindowWatch::told_live(live);
                watch.note(Some(rest), &window([1500.0, 900.0]), 1.0);
                assert!(watch.waits(1.0).is_some());
                assert_eq!(watch.note(Some(rest), &away, 1.1), Some(rest));
                assert!(watch.waits(1.1).is_none(), "{away:?}");
                assert_eq!(watch.note(Some(rest), &away, 900.0), Some(rest));
                assert!(watch.waits(900.0).is_none(), "{away:?}");
                assert_eq!(watch.note(Some(rest), &window([1500.0, 900.0]), 901.0), Some(rest));
                let mut remembered = Some(rest);
                for now in [902.2, 902.8] {
                    remembered = watch.note(remembered, &window([1500.0, 900.0]), now);
                }
                assert_eq!(remembered, Some(place([1500.0, 900.0], false)), "{away:?}");
                assert!(watch.waits(902.8).is_none());
            }
        }

        for away in [Seen { full_screen: true, zoomed: true, ..window(SCREEN) }, Seen { size: None, zoomed: true, ..window(SCREEN) }] {
            let mut watch = WindowWatch::told_live(false);
            watch.note(Some(rest), &Seen { zoomed: true, ..window([2560.0, 1335.0]) }, 0.0);
            assert!(watch.waits(0.0).is_some());
            watch.note(Some(rest), &away, 0.1);
            assert!(watch.waits(0.1).is_none(), "{away:?}");
        }
    }

    #[test]
    fn a_window_that_has_just_left_full_screen_is_not_looked_at() {
        for live in [true, false] {
            let mut watch = WindowWatch::told_live(live);
            let rest = place([1240.0, 820.0], true);
            let zoomed = Seen { zoomed: true, ..window([2560.0, 1415.0]) };
            for now in [0.0, 1.0] {
                assert_eq!(watch.note(Some(rest), &zoomed, now), Some(rest));
            }
            assert_eq!(watch.note(Some(rest), &Seen { full_screen: true, zoomed: true, ..window(SCREEN) }, 5.0), Some(rest));

            for now in [9.0, 9.3, 9.6, 9.9] {
                assert_eq!(watch.note(Some(rest), &Seen { zoomed: !live, ..window(SCREEN) }, now), Some(rest), "at {now}");
                let wait = watch.waits(now).map(|w| w.as_secs_f64()).unwrap();
                assert!((wait - (10.05 - now)).abs() < 1e-6, "at {now}: looks again after the moment, {wait}");
            }
            assert_eq!(watch.note(Some(rest), &zoomed, 10.1), Some(rest));
            assert_eq!(watch.note(Some(rest), &zoomed, 11.0), Some(rest));
            assert!(watch.waits(11.0).is_none());
        }
    }

    #[test]
    fn a_window_dragged_wide_and_narrower_again_is_a_window_where_the_system_does_not_say() {
        for per_frame in [1.0, 1.4] {
            let screen = [1728.0, 1117.0];
            let seen = |size: [f32; 2]| Seen { size: Some(size), screen: Some(screen), ..Default::default() };
            let rest = place([1600.0, 950.0], false);
            let mut watch = WindowWatch::told_live(false);
            let mut remembered = watch.note(Some(rest), &seen(rest.size), 0.0);
            let mut size = [1728.0, 950.0];
            let mut now = 1.0;
            for _ in 0..40 {
                remembered = watch.note(remembered, &seen(size), now);
                size = [size[0] - per_frame, size[1] + 3.0];
                now += 1.0 / 60.0;
            }
            for _ in 0..3 {
                remembered = watch.note(remembered, &seen(size), now);
                now += 0.3;
            }
            assert_eq!(remembered, Some(place(size, false)), "{per_frame} pt narrower a frame");
        }

        let mut watch = WindowWatch::told_live(false);
        let rest = place([1300.0, 800.0], true);
        for now in [0.0, 1.0] {
            watch.note(Some(rest), &Seen { zoomed: true, ..window([2560.0, 1335.0]) }, now);
        }
        let mut remembered = Some(rest);
        for frame in 1..=10 {
            remembered = watch.note(remembered, &Seen { zoomed: true, ..window([2560.0 - frame as f32, 1335.0]) }, 2.0 + f64::from(frame) / 60.0);
        }
        assert_eq!(remembered.map(|p| p.zoomed), Some(false), "ten points narrower, a point at a time");

        let mut watch = WindowWatch::told_live(false);
        for now in [0.0, 1.0] {
            watch.note(Some(rest), &Seen { zoomed: true, ..window([2560.0, 1415.0]) }, now);
        }
        let shorter = Seen { zoomed: true, ..window([2560.0, 1385.0]) };
        watch.note(Some(rest), &shorter, 2.0);
        assert_eq!(watch.note(Some(rest), &shorter, 2.6), Some(place([2560.0, 1385.0], false)));
    }

    #[test]
    fn a_zoomed_window_changed_before_it_rested_is_a_window_where_the_system_does_not_say() {
        let rest = place([1240.0, 820.0], true);
        let zoomed = Seen { zoomed: true, ..window([2560.0, 1415.0]) };
        for at in [0.1, 0.3] {
            let mut watch = WindowWatch::told_live(false);
            watch.note(Some(rest), &zoomed, 0.0);
            let dragged = Seen { zoomed: true, ..window([2000.0, 1415.0]) };
            assert_eq!(watch.note(Some(rest), &dragged, at), Some(place([1240.0, 820.0], false)), "dragged at {at}");
            assert_eq!(watch.note(Some(rest), &dragged, at + 0.6), Some(place([2000.0, 1415.0], false)));
        }

        for at in [0.2, 0.52, 0.9] {
            let mut watch = WindowWatch::told_live(false);
            watch.note(Some(rest), &zoomed, 0.0);
            let carried = Seen { size: Some([2560.0, 1415.0]), screen: Some([5120.0, 2880.0]), zoomed: true, ..Default::default() };
            assert_eq!(watch.note(Some(rest), &carried, at).map(|p| p.zoomed), Some(false), "carried at {at}");
        }

        let mut watch = WindowWatch::told_live(false);
        for now in [0.0, 1.0] {
            watch.note(Some(rest), &zoomed, now);
        }
        assert_eq!(watch.note(Some(rest), &Seen { screen: None, ..zoomed }, 2.0), Some(rest));
        assert_eq!(watch.note(Some(rest), &zoomed, 2.1), Some(rest));
    }

    #[test]
    fn a_window_made_out_is_not_taken_for_zoomed_again_on_the_systems_old_word() {
        for away in [Seen { full_screen: true, zoomed: true, ..window(SCREEN) }, Seen { size: None, zoomed: true, ..window(SCREEN) }] {
            let mut watch = WindowWatch::told_live(false);
            let rest = place([1240.0, 820.0], true);
            for now in [0.0, 1.0] {
                watch.note(Some(rest), &Seen { zoomed: true, ..window([2560.0, 1415.0]) }, now);
            }
            let dragged = Seen { zoomed: true, ..window([1500.0, 900.0]) };
            let mut remembered = watch.note(Some(rest), &dragged, 2.0);
            remembered = watch.note(remembered, &dragged, 2.6);
            assert_eq!(remembered, Some(place([1500.0, 900.0], false)));
            remembered = watch.note(remembered, &away, 5.0);
            for now in [8.0, 8.6, 9.2, 30.0] {
                remembered = watch.note(remembered, &dragged, now);
                assert_eq!(remembered, Some(place([1500.0, 900.0], false)), "{away:?} at {now}");
            }
        }
    }

    #[test]
    fn where_the_system_says_only_its_word_counts() {
        let rest = place([1300.0, 800.0], false);
        let mut watch = WindowWatch::told_live(true);
        let mut remembered = Some(rest);
        for (i, size) in [[1300.0, 800.0], [2000.0, 1100.0], [2560.0, 1335.0], [2560.0, 1335.0], [2560.0, 1335.0]].into_iter().enumerate() {
            remembered = watch.note(remembered, &window(size), i as f64 * 0.4);
            assert_eq!(remembered.map(|p| p.zoomed), Some(false));
        }
        assert_eq!(remembered, Some(place([2560.0, 1335.0], false)));

        let mut watch = WindowWatch::default();
        for now in [0.0, 1.0] {
            watch.note(Some(rest), &Seen { zoomed: true, ..window([2560.0, 1335.0]) }, now);
        }
        let zoomed = watch.note(Some(rest), &Seen { zoomed: true, ..window([1500.0, 900.0]) }, 2.0).map(|p| p.zoomed);
        assert_eq!(zoomed, Some(!cfg!(target_os = "macos")), "macOS goes by the size, the others by the word");
    }

    #[test]
    fn nothing_waits_when_a_window_just_back_from_full_screen_goes_away_again() {
        let rest = place([1300.0, 800.0], false);
        for live in [true, false] {
            for away in [Seen { minimized: true, ..window([160.0, 28.0]) }, Seen { full_screen: true, ..window(SCREEN) }] {
                let mut watch = WindowWatch::told_live(live);
                watch.note(Some(rest), &Seen { full_screen: true, ..window(SCREEN) }, 1.0);
                watch.note(Some(rest), &window([1300.0, 800.0]), 2.0);
                assert!(watch.waits(2.0).is_some(), "the moment after full screen");
                for now in [2.1, 2.7, 60.0] {
                    assert_eq!(watch.note(Some(rest), &away, now), Some(rest));
                    assert!(watch.waits(now).is_none(), "{away:?} at {now}");
                }
            }
            let mut watch = WindowWatch::told_live(live);
            watch.note(Some(rest), &window([1300.0, 800.0]), 0.0);
            for now in [1.0, 1.6, 2.2, 60.0] {

                assert_eq!(watch.note(Some(rest), &window(SCREEN), now).map(|p| p.size), Some(rest.size), "covering its screen at {now}");
            }
            assert!(watch.waits(60.0).is_none());
        }
    }

    #[test]
    fn a_window_smaller_than_the_smallest_is_remembered_once() {
        for live in [true, false] {
            let mut watch = WindowWatch::told_live(live);
            let small = window([640.0, 700.0]);
            let mut remembered = watch.note(Some(place([1300.0, 800.0], false)), &small, 0.0);
            remembered = watch.note(remembered.and_then(WindowPlace::checked), &small, 0.6);
            assert_eq!(remembered, Some(place([MIN_SIZE[0], 700.0], false)));
            for frame in 0..20 {
                let now = 1.0 + f64::from(frame) * 0.1;
                assert_eq!(watch.note(remembered.and_then(WindowPlace::checked), &small, now), remembered);
                assert!(watch.waits(now).is_none(), "frame {frame}");
            }
        }
    }

    #[test]
    fn full_screen_and_minimized_windows_are_not_remembered() {
        let rest = place([1300.0, 800.0], false);
        for seen in [
            Seen { full_screen: true, ..window(SCREEN) },
            Seen { full_screen: true, zoomed: true, ..window(SCREEN) },
            Seen { minimized: true, ..window([160.0, 28.0]) },
            Seen { size: None, ..window([0.0, 0.0]) },
        ] {
            for live in [true, false] {
                let mut watch = WindowWatch::told_live(live);
                assert_eq!(watch.note(Some(rest), &seen, 0.0), Some(rest), "{seen:?}");
                assert_eq!(watch.note(Some(rest), &seen, 5.0), Some(rest), "{seen:?}");
                assert_eq!(watch.at_exit(Some(rest), 6.0), Some(rest));
            }
        }
    }

    #[test]
    fn a_size_the_window_rested_at_is_remembered_when_the_app_quits() {
        let rest = place([1300.0, 800.0], false);
        let mut watch = WindowWatch::told_live(true);
        watch.note(Some(rest), &window([1500.0, 900.0]), 1.0);
        assert_eq!(watch.at_exit(Some(rest), 1.3), Some(place([1500.0, 900.0], false)));
        assert_eq!(watch.at_exit(Some(rest), 9.0), Some(rest), "said once");
        let mut watch = WindowWatch::told_live(true);
        watch.note(Some(rest), &window([1500.0, 900.0]), 1.00);
        watch.note(Some(rest), &window([1700.0, 1000.0]), 1.02);
        assert_eq!(watch.at_exit(Some(rest), 1.04), Some(rest), "a size it was passing through");
        assert_eq!(WindowWatch::told_live(true).at_exit(None, 3.0), None);
    }

    #[test]
    fn where_the_window_rests_is_remembered() {
        let at = |pos: [f32; 2]| Seen { position: Some(pos), ..window([1300.0, 800.0]) };
        let rest = Some(WindowPlace { position: Some([100.0, 80.0]), ..place([1300.0, 800.0], false) });
        let moved = Some(WindowPlace { position: Some([900.0, 300.0]), ..place([1300.0, 800.0], false) });
        let mut watch = WindowWatch::told_live(true);
        assert_eq!(watch.note(rest, &at([100.0, 80.0]), 0.0), rest);
        assert_eq!(watch.note(rest, &at([900.0, 300.0]), 1.0), rest, "not at rest yet");
        assert_eq!(watch.note(rest, &at([900.0, 300.0]), 1.6), moved);

        let mut watch = WindowWatch::told_live(true);
        watch.note(rest, &at([900.0, 300.0]), 1.0);
        assert_eq!(watch.at_exit(rest, 1.3), moved);

        let mut watch = WindowWatch::told_live(true);
        let zoomed = Seen { zoomed: true, position: Some([0.0, 25.0]), ..window([2560.0, 1415.0]) };
        assert_eq!(watch.note(moved, &zoomed, 2.0), moved.map(|m| WindowPlace { zoomed: true, ..m }));

        let mut watch = WindowWatch::told_live(true);
        watch.note(moved, &window([1500.0, 900.0]), 3.0);
        assert_eq!(
            watch.note(moved, &window([1500.0, 900.0]), 3.6),
            Some(WindowPlace { position: Some([900.0, 300.0]), ..place([1500.0, 900.0], false) })
        );
    }

    #[test]
    fn the_window_is_seen_in_the_systems_points() {
        use egui::{Rect, ViewportInfo, pos2, vec2};
        let info = ViewportInfo { monitor_size: Some(vec2(1280.0, 720.0)), maximized: Some(true), fullscreen: Some(false), ..Default::default() };
        let content = Rect::from_min_size(pos2(0.0, 0.0), vec2(650.0, 400.0));

        let seen = Seen::of(&info, content, 2.0);
        assert_eq!(
            seen,
            Seen {
                size: Some([1300.0, 800.0]),
                screen: Some([2560.0, 1440.0]),
                position: None,
                zoomed: true,
                full_screen: false,
                minimized: false,
                hidden: false
            }
        );

        let placed = ViewportInfo { outer_rect: Some(Rect::from_min_size(pos2(-600.0, 50.0), vec2(650.0, 430.0))), ..info.clone() };
        assert_eq!(Seen::of(&placed, content, 2.0).position, Some([-1200.0, 100.0]));
        let lost = ViewportInfo { outer_rect: Some(Rect::from_min_size(pos2(f32::NAN, 0.0), vec2(1.0, 1.0))), ..info.clone() };
        assert_eq!(Seen::of(&lost, content, 1.0).position, None, "no place");
        let away = ViewportInfo { maximized: Some(false), fullscreen: Some(true), minimized: Some(true), ..Default::default() };
        let seen = Seen::of(&away, content, 1.0);
        assert!(!seen.zoomed && seen.full_screen && seen.minimized);

        assert_eq!(Seen::of(&ViewportInfo::default(), content, 1.0).size, Some([650.0, 400.0]));

        assert_eq!(Seen::of(&info, content, f32::NAN).size, Some([650.0, 400.0]));
        assert_eq!(Seen::of(&info, Rect::NOTHING, 1.0).size, None);
        assert_eq!(Seen::of(&info, Rect::from_min_size(pos2(0.0, 0.0), vec2(0.0, 0.0)), 1.0).size, None);
    }

    #[test]
    fn what_was_remembered_is_checked_and_never_costs_the_other_settings() {
        #[derive(Deserialize, Debug, PartialEq)]
        struct Settings {
            #[serde(default, deserialize_with = "WindowPlace::lenient")]
            window: Option<WindowPlace>,
            other: u8,
        }
        let read = |window: &str| serde_json::from_str::<Settings>(&format!(r#"{{"window":{window},"other":7}}"#)).map(|s| s.window);
        assert_eq!(read(r#"{"size":[1300.0,800.0],"zoomed":true}"#).unwrap(), Some(place([1300.0, 800.0], true)));
        assert_eq!(read(r#"{"size":[1300,800]}"#).unwrap(), Some(place([1300.0, 800.0], false)));

        let at = |x: f32, y: f32| Some(WindowPlace { position: Some([x, y]), ..place([1300.0, 800.0], false) });
        assert_eq!(read(r#"{"size":[1300,800],"position":[40,60],"zoomed":false}"#).unwrap(), at(40.0, 60.0));
        assert_eq!(read(r#"{"size":[1300,800],"position":[-2000,60]}"#).unwrap(), at(-2000.0, 60.0));
        for no_place in [r#"[1e30,60]"#, r#"[40]"#, r#""left""#, r#"[40,-1e9]"#] {
            let got = read(&format!(r#"{{"size":[1300,800],"position":{no_place}}}"#)).unwrap();
            assert!(got.is_none() || got == Some(place([1300.0, 800.0], false)), "{no_place}: {got:?}");
        }
        assert_eq!(WindowPlace { position: Some([f32::NAN, 0.0]), ..place([1300.0, 800.0], false) }.checked(), Some(place([1300.0, 800.0], false)));
        assert_eq!(read(r#"{"size":[200,100]}"#).unwrap().map(|p| p.size), Some(MIN_SIZE), "too small to be the app's window");
        for odd in [
            "null",
            "{}",
            r#""x""#,
            "5",
            "[]",
            "true",
            r#"{"size":[1,2,3]}"#,
            r#"{"size":[1]}"#,
            r#"{"size":"big"}"#,
            r#"{"size":[null,800]}"#,
            r#"{"size":[1300,800],"zoomed":1}"#,
            r#"{"size":[0,0]}"#,
            r#"{"size":[-5,800]}"#,
            r#"{"size":[1e39,800]}"#,
            r#"{"size":[99999,800]}"#,
        ] {
            assert_eq!(read(odd).unwrap(), None, "{odd}");
        }
        assert_eq!(serde_json::from_str::<Settings>(r#"{"other":7}"#).unwrap(), Settings { window: None, other: 7 }, "settings from before");

        let written = serde_json::to_string(&place([1300.5, 800.25], true)).unwrap();
        assert_eq!(read(&written).unwrap(), Some(place([1300.5, 800.25], true)));
        for size in [[f32::NAN, 800.0], [f32::INFINITY, 800.0], [0.5, 800.0]] {
            assert_eq!(place(size, false).checked(), None, "{size:?}");
        }
    }

    #[test]
    fn the_window_is_maximized_once_it_shows_and_again_if_it_only_says_so() {
        use egui::ViewportCommand as C;
        let mut s = StartPlace::new(true);
        assert!(s.step(&Seen::default(), 0.0, 1.0).is_empty(), "not shown yet");
        assert!(s.step(&window([1300.0, 800.0]), 0.0, 1.0).is_empty(), "a frame first");
        assert_eq!(s.step(&window([1300.0, 800.0]), 0.2, 1.0), vec![C::Maximized(true)]);
        assert!(s.step(&window([1300.0, 800.0]), 0.3, 1.0).is_empty(), "the system animates");

        let half = Seen { zoomed: true, ..window([1280.0, 1400.0]) };
        assert_eq!(s.step(&half, 1.0, 1.0), vec![C::Maximized(false), C::Maximized(true)]);
        let full = Seen { zoomed: true, ..window([2560.0, 1392.0]) };
        assert!(s.step(&full, 1.2, 1.0).is_empty());
        assert!(s.step(&full, 1.7, 1.0).is_empty() && s.done());
        assert_eq!(s.waits(), None);

        let mut s = StartPlace::new(true);
        s.step(&window([1300.0, 800.0]), 0.0, 1.0);
        s.step(&window([1300.0, 800.0]), 0.2, 1.0);
        assert!(s.step(&full, 1.0, 1.0).is_empty() && s.done());

        let mut s = StartPlace::new(true);
        s.step(&window([1300.0, 800.0]), 0.0, 1.0);
        s.step(&window([1300.0, 800.0]), 0.2, 1.0);
        assert_eq!(s.step(&half, 1.0, 1.0).len(), 2);
        assert!(s.step(&half, 2.0, 1.0).is_empty() && s.done());

        let mut s = StartPlace::new(false);
        let big = Seen { size: Some([3000.0, 2000.0]), screen: Some([1920.0, 1080.0]), ..Default::default() };
        assert_eq!(s.step(&big, 0.0, 1.0), vec![C::InnerSize(egui::vec2(1728.0, 972.0))]);
        assert!(s.done() && s.step(&big, 1.0, 1.0).is_empty());
        let mut s = StartPlace::new(false);
        assert!(s.step(&window([1300.0, 800.0]), 0.0, 1.0).is_empty() && s.done());

        let mut s = StartPlace::new(true);
        assert!(s.step(&Seen { full_screen: true, ..window([2560.0, 1440.0]) }, 1.0, 1.0).is_empty());

        assert!(s.step(&Seen { full_screen: true, ..window([2560.0, 1440.0]) }, 6.5, 1.0).is_empty());
        assert!(s.done() && s.waits().is_none());

        let mut s = StartPlace::new(true);
        assert!(s.step(&Seen::default(), 0.0, 1.0).is_empty());
        assert!(s.step(&Seen::default(), 5.5, 1.0).is_empty() && s.done());

        let mut s = StartPlace::new(false);
        assert_eq!(s.step(&big, 0.0, 2.0), vec![C::InnerSize(egui::vec2(864.0, 486.0))]);
    }

    /// Given a window sent to another catalog's frame, then it goes there place first, then size,
    /// in the interface's points; a zoomed window leaves its zoom first, and a zoomed frame is
    /// zoomed again last, so the frame given is the one it goes back to.
    #[test]
    fn a_window_is_moved_place_first_and_zoomed_last() {
        use egui::ViewportCommand as C;
        let frame = |zoomed| WindowPlace { size: [1200.0, 800.0], zoomed, position: Some([300.0, 60.0]) };
        let moved = |zoomed| [C::OuterPosition(egui::pos2(200.0, 40.0)), C::InnerSize(egui::vec2(800.0, 800.0 / 1.5))].map(|c| (c, zoomed));
        let [(place, _), (size, _)] = moved(false);
        assert_eq!(moved_to(frame(false), false, 1.5), vec![place.clone(), size.clone()], "a window to a window");
        assert_eq!(moved_to(frame(false), true, 1.5), vec![C::Maximized(false), place.clone(), size.clone()], "out of its zoom first");
        assert_eq!(moved_to(frame(true), false, 1.5), vec![place.clone(), size.clone(), C::Maximized(true)], "zoomed last");
        assert_eq!(
            moved_to(frame(true), true, 1.5),
            vec![C::Maximized(false), place, size, C::Maximized(true)],
            "a zoomed window to a zoomed frame takes that frame to go back to"
        );
        assert_eq!(moved_to(frame(false), false, f32::NAN).len(), 2, "a zoom that is not one is taken as none");
    }

    /// Given a window at rest, when the app is hidden (or the window minimized) and the system
    /// reports it at another frame meanwhile, then nothing of that is remembered, and the window
    /// is remembered again once it is back.
    #[test]
    fn a_hidden_or_minimized_window_is_not_remembered() {
        for (hidden, minimized) in [(true, false), (false, true)] {
            let mut watch = WindowWatch::told_live(true);
            let rest = Some(WindowPlace { size: [1200.0, 800.0], zoomed: false, position: Some([10.0, 10.0]) });
            let away = Seen {
                size: Some([1000.0, 700.0]),
                screen: Some(SCREEN),
                position: Some([-32000.0, -32000.0]),
                hidden,
                minimized,
                ..Default::default()
            };
            let mut remembered = rest;
            for i in 0..20 {
                remembered = watch.note(remembered, &away, f64::from(i) * 0.1);
            }
            assert_eq!(remembered, rest, "hidden {hidden}, minimized {minimized}");
            assert!(watch.waits(2.0).is_none(), "nothing waits to be remembered");
            let back = Seen { size: Some([1000.0, 700.0]), screen: Some(SCREEN), position: Some([50.0, 60.0]), ..Default::default() };
            remembered = watch.note(remembered, &back, 3.0);
            remembered = watch.note(remembered, &back, 3.6);
            assert_eq!(remembered.map(|r| r.size), Some([1000.0, 700.0]), "seen again once back");
        }
    }
}
