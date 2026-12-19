//! Dev-only demo of screen modes and the Secondary Display; not part of the main app.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]
#![forbid(unsafe_code)]

pub mod app;
pub mod backend;
pub mod commands;
pub mod config;
pub mod control;
pub mod display_set;
pub mod gpu;
pub mod linux;
#[cfg(target_os = "macos")]
pub mod mac;
pub mod menu;
pub mod modes;
pub mod photos;
pub mod platform;
pub mod windows;
