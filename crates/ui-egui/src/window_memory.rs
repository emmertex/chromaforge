//! What the app remembers of its windows: the size and the place the user gave each (`docs/dialog-windows.md`).
//!
//! A window names one of three behaviours ([`Keeps`]) where it is declared, in
//! [`HeldWindow::keeps`](crate::dialog_window::HeldWindow::keeps); `dialog_window` carries it out, and what the user gave
//! is here, as they left it: it is fitted to the screen each time it is used, never when it is kept. [`sync`] takes what
//! outlives the app from the settings and back.

use std::collections::{BTreeMap, HashMap};

use egui::{Context, Id, Pos2, Vec2};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// How long a window keeps the size and the place the user gives it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keeps {
    /// The app decides both: no side can be dragged, and it opens in the middle each time. (It can be moved while open.)
    Fixed,
    /// Until the app quits.
    UntilQuit,
    /// Also after the app has quit: they are saved in the settings.
    AcrossRestarts,
}

/// The most windows read from the settings, and the longest name of one: a damaged file can't fill the memory.
const MOST: usize = 128;
const LONGEST_NAME: usize = 200;
/// The most windows of plug-ins kept across restarts, so that they leave room for the app's own.
const MOST_OF_PLUGINS: usize = 64;
/// What the names of plug-ins' windows start with.
const PLUGIN: &str = "plugin:";
/// No side or place is further than this, in points.
const FURTHEST: f32 = 32_768.0;

/// What the user gave one window, as they left it. `None`: nothing yet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Given {
    /// Its size, frame included.
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "whole_size")]
    pub size: Option<Vec2>,
    /// Its top left corner.
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "whole_pos")]
    pub at: Option<Pos2>,
}

fn whole_size<S: serde::Serializer>(v: &Option<Vec2>, s: S) -> Result<S::Ok, S::Error> {
    v.map(|v| [v.x.round(), v.y.round()]).serialize(s)
}

fn whole_pos<S: serde::Serializer>(v: &Option<Pos2>, s: S) -> Result<S::Ok, S::Error> {
    v.map(|v| [v.x.round(), v.y.round()]).serialize(s)
}

impl Given {
    /// What can be used of a saved value, each part on its own.
    fn read(value: &Value) -> Self {
        let pair = |key: &str| -> Option<[f32; 2]> {
            let v = <[f32; 2]>::deserialize(value.get(key)?).ok()?;
            v.iter().all(|n| n.is_finite() && (0.0..=FURTHEST).contains(n)).then_some(v)
        };
        Self { size: pair("size").filter(|s| s.iter().all(|n| *n > 0.0)).map(Vec2::from), at: pair("at").map(Pos2::from) }
    }
}

/// The windows whose size and place outlive the app, by their names. In the settings file as `keptWindows`.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(transparent)]
pub struct KeptWindows(BTreeMap<String, Given>);

impl KeptWindows {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// What is kept of the window `name`.
    pub fn get(&self, name: &str) -> Given {
        self.0.get(name).copied().unwrap_or_default()
    }

    pub fn set(&mut self, name: &str, given: Given) {
        if given == Given::default() {
            self.0.remove(name);
        } else if name.len() <= LONGEST_NAME {
            // (one more than plug-ins may have: another plug-in window's goes, never the one in use)
            if name.starts_with(PLUGIN)
                && !self.0.contains_key(name)
                && self.0.keys().filter(|k| k.starts_with(PLUGIN)).count() >= MOST_OF_PLUGINS
                && let Some(other) = self.0.keys().find(|k| k.starts_with(PLUGIN)).cloned()
            {
                self.0.remove(&other);
            }
            self.0.insert(name.to_string(), given);
        }
    }

    /// The plug-in a window's name says it belongs to.
    fn plugin_of(name: &str) -> Option<&str> {
        name.strip_prefix(PLUGIN).map(|rest| rest.split_once('/').map_or(rest, |(id, _)| id))
    }
}

/// Damaged values are left out, each on its own: they never cost the rest of the settings.
impl<'de> Deserialize<'de> for KeptWindows {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(d)?;
        let mut out = Self::default();
        for (name, v) in value.as_object().into_iter().flatten() {
            if out.0.len() < MOST {
                out.set(name, Given::read(v));
            }
        }
        Ok(out)
    }
}

/// The name a plug-in's window is saved under: `what` is the plug-in's own name for it (neither has a `/`).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn plugin_window(id: &str, what: &str) -> String {
    format!("{PLUGIN}{id}/{what}")
}

