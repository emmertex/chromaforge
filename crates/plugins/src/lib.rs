//! Sandboxed WASM plug-ins (ABI v1, `wasmi`, fresh instance per call, fuel/memory/recursion caps).
//! Layering: no app/UI crate deps.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

/// The host's base64 reader and writer; public for the parity test with the engine's and the SDK's.
#[doc(hidden)]
pub mod b64;
pub mod background;
mod context;
pub mod manager;
pub mod manifest;
pub mod marketplace;
pub mod paths;
pub mod permissions;
pub mod print;
pub mod programs;
pub mod publish;
mod runtime;
mod safe_io;
pub mod settings;
pub mod sftp;
pub mod signature;
mod store;
pub mod updates;

pub use context::{
    COPY_TICK, CopyRequest, DngRequest, HostApi, JobReporter, JobUnit, MAX_FORM_NAME, MAX_FORM_PARTS, MAX_HTTP_TIMEOUT_SECS, MAX_JOB_LABEL,
    MAX_RESPONSE_HEADERS, MAX_SECRET_BYTES, MAX_SPAWNED, NoHost, PIXELS_DEFAULT_EDGE, PIXELS_MAX_EDGE, PIXELS_MIN_EDGE, REFUSED_IN_A_JOB, RUN_TICK,
    SecretOp, SecretRequest, SpawnRequest, Unwatched, refused_in_a_job, secret_service,
};
pub use lcc_pluginkit::about::{self, About};
pub use manager::{
    BeforeImportAsk, Begun, Denial, Failed, Installed, LastCheck, MAX_BATCH, Manager, PendingCall, Pin, Prepared, RequestState, SettingsView,
    SignerAnswer, UpdateCheck, duplicate_error, read_module,
};
pub use manifest::{
    CommandDecl, DestinationDecl, DialogKeeps, Field, FieldKind, HOST_FEATURES, Header, Hooks, MAX_PICTURE_BYTES, MAX_QUICK_ACTIONS, Manifest,
    MetadataField, PublishDecl,
};
pub use permissions::{FsRoot, Group, Permissions, Request, cert_key, cert_value, host_key_key, host_key_value, local_network_host, refused_root};
pub use programs::{EndStatus, Exit, Found, ProgramDecl, Ran, Reservation, RunDir, Running, StartRequest};
pub use runtime::{ABI_VERSION, Inspection, Limits, LogLine, LogSource, MANIFEST_SECTION, ManifestSource, Outcome, Plugin};
pub use safe_io::open_checked;
pub use settings::SettingsStore;
pub use signature::{MAX_SIGNATURE_BYTES, SIGNATURE_SECTION, Signature, Signer};
pub use store::NamespaceStore;
pub use updates::{Fetch, Offer};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("not a valid plug-in module: {0}")]
    Module(String),
    #[error("plug-in ABI: {0}")]
    Abi(String),
    #[error("plug-in manifest: {0}")]
    Manifest(String),
    #[error("plug-in signature: {0}")]
    Signature(String),
    /// Not signed by the pinned key (or unsigned); requires explicit user approval.
    #[error("{0}")]
    Signer(String),
    #[error("{}", missing_message(.0))]
    Unsupported(Vec<String>),
    #[error("version {new} is older than the installed version {installed}; confirm to install it anyway (allowDowngrade)")]
    Downgrade { installed: String, new: String },
    #[error("plug-in trapped: {0}")]
    Trap(String),
    #[error("plug-in exceeded its {0}")]
    Limit(String),
    #[error("plug-in arguments: {0}")]
    Params(String),
    #[error("plug-in failed: {0}")]
    Failed(String),
    #[error("no plug-in {0:?} is installed")]
    NotFound(String),
    #[error("plug-in {0:?} is disabled")]
    Disabled(String),
    #[error("plug-in {0:?} is busy: {1}")]
    Busy(String, String),
    #[error("cancelled")]
    Cancelled,
    #[error("{0}")]
    Io(String),
    #[error("plug-in update: {0}")]
    Update(String),
    /// Update manifest requests permission groups not declared in its feed; `requests` = delta over installed.
    #[error("the update asks for {} too, which its update feed didn't say; install it only if you expect that (acceptUndeclared)", .groups.join(", "))]
    Undeclared { groups: Vec<String>, requests: Vec<Request> },
}

pub type Result<T> = std::result::Result<T, Error>;

pub fn redact(text: &str, secrets: &[String]) -> String {
    let mut sorted: Vec<&String> = secrets.iter().filter(|s| !s.is_empty()).collect();
    sorted.sort_by_key(|s| std::cmp::Reverse(s.len()));
    let mut out = text.to_string();
    for s in sorted {
        if out.contains(s.as_str()) {
            out = out.replace(s.as_str(), "[secret]");
        }
    }
    out
}
fn missing_message(missing: &[String]) -> String {
    let names: Vec<String> = missing.iter().map(|m| format!("`{m}`")).collect();
    let list = match names.as_slice() {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    };
    format!("the plug-in needs {list}, which this version of the app doesn't have")
}
