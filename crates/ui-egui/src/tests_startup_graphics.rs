//! Start-up never asks a graphics driver on the main thread: a driver that doesn't answer there
//! leaves the app running with no window.

use lcc_engine::Session;
use lcc_engine::gpu::steps::driver_asks_on_this_thread;

use crate::LccApp;
use crate::headless::Headless;
use crate::state::ViewMode;

fn asks_nothing(set_up: impl FnOnce(&mut LccApp)) {
    let before = driver_asks_on_this_thread();
    let mut app = LccApp::new(Session::with_demo(), Default::default());
    set_up(&mut app);
    let mut h = Headless::new(app, [1300.0, 900.0], 1.0);
    for _ in 0..5 {
        h.step();
    }
    assert_eq!(driver_asks_on_this_thread(), before, "start-up made a call that can wait for a graphics driver");
}

#[test]
fn the_start_up_frames_never_ask_a_graphics_driver_on_the_main_thread() {
    asks_nothing(|_| {});
}

/// The view is remembered, and People asks where the face models run.
#[test]
fn a_start_in_the_people_view_never_asks_a_graphics_driver_on_the_main_thread() {
    asks_nothing(|app| app.ui.view = ViewMode::People);
}