/// Forgets the windows of plug-ins that aren't installed any more, whoever removed them. `seen`: the plug-ins when it last
/// looked.
pub(crate) fn forget_removed_plugins(settings: &mut KeptWindows, seen: &mut Option<u64>) {
    let mut ids: Vec<String> = settings.0.keys().filter_map(|name| KeptWindows::plugin_of(name)).map(str::to_string).collect();
    if ids.is_empty() {
        return;
    }
    ids.dedup();
    let gone = lcc_engine::cmd::plugins::gone_since(seen, &ids);
    settings.0.retain(|name, _| KeptWindows::plugin_of(name).is_none_or(|id| !gone.iter().any(|g| g == id)));
}

/// Where a window's size and place are remembered.
#[derive(Clone, Debug)]
pub(crate) enum Key {
    /// Until the app quits.
    Run(Id),
    /// In the settings, under this name.
    Saved(String),
}

#[derive(Clone, Default)]
struct Memory {
    run: HashMap<Id, Given>,
    saved: KeptWindows,
    /// `saved` as the settings had it at the last [`sync`].
    synced: KeptWindows,
    /// How often every window has been put back.
    resets: u64,
}

fn memory<R>(ctx: &Context, f: impl FnOnce(&mut Memory) -> R) -> R {
    ctx.data_mut(|d| f(d.get_temp_mut_or_default(Id::new("window-memory"))))
}

/// What the user gave the window.
pub(crate) fn given(ctx: &Context, key: &Key) -> Given {
    memory(ctx, |m| match key {
        Key::Run(id) => m.run.get(id).copied().unwrap_or_default(),
        Key::Saved(name) => m.saved.get(name),
    })
}

/// Changes what is remembered of the window.
pub(crate) fn give(ctx: &Context, key: &Key, change: impl FnOnce(&mut Given)) {
    memory(ctx, |m| match key {
        Key::Run(id) => change(m.run.entry(*id).or_default()),
        Key::Saved(name) => {
            let mut now = m.saved.get(name);
            change(&mut now);
            m.saved.set(name, now);
        }
    });
}

/// Moves the sizes an earlier version saved, in a field for each window, to the windows' own: a window that has a size
/// by now keeps that one. Called once a frame, before [`sync`], so it doesn't matter which window opens, how, or whether
/// any does.
pub fn take_over(ctx: &Context, ui: &mut crate::state::UiState) {
    let settings = crate::settings_screen::size_from_before(ctx, ui.settings.settings_size.take());
    let presets = ui.presets_manager_size.take().map(Vec2::from);
    let profiles = ui.profile_manager_size.take().map(Vec2::from);
    let old =
        [(crate::settings_screen::KEPT, settings), (crate::panels::presets_manager::KEPT, presets), (crate::panels::profile_manager::KEPT, profiles)];
    for (name, size) in old {
        let Some(size) = size.filter(|s| s.is_finite() && s.min_elem() > 0.0 && s.max_elem() <= FURTHEST) else { continue };
        let now = ui.kept_windows.get(name);
        ui.kept_windows.set(name, Given { size: now.size.or(Some(size)), ..now });
    }
}

/// How often every window has been put back. (A window egui itself places and sizes gets a new id then: egui has no
/// other way to forget one.)
pub(crate) fn resets(ctx: &Context) -> u64 {
    memory(ctx, |m| m.resets)
}

/// Forgets every size and place, the saved ones and the ones kept until the app quits: every window goes back to its
/// usual ones. `ctx`: the app window's.
pub fn reset(ctx: &Context, ui: &mut crate::state::UiState) {
    ui.kept_windows = KeptWindows::default();
    (ui.settings.settings_size, ui.presets_manager_size, ui.profile_manager_size) = (None, None, None);
    memory(ctx, |m| *m = Memory { resets: m.resets.wrapping_add(1), ..Memory::default() });
    // (else egui would place a palette beside the one it was)
    ctx.memory_mut(egui::Memory::reset_areas);
    ctx.request_repaint();
}

/// Takes the windows' sizes and places from the settings when those have changed, else puts what the user changed there.
/// Called once a frame, before any window is drawn.
pub fn sync(ctx: &Context, settings: &mut KeptWindows) {
    // (a drag is written down when it ends)
    let busy = ctx.input(|i| i.pointer.any_down());
    memory(ctx, |m| {
        if *settings != m.synced {
            m.saved = settings.clone();
            m.synced = settings.clone();
        } else if !busy && m.saved != m.synced {
            *settings = m.saved.clone();
            m.synced = m.saved.clone();
        }
    });
}

#[cfg(test)]
#[path = "tests_window_memory.rs"]
mod tests;
