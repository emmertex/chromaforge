//! The AppKit adapter: turns a [`Plan`] into style mask, frame and presentation options on a window
//! found by its title, in place (no native full screen, so no new Space). Safe code only: windows
//! come from `NSApplication.windows`, not from raw handles.
//!
//! Never-crash: every call checks the main thread and the presentation-options rule (AppKit raises
//! an exception for a hidden menu bar with a shown Dock), reads the window back afterwards, and on
//! a mismatch puts the window as it was and returns an error.

use crate::backend::{DisplayInfo, WindowBackend, WindowState};
use crate::modes::Plan;
use objc2::rc::Retained;
use objc2::runtime::NSObjectProtocol;
use objc2::{MainThreadMarker, sel};
use objc2_app_kit::{NSApplication, NSApplicationPresentationOptions as Opts, NSScreen, NSWindow, NSWindowStyleMask};
use objc2_foundation::{NSPoint, NSRect, NSSize};

#[derive(Debug, Clone, PartialEq)]
pub struct Readout {
    pub style_mask: usize,
    /// The native full-screen bit: set means a Space of its own (what we must never see).
    pub native_fullscreen: bool,
    pub titled: bool,
    pub frame: [f64; 4],
    pub presentation: usize,
    pub display: Option<usize>,
    pub display_frame: [f64; 4],
    pub visible: bool,
    /// The content view's frame inside the window: its height plus the title bar is the frame's.
    pub content: [f64; 4],
    pub key: bool,
    pub level: isize,
    /// What the system says its menu bar is (a probe: may not know the notch).
    pub menu_bar_height: f64,
    pub cutout: f64,
    pub hides_on_deactivate: bool,
    /// Whether the content view (winit's, which takes the keys) is the first responder.
    pub content_is_first_responder: bool,
    /// The window's display's extended-range headroom (a multiple of SDR white): now, at most, and the
    /// reference level. Above 1 only where the display shows more than white.
    pub edr: [f64; 3],
}

/// What to put back to leave a full-screen plan.
#[derive(Debug, Clone, Copy)]
pub struct Saved {
    style: NSWindowStyleMask,
    frame: NSRect,
    presentation: Opts,
    /// The Dock is on this window's display (read while the window is Normal: once the Dock is hidden
    /// the display's visible frame no longer shows it).
    has_dock: bool,
}

fn rect(r: NSRect) -> [f64; 4] {
    [r.origin.x, r.origin.y, r.size.width, r.size.height]
}

fn window(mtm: MainThreadMarker, title: &str) -> Result<Retained<NSWindow>, String> {
    let app = NSApplication::sharedApplication(mtm);
    app.windows().iter().find(|w| w.title().to_string() == title).ok_or_else(|| format!("no window titled {title:?}"))
}

fn display_index(mtm: MainThreadMarker, w: &NSWindow) -> Option<usize> {
    let screen = w.screen()?;
    NSScreen::screens(mtm).iter().position(|s| s == screen)
}

fn first_responder_is_content(w: &NSWindow) -> bool {
    match (w.firstResponder(), w.contentView()) {
        (Some(r), Some(v)) => std::ptr::eq(Retained::as_ptr(&r).cast::<u8>(), Retained::as_ptr(&v).cast::<u8>()),
        _ => false,
    }
}

pub fn readout(title: &str) -> Result<Readout, String> {
    let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
    let w = window(mtm, title)?;
    let mask = w.styleMask();
    let screen_frame = w.screen().map(|s| s.frame()).unwrap_or_default();
    Ok(Readout {
        style_mask: mask.0,
        native_fullscreen: mask.contains(NSWindowStyleMask::FullScreen),
        titled: mask.contains(NSWindowStyleMask::Titled),
        frame: rect(w.frame()),
        presentation: NSApplication::sharedApplication(mtm).presentationOptions().0,
        display: display_index(mtm, &w),
        display_frame: rect(screen_frame),
        visible: w.isVisible() && !w.isMiniaturized(),
        content: w.contentView().map(|v| rect(v.frame())).unwrap_or_default(),
        key: w.isKeyWindow(),
        level: w.level(),
        menu_bar_height: NSApplication::sharedApplication(mtm).mainMenu().map(|m| m.menuBarHeight()).unwrap_or(0.0),
        cutout: w.screen().map(|s| cutout(&s)).unwrap_or(0.0),
        hides_on_deactivate: w.hidesOnDeactivate(),
        content_is_first_responder: first_responder_is_content(&w),
        edr: w
            .screen()
            .map(|s| {
                [
                    s.maximumExtendedDynamicRangeColorComponentValue(),
                    s.maximumPotentialExtendedDynamicRangeColorComponentValue(),
                    s.maximumReferenceExtendedDynamicRangeColorComponentValue(),
                ]
            })
            .unwrap_or_default(),
    })
}

