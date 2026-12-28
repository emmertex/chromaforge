//! What the plug-in host (`lcc-plugins`) and the pixel-filter host (`lcc-filters`) share, so a
//! check or a hardening fix is made once for both: what a manifest's ids, names, pictures and About links may hold, and the
//! wasmi sandbox untrusted modules run in.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod about;
pub mod picture;
pub mod sandbox;
pub mod text;
