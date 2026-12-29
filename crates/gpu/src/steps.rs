//! Start-up steps in the log: a line before a step that can get stuck (a graphics driver that never
//! answers) and one after it, so the last line of a start that stopped names where.

use std::time::Instant;

/// One step under way. [`Step::done`] is not called on drop: a step that didn't finish says nothing more.
#[must_use = "call done() when the step ends"]
pub struct Step {
    what: String,
    since: Instant,
}

impl Step {
    /// Logs that `what` has started. The line is written before this returns.
    pub fn begin(what: impl Into<String>) -> Step {
        let what = what.into();
        log::info!("start-up: {what}: started");
        Step { what, since: Instant::now() }
    }

    /// Logs that the step ended, and how long it took.
    pub fn done(self) {
        self.ended("done");
    }

    /// [`Step::done`] with an outcome of its own.
    pub fn ended(self, outcome: &str) {
        log::info!("start-up: {}: {outcome} in {} ms", self.what, self.since.elapsed().as_millis());
    }
}

thread_local! {
    static DRIVER_ASKS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Count a call on this thread that may ask a graphics driver, or wait for one that is asking.
pub(crate) fn note_driver_ask() {
    DRIVER_ASKS.with(|n| n.set(n.get().saturating_add(1)));
}

/// How many calls on this thread could have asked a graphics driver or waited for one: tests check
/// that start-up makes none on the main thread, where a driver that never answers hides the window.
#[doc(hidden)]
pub fn driver_asks_on_this_thread() -> u64 {
    DRIVER_ASKS.with(std::cell::Cell::get)
}

/// `f` between the two lines of the step `what`.
pub fn run<T>(what: impl Into<String>, f: impl FnOnce() -> T) -> T {
    let step = Step::begin(what);
    let made = f();
    step.done();
    made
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

    #[test]
    fn a_step_says_that_it_started_before_it_runs_and_how_it_ended() {
        captured::install();
        let inside = run("a test step", || captured::lines_with("a test step"));
        assert_eq!(inside, ["start-up: a test step: started"], "written before the work begins");
        let lines = captured::lines_with("a test step");
        assert_eq!(lines.len(), 2);
        assert!(lines[1].starts_with("start-up: a test step: done in ") && lines[1].ends_with(" ms"), "{lines:?}");
    }

    #[test]
    fn a_step_that_never_ends_says_only_that_it_started() {
        captured::install();
        drop(Step::begin("a hung step"));
        assert_eq!(captured::lines_with("a hung step"), ["start-up: a hung step: started"]);
    }

    /// (no driver is needed: a backend with no cards answers too)
    #[test]
    fn listing_the_graphics_cards_is_logged_before_and_after() {
        captured::install();
        let _ = crate::backend::list_adapters("for a test", wgpu::Backends::empty());
        let lines = captured::lines_with("graphics cards for a test");
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].ends_with(": started") && lines[0].contains("listing Backends(0x0)"), "{lines:?}");
        assert!(lines[1].contains(": done in "), "{lines:?}");
    }

    #[test]
    fn listing_the_graphics_cards_again_is_logged_and_counted() {
        captured::install();
        let before = driver_asks_on_this_thread();
        let _ = crate::refresh_adapters();
        assert!(driver_asks_on_this_thread() > before);
        if crate::backend::compute_backends().is_some() {
            let lines = captured::lines_with("graphics cards again");
            assert!(lines.iter().any(|l| l.ends_with(": started")) && lines.iter().any(|l| l.contains(": done in ")), "{lines:?}");
        }
    }
}
