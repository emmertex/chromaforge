//! Publish service trait and built-in service factory.

use lcc_catalog::PhotoId;
use serde::Serialize;

use crate::ServiceConfig;
use crate::config::CollectionConfig;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PublishError {
    Config(String),
    Io(String),
    Service(String),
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    pub comments: bool,
    pub likes: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Comment {
    pub author: String,
    pub text: String,
    /// ISO 8601.
    pub date: Option<String>,
}

pub struct Upload<'a> {
    pub photo: PhotoId,
    pub file_name: &'a str,
    pub bytes: &'a [u8],
    pub sidecars: &'a [(&'static str, Vec<u8>)],
    /// Remote ID of previous publication in this collection (replaced on re-publish).
    pub previous: Option<&'a str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Published {
    pub remote_id: String,
    /// Sidecar files written beside it; only these are removed with it.
    pub sidecars: Vec<String>,
    /// The asset of the previous publication whose places on the service (other collections' albums
    /// included) moved to this one: the photo's links in the service's other collections that named
    /// it now name this publication (Immich, issue #2501). `None`: nothing moved.
    pub replaced: Option<String>,
}

impl Published {
    pub fn new(remote_id: String) -> Self {
        Published { remote_id, sidecars: Vec::new(), replaced: None }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunInfo {
    pub new: usize,
    pub update: usize,
    pub remove: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunResult {
    pub photo: PhotoId,
    /// `None` for removal or failure.
    pub remote_id: Option<String>,
    pub removed: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunSummary {
    /// Failures first, then removals, then publications; unreached photos omitted.
    pub results: Vec<RunResult>,
    pub cancelled: bool,
}

/// Publish service opened for one collection.
///
/// Lifecycle: `begin` -> `publish`/`remove` per photo -> `finish` (called even on cancel/all-fail,
/// only if `begin` succeeded).
pub trait PublishService: Send {
    fn kind(&self) -> &'static str;
    fn capabilities(&self) -> Capabilities {
        Capabilities::default()
    }
    fn publish(&mut self, up: &Upload<'_>) -> Result<Published, PublishError>;
    /// Publish `photo` as the service's other collection already has it, without a render: `sibling` is that
    /// collection's remote id for the photo, up to date with the photo as it is now, and `previous` this collection's
    /// own (replaced, as in [`Upload::previous`]). `Ok(None)`: not possible here (the default, or the published copy is
    /// gone), and the photo is rendered and published as usual (issue #2501).
    fn reuse(&mut self, _photo: PhotoId, _previous: Option<&str>, _sibling: &str) -> Result<Option<Published>, PublishError> {
        Ok(None)
    }
    /// Already gone is not an error.
    fn remove(&mut self, remote_id: &str) -> Result<(), PublishError>;
    fn comments(&mut self, _remote_id: &str) -> Result<Vec<Comment>, PublishError> {
        Ok(Vec::new())
    }
    /// Error fails every photo of the run.
    fn begin(&mut self, _run: &RunInfo) -> Result<(), PublishError> {
        Ok(())
    }
    /// Error is reported, but published photos stay published. Returns optional collection URL.
    fn finish(&mut self, _summary: &RunSummary) -> Result<Option<String>, PublishError> {
        Ok(None)
    }
}

pub fn open_service(svc: &ServiceConfig, coll: &CollectionConfig) -> Result<Box<dyn PublishService>, PublishError> {
    match svc.kind.as_str() {
        crate::KIND_HARD_DRIVE => Ok(Box::new(crate::hard_drive::HardDrive::open(svc, coll)?)),
        other => Err(PublishError::Unsupported(format!("this build can't publish to `{other}` services (known: {})", crate::KINDS.join(", ")))),
    }
}
