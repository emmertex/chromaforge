//! The main window's screen modes on macOS, changed in place: a [`Plan`] becomes a style mask, a frame and the app's
//! presentation options, never the system's full screen, so the window stays in its Space. Safe calls only: the window
//! comes from `NSApplication.windows`, not from a raw handle.
//!
//! Never crash: AppKit raises an exception (which would end the app) for a hidden menu bar with a shown Dock, so only
//! the combinations [`options_for`] makes are ever set; each change is read back, and a window that is not where it was
//! asked to be is put back as it was, with an error. `tools/windowing-demo` is where these rules were tried.

use lcc_ui_egui::screen_modes::{Plan, WindowModes};
use objc2::rc::Retained;
use objc2::runtime::NSObjectProtocol;
use objc2::{MainThreadMarker, sel};
use objc2_app_kit::{NSApplication, NSApplicationPresentationOptions as Options, NSScreen, NSWindow, NSWindowStyleMask};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use serde_json::{Value, json};

/// What leaving a screen mode puts back.
#[derive(Debug, Clone, Copy)]
struct Saved {
    style: NSWindowStyleMask,
    frame: NSRect,
    /// The Dock is on the window's display (read while it is a plain window: once hidden, the display doesn't show it).
    has_dock: bool,
    /// The frame of that display.
    display: NSRect,
}

/// One window of the app, and how it was before a screen mode.
pub struct Window {
    window: Retained<NSWindow>,
    saved: Option<Saved>,
    /// The menu bar and Dock are still to be given back: another window of the app was in the system's full screen.
    options_due: bool,
}

impl Window {
    /// The app's main window. Asked while the app starts, when it still has the name it was made with (later the title
    /// names the library too).
    pub fn main() -> Option<Window> {
        let mtm = MainThreadMarker::new()?;
        let window = NSApplication::sharedApplication(mtm).windows().iter().find(|w| w.title().to_string() == lcc_brand::DISPLAY_NAME);
        if window.is_none() {
            log::warn!("screen modes: the app's window was not found; they use the system's full screen");
        }
        Some(Window { window: window?, saved: None, options_due: false })
    }
}

impl WindowModes for Window {
    fn apply(&mut self, plan: Plan) -> Result<bool, String> {
        let mtm = MainThreadMarker::new().ok_or("windows can only be changed on the main thread")?;
        let w = &self.window;
        if w.styleMask().contains(NSWindowStyleMask::FullScreen) {
            return Ok(false);
        }
        // another window of the app is in the system's full screen: the options are not ours to change. A mode waits;
        // leaving one doesn't, only the menu bar and Dock do (`settle`)
        let system = system_full_screen(mtm);
        if system && plan != Plan::Normal {
            return Ok(false);
        }
        let saved = match self.saved {
            Some(saved) => saved,
            None if plan == Plan::Normal => return Ok(true),
            None => {
                let screen = w.screen().ok_or("the window is on no display")?;
                Saved { style: w.styleMask(), frame: w.frame(), has_dock: dock_on(&screen), display: screen.frame() }
            }
        };
        change(mtm, w, plan, &saved, !system)?;
        self.saved = (plan != Plan::Normal).then_some(saved);
        self.options_due = system;
        Ok(true)
    }

    fn settle(&mut self) -> bool {
        if self.options_due
            && let Some(mtm) = MainThreadMarker::new()
            && !system_full_screen(mtm)
        {
            NSApplication::sharedApplication(mtm).setPresentationOptions(Options::empty());
            self.options_due = false;
        }
        self.options_due
    }

    fn state(&self) -> Value {
        let Some(mtm) = MainThreadMarker::new() else { return Value::Null };
        let w = &self.window;
        let style = w.styleMask();
        let screen = w.screen();
        json!({
            "frame": rect(w.frame()),
            "content": w.contentView().map(|v| rect(v.frame())),
            "display": screen.as_ref().and_then(|s| NSScreen::screens(mtm).iter().position(|o| o == *s)),
            "displayFrame": screen.as_ref().map(|s| rect(s.frame())),
            "cutout": screen.as_ref().map(|s| cutout(s)),
            "nativeFullScreen": style.contains(NSWindowStyleMask::FullScreen),
            "titled": style.contains(NSWindowStyleMask::Titled),
            "onActiveSpace": w.isOnActiveSpace(),
            "visible": w.isVisible() && !w.isMiniaturized(),
            "key": w.isKeyWindow(),
            "contentHasKeys": content_has_keys(w),
            "presentation": NSApplication::sharedApplication(mtm).presentationOptions().0,
        })
    }
}

/// Some window of the app is in the system's full screen.
fn system_full_screen(mtm: MainThreadMarker) -> bool {
    NSApplication::sharedApplication(mtm).presentationOptions().contains(Options::FullScreen)
}

