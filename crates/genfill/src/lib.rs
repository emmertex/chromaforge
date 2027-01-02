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
#[cfg(all(feature = "files", not(target_arch = "wasm32")))]
pub mod flux2_klein;
pub mod matching;
pub mod noise;
pub mod patch;

#[cfg(all(feature = "cloud", not(target_arch = "wasm32")))]
pub mod cloud;

#[cfg(all(feature = "local", not(target_arch = "wasm32")))]
pub mod local;

/// An online service the app offered once. Saved edits and choices keep its id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Retired {
    pub id: &'static str,
    pub name: &'static str,
    /// What a caller who names it is told.
    pub why: &'static str,
}

const RETIRED: [Retired; 1] = [Retired {
    id: "stability",
    name: "Stability AI",
    why: "Stability AI is no longer offered: it retired the image endpoints the app used (10 December 2026). Choose another service; photos filled with it are unchanged.",
}];

/// The retired service called `id`, if there was one.
pub fn retired(id: &str) -> Option<Retired> {
    RETIRED.into_iter().find(|r| r.id == id)
}

pub use encode::Neutral;
pub use patch::{PatchError, PatchInfo, PatchLayer};
