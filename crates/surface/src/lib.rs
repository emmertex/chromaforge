#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod binding;
pub mod catalog;
pub mod context;
pub mod defaults;
pub mod devices;
pub mod feedback;
pub mod icons;
pub mod layout;
pub mod loupedeck;
pub mod midi;
pub mod midi_layouts;
pub mod motion;
pub mod pickup;
pub mod profile;
pub mod protocol;
pub mod runtime;
pub mod settings;
pub mod tactilebridge;
pub mod targets;
pub mod zip;

pub use binding::{Binding, Modifier};
pub use context::Context;
pub use devices::{ControlDef, ControlKind, DeviceDef, PageGroup};
pub use profile::{Page, Profile};
pub use runtime::{Effect, Input, Runtime};
pub use settings::SurfaceSettings;
pub use targets::{TargetKind, TargetSpec};
