//! The integration tests, one module per file, linked into one test binary.
//! `tests/jxl_tail_heap.rs` stays a binary of its own: it installs dhat as the global allocator.

#[cfg(not(target_arch = "wasm32"))]
mod avif_third_party;
mod budgets;
mod corpus;
mod float_tiff;
mod fuzz;
mod header;
#[cfg(feature = "heif")]
mod heif;
mod jpeg_segment_caps;
#[cfg(all(feature = "jxl", not(target_arch = "wasm32")))]
mod jxl_streaming;
mod psd_resources;
mod psd_transparency;
mod rgbi;
mod roundtrip;
mod system_profiles;
mod tiff_zip;
