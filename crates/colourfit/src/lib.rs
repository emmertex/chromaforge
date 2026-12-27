//! Sources: own design; DNG spec 1.7 ch. 6; CIEDE2000 (Sharma, Wu, Dalal 2005).
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod chart;
pub mod compare;
pub mod dataset;
pub mod deltae;
pub mod fit;
pub mod preset;
pub mod probe;
pub mod report;
#[cfg(test)]
mod testraw;
pub mod verify;

#[derive(Debug, Clone, PartialEq)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<String> for Error {
    fn from(s: String) -> Self {
        Error(s)
    }
}

pub type Result<T> = std::result::Result<T, Error>;