fn rect(r: NSRect) -> [f64; 4] {
    [r.origin.x, r.origin.y, r.size.width, r.size.height]
}

/// Whether the content view (winit's, which takes the keys) is the first responder.
fn content_has_keys(w: &NSWindow) -> bool {
    match (w.firstResponder(), w.contentView()) {
        (Some(r), Some(v)) => std::ptr::eq(Retained::as_ptr(&r).cast::<u8>(), Retained::as_ptr(&v).cast::<u8>()),
        _ => false,
    }
}

/// The height of the camera housing on a notched display, 0 where there is none (or the system predates
/// `safeAreaInsets`, macOS 12: asking would raise an exception).
fn cutout(screen: &NSScreen) -> f64 {
    if !screen.respondsToSelector(sel!(safeAreaInsets)) {
        return 0.0;
    }
    screen.safeAreaInsets().top.clamp(0.0, 100.0)
}

/// Whether the display has a menu bar: all do when each has its own Spaces, otherwise only the first.
fn has_menubar(mtm: MainThreadMarker, screen: &NSScreen) -> bool {
    NSScreen::screensHaveSeparateSpaces(mtm) || NSScreen::screens(mtm).iter().next().is_some_and(|first| &*first == screen)
}

/// Whether the Dock is shown on this display: the visible frame loses a strip at the left, right or bottom.
fn dock_on(screen: &NSScreen) -> bool {
    let (f, v) = (screen.frame(), screen.visibleFrame());
    let left = v.origin.x - f.origin.x;
    let right = (f.origin.x + f.size.width) - (v.origin.x + v.size.width);
    let bottom = v.origin.y - f.origin.y;
    left > 1.0 || right > 1.0 || bottom > 1.0
}

/// The strip the menu bar takes at the top of the display, 0 where it has none. Two estimates, the larger wins: the
/// display's visible frame (stale for a moment after the bar comes back) and the system's own height (1 point less).
fn menubar(mtm: MainThreadMarker, screen: &NSScreen) -> f64 {
    if !has_menubar(mtm, screen) {
        return 0.0;
    }
    let plausible = |h: f64| if (0.0..=100.0).contains(&h) { h } else { 0.0 };
    let (full, visible) = (screen.frame(), screen.visibleFrame());
    let from_frame = plausible((full.origin.y + full.size.height) - (visible.origin.y + visible.size.height));
    let system = plausible(NSApplication::sharedApplication(mtm).mainMenu().map_or(0.0, |m| m.menuBarHeight()));
    from_frame.max(system + 1.0).max(cutout(screen)).max(24.0)
}

/// The presentation options for `plan`. They are the app's, so they reach every display: Full Screen hides the menu bar
/// and Dock wherever they are, the others only what this window's display has. A hidden menu bar always takes the Dock
/// with it: AppKit raises an exception otherwise.
fn options_for(plan: Plan, menubar_here: bool, dock_here: bool) -> Options {
    let hide_menubar = matches!(plan, Plan::Full | Plan::PreviewOverFull) || (plan.hides_menubar() && menubar_here);
    let hide_dock = plan.hides_dock() && (dock_here || hide_menubar);
    match (hide_dock, hide_menubar) {
        (false, _) => Options::empty(),
        (true, false) => Options::HideDock,
        (true, true) => Options::HideDock | Options::HideMenuBar,
    }
}

/// `full` without a strip of `top` at its top (AppKit's origin is at the bottom left).
fn below(full: NSRect, top: f64) -> NSRect {
    NSRect::new(full.origin, NSSize::new(full.size.width, (full.size.height - top).max(1.0)))
}

/// `frame`, or, when the display it was on is gone, that size at the middle of `screen`.
fn on_a_display(mtm: MainThreadMarker, frame: NSRect, screen: &NSScreen) -> NSRect {
    if NSScreen::screens(mtm).iter().any(|s| overlap(frame, s.visibleFrame())) { frame } else { centred(frame.size, screen.visibleFrame()) }
}

/// Enough of `a` lies in `b` to take hold of the window there.
fn overlap(a: NSRect, b: NSRect) -> bool {
    let along = |a0: f64, a1: f64, b0: f64, b1: f64| (a0 + a1).min(b0 + b1) - a0.max(b0);
    along(a.origin.x, a.size.width, b.origin.x, b.size.width) >= 40.0 && along(a.origin.y, a.size.height, b.origin.y, b.size.height) >= 40.0
}

fn centred(size: NSSize, room: NSRect) -> NSRect {
    let size = NSSize::new(size.width.min(room.size.width), size.height.min(room.size.height));
    let origin = NSPoint::new(room.origin.x + (room.size.width - size.width) / 2.0, room.origin.y + (room.size.height - size.height) / 2.0);
    NSRect::new(origin, size)
}

