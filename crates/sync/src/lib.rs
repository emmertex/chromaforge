#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod clock;
pub mod log;
pub mod model;
pub mod pill;
pub mod proto;
pub mod replica;

#[cfg(test)]
mod proptests;

pub use clock::{Clock, Lww, Stamp};
pub use model::{Collection, CollectionKind, DeviceInfo, Grant, Group, Mode, Take};
pub use pill::{Depth, Location, Pill, Status};
pub use replica::{Item, Merge, Replica};

pub fn fnv64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

pub fn digest(v: &serde_json::Value) -> u64 {
    fnv64(serde_json::to_string(v).unwrap_or_default().as_bytes())
}
