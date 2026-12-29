//! Where a clip's [`VideoMeta`] lives (`Photo::video`) and how it changes (the catalog's
//! `Op::SetVideoMeta` / `Op::SetVideoTrim` / `Op::SetVideoPoster`).

use std::path::PathBuf;

use lcc_catalog::{MediaKind, Op, PhotoId, Source};

use super::VideoMeta;
use super::{UNAVAILABLE, VideoBackend};
use crate::{EngineError, Result, Session};

pub fn is_video(s: &Session, id: PhotoId) -> bool {
    s.catalog.photo(id).is_some_and(|p| p.kind == MediaKind::Video)
}

pub fn backend(s: &Session) -> Result<std::sync::Arc<dyn VideoBackend>> {
    s.video.backend.clone().ok_or_else(|| EngineError::Other(UNAVAILABLE.into()))
}

pub fn clip_path(s: &Session, id: PhotoId) -> Result<PathBuf> {
    match s.catalog.photo(id).map(|p| &p.source) {
        Some(Source::File { path }) => Ok(PathBuf::from(path)),
        Some(Source::Demo { .. }) => Err(EngineError::Other("a generated demo photo is not a video".into())),
        None => Err(EngineError::Other(format!("no photo {}", id.0))),
    }
}

/// Returns catalogued metadata or probes and saves it without an undo step.
pub fn meta(s: &mut Session, id: PhotoId) -> Result<VideoMeta> {
    if !is_video(s, id) {
        return Err(EngineError::Other("the photo isn't a video".into()));
    }
    if let Some(m) = s.catalog.photo(id).and_then(|p| p.video.clone()) {
        return Ok(m);
    }
    let be = backend(s)?;
    let path = clip_path(s, id)?;
    let info = be.probe(&path).map_err(|e| EngineError::Other(format!("can't read the video: {e}")))?;
    info.check().map_err(|e| EngineError::Other(format!("can't read the video: {e}")))?;
    let m = info.to_meta();
    // (kept from the record while an import is not over, as everything that fills in by itself: a video looked at then would
    // count as changed by the user when the import is taken back)
    if !s.photos_wait_for_import() {
        s.apply_unrecorded(Op::SetVideoMeta { id, meta: Some(m.clone()) })?;
    }
    Ok(m)
}

pub fn commit_trim(s: &mut Session, id: PhotoId, trim_in: f64, trim_out: Option<f64>, label: &str) -> Result<()> {
    s.commit(label, Op::SetVideoTrim { id, trim_in, trim_out })
}

pub fn commit_poster(s: &mut Session, id: PhotoId, time: Option<f64>, label: &str) -> Result<()> {
    s.commit(label, Op::SetVideoPoster { id, time })
}
