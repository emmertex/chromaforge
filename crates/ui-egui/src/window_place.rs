use serde::{Deserialize, Serialize};

pub const DEFAULT_SIZE: [f32; 2] = [1600.0, 1000.0];

pub const MIN_SIZE: [f32; 2] = [900.0, 560.0];
/// Smallest the Secondary Display's window gets.
pub const SECOND_MIN_SIZE: [f32; 2] = [480.0, 320.0];
/// Maximum window width/height; a larger settings number is not a size.
const MAX_SIDE: f32 = 16_384.0;

const SETTLED_SECONDS: f64 = 0.5;

const SETTLED_AT_EXIT_SECONDS: f64 = 0.15;

const SAME_WITHIN: f32 = 1.5;

const LOOK_AGAIN_MARGIN_SECONDS: f64 = 0.05;

const AFTER_FULL_SCREEN_SECONDS: f64 = 1.0;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowPlace {
    pub size: [f32; 2],

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<[f32; 2]>,
}

fn size_is_one(size: [f32; 2]) -> bool {
    size.iter().all(|s| s.is_finite() && (1.0..=MAX_SIDE).contains(s))
}

/// `size`, or the minimum where smaller (WM ignoring the minimum, a script): the remembered size is always one the
/// window opens at.
fn at_least(size: [f32; 2], min: [f32; 2]) -> [f32; 2] {
    [size[0].max(min[0]), size[1].max(min[1])]
}

fn position_is_one(pos: [f32; 2]) -> bool {
    pos.iter().all(|p| p.is_finite() && (-MAX_SIDE..=MAX_SIDE).contains(p))
}

impl WindowPlace {
    pub fn checked(self) -> Option<WindowPlace> {
        self.checked_at_least(MIN_SIZE)
    }

    /// As [`WindowPlace::checked`] for a window whose minimum is `min` (Secondary Display).
    pub fn checked_at_least(self, min: [f32; 2]) -> Option<WindowPlace> {
        size_is_one(self.size).then(|| WindowPlace { size: at_least(self.size, min), position: self.position.filter(|p| position_is_one(*p)) })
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

    pub full_screen: bool,
    pub minimized: bool,
    /// Off screen though not minimized: app hidden (⌘H) or window wholly covered. Nothing seen then is taken (a system
    /// may report a hidden window somewhere it is not).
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
            full_screen: info.fullscreen == Some(true),
            minimized: info.minimized == Some(true),
            hidden: info.occluded == Some(true),
        }
    }
}

#[derive(Debug)]
pub struct WindowWatch {
    resting: Option<(WindowPlace, f64)>,

    full_screen: bool,

    back_from_full_screen: Option<f64>,
    /// Minimum size: a smaller size seen is remembered as this.
    min: [f32; 2],
}

impl Default for WindowWatch {
    fn default() -> Self {
        WindowWatch { resting: None, full_screen: false, back_from_full_screen: None, min: MIN_SIZE }
    }
}

impl WindowWatch {
    /// Watch for a window whose minimum is `min` (Secondary Display).
    pub fn at_least(self, min: [f32; 2]) -> WindowWatch {
        WindowWatch { min, ..self }
    }

    /// Window `seen` at `now` (seconds), `remembered` = what settings hold: returns what they should hold: the
    /// window's frame as it is, once it has rested briefly (a zoomed window is just a big frame). Minimized, hidden,
    /// full-screen (or just left full screen) changes nothing.
    pub fn note(&mut self, remembered: Option<WindowPlace>, seen: &Seen, now: f64) -> Option<WindowPlace> {
        if seen.full_screen {
            self.full_screen = true;
            self.back_from_full_screen = None;
            self.resting = None;
            return remembered;
        }
        if std::mem::take(&mut self.full_screen) {
            self.back_from_full_screen = Some(now + AFTER_FULL_SCREEN_SECONDS);
        }
        if seen.minimized || seen.hidden {
            self.back_from_full_screen = None;
            self.resting = None;
            return remembered;
        }
        if self.back_from_full_screen.is_some_and(|until| now < until) {
            self.resting = None;
            return remembered;
        }
        self.back_from_full_screen = None;
        let Some(size) = seen.size else {
            self.resting = None;
            return remembered;
        };

        let position = seen.position.or_else(|| remembered.and_then(|r| r.position));
        let place = WindowPlace { size: at_least(size, self.min), position };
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

        remembered
    }

