//! Screen modes in place: a host with [`WindowModes`] (macOS) puts the window itself into what Window ▸ Screen Mode and
//! Full Screen Preview ask for, with no full screen of the system's, so the window stays in its Space. A host without it
//! (Windows, Linux, the web) keeps using the system's full screen for them (`UiState::window_fullscreen`).
//!
//! The interface holds what is wanted (`UiState::screen_mode`, `UiState::fullscreen`); [`follow`] compares it each frame
//! with what the window shows and asks the host for the difference. Enter Full Screen stays the system's own: a screen
//! mode chosen meanwhile leaves it first, a preview covers the window that is in it.

use std::time::Duration;

use serde_json::Value;

use crate::LccApp;
use crate::module::ScreenMode;

/// What the window looks like.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Plan {
    /// Title bar, the frame the person left it at, menu bar and Dock as they are.
    #[default]
    Normal,
    /// No title bar, covers the display below the menu bar; Dock hidden.
    FullWithMenubar,
    /// No title bar, covers the display below the camera cutout; menu bar and Dock hidden.
    Full,
    /// Covers the display as `Full` does; the menu bar and Dock are hidden only where this display has them.
    Preview,
    /// A preview over `Full`: keeps hidden what `Full` hid, wherever the window is.
    PreviewOverFull,
    /// The Secondary Display filling its own display, below that display's menu bar; the menu bar and Dock are left as
    /// they are on every display. Never the main window's.
    Display,
}

impl Plan {
    pub fn hides_menubar(self) -> bool {
        matches!(self, Plan::Full | Plan::Preview | Plan::PreviewOverFull)
    }

    pub fn hides_dock(self) -> bool {
        !matches!(self, Plan::Normal | Plan::Display)
    }
}

/// The host's side: one window, changed in place.
pub trait WindowModes {
    /// Puts the window in `plan`; [`Plan::Normal`] gives back the frame it had before. `Ok(false)`: not now (a window of
    /// the app is in the system's full screen), ask again. On an error the window is as it was.
    fn apply(&mut self, plan: Plan) -> Result<bool, String>;

    /// Finishes what a change had to leave for later; true while something is still to be done.
    fn settle(&mut self) -> bool {
        false
    }

    /// The window as the system reports it, for a script to check (`ui.inspect` → `hostWindow`).
    fn state(&self) -> Value;
}

/// How long the window gets to come out of the system's full screen before a mode is applied: the system puts its frame
/// back at the end of the animation, over anything set meanwhile.
const AFTER_NATIVE_SECONDS: f64 = 1.0;

/// How long a host may answer "not now" before the mode is given up.
const GIVE_UP_SECONDS: f64 = 5.0;

const TRY_AGAIN: Duration = Duration::from_millis(100);

/// How often the host is asked to finish a change ([`WindowModes::settle`]), or to fit the window to new displays.
const SETTLE: Duration = Duration::from_secs(1);

/// What the interface asks for, or what the window shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Shown {
    mode: ScreenMode,
    preview: bool,
}

impl Shown {
    fn plan(self) -> Plan {
        match (self.mode, self.preview) {
            (ScreenMode::FullScreen | ScreenMode::FullScreenHidePanels, true) => Plan::PreviewOverFull,
            (_, true) => Plan::Preview,
            (ScreenMode::Normal, false) => Plan::Normal,
            (ScreenMode::FullScreenMenu, false) => Plan::FullWithMenubar,
            (ScreenMode::FullScreen | ScreenMode::FullScreenHidePanels, false) => Plan::Full,
        }
    }
}

/// The window's screen mode as last applied, and what is on its way.
#[derive(Debug, Default)]
pub struct State {
    applied: Shown,
    /// Enter Full Screen asked for the system's full screen on or off.
    native: Option<bool>,
    was_native: bool,
    /// Nothing is applied before this time (the system's full screen has just been left).
    settle_until: Option<f64>,
    /// Since when the host has answered "not now".
    waiting_since: Option<f64>,
    /// The host is placing its window (at launch, or where another catalog had it): a mode waits until it is there, so it
    /// covers the right display and gives back the right frame.
    pub hold: bool,
    /// The displays' frames the window was last fitted to.
    displays: Vec<[f64; 4]>,
    /// The displays changed since: the window is still to be fitted to them.
    refit: bool,
}

fn wanted(app: &LccApp) -> Shown {
    Shown { mode: app.ui.screen_mode, preview: app.ui.fullscreen }
}

/// The host changes screen modes in place.
pub fn in_place(app: &LccApp) -> bool {
    app.services.window_modes.is_some()
}

/// The window is in a screen mode of its own, or about to be: its frame is not one to remember.
pub fn covers(app: &LccApp) -> bool {
    in_place(app) && (applied(app) || wanted(app).plan() != Plan::Normal)
}

/// The window covers its display now, in place: it is not to be moved.
pub fn applied(app: &LccApp) -> bool {
    app.screen_modes.applied.plan() != Plan::Normal
}

/// The window has no title bar (and no window buttons) now: a screen mode in place, or the system's full screen.
pub fn no_title_bar(app: &LccApp) -> bool {
    app.window_is_fullscreen || applied(app)
}

/// The full-screen preview shows the photo alone (a slideshow over it has messages of its own).
pub(crate) fn photo_alone(app: &LccApp) -> bool {
    app.ui.fullscreen && !crate::slideshow_show::full_screen_playing(app)
}

