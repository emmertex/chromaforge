//! Lossless PSD (v1) and PSB (v2) reader/writer.
//!
//! - [`PsdFile::from_bytes`] / [`PsdFile::to_bytes`]: byte-for-byte round-trip for unmodified files.
//! - Lazy channel decode ([`ChannelData::decode`], [`ImageData::decode`]), all 4 compressions.
//! - [`PsdBuilder`]: builds files from pixel buffers; caller supplies merged composite.
//! - Clean-room from Adobe PSD spec; undocumented details follow MIT `psd-tools`/`ag-psd` (noted inline).
//! - Never panics on malformed input; dimensions ≤ 300000, bounded allocations/nesting.
#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod abr;
pub mod aco;
pub mod ase;
pub mod atn;
pub mod blend;
pub mod builder;
pub mod compression;
pub mod descriptor;
pub mod error;
pub mod file;
pub mod filter_effects;
pub mod grd;
pub mod hdr;
pub mod header;
pub mod image_data;
mod io;
pub mod layer;
pub mod metadata;
pub mod path;
pub mod patterns;
pub mod pixels;
pub mod resources;
pub mod shc;
pub mod slices;
pub mod tagged;
#[cfg(any(test, feature = "testgen"))]
// Test-data generator (tests and fuzz seeds only): failing loudly is the point.
#[allow(clippy::expect_used)]
pub mod testgen;
pub mod tiff;
pub mod tree;

pub use blend::BlendMode;
pub use builder::{GroupSpec, LayerSpec, MaskSpec, PixelData, PsdBuilder};
pub use compression::{Compression, PlaneLayout};
pub use descriptor::{Descriptor, VersionedDescriptor};
pub use error::{PsdError, Result};
pub use file::{GlobalLayerMask, LayerInfoPlacement, PsdFile};
pub use header::{ColorMode, Header, PSD_MAX_SIDE, Version};
pub use image_data::ImageData;
pub use layer::{BlendingRanges, ChannelData, LayerFlags, LayerInfo, LayerMask, LayerRecord, MaskData, MaskParameters, RealMask, Rect};
pub use pixels::{GrayImage, Layer, RgbaImage};
pub use resources::{ImageResource, ResolutionInfo, ResourceData};
pub use tagged::{BlockData, SectionDivider, SectionType, TaggedBlock};
pub use tree::LayerNode;
