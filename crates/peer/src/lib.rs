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
    /// Nothing answered at an address typed by hand, or something other than the app did.
    Unreachable,
    /// The other device answered, but takes no pairing now.
    NotLooking,
    /// The device that answered is this one.
    Itself,
}

impl Error {
    /// The name (in `sync.status`, `pairing.problem`) of an error that has a remedy the app words itself.
    pub fn problem(&self) -> Option<&'static str> {
        match self {
            Error::Unreachable => Some("unreachable"),
            Error::NotLooking => Some("notLooking"),
            Error::Itself => Some("itself"),
            _ => None,
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Io(m) | Error::Corrupt(m) | Error::Protocol(m) => f.write_str(m),
            Error::Busy => f.write_str("a pairing is already in progress"),
            Error::NotPaired => f.write_str("the two devices aren't paired with each other (any more); pair them again"),
            Error::Version => f.write_str("the two devices run different versions of the app; both devices need the same app version"),
            Error::Unreachable => f.write_str(
                "no answer at that address: check it, that both devices are on the same network or VPN, and that Settings ▸ Sync is open in the app there",
            ),
            Error::NotLooking => f.write_str("the other device isn't looking for devices: open Settings ▸ Sync there, then pair again"),
            Error::Itself => f.write_str("that is this device's own address: use one of the other device's"),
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
