//! HTTP(S) for everything that talks to a server: Immich, publish services, map tiles and
//! geocoding, model downloads. Pure Rust: `std::net` sockets and rustls with the RustCrypto
//! provider (no `ring`/`aws-lc-rs`, nothing compiled from C), Mozilla roots from `webpki-roots`,
//! gzip through `flate2`'s Rust backend.
//!
//! - [`Client`] with [`ClientConfig`]: connect and stall timeouts, redirects (credentials never
//!   follow a redirect to another origin, and https never downgrades to http), an optional HTTP
//!   proxy (`CONNECT` for https), and per-connection [`Trust`]: extra CA certificates, pinned
//!   fingerprints, and trust-on-first-use with a confirmation hook for self-signed home servers.
//! - [`Request`]: GET/HEAD/POST/PUT/PATCH/DELETE, headers ([`Request::secret_header`] /
//!   [`Request::bearer`] for credentials), JSON or raw bodies, bodies streamed from a reader
//!   ([`Request::body_reader`]: a file of any size), streaming [`Multipart`] uploads
//!   with progress, cancellation through an `AtomicBool`.
//! - [`Response`]: status, headers, the body as a [`std::io::Read`] stream (gzip decoded), or
//!   capped [`Response::bytes`] / [`Response::text`] / [`Response::json`].
//! - [`Client::download`]: resumable, size-capped, SHA-256-verified downloads to a file.
//! - [`Request::send_staged`] with [`not_delivered`] and [`transient`]: whether a failed request
//!   that must not run twice (a paid generation) is safe to send again.
//!
//! This is the one HTTP stack: `lcc-fetch` (model downloads from mirrors) is a layer over it.
//!
//! Blocking by design: callers run requests on worker threads. Logging never includes header
//! values, bodies or query strings (they carry API keys and share keys).
//!
//! Native only: on wasm32 this crate is empty.

#![cfg(not(target_arch = "wasm32"))]
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod client;
mod conn;
mod download;
mod error;
pub mod http;
mod multipart;
pub mod reach;
mod tls;
mod url;

pub use client::{Client, ClientConfig, Method, Progress, Request, Response, Stage, not_delivered, transient};
pub use download::{DEFAULT_DEADLINE, DownloadOptions, Downloaded};
pub use error::NetError;
pub use multipart::Multipart;
pub use tls::{CertInfo, Fingerprint, TofuHook, Trust};
pub use url::Url;

/// Run `f` with a cancel flag it can hand to [`Request::cancel`] that follows `flag`, for callers
/// that hold a borrowed flag rather than an `Arc`: a helper thread raises the shared flag within
/// about 10 ms of `flag` going up, and ends when `f` returns. Should that thread fail to start, `f`
/// still runs (and only `flag`'s own checks between requests see a cancel).
pub fn with_cancel<T>(flag: &std::sync::atomic::AtomicBool, f: impl FnOnce(std::sync::Arc<std::sync::atomic::AtomicBool>) -> T) -> T {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    /// Ends the helper thread however `f` ends (a panic included: the scope waits for it).
    struct Done<'a>(&'a AtomicBool);
    impl Drop for Done<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }
    let shared = Arc::new(AtomicBool::new(flag.load(Ordering::Relaxed)));
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let watched = shared.clone();
        let done_ref = &done;
        let started = std::thread::Builder::new().name("lcc-net-cancel".into()).spawn_scoped(scope, move || {
            while !done_ref.load(Ordering::Relaxed) {
                if flag.load(Ordering::Relaxed) {
                    watched.store(true, Ordering::Relaxed);
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        });
        if let Err(e) = started {
            log::warn!("net: no cancel helper thread ({e}); cancel takes effect between requests");
        }
        let _done = Done(&done);
        f(shared)
    })
}

/// `User-Agent`: the brand's binary name and the version.
pub fn user_agent() -> String {
    format!("{}/{}", lcc_brand::BINARY, env!("CARGO_PKG_VERSION"))
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_robust;
