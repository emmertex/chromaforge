//! AI denoise between sensor and demosaic. Hostile-input safe: bounded sizes, finite numbers, errors on malformed data.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

#[cfg(feature = "runtime")]
pub mod cpu;

pub mod net;
pub mod onnx;
mod onnx_proto;
pub mod ort;

pub mod reference;
pub mod remote;

#[cfg(feature = "runtime")]
pub mod runtime;
#[doc(hidden)]
pub mod synthetic;

pub use lcc_denoise_core::*;

pub mod synthetic_proto;