/// Puts `w` in `plan`, with the app's presentation options too when `options`.
fn change(mtm: MainThreadMarker, w: &NSWindow, plan: Plan, saved: &Saved, options: bool) -> Result<(), String> {
    let app = NSApplication::sharedApplication(mtm);
    let (style_before, frame_before, options_before) = (w.styleMask(), w.frame(), app.presentationOptions());
    let had_key = w.isKeyWindow();
    let responder = w.firstResponder();
    let set = |style: NSWindowStyleMask, frame: NSRect| {
        w.setStyleMask(style);
        // a changed style mask leaves the content laid out for the old one (under a title bar that is back): a frame
        // a point wider, then the right one, lays it out again
        let mut nudge = frame;
        nudge.size.width += 1.0;
        w.setFrame_display(nudge, false);
        w.setFrame_display(frame, true);
        // the same change gives up the keys: the window's key status, and the view that takes them
        if had_key {
            w.makeKeyAndOrderFront(None);
        }
        if let Some(r) = &responder {
            w.makeFirstResponder(Some(r));
        }
    };
    let result = (|| {
        let screen = w.screen().or_else(|| NSScreen::mainScreen(mtm)).ok_or("the window is on no display")?;
        // (on another display than it was on, whether the Dock is there can't be read while it is hidden: it may be)
        let dock_here = saved.has_dock || !same(screen.frame(), saved.display);
        if options {
            app.setPresentationOptions(options_for(plan, has_menubar(mtm, &screen), dock_here));
        }
        let frame = match plan {
            Plan::Normal => on_a_display(mtm, saved.frame, &screen),
            Plan::FullWithMenubar => below(screen.frame(), menubar(mtm, &screen)),
            Plan::Full | Plan::Preview | Plan::PreviewOverFull => below(screen.frame(), cutout(&screen)),
        };
        set(if plan == Plan::Normal { saved.style } else { NSWindowStyleMask::Borderless }, frame);
        let got = w.frame();
        // (a plain window may be kept on screen by the system: where it was can be on a display that is gone)
        if plan == Plan::Normal || same(got, frame) {
            Ok(())
        } else {
            Err(format!("the system put the window at {:?}, not {:?}", rect(got), rect(frame)))
        }
    })();
    if result.is_err() {
        if options {
            app.setPresentationOptions(options_before);
        }
        set(style_before, frame_before);
    }
    result
}

fn same(a: NSRect, b: NSRect) -> bool {
    rect(a).iter().zip(rect(b)).all(|(a, b)| (a - b).abs() < 2.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_hides_the_menu_bar_and_dock_only_where_its_display_has_them() {
        let both = Options::HideDock | Options::HideMenuBar;
        for (plan, menubar, dock, want) in [
            (Plan::Normal, true, true, Options::empty()),
            (Plan::FullWithMenubar, true, true, Options::HideDock),
            (Plan::FullWithMenubar, true, false, Options::empty()),
            // Full Screen hides them wherever the window is, and a preview over it gives nothing back
            (Plan::Full, false, false, both),
            (Plan::PreviewOverFull, false, false, both),
            (Plan::Preview, false, false, Options::empty()),
            (Plan::Preview, false, true, Options::HideDock),
            (Plan::Preview, true, false, both),
            (Plan::Preview, true, true, both),
        ] {
            assert_eq!(options_for(plan, menubar, dock), want, "{plan:?}, menu bar here: {menubar}, Dock here: {dock}");
        }
    }

    #[test]
    fn a_hidden_menu_bar_always_takes_the_dock_with_it() {
        for plan in [Plan::Normal, Plan::FullWithMenubar, Plan::Full, Plan::Preview, Plan::PreviewOverFull] {
            for (menubar, dock) in [(false, false), (false, true), (true, false), (true, true)] {
                let o = options_for(plan, menubar, dock);
                assert!(!o.contains(Options::HideMenuBar) || o.contains(Options::HideDock), "AppKit raises an exception for {plan:?} otherwise");
            }
        }
    }

    #[test]
    fn a_window_whose_display_is_gone_comes_back_in_the_middle_of_another() {
        let room = NSRect::new(NSPoint::new(0.0, 50.0), NSSize::new(1000.0, 700.0));
        let gone = NSRect::new(NSPoint::new(1500.0, 100.0), NSSize::new(600.0, 800.0));
        assert!(!overlap(gone, room));
        assert!(overlap(NSRect::new(NSPoint::new(900.0, 100.0), gone.size), room), "partly on it is on it");
        assert_eq!(rect(centred(gone.size, room)), [200.0, 50.0, 600.0, 700.0], "no larger than the display");
    }

    #[test]
    fn no_window_off_the_main_thread() {
        assert!(std::thread::spawn(|| Window::main().is_none()).join().unwrap());
    }
}
