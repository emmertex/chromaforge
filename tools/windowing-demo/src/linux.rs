//! Linux window backend: a stub. Every call returns an "unsupported" error, so the app runs in
//! Normal and shows the error for a mode command. Fill the functions in using the contracts on
//! [`WindowBackend`] and the notes below, then check against the rules in `PORTING.md`.
//!
//! Notes (from knowledge, untried):
//! - X11: `_NET_WM_STATE_FULLSCREEN` is not wanted (it can be a mode of its own); use a borderless window sized to
//!   the monitor. Palette: `WM_TRANSIENT_FOR` plus `_NET_WM_WINDOW_TYPE_UTILITY`.
//! - Wayland: a client cannot position a window or force it on top, so the Secondary's guarantees weaken; say
//!   which ones in `PORTING.md` instead of faking them.
//! - Window managers differ (GNOME, KDE, tiling): test on at least two.
//! - `attach_menu`: muda's GTK path needs a GTK window; the demo may have no global menu on Linux at all.
//!
//! This file has no platform dependencies so it compiles everywhere. Put real calls behind this module's
//! own `cfg` and, if they need `unsafe`, in an isolated helper crate (the demo keeps `forbid(unsafe_code)`).

use crate::backend::{DisplayInfo, WindowBackend, WindowState, unsupported};
use crate::modes::Plan;

pub struct Linux;

const P: &str = "Linux";

impl WindowBackend for Linux {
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