/// The messages to draw now: over the photo alone only what went wrong.
pub(crate) fn messages(app: &LccApp, now: f64) -> Vec<&crate::toast::Toast> {
    use crate::ToastKind::{Error, Sticky};
    let alone = photo_alone(app);
    app.ui.toasts_shown().into_iter().filter(|t| t.until >= now && (!alone || matches!(t.kind, Error | Sticky))).collect()
}

/// A screen mode was chosen: a preview ends, and so does the system's full screen (Normal means a window).
pub(crate) fn chosen(app: &mut LccApp) {
    if in_place(app) {
        app.leave_fullscreen_preview();
        // (also in place of an Enter Full Screen still on its way: the last one asked for counts)
        app.screen_modes.native = app.window_is_fullscreen.then_some(false);
    }
}

/// Enter Full Screen on such a host.
pub(crate) fn request_native(app: &mut LccApp, on: bool) {
    app.screen_modes.native = Some(on);
}

fn send_native(app: &mut LccApp, ctx: &egui::Context, on: bool) {
    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
    app.window_is_fullscreen = on;
    app.screen_modes.was_native = true;
    ctx.request_repaint();
}

/// Each frame: the window is brought to what the interface asks for.
pub(crate) fn follow(app: &mut LccApp, ctx: &egui::Context) {
    // (asked of hosts whose modes are the system's full screen)
    app.ui.window_fullscreen = None;
    let now = ctx.input(|i| i.time);
    if app.services.window_modes.as_mut().is_some_and(|host| host.settle()) {
        ctx.request_repaint_after(SETTLE);
    }
    let native = app.window_is_fullscreen;
    if std::mem::replace(&mut app.screen_modes.was_native, native) && !native {
        app.screen_modes.settle_until = Some(now + AFTER_NATIVE_SECONDS);
    }
    if native {
        app.screen_modes.waiting_since = None;
        let leave = app.screen_modes.native.take() == Some(false) || app.ui.screen_mode != ScreenMode::Normal;
        if leave {
            send_native(app, ctx, false);
        }
        return;
    }
    if !applied(app) && (app.screen_modes.hold || app.catalog_windows.moves_primary()) {
        return;
    }
    if let Some(until) = app.screen_modes.settle_until {
        if now < until {
            ctx.request_repaint_after(TRY_AGAIN);
            return;
        }
        app.screen_modes.settle_until = None;
    }
    if app.screen_modes.native == Some(false) {
        app.screen_modes.native = None;
    }
    let entering = app.screen_modes.native == Some(true);
    if entering {
        // (the system's full screen starts from a plain window; a preview stays on over it)
        app.ui.screen_mode = ScreenMode::Normal;
    }
    let want = if entering { Shown::default() } else { wanted(app) };
    // (kept until the host has answered: "not now" leaves it to be done)
    app.screen_modes.refit |= displays_changed(app);
    let refit = app.screen_modes.refit && want.plan() != Plan::Normal;
    if want.plan() != app.screen_modes.applied.plan() || refit {
        let Some(host) = app.services.window_modes.as_mut() else { return };
        let answer = match host.apply(want.plan()) {
            // only the fit to the displays is due: nobody asked for it, so it waits as long as it takes
            Ok(false) if want.plan() == app.screen_modes.applied.plan() => {
                app.screen_modes.waiting_since = None;
                ctx.request_repaint_after(SETTLE);
                return;
            }
            Ok(false) => {
                let since = *app.screen_modes.waiting_since.get_or_insert(now);
                if now - since < GIVE_UP_SECONDS {
                    ctx.request_repaint_after(TRY_AGAIN);
                    return;
                }
                Err("a window of the app is still in full screen".to_string())
            }
            other => other,
        };
        // (a mode given up leaves the fit due; an error doesn't, or it would come back every frame)
        let given_up = app.screen_modes.waiting_since.is_some_and(|since| now - since >= GIVE_UP_SECONDS);
        if let Err(e) = answer {
            // the interface goes back to what the window shows
            app.screen_modes.waiting_since = None;
            app.screen_modes.refit &= given_up;
            let shown = app.screen_modes.applied;
            app.screen_modes.native = None;
            app.ui.screen_mode = shown.mode;
            app.ui.fullscreen = shown.preview;
            log::warn!("screen mode: {e}");
            app.toast_error(ctx, format!("{}: {e}", crate::i18n::tr("Screen mode not changed")));
            return;
        }
    }
    app.screen_modes.waiting_since = None;
    app.screen_modes.refit = false;
    app.screen_modes.applied = want;
    if entering {
        app.screen_modes.native = None;
        send_native(app, ctx, true);
    }
}

/// Whether the connected displays are others than when last asked, once they have settled: a window covering its display
/// is fitted to it again.
fn displays_changed(app: &mut LccApp) -> bool {
    let Some(now) = app.catalog_windows.settled_display_frames() else { return false };
    if now == app.screen_modes.displays {
        return false;
    }
    !std::mem::replace(&mut app.screen_modes.displays, now).is_empty()
}

#[cfg(test)]
impl LccApp {
    pub(crate) fn screen_modes_applied(&self) -> Plan {
        self.screen_modes.applied.plan()
    }
}
