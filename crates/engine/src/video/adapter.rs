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

impl Session {
    /// Whether photo `id` is a video whose file is known not to be on this device: its drive is away, or device sync
    /// brought less than the original. Cheap (cached answers): for every frame.
    pub fn video_not_here(&self, id: PhotoId) -> bool {
        let Some(p) = self.catalog.photo(id).filter(|p| p.kind == MediaKind::Video) else { return false };
        let Source::File { path } = &p.source else { return false };
        self.video_awaiting_thumbnail(id) || self.media.availability.is_offline(path)
    }

    /// What to say of a video that is not here ([`Session::video_not_here`]): one device sync never brought is on
    /// another device, any other one's file is gone or its drive is away.
    pub fn video_absence(&self, id: PhotoId) -> &'static str {
        if self.original_elsewhere(id) { super::NOT_ON_DEVICE } else { super::FILE_GONE }
    }

    /// Whether photo `id` is a synced video of which nothing has arrived yet, not even its thumbnail.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn video_awaiting_thumbnail(&self, id: PhotoId) -> bool {
        is_video(self, id) && self.sync_holds(id) == Some(lcc_sync::pill::Depth::None)
    }

    /// (The web app has no device sync.)
    #[cfg(target_arch = "wasm32")]
    pub fn video_awaiting_thumbnail(&self, _: PhotoId) -> bool {
        false
    }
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
