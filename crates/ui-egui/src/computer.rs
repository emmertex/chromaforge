//! What screens ask about the computer they run on: the real one, or the made-up one in
//! [`crate::LccApp::example_machine`] where it says something else.

use lcc_engine::gpu;

use crate::LccApp;
use crate::example_machine::Graphics;

fn stand_in(app: &LccApp) -> Option<&Graphics> {
    app.example_machine.as_ref()?.graphics.as_ref()
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn cards(app: &LccApp) -> Vec<gpu::cards::AdapterEntry> {
    stand_in(app).map_or_else(gpu::adapters, |g| g.cards.clone())
}

/// The key of the editing card, and whether another is being set up.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn editing_card(app: &LccApp) -> (Option<String>, bool) {
    match stand_in(app) {
        Some(g) => (g.editing.clone(), false),
        None => {
            let (_, editing, switching) = gpu::card_status();
            (editing, switching)
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn second_card(app: &LccApp) -> (&'static str, Option<String>) {
    stand_in(app).map_or_else(gpu::helper_status, |g| g.second.clone())
}

/// Whether the device is still being created.
pub(crate) fn gpu_starting(app: &LccApp) -> bool {
    stand_in(app).is_none() && gpu::enabled() && !gpu::ready()
}

pub(crate) fn gpu_ready(app: &LccApp) -> bool {
    stand_in(app).is_some() || gpu::ready()
}

/// Waits for a device that is still being created: ask [`gpu_ready`] first.
pub(crate) fn gpu_available(app: &LccApp) -> bool {
    stand_in(app).map_or_else(gpu::available, |g| g.unavailable.is_none())
}

pub(crate) fn gpu_unavailable(app: &LccApp) -> Option<gpu::Unavailable> {
    stand_in(app).map_or_else(gpu::unavailable, |g| g.unavailable.clone())
}

pub(crate) fn adapter_name(app: &LccApp) -> Option<String> {
    stand_in(app).map_or_else(gpu::adapter_name, |g| g.adapter_name.clone())
}

/// As `std::env::consts::OS` names it.
pub(crate) fn os(app: &LccApp) -> &str {
    app.example_machine.as_ref().and_then(|m| m.os).unwrap_or(std::env::consts::OS)
}

pub(crate) fn export_dir(app: &LccApp) -> String {
    app.example_machine.as_ref().and_then(|m| m.export_dir.clone()).unwrap_or_else(crate::control::default_export_dir)
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn config_dir(app: &LccApp) -> Option<String> {
    app.example_machine.as_ref().and_then(|m| m.config_dir.clone()).or_else(|| lcc_engine::config::config_dir().map(|d| d.display().to_string()))
}
