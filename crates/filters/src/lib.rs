//! Sandboxed WASM pixel filters (`wasmi` host for PhotoCraft plug-in ABI v1).
//! No host imports; metered fuel, memory cap, recursion cap, fresh instance per band.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod apply;
pub mod manifest;
mod registry;
mod runtime;
mod sniff;

pub use apply::{FrameInfo, ImageSource, MAX_MERGE, MAX_MERGE_BYTES};
pub use lcc_pluginkit::about::{self, About};
pub use manifest::{
    Analyze, AnalyzeArea, Area, Bands, BaseTone, ENCODING_PARAM, Header, Kind, MAX_OPTION_BYTES, MAX_PICTURE_BYTES, MAX_STATUS_CHARS, Manifest,
    ParamSection, ParamSpec, STATUS_KEY, Stage, analysis_status, humanise, valid_id,
};
pub use registry::{FolderReport, MAX_FOLDER_ENTRIES, MAX_MODULES, Registry};
pub use runtime::{ABI_VERSION, Filter, Limits, MAX_ANALYSIS_BYTES};
pub use sniff::is_filter_module;

/// A filter failure; every module misbehaviour ends here, never in a panic.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("not a valid filter module: {0}")]
    Module(String),
    #[error("filter ABI: {0}")]
    Abi(String),
    #[error("filter manifest: {0}")]
    Manifest(String),
    #[error("filter trapped: {0}")]
    Trap(String),
    #[error("filter exceeded its {0}")]
    Limit(String),
    #[error("filter parameters: {0}")]
    Params(String),
    #[error("filter failed: {0}")]
    Failed(String),
    #[error("filter run cancelled")]
    Cancelled,
    #[error("no filter {0:?} is installed")]
    NotFound(String),
    #[error("{0}")]
    Io(String),
}

pub type Result<T> = std::result::Result<T, Error>;
