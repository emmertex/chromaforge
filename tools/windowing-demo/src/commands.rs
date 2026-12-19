//! The registered commands: id, label, menu path, shortcut. Menu, keys and the control channel
//! all dispatch by id (AGENTS.md: everything is a command). Pure state, no windows.

use crate::modes::{Screen, ScreenMode, SecondaryView};
use serde_json::{Value, json};

pub struct Command {
    pub id: &'static str,
    pub label: &'static str,
    /// Menu under Window; `""` for none.
    pub menu: &'static str,
    /// The Lightroom Classic shortcut, as written in its menus (macOS).
    pub shortcut: Option<&'static str>,
}

pub const COMMANDS: &[Command] = &[
    Command { id: "window.screenMode.normal", label: "Normal", menu: "Window>Screen Mode", shortcut: Some("Cmd+Opt+F") },
    Command { id: "window.screenMode.fullWithMenubar", label: "Full Screen with Menubar", menu: "Window>Screen Mode", shortcut: None },
    Command { id: "window.screenMode.full", label: "Full Screen", menu: "Window>Screen Mode", shortcut: None },
    Command { id: "window.fullScreenPreview", label: "Full Screen Preview", menu: "Window>Screen Mode", shortcut: Some("F") },
    Command { id: "window.screenMode.cycle", label: "Next Screen Mode", menu: "Window>Screen Mode", shortcut: Some("Shift+F") },
    Command { id: "window.screenMode.previous", label: "Previous Screen Mode", menu: "Window>Screen Mode", shortcut: None },
    Command { id: "window.secondary.show", label: "Show", menu: "Window>Secondary Display", shortcut: Some("Cmd+F11") },
    Command { id: "window.secondary.grid", label: "Grid", menu: "Window>Secondary Display", shortcut: Some("Shift+G") },
    Command { id: "window.secondary.loupe", label: "Loupe - Normal", menu: "Window>Secondary Display", shortcut: Some("Shift+E") },
    Command { id: "window.secondary.fullScreen", label: "Full Screen", menu: "Window>Secondary Display", shortcut: Some("Cmd+Shift+F11") },
    Command { id: "view.grid", label: "Grid", menu: "View", shortcut: Some("G") },
    Command { id: "view.loupe", label: "Loupe", menu: "View", shortcut: Some("E") },
    Command { id: "module.library", label: "Library", menu: "Window", shortcut: Some("Cmd+Opt+1") },
    Command { id: "module.develop", label: "Develop", menu: "Window", shortcut: Some("Cmd+Opt+2") },
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Module {
    #[default]
    Library,
    Develop,
}

#[derive(Clone, Debug, Default)]
pub struct State {
    pub screen: Screen,
    pub secondary_open: bool,
    pub secondary_view: SecondaryView,
    pub secondary_fullscreen: bool,
    pub primary_loupe: bool,
    pub module: Module,
    pub quit: bool,
}

impl State {
    /// Run command `id`. Unknown ids and bad params are errors, never panics.
    pub fn run(&mut self, id: &str, params: &Value) -> Result<Value, String> {
        match id {
            "window.screenMode.cycle" => self.screen.cycle(),
            "window.screenMode.previous" => self.screen.cycle_back(),
            "window.screenMode.normal" => self.screen.set_mode(ScreenMode::Normal),
            "window.screenMode.fullWithMenubar" => self.screen.set_mode(ScreenMode::FullWithMenubar),
            "window.screenMode.full" => self.screen.set_mode(ScreenMode::Full),
            "window.fullScreenPreview" => match params.get("on").and_then(Value::as_bool) {
                Some(on) => self.screen.preview = on,
                None => self.screen.toggle_preview(),
            },
            "window.secondary.show" => {
                self.secondary_open = params.get("show").and_then(Value::as_bool).unwrap_or(!self.secondary_open);
                if !self.secondary_open {
                    self.secondary_fullscreen = false;
                }
            }
            "window.secondary.grid" => self.secondary_view = SecondaryView::Grid,
            "window.secondary.loupe" => self.secondary_view = SecondaryView::Loupe,
            "window.secondary.fullScreen" => {
                self.secondary_fullscreen = params.get("on").and_then(Value::as_bool).unwrap_or(!self.secondary_fullscreen);
            }
            "view.grid" => self.primary_loupe = false,
            "view.loupe" => self.primary_loupe = true,
            "module.library" => self.module = Module::Library,
            "module.develop" => self.module = Module::Develop,
            "app.quit" => self.quit = true,
            _ => return Err(format!("unknown command {id:?}")),
        }
        Ok(self.summary())
    }

    pub fn summary(&self) -> Value {
        json!({
            "screenMode": self.screen.mode.id(),
            "preview": self.screen.preview,
            "secondary": self.secondary_open,
            "secondaryFullScreen": self.secondary_fullscreen,
            "secondaryView": if self.secondary_view == SecondaryView::Grid { "grid" } else { "loupe" },
            "primaryView": if self.primary_loupe { "loupe" } else { "grid" },
            "module": if self.module == Module::Library { "library" } else { "develop" },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_menu_item_is_a_command_that_runs() {
        for c in COMMANDS {
            assert!(State::default().run(c.id, &json!({})).is_ok(), "{} should run", c.id);
        }
    }

    #[test]
    fn an_unknown_command_is_an_error_not_a_panic() {
        assert!(State::default().run("nope", &json!({})).is_err());
    }

    #[test]
    fn the_screen_mode_command_set_carries_the_lightroom_shortcuts() {
        let key = |id| COMMANDS.iter().find(|c| c.id == id).and_then(|c| c.shortcut);
        assert_eq!(key("window.screenMode.cycle"), Some("Shift+F"));
        assert_eq!(key("window.screenMode.normal"), Some("Cmd+Opt+F"));
        assert_eq!(key("window.fullScreenPreview"), Some("F"));
    }

    #[test]
    fn hiding_the_secondary_drops_its_full_screen() {
        let mut s = State::default();
        s.run("window.secondary.show", &json!({})).ok();
        s.run("window.secondary.fullScreen", &json!({})).ok();
        s.run("window.secondary.show", &json!({})).ok();
        assert!(!s.secondary_fullscreen);
    }

    #[test]
    fn command_ids_are_unique() {
        let mut ids: Vec<_> = COMMANDS.iter().map(|c| c.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), COMMANDS.len());
    }
}
