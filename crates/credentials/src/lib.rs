//! Secret storage (L0): OS keychain where reachable in pure Rust, else Argon2id + XChaCha20-Poly1305 [`FileStore`]. Empty on wasm32.

#![cfg(not(target_arch = "wasm32"))]
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod file;
mod platform;

pub use file::FileStore;

use zeroize::Zeroizing;

/// Zeroized on drop; `Debug`/`Display` emit `<redacted>`.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(Zeroizing<String>);

impl Secret {
    pub fn new(value: impl Into<String>) -> Secret {
        Secret(Zeroizing::new(value.into()))
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

impl std::fmt::Display for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Key {
    pub service: String,
    pub account: String,
}

impl Key {
    pub fn new(service: &str, account: &str) -> Key {
        Key { service: service.to_string(), account: account.to_string() }
    }
}

/// Messages never contain secrets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredError {
    Unsupported(&'static str),
    Unavailable(String),
    Locked,
    WrongPassphrase,
    Corrupt(String),
    Io(String),
}

impl std::fmt::Display for CredError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CredError::Unsupported(e) => write!(f, "no system keychain available: {e}"),
            CredError::Unavailable(e) => write!(f, "the system keychain can't be reached: {e}"),
            CredError::Locked => write!(f, "the system keychain is locked; unlock it and try again"),
            CredError::WrongPassphrase => write!(f, "wrong passphrase, or the credentials file was altered"),
            CredError::Corrupt(e) => write!(f, "unreadable credentials file: {e}"),
            CredError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for CredError {}

impl CredError {
    pub fn kind(&self) -> &'static str {
        match self {
            CredError::Unsupported(_) => "unsupported",
            CredError::Unavailable(_) => "unavailable",
            CredError::Locked => "locked",
            CredError::WrongPassphrase => "wrongPassphrase",
            CredError::Corrupt(_) => "corrupt",
            CredError::Io(_) => "io",
        }
    }
}

pub trait SecretStore: Send + Sync {
    fn name(&self) -> &'static str;
    fn get(&self, key: &Key) -> Result<Option<Secret>, CredError>;
    fn set(&self, key: &Key, secret: &Secret) -> Result<(), CredError>;
    fn delete(&self, key: &Key) -> Result<bool, CredError>;
    /// Blocks for OS unlock prompt if needed; call off UI thread. Dismissed prompt returns [`CredError::Locked`].
    fn unlock(&self) -> Result<(), CredError> {
        Ok(())
    }
}

pub fn os_store() -> Result<Box<dyn SecretStore>, CredError> {
    platform::open()
}

#[cfg(test)]
mod tests;
