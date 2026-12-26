//! The log's last start-up steps: preparing the first frame, drawing it, then showing it. The window
//! appears once a frame is presented: one has had a surface to be painted into, and a later one is
//! drawn. egui can draw one frame in several passes, so frames are told apart by their number.

use lcc_engine::gpu::steps::Step;
use std::time::Duration;

/// Frames asked for at once before a window that gets no surface is only looked at now and then.
const EAGER_FRAMES: u64 = 10;
const LATER: Duration = Duration::from_millis(100);

#[derive(Default)]
pub enum FirstFrame {
    #[default]
    NotYet,
    Preparing(Step),
    Drawing(Step, u64),
    Showing(Step, u64),
    Shown,
}

impl FirstFrame {
    /// The app is set up: until the first frame is drawn, the app's logic and eframe are at work.
    pub fn prepare(&mut self) {
        *self = FirstFrame::Preparing(Step::begin("preparing the first frame"));
    }

    /// Frame number `frame` is about to be drawn (again, for a later pass of it). `acquired`: an
    /// earlier frame has had a surface.
    pub fn starts(&mut self, frame: u64, acquired: bool) {
        *self = match std::mem::replace(self, FirstFrame::Shown) {
            FirstFrame::NotYet => FirstFrame::Drawing(Step::begin("drawing the first frame"), frame),
            FirstFrame::Preparing(step) => {
                step.done();
                FirstFrame::Drawing(Step::begin("drawing the first frame"), frame)
            }
            FirstFrame::Showing(step, first) if frame > first && acquired => {
                step.done();
                FirstFrame::Shown
            }
            other => other,
        };
    }

    /// Frame number `frame` is drawn. While the first one is not on screen yet, when to ask for
    /// another (an idle window draws none).
    pub fn drawn(&mut self, frame: u64) -> Option<Duration> {
        *self = match std::mem::replace(self, FirstFrame::Shown) {
            FirstFrame::Drawing(step, first) => {
                step.done();
                FirstFrame::Showing(Step::begin("showing the first frame"), first)
            }
            other => other,
        };
        match self {
            FirstFrame::Showing(_, first) if frame.saturating_sub(*first) < EAGER_FRAMES => Some(Duration::ZERO),
            FirstFrame::Showing(..) => Some(LATER),
            _ => None,
        }
    }
}

/// Every log line of this test binary. Tests run in parallel: look for lines of their own.
#[cfg(test)]
#[allow(clippy::unwrap_used)]
pub(crate) mod captured {
    use std::sync::{Mutex, Once};

    static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

    struct Capture;

    impl log::Log for Capture {
        fn enabled(&self, _: &log::Metadata<'_>) -> bool {
            true
        }
        fn log(&self, r: &log::Record<'_>) {
            LINES.lock().unwrap().push(r.args().to_string());
        }
        fn flush(&self) {}
    }

    pub(crate) fn install() {
        static ONCE: Once = Once::new();
        ONCE.call_once(|| {
            log::set_logger(&Capture).unwrap();
            log::set_max_level(log::LevelFilter::Info);
        });
    }

    /// The lines that contain `text`.
    pub(crate) fn lines_with(text: &str) -> Vec<String> {
        LINES.lock().unwrap().iter().filter(|l| l.contains(text)).cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said() -> Vec<String> {
        captured::lines_with("the first frame")
    }

    #[test]
    fn the_first_frame_is_drawn_then_shown_and_logged_once() {
        captured::install();
        let mut f = FirstFrame::default();
        f.prepare();
        assert_eq!(said(), ["start-up: preparing the first frame: started"]);
        f.starts(7, false);
        assert!(said()[1].starts_with("start-up: preparing the first frame: done"), "{:?}", said());
        assert_eq!(said()[2], "start-up: drawing the first frame: started");
        assert_eq!(f.drawn(7), Some(Duration::ZERO), "the first frame asks for a second one");
        // a second pass of the same frame: nothing is on screen yet
        f.starts(7, true);
        assert_eq!(f.drawn(7), Some(Duration::ZERO), "still the first frame");
        let lines = said();
        assert_eq!(lines.len(), 5, "{lines:?}");
        assert!(lines[3].starts_with("start-up: drawing the first frame: done"), "{lines:?}");
        assert_eq!(lines[4], "start-up: showing the first frame: started");
        // later frames of a window that is still hidden: they had no surface
        f.starts(8, false);
        assert_eq!(f.drawn(8), Some(Duration::ZERO));
        f.starts(30, false);
        assert_eq!(f.drawn(30), Some(LATER), "no tight loop for a window that never gets one");
        assert_eq!(said().len(), 5, "nothing is on screen yet");
        f.starts(31, true);
        assert!(said()[5].starts_with("start-up: showing the first frame: done"), "{:?}", said());
        for frame in 31..100 {
            f.starts(frame, true);
            assert_eq!(f.drawn(frame), None);
        }
        assert_eq!(said().len(), 6, "later frames say nothing");
    }
}
