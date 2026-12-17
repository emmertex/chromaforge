//! The displays that are connected, for remembering a catalog's windows per set of displays
//! (`lcc_ui_egui::window_config`). Only macOS lists them so far: elsewhere there is no list, and a catalog keeps one
//! configuration for all.

use lcc_ui_egui::display_set::Display;

/// The connected displays, or `None` where the platform's list is not read. An empty list is a real answer (the
/// displays are asleep or changing).
#[cfg(target_os = "macos")]
pub fn list() -> Option<Vec<Display>> {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSScreen;
    let mtm = MainThreadMarker::new()?;
    // (only one display carries the menu bar unless the system gives each its own)
    let separate = NSScreen::screensHaveSeparateSpaces(mtm);
    Some(
        NSScreen::screens(mtm)
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let (f, v) = (s.frame(), s.visibleFrame());
                Display {
                    frame: [f.origin.x, f.origin.y, f.size.width, f.size.height],
                    visible: [v.origin.x, v.origin.y, v.size.width, v.size.height],
                    has_menubar: separate || i == 0,
                }
            })
            .collect(),
    )
}

#[cfg(not(target_os = "macos"))]
pub fn list() -> Option<Vec<Display>> {
    None
}
