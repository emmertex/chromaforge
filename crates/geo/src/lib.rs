//! Maps and places (L2): Web-Mercator projection, tile servers/cache/fetch, pin clustering,
//! GPX/KML/GeoJSON tracks, saved locations, and opt-in reverse geocoding.
//! Sources: OSM wiki "Slippy map tilenames" (prose spec), GeoNames dump readme, Nominatim API docs.

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod cache;
pub mod cluster;
#[cfg(not(target_arch = "wasm32"))]
pub mod fetch;
pub mod geocode;
pub mod mercator;
pub mod places;
#[cfg(test)]
mod robust_tests;
pub mod tiles;
pub mod tracks;
pub mod unzip;

pub use cluster::{Cluster, cluster};
pub use mercator::{LatLon, TileKey, distance_m};
pub use places::SavedLocation;
pub use tiles::TileServer;

#[derive(Debug, Clone, PartialEq)]
pub enum GeoError {
    Invalid(String),
    Io(String),
    Net(String),
    NoConsent,
}

impl std::fmt::Display for GeoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GeoError::Invalid(s) => write!(f, "{s}"),
            GeoError::Io(s) => write!(f, "{s}"),
            GeoError::Net(s) => write!(f, "{s}"),
            GeoError::NoConsent => write!(f, "online lookups are off: turn on online reverse geocoding first"),
        }
    }
}

impl std::error::Error for GeoError {}

impl From<std::io::Error> for GeoError {
    fn from(e: std::io::Error) -> Self {
        GeoError::Io(e.to_string())
    }
}
