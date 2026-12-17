//! Generative fill for the Remove tool (`docs/generative-fill.md`): a cloud image model (user's
//! own account/key) fills a hole in a crop of the photo. Result returns to the photo's own pixels,
//! early in the develop pipeline, so WB/exposure/NR and every other edit still apply on top:
//!
//! * [`encode`]: fixed invertible transform a crop is sent with (linear as-shot Rec.2020 → gain →
//!   sRGB primaries → flat log curve, 2 stops headroom → 8-bit) and its inverse.
//! * [`matching`]: match returned pixels in colour/level to the original pixels around the hole
//!   (smooth correction field, like Heal's).
//! * [`patch`]: [`patch::PatchLayer`] holds matched pixels at native resolution with blend weight
//!   and normalized source rect; stored as a small file next to the library (never XMP), composited
//!   into the scene-linear image before white balance ([`patch::composite`]).
//! * [`noise`]: renders add sensor noise measured around the patch in the very image being rendered
//!   (any size, with/without AI Denoise), before noise reduction.
//! * `cloud` (feature): providers, request/response shapes, API keys outside the catalog, loopback
//!   mock for tests.

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod encode;
pub mod matching;
pub mod noise;
pub mod patch;

#[cfg(all(feature = "cloud", not(target_arch = "wasm32")))]
pub mod cloud;

#[cfg(all(feature = "local", not(target_arch = "wasm32")))]
pub mod local;

pub use encode::Neutral;
pub use patch::{PatchError, PatchInfo, PatchLayer};
