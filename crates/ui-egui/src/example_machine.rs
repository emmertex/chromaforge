//! A made-up computer, for pictures of the app that get published (the manual's): network
//! addresses, device name, memory, graphics card and folders are these instead of this machine's.
//! Only the headless `snapshot --example-machine` turns it on ([`crate::LccApp::example_machine`]);
//! the desktop app has no way to.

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

/// Settings ▸ Sync's status on the made-up computer: nothing found or paired, one address.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn sync_status(status: &mut Value) {
    if !status.is_object() {
        *status = json!({});
    }
    let Some(o) = status.as_object_mut() else { return };
    o.insert("name".into(), json!(DEVICE_NAME));
    o.insert("available".into(), json!(true));
    o.insert("addresses".into(), json!([ADDRESS]));
    o.insert("finding".into(), json!(true));
    o.insert("found".into(), json!([]));
    o.insert("paired".into(), json!([]));
    o.insert("offers".into(), json!([]));
}
