use egui::ViewportCommand;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gesture {

    DragStarted,

    DoubleClicked,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WindowState {

    pub maximized: bool,

    pub fullscreen: bool,
}

pub fn command_for(gesture: Gesture, window: WindowState) -> Option<ViewportCommand> {
    if window.fullscreen {
        return None;
    }
    match gesture {
        Gesture::DragStarted => Some(ViewportCommand::StartDrag),
        Gesture::DoubleClicked => Some(ViewportCommand::Maximized(!window.maximized)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NORMAL: WindowState = WindowState { maximized: false, fullscreen: false };
    const ZOOMED: WindowState = WindowState { maximized: true, fullscreen: false };
    const FULL: WindowState = WindowState { maximized: false, fullscreen: true };

    #[test]
    fn gestures_move_zoom_and_restore_the_window_except_in_full_screen() {
        for (gesture, state, want) in [
            (Gesture::DragStarted, NORMAL, Some(ViewportCommand::StartDrag)),
            (Gesture::DragStarted, ZOOMED, Some(ViewportCommand::StartDrag)),
            (Gesture::DoubleClicked, NORMAL, Some(ViewportCommand::Maximized(true))),
            (Gesture::DoubleClicked, ZOOMED, Some(ViewportCommand::Maximized(false))),
            (Gesture::DragStarted, FULL, None),
            (Gesture::DoubleClicked, FULL, None),
        ] {
            assert_eq!(command_for(gesture, state), want, "{gesture:?} on {state:?}");
        }
    }
}