    pub fn waits(&self, now: f64) -> Option<std::time::Duration> {
        let (since, wait) = match (self.back_from_full_screen, self.resting) {
            (Some(until), _) => (until - AFTER_FULL_SCREEN_SECONDS, AFTER_FULL_SCREEN_SECONDS),
            (None, Some((_, since))) => (since, SETTLED_SECONDS),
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

const FIT_TO_SCREEN: f32 = 0.9;

const PLACE_WITHIN_SECONDS: f64 = 5.0;

#[derive(Debug)]
pub struct StartPlace {
    first_step: Option<f64>,
    done: bool,
}

impl Default for StartPlace {
    fn default() -> Self {
        StartPlace::new()
    }
}

impl StartPlace {
    pub fn new() -> StartPlace {
        StartPlace { first_step: None, done: false }
    }

    pub fn done(&self) -> bool {
        self.done
    }

    /// Once the window is on screen, fit it to the screen if it is larger than the screen. A window that fills the
    /// screen is left as it is.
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
        self.done = true;
        if size[0] > screen[0] + SAME_WITHIN || size[1] > screen[1] + SAME_WITHIN {
            let fit = [(screen[0] * FIT_TO_SCREEN).max(MIN_SIZE[0]), (screen[1] * FIT_TO_SCREEN).max(MIN_SIZE[1])];

            let zoom = if zoom.is_finite() && zoom > 0.0 { zoom } else { 1.0 };
            return vec![egui::ViewportCommand::InnerSize(egui::vec2(fit[0] / zoom, fit[1] / zoom))];
        }
        Vec::new()
    }

    pub fn waits(&self) -> Option<std::time::Duration> {
        (!self.done).then(|| std::time::Duration::from_millis(100))
    }
}

/// What moves a window to `place` (system points; commands in interface points, scaled by `zoom`): its place, then
/// its size. Nothing about zoom: no un-zoom, no maximize.
pub fn moved_to(place: WindowPlace, zoom: f32) -> Vec<egui::ViewportCommand> {
    let zoom = if zoom.is_finite() && zoom > 0.0 { zoom } else { 1.0 };
    let mut out = Vec::new();
    if let Some([x, y]) = place.position {
        out.push(egui::ViewportCommand::OuterPosition(egui::pos2(x / zoom, y / zoom)));
    }
    out.push(egui::ViewportCommand::InnerSize(egui::vec2(place.size[0] / zoom, place.size[1] / zoom)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: [f32; 2] = [2560.0, 1440.0];

    fn window(size: [f32; 2]) -> Seen {
        Seen { size: Some(size), screen: Some(SCREEN), ..Default::default() }
    }

    fn place(size: [f32; 2]) -> WindowPlace {
        WindowPlace { size, position: None }
    }

    #[test]
    fn a_window_is_remembered_at_the_size_it_comes_to_rest_at() {
        {
            let mut watch = WindowWatch::default();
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
            assert_eq!(remembered, Some(place([1300.0, 800.0])));
            assert!(watch.waits(0.9).is_none());

            assert_eq!(watch.note(remembered, &window([1300.0, 800.0]), 5.0), remembered);
            assert!(watch.waits(5.0).is_none());
        }
    }

    #[test]
    fn nothing_waits_while_the_window_is_full_screen_or_minimized() {
        let rest = place([1300.0, 800.0]);
        {
            for away in [
                Seen { full_screen: true, ..window(SCREEN) },
                Seen { minimized: true, ..window([160.0, 28.0]) },
                Seen { size: None, ..window(SCREEN) },
            ] {
                let mut watch = WindowWatch::default();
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
                assert_eq!(remembered, Some(place([1500.0, 900.0])), "{away:?}");
                assert!(watch.waits(902.8).is_none());
            }
        }

        for away in [Seen { full_screen: true, ..window(SCREEN) }, Seen { size: None, ..window(SCREEN) }] {
            let mut watch = WindowWatch::default();
            watch.note(Some(rest), &window([2560.0, 1335.0]), 0.0);
            assert!(watch.waits(0.0).is_some());
            watch.note(Some(rest), &away, 0.1);
            assert!(watch.waits(0.1).is_none(), "{away:?}");
        }
    }

    #[test]
    fn a_window_that_has_just_left_full_screen_is_not_looked_at() {
        {
            let mut watch = WindowWatch::default();
            let rest = place([1240.0, 820.0]);
            let zoomed = window([2560.0, 1415.0]);
            assert_eq!(watch.note(Some(rest), &zoomed, 0.0), Some(rest));
            assert_eq!(watch.note(Some(rest), &Seen { full_screen: true, ..window(SCREEN) }, 5.0), Some(rest));

            for now in [9.0, 9.3, 9.6, 9.9] {
                assert_eq!(watch.note(Some(rest), &window(SCREEN), now), Some(rest), "at {now}");
                let wait = watch.waits(now).map(|w| w.as_secs_f64()).unwrap();
                assert!((wait - (10.05 - now)).abs() < 1e-6, "at {now}: looks again after the moment, {wait}");
            }
            assert_eq!(watch.note(Some(rest), &zoomed, 10.1), Some(rest), "not before it rests");
            assert_eq!(watch.note(Some(rest), &zoomed, 11.0), Some(place([2560.0, 1415.0])), "then it is the frame it is");
            assert!(watch.waits(11.0).is_none());
        }
    }

    #[test]
    fn nothing_waits_when_a_window_just_back_from_full_screen_goes_away_again() {
        let rest = place([1300.0, 800.0]);
        {
            for away in [Seen { minimized: true, ..window([160.0, 28.0]) }, Seen { full_screen: true, ..window(SCREEN) }] {
                let mut watch = WindowWatch::default();
                watch.note(Some(rest), &Seen { full_screen: true, ..window(SCREEN) }, 1.0);
                watch.note(Some(rest), &window([1300.0, 800.0]), 2.0);
                assert!(watch.waits(2.0).is_some(), "the moment after full screen");
                for now in [2.1, 2.7, 60.0] {
                    assert_eq!(watch.note(Some(rest), &away, now), Some(rest));
                    assert!(watch.waits(now).is_none(), "{away:?} at {now}");
                }
            }
            let mut watch = WindowWatch::default();
            watch.note(Some(rest), &window([1300.0, 800.0]), 0.0);
            assert_eq!(watch.note(Some(rest), &window(SCREEN), 1.0).map(|p| p.size), Some(rest.size), "not before it rests");
            assert_eq!(watch.note(Some(rest), &window(SCREEN), 1.6).map(|p| p.size), Some(SCREEN), "then the frame it covers its screen with");
            assert!(watch.waits(60.0).is_none());
        }
    }

    #[test]
    fn a_window_smaller_than_the_smallest_is_remembered_once() {
        {
            let mut watch = WindowWatch::default();
            let small = window([640.0, 700.0]);
            let mut remembered = watch.note(Some(place([1300.0, 800.0])), &small, 0.0);
            remembered = watch.note(remembered.and_then(WindowPlace::checked), &small, 0.6);
            assert_eq!(remembered, Some(place([MIN_SIZE[0], 700.0])));
            for frame in 0..20 {
                let now = 1.0 + f64::from(frame) * 0.1;
                assert_eq!(watch.note(remembered.and_then(WindowPlace::checked), &small, now), remembered);
                assert!(watch.waits(now).is_none(), "frame {frame}");
            }
        }
    }

    #[test]
    fn full_screen_and_minimized_windows_are_not_remembered() {
        let rest = place([1300.0, 800.0]);
        for seen in [
            Seen { full_screen: true, ..window(SCREEN) },
            Seen { full_screen: true, ..window(SCREEN) },
            Seen { minimized: true, ..window([160.0, 28.0]) },
            Seen { size: None, ..window([0.0, 0.0]) },
        ] {
            {
                let mut watch = WindowWatch::default();
                assert_eq!(watch.note(Some(rest), &seen, 0.0), Some(rest), "{seen:?}");
                assert_eq!(watch.note(Some(rest), &seen, 5.0), Some(rest), "{seen:?}");
                assert_eq!(watch.at_exit(Some(rest), 6.0), Some(rest));
            }
        }
    }

    #[test]
    fn a_size_the_window_rested_at_is_remembered_when_the_app_quits() {
        let rest = place([1300.0, 800.0]);
        let mut watch = WindowWatch::default();
        watch.note(Some(rest), &window([1500.0, 900.0]), 1.0);
        assert_eq!(watch.at_exit(Some(rest), 1.3), Some(place([1500.0, 900.0])));
        assert_eq!(watch.at_exit(Some(rest), 9.0), Some(rest), "said once");
        let mut watch = WindowWatch::default();
        watch.note(Some(rest), &window([1500.0, 900.0]), 1.00);
        watch.note(Some(rest), &window([1700.0, 1000.0]), 1.02);
        assert_eq!(watch.at_exit(Some(rest), 1.04), Some(rest), "a size it was passing through");
        assert_eq!(WindowWatch::default().at_exit(None, 3.0), None);
    }

    #[test]
    fn where_the_window_rests_is_remembered() {
        let at = |pos: [f32; 2]| Seen { position: Some(pos), ..window([1300.0, 800.0]) };
        let rest = Some(WindowPlace { position: Some([100.0, 80.0]), ..place([1300.0, 800.0]) });
        let moved = Some(WindowPlace { position: Some([900.0, 300.0]), ..place([1300.0, 800.0]) });
        let mut watch = WindowWatch::default();
        assert_eq!(watch.note(rest, &at([100.0, 80.0]), 0.0), rest);
        assert_eq!(watch.note(rest, &at([900.0, 300.0]), 1.0), rest, "not at rest yet");
        assert_eq!(watch.note(rest, &at([900.0, 300.0]), 1.6), moved);

        let mut watch = WindowWatch::default();
        watch.note(rest, &at([900.0, 300.0]), 1.0);
        assert_eq!(watch.at_exit(rest, 1.3), moved);

        let mut watch = WindowWatch::default();
        let zoomed = Seen { position: Some([0.0, 25.0]), ..window([2560.0, 1415.0]) };
        assert_eq!(watch.note(moved, &zoomed, 2.0), moved);

        let mut watch = WindowWatch::default();
        watch.note(moved, &window([1500.0, 900.0]), 3.0);
        assert_eq!(watch.note(moved, &window([1500.0, 900.0]), 3.6), Some(WindowPlace { position: Some([900.0, 300.0]), ..place([1500.0, 900.0]) }));
    }

    #[test]
    fn the_window_is_seen_in_the_systems_points() {
        use egui::{Rect, ViewportInfo, pos2, vec2};
        let info = ViewportInfo { monitor_size: Some(vec2(1280.0, 720.0)), maximized: Some(true), fullscreen: Some(false), ..Default::default() };
        let content = Rect::from_min_size(pos2(0.0, 0.0), vec2(650.0, 400.0));

        let seen = Seen::of(&info, content, 2.0);
        assert_eq!(
            seen,
            Seen { size: Some([1300.0, 800.0]), screen: Some([2560.0, 1440.0]), position: None, full_screen: false, minimized: false, hidden: false }
        );

        let placed = ViewportInfo { outer_rect: Some(Rect::from_min_size(pos2(-600.0, 50.0), vec2(650.0, 430.0))), ..info.clone() };
        assert_eq!(Seen::of(&placed, content, 2.0).position, Some([-1200.0, 100.0]));
        let lost = ViewportInfo { outer_rect: Some(Rect::from_min_size(pos2(f32::NAN, 0.0), vec2(1.0, 1.0))), ..info.clone() };
        assert_eq!(Seen::of(&lost, content, 1.0).position, None, "no place");
        let away = ViewportInfo { maximized: Some(false), fullscreen: Some(true), minimized: Some(true), ..Default::default() };
        let seen = Seen::of(&away, content, 1.0);
        assert!(seen.full_screen && seen.minimized);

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
        assert_eq!(read(r#"{"size":[1300.0,800.0],"zoomed":true}"#).unwrap(), Some(place([1300.0, 800.0])));
        assert_eq!(read(r#"{"size":[1300,800]}"#).unwrap(), Some(place([1300.0, 800.0])));

        let at = |x: f32, y: f32| Some(WindowPlace { position: Some([x, y]), ..place([1300.0, 800.0]) });
        assert_eq!(read(r#"{"size":[1300,800],"position":[40,60],"zoomed":false}"#).unwrap(), at(40.0, 60.0));
        assert_eq!(read(r#"{"size":[1300,800],"position":[-2000,60]}"#).unwrap(), at(-2000.0, 60.0));
        for no_place in [r#"[1e30,60]"#, r#"[40]"#, r#""left""#, r#"[40,-1e9]"#] {
            let got = read(&format!(r#"{{"size":[1300,800],"position":{no_place}}}"#)).unwrap();
            assert!(got.is_none() || got == Some(place([1300.0, 800.0])), "{no_place}: {got:?}");
        }
        assert_eq!(WindowPlace { position: Some([f32::NAN, 0.0]), ..place([1300.0, 800.0]) }.checked(), Some(place([1300.0, 800.0])));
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
            r#"{"size":[0,0]}"#,
            r#"{"size":[-5,800]}"#,
            r#"{"size":[1e39,800]}"#,
            r#"{"size":[99999,800]}"#,
        ] {
            assert_eq!(read(odd).unwrap(), None, "{odd}");
        }
        assert_eq!(serde_json::from_str::<Settings>(r#"{"other":7}"#).unwrap(), Settings { window: None, other: 7 }, "settings from before");

        let written = serde_json::to_string(&place([1300.5, 800.25])).unwrap();
        assert_eq!(read(&written).unwrap(), Some(place([1300.5, 800.25])));
        for size in [[f32::NAN, 800.0], [f32::INFINITY, 800.0], [0.5, 800.0]] {
            assert_eq!(place(size).checked(), None, "{size:?}");
        }
    }

    /// A window at rest, app hidden (or window minimized) while the system reports another frame: none of that is
    /// remembered; remembering resumes once it is back.
    #[test]
    fn a_hidden_or_minimized_window_is_not_remembered() {
        for (hidden, minimized) in [(true, false), (false, true)] {
            let mut watch = WindowWatch::default();
            let rest = Some(WindowPlace { size: [1200.0, 800.0], position: Some([10.0, 10.0]) });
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

    #[test]
    fn a_window_that_fills_its_screen_is_remembered_as_the_frame_it_is() {
        let mut watch = WindowWatch::default();
        let rest = place([1300.0, 800.0]);
        let mut remembered = watch.note(Some(rest), &window(SCREEN), 0.0);
        assert_eq!(remembered, Some(rest), "not before it rests");
        remembered = watch.note(remembered, &window(SCREEN), 0.6);
        assert_eq!(remembered, Some(place(SCREEN)), "the record follows a full-screen-sized window");
        remembered = watch.note(remembered, &window([1400.0, 900.0]), 1.0);
        remembered = watch.note(remembered, &window([1400.0, 900.0]), 1.6);
        assert_eq!(remembered, Some(place([1400.0, 900.0])), "and follows it back, with nothing kept of the zoom");
    }

    #[test]
    fn a_window_is_moved_by_its_place_and_size_only() {
        let at = WindowPlace { size: [1300.0, 800.0], position: Some([100.0, 80.0]) };
        assert_eq!(
            moved_to(at, 2.0),
            vec![egui::ViewportCommand::OuterPosition(egui::pos2(50.0, 40.0)), egui::ViewportCommand::InnerSize(egui::vec2(650.0, 400.0)),],
            "no un-zoom before, no maximize after"
        );
        assert_eq!(moved_to(place([900.0, 600.0]), 1.0), vec![egui::ViewportCommand::InnerSize(egui::vec2(900.0, 600.0))]);
    }

    #[test]
    fn a_record_with_a_zoom_flag_still_loads_and_is_written_without_it() {
        let read = |json: &str| serde_json::from_str::<Option<WindowPlace>>(json).map(|p| p.and_then(WindowPlace::checked));
        let old = read(r#"{"size":[1300,800],"position":[40,60],"zoomed":true}"#).unwrap();
        assert_eq!(old, Some(WindowPlace { size: [1300.0, 800.0], position: Some([40.0, 60.0]) }));
        let written = serde_json::to_string(&old).unwrap();
        assert!(!written.contains("zoom"), "{written}");
    }
}
