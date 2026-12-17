//! Reads a raw file with [LibRaw](https://github.com/LibRaw/LibRaw): unpacked mosaic, colour filter layout,
//! black/white levels, as-shot multipliers, camera matrix. Nothing more: LibRaw's own processing never runs;
//! the app develops the mosaic itself.
//!
//! LibRaw (C++, the one C/C++ dependency) is opt-in: linked only when `build.rs` finds it (`LIBRAW_DIR` or
//! `LIBRAW_SYSTEM=1`), used only with the engine's `libraw` feature; absent on web/Android/iOS, where
//! [`decode`] says so. The `unsafe` FFI lives in `ffi`; [`layout`] is plain Rust checking LibRaw's numbers
//! as hostile input.

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

#[cfg(lcc_libraw)]
mod ffi;
pub mod layout;

pub use layout::{BlackGrid, Facts, Pattern, Unpacked};

/// Whether this build has LibRaw.
pub fn available() -> bool {
    cfg!(lcc_libraw)
}

/// LibRaw's version (`"0.23.0-…"`), when this build has it.
pub fn version() -> Option<String> {
    #[cfg(lcc_libraw)]
    {
        Some(ffi::version())
    }
    #[cfg(not(lcc_libraw))]
    {
        None
    }
}

/// Unpack a raw file held in memory.
pub fn decode(bytes: &[u8]) -> Result<Unpacked, String> {
    #[cfg(lcc_libraw)]
    {
        ffi::decode(bytes)
    }
    #[cfg(not(lcc_libraw))]
    {
        let _ = bytes;
        Err("this build of the app has no LibRaw".into())
    }
}
