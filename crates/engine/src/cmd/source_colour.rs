//! Source colour for photos already in the library: `photo.readSourceColour` (Metadata ▸ Read Source Colour) and the
//! per-frame `sourceColour.pump` that keeps the background job going. The job itself is `crate::source_colour_scan`.

use serde_json::Value;

use super::{CommandSpec, cmd};
use crate::{Result, Session};

#[cfg(not(target_arch = "wasm32"))]
fn read_colours(s: &mut Session, p: &Value) -> Result<Value> {
    crate::source_colour_scan::read_colours(s, p)
}

#[cfg(target_arch = "wasm32")]
fn read_colours(_: &mut Session, _: &Value) -> Result<Value> {
    Err(super::bad("photo.readSourceColour", "reading source colours needs the photos' files on disk"))
}

#[cfg(not(target_arch = "wasm32"))]
fn pump(s: &mut Session, p: &Value) -> Result<Value> {
    crate::source_colour_scan::pump(s, p)
}

#[cfg(target_arch = "wasm32")]
fn pump(_: &mut Session, _: &Value) -> Result<Value> {
    Ok(serde_json::json!({"active": false}))
}

impl Session {
    /// Is the source-colour reader going through its photos? (Headless runs wait for this; never in the browser, which
    /// has no reader.)
    pub fn source_colour_busy(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            crate::source_colour_scan::busy(self)
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "photo.readSourceColour",
            "Read Source Colour",
            ["Metadata"],
            None,
            "{ids?, wait?: false} → {queued, running, last?: {total, done, found, none, unavailable, bytesRead, seconds, cancelled}}: read the bits per channel, colour model and embedded ICC profile name of the photos' files, for the smart-album fields Bits Per Channel, Source Color Mode and Source Color Profile, on a background job with a row in the activity stack. Photos imported before these were read have none until this runs (it also starts by itself once per library opening). Reads the first 8 MB of a file whose headers sit at its start, and all of a TIFF or raw file. Without `ids`, every photo not read yet; with `ids`, those photos, read again. No undo step and no sidecar write. `wait: true` returns when all are read (scripts)",
            super::always,
            read_colours
        ),
        cmd!(
            query "sourceColour.pump",
            "Read Source Colours in the Background",
            [],
            None,
            "{pace?: pause | light | normal} → {active, running?: {done, total, found}, last?}: cheap to call every frame (the app does): takes in what the background source-colour reader has read and commits it in batches; reads nothing new while paused and rests between files when light. Starts the reader by itself once per library opening when photos are left to read",
            super::always,
            pump
        ),
    ]
}
