//! Local-network device discovery, pairing, and authenticated transport (`lcc-peer-v2`).
//! Uses a commit-then-reveal handshake to prevent key-grinding MitM on the 6-digit pairing code.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

#[cfg(not(target_arch = "wasm32"))]
pub mod beacon;
#[cfg(not(target_arch = "wasm32"))]
pub mod dns;
#[cfg(not(target_arch = "wasm32"))]
pub mod identity;
#[cfg(not(target_arch = "wasm32"))]
pub mod secure;
#[cfg(not(target_arch = "wasm32"))]
pub mod service;

#[cfg(not(target_arch = "wasm32"))]
pub use identity::{AddressProblem, Identity, Peer, Store, parse_address};
#[cfg(not(target_arch = "wasm32"))]
pub use secure::{Channel, Frame};
#[cfg(not(target_arch = "wasm32"))]
pub use service::{HelloHandler, Reach, Service, Stage, Status};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Io(String),
    Corrupt(String),
    Protocol(String),
    Busy,
    NotPaired,
    Version,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Io(m) | Error::Corrupt(m) | Error::Protocol(m) => f.write_str(m),
            Error::Busy => f.write_str("a pairing is already in progress"),
            Error::NotPaired => f.write_str("the two devices aren't paired with each other (any more); pair them again"),
            Error::Version => f.write_str("the two devices run different versions of the app; both devices need the same app version"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;
