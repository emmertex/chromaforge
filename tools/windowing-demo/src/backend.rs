//! The seam between the portable app and one platform's window system.
//!
//! Everything the demo asks of the OS is here: put a window in a `Plan`, make the Secondary a
//! floating palette of the Primary, hand key status back, read a window and the displays. Windows are
//! addressed by title because eframe gives no native handle. `platform::Backend` is the one place
//! that picks the implementation; `mac.rs` is the reference, `windows.rs` and `linux.rs` are stubs
//! (see `PORTING.md`).

use crate::modes::Plan;
use serde_json::Value;

/// What every platform can say about a window.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct WindowState {
    /// x, y, width, height in points, in the platform's global space.
    pub frame: [f64; 4],
    /// Index into [`WindowBackend::displays`] of the display holding most of the window.
    pub display: Option<usize>,
    pub visible: bool,
    /// The window has keyboard focus.
    pub key: bool,
    /// No title bar and no frame.
    pub borderless: bool,
    /// Platform-specific fields for the control channel's `window.state` reply (the macOS style mask,
    /// presentation options, window level, ...). Free-form: tests use only the fields above.
    pub details: Value,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct DisplayInfo {
    pub frame: [f64; 4],
    /// This display carries the system menu bar (macOS: every display with its own menu bar).
    pub has_menubar: bool,
    /// Height of a camera cutout (notch) at the top, 0 when there is none.
    pub cutout: f64,
    /// The Dock or taskbar is shown on this display.
    pub dock_on: bool,
}

/// The error a stub returns: names the platform and the call, so a status bar says what to implement.
pub fn unsupported(platform: &str, call: &str) -> String {
    format!("{call} is not implemented on {platform} yet (see PORTING.md)")
}

/// One platform's window calls. All are associated functions: the state lives in the windows.
/// Never panic: every failure is an `Err` the app shows and survives, leaving the window as it was.
pub trait WindowBackend {
    /// What [`apply`](Self::apply) needs to put a window back to Normal (style, frame, system UI state).
    type Saved: Copy;

    /// Read what Normal looks like, before a full-screen plan changes it.
    fn capture(title: &str) -> Result<Self::Saved, String>;

    /// Put the window in `plan`, in place and with no animation or Space of its own. `Plan::Normal` restores
    /// `saved`. Afterwards the window must be sized for `plan` (see the table in `PORTING.md`), keep keyboard
    /// focus if it had it, and on error be left as it was.
    fn apply(title: &str, plan: Plan, saved: &Self::Saved) -> Result<(), String>;

    fn state(title: &str) -> Result<WindowState, String>;

    /// Make `title` a floating palette: above its owner, hidden when the app is not frontmost.
    /// Called every frame the window exists, so it must be idempotent and cheap.
    fn make_palette(title: &str) -> Result<(), String>;

    /// Give keyboard focus back to `primary` when `secondary` took it, so one set of keys applies.
    /// Called every frame while the Secondary is open.
    fn return_key(primary: &str, secondary: &str) -> Result<(), String>;

    fn displays() -> Result<Vec<DisplayInfo>, String>;

    /// Test hook: put a Normal window on display `index`.
    fn move_to_display(title: &str, index: usize) -> Result<(), String>;

    /// Test hook: the app's window titles, front to back.
    fn z_order() -> Result<Vec<String>, String>;

    /// Attach the muda menu to the app (macOS: the global menu bar; Windows: the window's menu bar).
    fn attach_menu(menu: &muda::Menu) -> Result<(), String>;
}

#[cfg(test)]
pub mod fake {
    use super::*;

    /// A backend whose every call fails, for the app's error handling.
    pub struct Failing;

    impl WindowBackend for Failing {
        type Saved = ();
        fn capture(_: &str) -> Result<(), String> {
            Ok(())
        }
        fn apply(_: &str, _: Plan, _: &()) -> Result<(), String> {
            Err(unsupported("test", "apply"))
        }
        fn state(_: &str) -> Result<WindowState, String> {
            Err(unsupported("test", "state"))
        }
        fn make_palette(_: &str) -> Result<(), String> {
            Err(unsupported("test", "make_palette"))
        }
        fn return_key(_: &str, _: &str) -> Result<(), String> {
            Err(unsupported("test", "return_key"))
        }
        fn displays() -> Result<Vec<DisplayInfo>, String> {
            Err(unsupported("test", "displays"))
        }
        fn move_to_display(_: &str, _: usize) -> Result<(), String> {
            Err(unsupported("test", "move_to_display"))
        }
        fn z_order() -> Result<Vec<String>, String> {
            Err(unsupported("test", "z_order"))
        }
        fn attach_menu(_: &muda::Menu) -> Result<(), String> {
            Err(unsupported("test", "attach_menu"))
        }
    }
}
