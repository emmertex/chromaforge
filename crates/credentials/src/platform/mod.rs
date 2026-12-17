#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
mod secret_service;

use crate::{CredError, SecretStore};

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) fn open() -> Result<Box<dyn SecretStore>, CredError> {
    Ok(Box::new(secret_service::SecretService::connect()?))
}

/// No pure-Rust backend on macOS/Windows/mobile (`#![forbid(unsafe_code)]`).
#[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
pub(crate) fn open() -> Result<Box<dyn SecretStore>, CredError> {
    Err(CredError::Unsupported("this platform's keychain needs native code; use an encrypted file"))
}
