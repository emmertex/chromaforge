//! Windows window backend: a stub. Every call returns an "unsupported" error, so the app runs in
//! Normal and shows the error for a mode command. Fill the functions in using the contracts on
//! [`WindowBackend`] and the notes below, then check against the rules in `PORTING.md`.
//!
//! Notes (from knowledge, untried):
//! - `apply`: a borderless window sized to the monitor already covers the taskbar, so there is no Space or
//!   presentation state to manage. Normal restores the saved placement (`GetWindowPlacement`).
//! - There is no global menu bar. Decide with the user what "Full Screen with Menubar" means here (an in-window
//!   menu bar shown, with Full Screen hiding it); the plan table in `PORTING.md` says what is open.
//! - `make_palette` / `return_key`: an owned window (`WS_EX_TOOLWINDOW`, owner = the Primary) stays above its owner
//!   and hides with it; winit has `with_owner_window` but eframe does not expose it, so it is raw Win32.
//! - `attach_menu`: muda's `init_for_hwnd` needs the Primary's HWND.
//! - `displays`: `EnumDisplayMonitors`; `has_menubar` is false everywhere, `cutout` 0.
//!
//! This file has no platform dependencies so it compiles everywhere. Put real calls behind this module's
//! own `cfg` and, if they need `unsafe`, in an isolated helper crate (the demo keeps `forbid(unsafe_code)`).

use crate::backend::{DisplayInfo, WindowBackend, WindowState, unsupported};
use crate::modes::Plan;

pub struct Windows;

const P: &str = "Windows";

impl WindowBackend for Windows {
    /// What Normal looked like: the window's frame and style, plus anything the plans change system-wide.
    type Saved = ();

    fn capture(_title: &str) -> Result<(), String> {
        Err(unsupported(P, "capture"))
    }

    fn apply(_title: &str, _plan: Plan, _saved: &()) -> Result<(), String> {
        Err(unsupported(P, "apply"))
    }

    fn state(_title: &str) -> Result<WindowState, String> {
        Err(unsupported(P, "state"))
    }

    fn make_palette(_title: &str) -> Result<(), String> {
        Err(unsupported(P, "make_palette"))
    }

    fn return_key(_primary: &str, _secondary: &str) -> Result<(), String> {
        Err(unsupported(P, "return_key"))
    }

    fn displays() -> Result<Vec<DisplayInfo>, String> {
        Err(unsupported(P, "displays"))
    }

    fn move_to_display(_title: &str, _index: usize) -> Result<(), String> {
        Err(unsupported(P, "move_to_display"))
    }

    fn z_order() -> Result<Vec<String>, String> {
        Err(unsupported(P, "z_order"))
    }

    fn attach_menu(_menu: &muda::Menu) -> Result<(), String> {
        Err(unsupported(P, "attach_menu"))
    }
}
