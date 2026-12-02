//! The interface every publish service implements (the built-in ones, Immich and plugin services).

use lcc_catalog::PhotoId;
use serde::Serialize;

use crate::ServiceConfig;
use crate::config::CollectionConfig;

/// Why publishing failed, in words a user can act on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PublishError {
    /// The service's settings are missing or wrong (no folder, unknown kind, …).
    Config(String),
    /// Reading or writing a file failed.
    Io(String),
    /// The service refused or failed (network, permission, …).
    Service(String),
    /// The service can't do this.
    Unsupported(String),
}

impl std::fmt::Display for PublishError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PublishError::Config(m) | PublishError::Io(m) | PublishError::Service(m) | PublishError::Unsupported(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for PublishError {}

/// What a service can do besides publishing and removing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    /// Remote comments ([`PublishService::comments`]).
    pub comments: bool,
    /// Remote likes / favourites.
    pub likes: bool,
}

/// A remote comment on a published photo.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Comment {
    pub author: String,
    pub text: String,
    /// ISO 8601, when known.
    pub date: Option<String>,
}

/// One rendered photo to send.
pub struct Upload<'a> {
    pub photo: PhotoId,
    /// The file name the export settings gave it.
    pub file_name: &'a str,
    pub bytes: &'a [u8],
    /// Files that go with it, named like it with another extension (an XMP sidecar).
    pub sidecars: &'a [(&'static str, Vec<u8>)],
    /// The remote id of its previous publication in this collection (a re-publish replaces it).
    pub previous: Option<&'a str>,
}

/// Where a photo was published.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Published {
    pub remote_id: String,
    /// The files written beside it (Hard Drive: an XMP sidecar), recorded so that only these are
    /// ever removed with it.
    pub sidecars: Vec<String>,
}

impl Published {
    /// A publication with no files beside it.
    pub fn new(remote_id: String) -> Self {
        Published { remote_id, sidecars: Vec::new() }
    }
}

/// What a publish run is about to do, told to the service once before its first photo
/// ([`PublishService::begin`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunInfo {
    /// Photos sent for the first time.
    pub new: usize,
    /// Photos sent again, replacing their previous publication.
    pub update: usize,
    /// Photos taken off the service.
    pub remove: usize,
}

/// What happened to one photo of a run ([`RunSummary`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunResult {
    pub photo: PhotoId,
    /// Where it was published; `None` for a removal or a failure.
    pub remote_id: Option<String>,
    /// It was taken off the service.
    pub removed: bool,
    /// Why it failed.
    pub error: Option<String>,
}

/// What a publish run did, told to the service once at its end, after a cancel too
/// ([`PublishService::finish`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunSummary {
    /// Every photo the run sent, removed or failed (failures first, then removals, then
    /// publications). Photos a cancelled run never reached are not listed.
    pub results: Vec<RunResult>,
    pub cancelled: bool,
}

/// A publish service, opened for one collection.
///
/// A run calls [`begin`](Self::begin) once, then [`publish`](Self::publish) and
/// [`remove`](Self::remove) per photo, then [`finish`](Self::finish) once (also when the user
/// cancelled, or every photo failed). `finish` follows only a `begin` that succeeded.
pub trait PublishService: Send {
    fn kind(&self) -> &'static str;
    fn capabilities(&self) -> Capabilities {
        Capabilities::default()
    }
    /// Send (or replace, when `up.previous` is set) one photo.
    fn publish(&mut self, up: &Upload<'_>) -> Result<Published, PublishError>;
    /// Take a published photo off the service. Already gone is not an error.
    fn remove(&mut self, remote_id: &str) -> Result<(), PublishError>;
    /// Remote comments on a published photo (none for services without them).
    fn comments(&mut self, _remote_id: &str) -> Result<Vec<Comment>, PublishError> {
        Ok(Vec::new())
    }
    /// A run is starting (after the service opened). An error fails every photo of the run.
    fn begin(&mut self, _run: &RunInfo) -> Result<(), PublishError> {
        Ok(())
    }
    /// The run ended; the service may tidy up (write an index, close a remote album). An error is
    /// reported, but the photos it published stay published. May answer a URL where the
    /// collection can be seen.
    fn finish(&mut self, _summary: &RunSummary) -> Result<Option<String>, PublishError> {
        Ok(None)
    }
}

/// Open a built-in service for one of its collections.
pub fn open_service(svc: &ServiceConfig, coll: &CollectionConfig) -> Result<Box<dyn PublishService>, PublishError> {
    match svc.kind.as_str() {
        crate::KIND_HARD_DRIVE => Ok(Box::new(crate::hard_drive::HardDrive::open(svc, coll)?)),
        other => Err(PublishError::Unsupported(format!("this build can't publish to `{other}` services (known: {})", crate::KINDS.join(", ")))),
    }
}
