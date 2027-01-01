//! A made-up computer ([`crate::LccApp::example_machine`]), for pictures of the app that get published
//! (the manual's): network addresses, device name, memory, graphics card and folders are these instead
//! of this machine's. The headless `snapshot --example-machine` and tests set one up; the desktop app has
//! no way to. Screens ask [`crate::computer`] about what a picture leaves as it is.

#[cfg(not(target_arch = "wasm32"))]
use serde_json::{Value, json};

/// From the block reserved for documentation (RFC 5737).
pub const ADDRESS: &str = "192.0.2.10:47000";
pub const DEVICE_NAME: &str = "Studio PC";
pub const RAM_BYTES: u64 = 16 << 30;
pub const GRAPHICS_CARD: &str = "Example graphics card";
pub const PLUGINS_DIR: &str = "/home/user/plugins";
pub const SAM3_DIR: &str = "/home/user/models/sam3";
/// Room for previews from other devices: (bytes used, budget, automatic budget).
pub const PREVIEWS_KEPT: (u64, u64, u64) = (0, 10 << 30, 10 << 30);

/// What screens show of the computer they run on. A `None` is asked of the real one.
#[derive(Clone, Debug)]
pub struct Machine {
    pub device_name: String,
    pub ram_bytes: u64,
    /// The card Getting Started names.
    pub graphics_card: String,
    pub plugins_dir: String,
    pub sam3_dir: String,
    pub graphics: Option<Graphics>,
    /// As `std::env::consts::OS` names it.
    pub os: Option<&'static str>,
    /// As the update window words it (`linux-x86_64`).
    pub platform: Option<String>,
    /// Where exports go unless another folder is chosen.
    pub export_dir: Option<String>,
    pub config_dir: Option<String>,
    /// `availableDevices` and `onnxRuntime` of `ml.status`.
    pub ml: Option<(serde_json::Value, serde_json::Value)>,
}

impl Machine {
    /// The one the published pictures show.
    pub fn pictures() -> Self {
        Machine {
            device_name: DEVICE_NAME.into(),
            ram_bytes: RAM_BYTES,
            graphics_card: GRAPHICS_CARD.into(),
            plugins_dir: PLUGINS_DIR.into(),
            sam3_dir: SAM3_DIR.into(),
            graphics: None,
            os: None,
            platform: None,
            export_dir: None,
            config_dir: None,
            ml: None,
        }
    }
}

/// The graphics cards and what became of them.
#[derive(Clone, Debug)]
pub struct Graphics {
    #[cfg(not(target_arch = "wasm32"))]
    pub cards: Vec<lcc_engine::gpu::cards::AdapterEntry>,
    /// The key of the card in use for editing.
    pub editing: Option<String>,
    /// As `lcc_gpu::helper_status` says it.
    pub second: (&'static str, Option<String>),
    pub unavailable: Option<lcc_engine::gpu::Unavailable>,
    /// The device in use, with its interface.
    pub adapter_name: Option<String>,
}

/// Settings ▸ Sync's status on the made-up computer: nothing found or paired, one address.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn sync_status(status: &mut Value, name: &str) {
    if !status.is_object() {
        *status = json!({});
    }
    let Some(o) = status.as_object_mut() else { return };
    o.insert("name".into(), json!(name));
    o.insert("available".into(), json!(true));
    o.insert("addresses".into(), json!([ADDRESS]));
    o.insert("finding".into(), json!(true));
    o.insert("found".into(), json!([]));
    o.insert("paired".into(), json!([]));
    o.insert("offers".into(), json!([]));
}
