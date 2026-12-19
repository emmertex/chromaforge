#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use std::fmt;

#[derive(Debug, PartialEq)]
pub enum Error {
    Unsupported,
    NotMainThread,
    NoWindow,
    NoMethod(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Unsupported => f.write_str("the choice of background clicks is only on macOS"),
            Error::NotMainThread => f.write_str("windows can only be changed on the main thread"),
            Error::NoWindow => f.write_str("the app has no window of its own yet"),
            Error::NoMethod(class) => write!(f, "the window's view ({class}) doesn't decide first clicks itself"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

pub fn set_accept_background_clicks(accept: bool) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        mac::set(accept)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = accept;
        Err(Error::Unsupported)
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod mac;

#[cfg(test)]
mod tests;