/// NSFloatingWindowLevel: above every normal window, whichever is frontmost.
const FLOATING: isize = 3;

/// Make `title`'s window a floating palette: above the app's other windows whichever one is
/// frontmost (so it is never hidden behind the Primary, also on the same display), and hidden while
/// the app is not active (as Lightroom Classic's Secondary Display is). Idempotent and cheap: it
/// sets nothing that is already set, so it can run every frame.
pub fn make_palette(title: &str) -> Result<(), String> {
    let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
    let w = window(mtm, title)?;
    if w.level() != FLOATING {
        w.setLevel(FLOATING);
    }
    if !w.hidesOnDeactivate() {
        w.setHidesOnDeactivate(true);
    }
    Ok(())
}

/// A palette never keeps key status: if the Secondary got it (a click), the Primary takes it back,
/// so the Primary's title bar stays active and one set of accelerators applies.
pub fn return_key(primary: &str, secondary: &str) -> Result<(), String> {
    let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
    let (p, s) = (window(mtm, primary)?, window(mtm, secondary)?);
    if s.isKeyWindow() && p.isVisible() && !p.isMiniaturized() {
        p.makeKeyWindow();
    }
    Ok(())
}

/// The app's window titles, front to back.
pub fn order() -> Result<Vec<String>, String> {
    let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
    Ok(NSApplication::sharedApplication(mtm).orderedWindows().iter().map(|w| w.title().to_string()).collect())
}

/// Test hook: every display's frame, whether it has a menu bar, and its camera cutout.
pub fn displays() -> Result<Vec<([f64; 4], bool, f64, bool)>, String> {
    let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
    Ok(NSScreen::screens(mtm).iter().map(|s| (rect(s.frame()), has_menubar(mtm, &s), cutout(&s), dock_on(&s))).collect())
}

/// Test hook: put a Normal window on display `index`, so the other displays can be tried from a script.
pub fn move_to_display(title: &str, index: usize) -> Result<(), String> {
    let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
    let w = window(mtm, title)?;
    let screens = NSScreen::screens(mtm);
    let screen = screens.iter().nth(index).ok_or("no such display")?;
    let f = screen.frame();
    let mut frame = w.frame();
    frame.origin = NSPoint::new(f.origin.x + 100.0, f.origin.y + 100.0);
    w.setFrame_display(frame, true);
    Ok(())
}

pub fn is_key(title: &str) -> bool {
    MainThreadMarker::new().and_then(|m| window(m, title).ok()).is_some_and(|w| w.isKeyWindow())
}

/// Test hook: hide (Cmd+H) or unhide the whole app.
pub fn hide_app(hide: bool) -> Result<(), String> {
    let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
    let app = NSApplication::sharedApplication(mtm);
    if hide {
        app.hide(None)
    } else {
        app.unhide(None)
    }
    Ok(())
}

pub fn capture(title: &str) -> Result<Saved, String> {
    let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
    let w = window(mtm, title)?;
    let has_dock = w.screen().is_some_and(|s| dock_on(&s));
    Ok(Saved { style: w.styleMask(), frame: w.frame(), presentation: NSApplication::sharedApplication(mtm).presentationOptions(), has_dock })
}

/// The height of the camera housing on a notched display, or 0 where there is none (or the system
/// predates `safeAreaInsets`, macOS 12: asking would raise an unrecognized-selector exception).
fn cutout(screen: &NSScreen) -> f64 {
    if !screen.respondsToSelector(sel!(safeAreaInsets)) {
        return 0.0;
    }
    screen.safeAreaInsets().top.clamp(0.0, 100.0)
}

/// Whether the display has a menu bar: every display does when each has its own Space (the system
/// setting "Displays have separate Spaces"); otherwise only the one the menu bar is on, the first.
fn has_menubar(mtm: MainThreadMarker, screen: &NSScreen) -> bool {
    NSScreen::screensHaveSeparateSpaces(mtm) || NSScreen::screens(mtm).iter().next().is_some_and(|first| &*first == screen)
}

/// Whether the Dock is shown on this display: the visible frame loses a strip at the left, right or
/// bottom (never at the top: that is the menu bar).
fn dock_on(screen: &NSScreen) -> bool {
    let (f, v) = (screen.frame(), screen.visibleFrame());
    let left = v.origin.x - f.origin.x;
    let right = (f.origin.x + f.size.width) - (v.origin.x + v.size.width);
    let bottom = v.origin.y - f.origin.y;
    left > 1.0 || right > 1.0 || bottom > 1.0
}

