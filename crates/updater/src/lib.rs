#![cfg(not(target_arch = "wasm32"))]
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod checksum;
mod error;
mod release;
pub mod signature;
mod version;

mod check;
mod download;
mod install;
mod msi;
mod target;

pub use check::{
    Cache, Checked, MAX_DOWNLOAD_BYTES, Options, REUSE_AFTER, Update, api_url, check, from_release, manifest_url, network_unreachable,
    release_download_prefix,
};
pub use download::{Downloaded, client, download, hash_file, part_path, recheck, stage_dir};
pub use error::{NO_KEY, UpdateError};
pub use install::{
    CopyKind, Plan, Restart, Start, clean_up_after_update, confirm_update, copy_kind, install, install_with, is_command_line_tool,
    mark_command_line_tool, on_start, plan, release_start, reveal, runs_from_appimage,
};
pub use msi::installed_by_msi;
pub use release::{Release, newest, version_of};
pub use signature::UpdateKey;
pub use target::{Asset, Kind, Os, Target};
pub use version::Version;

pub fn user_agent() -> String {
    lcc_net::user_agent()
}
