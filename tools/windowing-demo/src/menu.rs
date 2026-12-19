//! The native menu bar (muda), generated from `COMMANDS`.

use crate::commands::COMMANDS;
use muda::accelerator::{Accelerator, Code, Modifiers};
use muda::{CheckMenuItem, Menu, MenuItem, Submenu};
use std::collections::HashMap;

/// The accelerators AppKit really delivers to a menu bar: function keys and ⌘/⌃ chords. The rest
/// (F, Shift+F, G, E) go to the window and are handled as keys.
fn accel(shortcut: &str) -> Option<Accelerator> {
    let code = match shortcut {
        "Cmd+F11" | "Cmd+Shift+F11" => Code::F11,
        "Cmd+Opt+1" => Code::Digit1,
        "Cmd+Opt+F" => Code::KeyF,
        "Cmd+Opt+2" => Code::Digit2,
        _ => return None,
    };
    let mods = match shortcut {
        "Cmd+Opt+1" | "Cmd+Opt+2" | "Cmd+Opt+F" => Modifiers::META | Modifiers::ALT,
        "Cmd+F11" => Modifiers::META,
        "Cmd+Shift+F11" => Modifiers::META | Modifiers::SHIFT,
        _ => Modifiers::empty(),
    };
    Some(Accelerator::new(mods, code))
}

pub fn build() -> Result<(Menu, Vec<(&'static str, CheckMenuItem)>), String> {
    let e = |e: muda::Error| e.to_string();
    let menu = Menu::new();
    let app = Submenu::new("Windowing Demo", true);
    // not the predefined Quit: it ends the process without a close event, so nothing could be saved
    app.append(&MenuItem::with_id("app.quit", "Quit Windowing Demo", true, Some(Accelerator::new(Modifiers::META, Code::KeyQ)))).map_err(e)?;
    menu.append(&app).map_err(e)?;
    let mut subs: HashMap<&str, Submenu> = HashMap::new();
    let mut checks = vec![];
    for (top, accel_menu) in [("View", "View"), ("Window", "Window")] {
        let s = Submenu::new(top, true);
        menu.append(&s).map_err(e)?;
        subs.insert(accel_menu, s);
    }
    for path in ["Window>Screen Mode", "Window>Secondary Display"] {
        let name = path.rsplit('>').next().unwrap_or(path);
        let s = Submenu::new(name, true);
        if let Some(w) = subs.get("Window") {
            w.append(&s).map_err(e)?;
        }
        subs.insert(path, s);
    }
    let toggles = [
        "window.screenMode.normal",
        "window.screenMode.fullWithMenubar",
        "window.screenMode.full",
        "window.fullScreenPreview",
        "window.secondary.show",
        "window.secondary.grid",
        "window.secondary.loupe",
        "window.secondary.fullScreen",
    ];
    for c in COMMANDS {
        let Some(parent) = subs.get(c.menu) else { continue };
        let a = c.shortcut.and_then(accel);
        if toggles.contains(&c.id) {
            let item = CheckMenuItem::with_id(c.id, c.label, true, false, a);
            parent.append(&item).map_err(e)?;
            checks.push((c.id, item));
        } else {
            parent.append(&MenuItem::with_id(c.id, c.label, true, a)).map_err(e)?;
        }
    }
    Ok((menu, checks))
}
