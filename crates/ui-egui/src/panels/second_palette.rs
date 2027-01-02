//! The Secondary Display as the main window's palette (macOS): it floats over the main window, never keeps the keyboard,
//! hides with the main window, under Open Catalog or when another app is in front, and has a full screen of its own on
//! another display. The host does the window's side ([`Palette`]); without one (Windows, Linux, the web) the Secondary
//! Display is a plain window and none of this runs.

use serde_json::{Value, json};

use crate::LccApp;

/// The Secondary Display's window as the host sees it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    /// It is on the main window's display. `None`: not known now (one of them is off screen).
    pub same_display: Option<bool>,
    /// It fills its display.
    pub filled: bool,
}

/// The host's side of the Secondary Display's window.
pub trait Palette {
    /// Asked each frame while the Secondary Display is open: the window called `title` is kept a palette, on screen when
    /// `shown` (and the main window is). `None`: there is no such window yet.
    fn follow(&mut self, title: &str, shown: bool) -> Option<Seen>;

    /// The window fills its display, or has the frame back that it had before. On an error it is as it was.
    fn fill(&mut self, on: bool) -> Result<(), String>;

    /// The Secondary Display is closed: its window is gone.
    fn closed(&mut self);

    /// The window as the system reports it, for a script to check (`ui.inspect` → `hostSecondWindow`).
    fn state(&self) -> Value;
}

/// What the interface keeps for it, with the Secondary Display's window state.
#[derive(Debug, Default)]
pub(crate) struct State {
    pub(super) seen: Seen,
    /// The person asked for full screen, and it is not known yet whether it can be: a refusal says so.
    asked: bool,
    /// A menu was open in the Secondary Display when its last frame ended.
    pub(super) menu_open: bool,
    /// A key or click in the main window ends that menu.
    pub(super) close_menus: bool,
}

const SAME_DISPLAY: &str = lcc_brand::msgid("The Secondary Display can only be full screen on another display than the main window");

/// The Secondary Display is a palette here.
pub(crate) fn on(app: &LccApp) -> bool {
    app.services.second_palette.is_some()
}

/// `second.fullScreen {on?}`: opens the Secondary Display when it is closed.
pub(crate) fn full_screen(app: &mut LccApp, on: Option<bool>) -> Result<Value, String> {
    if !self::on(app) {
        return Err("second.fullScreen: the Secondary Display has a full screen of its own only on macOS".into());
    }
    let on = on.unwrap_or(!(app.ui.second_window && app.ui.second_full_screen));
    if on && app.ui.second_window && app.second_host.palette.seen.same_display == Some(true) {
        return Err(crate::i18n::tr(SAME_DISPLAY).to_string());
    }
    app.ui.second_full_screen = on;
    app.second_host.palette.asked = on;
    app.ui.second_window |= on;
    Ok(json!({"fullScreen": on}))
}

/// What Window ▸ Secondary Display calls its command `id` on such a host: Lightroom Classic's names, which leave out what
/// the submenu's own name says. `None`: the command's label.
pub(crate) fn menu_label(app: &LccApp, id: &str) -> Option<&'static str> {
    if !on(app) {
        return None;
    }
    Some(match id {
        "view.secondWindow" => "Show",
        "second.fullScreen" => "Full Screen",
        "second.grid" => "Grid",
        "second.loupe" => lcc_brand::msgid("Loupe – Normal"),
        "second.live" => lcc_brand::msgid("Loupe – Live"),
        "second.locked" => lcc_brand::msgid("Loupe – Locked"),
        "second.compare" => "Compare",
        "second.survey" => "Survey",
        "second.slideshow" => "Slideshow",
        "second.filmstrip" => "Filmstrip",
        _ => return None,
    })
}

/// It stays on screen with `problem` up. Not beside Open Catalog (what closing the main window leads to) or a library that
/// couldn't be opened: it has nothing to show, and would lie over the list. Beside a library on its way (it would blink at
/// each launch), and after Continue Without Saving.
pub(crate) fn beside(problem: &super::library_problem::LibraryProblem) -> bool {
    problem.dismissed || problem.opening || problem.upgrading
}

/// Each frame, drawn or not (a minimized main window draws none): the window is kept a palette, and brought to the full
/// screen the interface asks for.
pub(crate) fn follow(app: &mut LccApp, ctx: &egui::Context) {
    let open = app.ui.second_window;
    let title = super::second::title();
    // (not while either window is on its way to its place)
    let placed = app.second_host.placed() && !app.screen_modes.hold && !app.catalog_windows.moves_primary();
    let shown = app.library_problem.as_ref().is_none_or(beside);
    let Some(palette) = app.services.second_palette.as_mut() else { return };
    if !open {
        palette.closed();
        return;
    }
    let Some(seen) = palette.follow(&title, shown) else { return };
    app.second_host.palette.seen = seen;
    let leaves = app.second_host.move_to.is_some();
    if placed && seen.same_display == Some(true) && app.ui.second_full_screen {
        app.ui.second_full_screen = false;
        if std::mem::take(&mut app.second_host.palette.asked) {
            app.toast_error(ctx, crate::i18n::tr(SAME_DISPLAY).to_string());
        }
    }
    // (a window is moved as a window: it fills its display again once it is there)
    let want = app.ui.second_full_screen && !leaves && if placed && seen.same_display.is_some() { true } else { seen.filled };
    if want == seen.filled {
        return;
    }
    let Some(palette) = app.services.second_palette.as_mut() else { return };
    app.second_host.palette.asked = false;
    match palette.fill(want) {
        Ok(()) => {
            app.second_host.palette.seen.filled = want;
            app.second_host.reframed();
        }
        Err(e) => {
            app.ui.second_full_screen = seen.filled;
            log::warn!("Secondary Display: {e}");
            app.toast_error(ctx, format!("{}: {e}", crate::i18n::tr("Screen mode not changed")));
        }
    }
    ctx.request_repaint();
}

/// The main window has the keyboard, so Esc for a menu in the Secondary Display arrives there, as does a click away
/// from it. Esc then only closes the menu.
pub(crate) fn filter(app: &mut LccApp, raw: &mut egui::RawInput) {
    if !on(app) || !app.second_host.palette.menu_open {
        return;
    }
    let before = raw.events.len();
    raw.events.retain(|e| !matches!(e, egui::Event::Key { key: egui::Key::Escape, pressed: true, .. }));
    let click = raw.events.iter().any(|e| matches!(e, egui::Event::PointerButton { pressed: true, .. }));
    app.second_host.palette.close_menus |= click || raw.events.len() != before;
}