/// The strip the menu bar takes at the top of the display, 0 where the display has none. Two
/// estimates, the larger wins: the display's visible frame (right once the Dock is hidden and the
/// bar settled, but stale for a moment after the bar comes back: 32 instead of 38 on a notched
/// display) and the system's own menu bar height (37 there, never stale, 1 pt less than the frame's).
fn menubar(mtm: MainThreadMarker, screen: &NSScreen) -> f64 {
    if !has_menubar(mtm, screen) {
        return 0.0;
    }
    let (full, vis) = (screen.frame(), screen.visibleFrame());
    let from_frame = (full.origin.y + full.size.height) - (vis.origin.y + vis.size.height);
    let from_frame = if (0.0..=100.0).contains(&from_frame) { from_frame } else { 0.0 };
    let system = NSApplication::sharedApplication(mtm).mainMenu().map(|m| m.menuBarHeight()).unwrap_or(0.0);
    let system = if (0.0..=100.0).contains(&system) { system + 1.0 } else { 0.0 };
    from_frame.max(system).max(cutout(screen)).max(24.0)
}

/// The frame the plan wants on the window's display, or `None` for Normal (the saved frame).
fn target_frame(mtm: MainThreadMarker, plan: Plan, screen: &NSScreen) -> Option<NSRect> {
    let full = screen.frame();
    let below = |top: f64| NSRect::new(full.origin, NSSize::new(full.size.width, full.size.height - top));
    match plan {
        Plan::Normal => None,
        // The menu bar stays, where the display has one: the window starts below it.
        Plan::FullWithMenubar => Some(below(menubar(mtm, screen))),
        // No menu bar and no title bar; only a camera cutout is left out (and letterboxed black).
        Plan::Full | Plan::Preview | Plan::PreviewOverFull => Some(below(cutout(screen))),
        Plan::Display => Some(full),
    }
}

/// The app-wide presentation options a plan wants, or `None` to leave them (the Secondary's plan).
/// They apply to every display, so a Preview or a Full Screen with Menubar hides an item only where
/// this window's display has it: a Preview on a display with neither leaves both alone, on the
/// display that has them. Full Screen hides them everywhere.
/// (AppKit raises an exception for a hidden menu bar with a shown Dock, so hiding the menu bar hides
/// the Dock too, wherever it is.)
fn options_for(plan: Plan, menubar_here: bool, dock_here: bool) -> Option<Opts> {
    if plan == Plan::Display {
        return None;
    }
    // Full Screen hides them wherever the window is (as Lightroom Classic does); a Preview only
    // where its display has them.
    let hide_menubar = matches!(plan, Plan::Full | Plan::PreviewOverFull) || (plan.hides_menubar() && menubar_here);
    let hide_dock = plan.hides_dock() && (dock_here || hide_menubar);
    Some(match (hide_dock, hide_menubar) {
        (false, _) => Opts::empty(),
        (true, false) => Opts::HideDock,
        (true, true) => Opts::HideDock | Opts::HideMenuBar,
    })
}

/// Apply `plan` to the window. `saved` is what leaving a full-screen plan restores; take it with
/// [`capture`] while the window is Normal. Returns the readout after the change.
pub fn apply(title: &str, plan: Plan, saved: &Saved) -> Result<Readout, String> {
    let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
    let w = window(mtm, title)?;
    let app = NSApplication::sharedApplication(mtm);
    if w.styleMask().contains(NSWindowStyleMask::FullScreen) {
        return Err("the window is in native full screen; leave it first".into());
    }
    let was_key = w.isKeyWindow();
    let responder = w.firstResponder();
    let before = Saved { style: w.styleMask(), frame: w.frame(), presentation: app.presentationOptions(), has_dock: saved.has_dock };

    let result = (|| {
        let screen = w.screen().ok_or("the window is on no display")?;
        // Options first: the visible frame depends on whether the Dock is hidden.
        if let Some(o) = options_for(plan, has_menubar(mtm, &screen), saved.has_dock) {
            app.setPresentationOptions(o);
        }
        let (style, frame) = match target_frame(mtm, plan, &screen) {
            None => (saved.style, saved.frame),
            Some(f) => (NSWindowStyleMask::Borderless, f),
        };
        w.setStyleMask(style);
        // A changed style mask leaves the content view at the old layout (a title bar back over the
        // top of it): nudge the frame so AppKit and the surface lay out again, then set it.
        let mut nudge = frame;
        nudge.size.width += 1.0;
        w.setFrame_display(nudge, false);
        w.setFrame_display(frame, true);
        // Changing the style mask makes the window give up key status: keep it if it had it.
        if was_key {
            w.makeKeyAndOrderFront(None);
        }
        // ...and the first responder (winit's view, which takes the keys), reset by the same change.
        if let Some(r) = &responder {
            w.makeFirstResponder(Some(r));
        }
        check(&w, plan, frame)
    })();

    match result {
        Ok(()) => readout(title),
        Err(e) => {
            app.setPresentationOptions(before.presentation);
            w.setStyleMask(before.style);
            w.setFrame_display(before.frame, true);
            Err(e)
        }
    }
}

