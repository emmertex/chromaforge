//! Immich integration (L3), written from Immich's public API docs (plan/immich.md; no Immich code
//! or generated SDK). Native-only: [`client`], [`error`], [`publish`], [`share`]. Pure modules
//! (catalog logic, no I/O) build everywhere:
//!
//! - [`link`]: asset→photo matching (SHA-1, external-library path, probable) + link ops.
//! - [`mapping`]: Immich→catalog metadata on import (one way).
//! - [`sync`]: two-way metadata sync (IMM-SYNC): snapshots, three-way merge, conflicts.
//! - [`people`]: Immich faces→face regions, names→Immich people (IMM-PEOPLE).
//! - [`extlib`]: container↔local path mapping for external libraries.
//! - [`stacks`]: catalog⇄Immich stacks three-way merge (RT.C3).
//! - [`sidecars`]: sidecar serving, pull conflict rules, naming (IMM-SIDECARS).
//! - [`accounts`]: connected accounts in settings (never the API key).

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod accounts;
pub mod dates;
pub mod extlib;
pub mod link;
pub mod mapping;
pub mod people;
pub mod sidecars;
pub mod stacks;
pub mod sync;
pub mod types;

#[cfg(not(target_arch = "wasm32"))]
pub mod client;
#[cfg(not(target_arch = "wasm32"))]
mod error;
#[cfg(not(target_arch = "wasm32"))]
pub mod publish;
#[cfg(not(target_arch = "wasm32"))]
pub mod share;

pub use accounts::{Account, Accounts};
#[cfg(not(target_arch = "wasm32"))]
pub use client::{Client, ServerOptions, ServerStatus};
#[cfg(not(target_arch = "wasm32"))]
pub use error::ImmichError;
pub use types::{Asset, AssetFile, MIN_ASSET_FILES_VERSION, MIN_VERSION, ServerVersion};

#[cfg(test)]
mod tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests_robust;