fn check(w: &NSWindow, plan: Plan, want: NSRect) -> Result<(), String> {
    let got = w.frame();
    let near = |a: f64, b: f64| (a - b).abs() < 2.0;
    if w.styleMask().contains(NSWindowStyleMask::FullScreen) {
        return Err("the window went to native full screen".into());
    }
    if plan.borderless() && !(near(got.origin.x, want.origin.x) && near(got.size.width, want.size.width) && near(got.size.height, want.size.height)) {
        return Err(format!("AppKit placed the window at {:?}, not {:?}", rect(got), rect(want)));
    }
    let _ = NSPoint::new(0.0, 0.0);
    Ok(())
}

/// The macOS [`WindowBackend`]: the functions above, under the neutral types.
pub struct Mac;

impl WindowBackend for Mac {
    type Saved = Saved;

    fn capture(title: &str) -> Result<Saved, String> {
        capture(title)
    }

    fn apply(title: &str, plan: Plan, saved: &Saved) -> Result<(), String> {
        apply(title, plan, saved).map(|_| ())
    }

    fn state(title: &str) -> Result<WindowState, String> {
        let r = readout(title)?;
        let details = serde_json::json!({
            "styleMask": r.style_mask, "nativeFullScreen": r.native_fullscreen, "titled": r.titled,
            "frame": r.frame, "presentation": r.presentation, "display": r.display,
            "displayFrame": r.display_frame, "visible": r.visible, "content": r.content, "key": r.key, "level": r.level,
            "menuBarHeight": r.menu_bar_height, "cutout": r.cutout, "hidesOnDeactivate": r.hides_on_deactivate,
            "contentIsFirstResponder": r.content_is_first_responder, "edr": r.edr,
        });
        Ok(WindowState { frame: r.frame, display: r.display, visible: r.visible, key: r.key, borderless: !r.titled, details })
    }

    fn make_palette(title: &str) -> Result<(), String> {
        make_palette(title)
    }

    fn return_key(primary: &str, secondary: &str) -> Result<(), String> {
        return_key(primary, secondary)
    }

    fn displays() -> Result<Vec<DisplayInfo>, String> {
        Ok(displays()?.into_iter().map(|(frame, has_menubar, cutout, dock_on)| DisplayInfo { frame, has_menubar, cutout, dock_on }).collect())
    }

    fn move_to_display(title: &str, index: usize) -> Result<(), String> {
        move_to_display(title, index)
    }

    fn z_order() -> Result<Vec<String>, String> {
        order()
    }

    fn attach_menu(menu: &muda::Menu) -> Result<(), String> {
        menu.init_for_nsapp();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_appkit_call_is_an_error_not_a_panic() {
        // Test threads are not the main thread, so every call must refuse politely.
        assert!(readout("no such window").is_err());
        assert!(capture("no such window").is_err());
        let saved = Saved { style: NSWindowStyleMask::Titled, frame: NSRect::ZERO, presentation: Opts::empty(), has_dock: false };
        assert!(apply("no such window", Plan::Full, &saved).is_err());
    }

    #[test]
    fn a_window_hides_the_menu_bar_and_dock_only_where_its_display_has_them() {
        // neither here: a Preview or Menubar mode leaves both, on the display that has them
        assert_eq!(options_for(Plan::Full, false, false), Some(Opts::HideDock | Opts::HideMenuBar), "Full Screen hides them everywhere");
        assert_eq!(options_for(Plan::Preview, false, false), Some(Opts::empty()));
        assert_eq!(
            options_for(Plan::PreviewOverFull, false, false),
            options_for(Plan::Full, false, false),
            "a Preview over Full Screen keeps what it hid"
        );
        assert_eq!(options_for(Plan::FullWithMenubar, false, false), Some(Opts::empty()));
        // a Dock but no menu bar here: only the Dock
        // a menu bar here: it goes, and AppKit needs the Dock to go with it
        assert_eq!(options_for(Plan::Full, true, false), Some(Opts::HideDock | Opts::HideMenuBar));
        assert_eq!(options_for(Plan::Preview, true, true), Some(Opts::HideDock | Opts::HideMenuBar));
        // Full Screen with Menubar keeps the menu bar
        assert_eq!(options_for(Plan::FullWithMenubar, true, true), Some(Opts::HideDock));
        assert_eq!(options_for(Plan::Normal, true, true), Some(Opts::empty()));
        assert_eq!(options_for(Plan::Display, true, true), None);
    }
}
