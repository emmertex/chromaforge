//! A decode is made for the photo's file content (review 6439, F05, F08): every caller that has the photo decodes under
//! [`media::photo_source_key`], so a photo whose file changed under its path (a Reload) never takes a decode of the old
//! file that something still holds, while a caller for the same content still shares the decode a render made.
//!
//! The decode share is process-global (it holds decodes weakly, by path, content and options), so every probe photo has
//! a path of its own. This file holds what the callers' tests share; each caller's test sits next to the caller, which
//! may be private.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use lcc_catalog::{Op, Photo, PhotoId, Source};
use lcc_pipeline::SourceInfo;
use lcc_raster::Rgb32f;

use crate::Session;
use crate::media::{self, DecodedSource, SourceRef};

/// A session of one photo (id 1) at a path of its own, decoded by a loader that counts its calls.
pub(crate) struct Probe {
    pub id: PhotoId,
    pub decodes: Arc<AtomicUsize>,
}

pub(crate) fn probe_session() -> (Session, Probe) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let mut s = Session::new();
    let id = PhotoId(1);
    let path = format!("source-key-probe-{}-{n}.jpg", std::process::id());
    let p = Photo::new(id, Source::File { path }, "probe.jpg", "JPEG", 6000, 4000, "2026-01-01");
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let decodes = Arc::new(AtomicUsize::new(0));
    let counted = decodes.clone();
    s.media.file_loader = Some(Arc::new(move |_, _, _| {
        counted.fetch_add(1, Ordering::SeqCst);
        Ok((Rgb32f::new(16, 16), SourceInfo::default()))
    }));
    (s, Probe { id, decodes })
}

/// The photo's file changed on disk and was reloaded: a new content hash under the same path.
pub(crate) fn reload(s: &mut Session, id: PhotoId) {
    s.catalog
        .apply(Op::SetContent {
            id,
            width: 6000,
            height: 4000,
            file_size: 99,
            content_hash: Some("changed-on-disk".into()),
            preview_only: None,
            preview_checked: String::new(),
        })
        .unwrap();
    s.media.forget(id);
}

/// A decode of the photo's current file content through `source`, as a render job of it makes (what something holds
/// while a caller decodes the same pixels).
pub(crate) fn hold(s: &Session, id: PhotoId, source: &SourceRef) -> DecodedSource {
    let p = s.catalog.photo(id).expect("the photo");
    source.load_source_of(Some(media::photo_source_key(p))).expect("a decode")
}

/// What a caller that decodes photo `probe.id` through the source `source_of` gives, must do about the file content:
/// `call` is the caller (the real code path, not a copy of it).
///
/// 1. For the content a render's decode is held for, it takes that decode (it asks for the photo's own content key, not
///    for no content: a content-less decode never shares with a keyed one).
/// 2. After the file was reloaded (the old decode still held), it decodes the new file, not the held old one.
pub(crate) fn assert_decodes_for_the_photos_content(
    name: &str,
    s: &mut Session,
    probe: &Probe,
    mut source_of: impl FnMut(&mut Session) -> SourceRef,
    mut call: impl FnMut(&mut Session),
) {
    let at_start = probe.decodes.load(Ordering::SeqCst);
    let source = source_of(s);
    let before = hold(s, probe.id, &source);
    assert_eq!(probe.decodes.load(Ordering::SeqCst), at_start + 1, "{name}: the render's decode ran once");
    call(s);
    assert_eq!(probe.decodes.load(Ordering::SeqCst), at_start + 1, "{name}: the same file content takes the decode held for it");
    reload(s, probe.id);
    call(s);
    assert_eq!(
        probe.decodes.load(Ordering::SeqCst),
        at_start + 2,
        "{name}: a reloaded file is decoded again, not taken from the old decode that is still held"
    );
    // (held to here: it is what the share would hand to a caller that named no content)
    assert!(before.image.width > 0);
}

/// The thumbnail-level source of the probe photo, as the commands below resolve it.
fn thumb_source(probe: &Probe) -> impl FnMut(&mut Session) -> SourceRef + use<> {
    let id = probe.id;
    move |s: &mut Session| {
        let p = (**s.catalog.photo(id).expect("the photo")).clone();
        s.media.source_ref(&p, media::SourceLevel::Thumb)
    }
}

/// The Image Quality Scanner decodes a photo for its file content ([`crate::quality_scan`]'s frames).
#[test]
fn the_quality_scan_decodes_a_photo_for_its_file_content() {
    let (mut s, probe) = probe_session();
    let ids = vec![probe.id.0];
    assert_decodes_for_the_photos_content("photo.qualityScan", &mut s, &probe, thumb_source(&probe), |s| {
        let r = s.execute("photo.qualityScan", &serde_json::json!({"ids": ids, "wait": true, "rescan": true})).unwrap();
        assert_eq!(r["failed"].as_u64(), Some(0), "{r}");
    });
}

/// Find Similar Photos reads a photo's signature from a decode made for its file content (the frames of a run).
#[test]
fn find_similar_decodes_a_photo_for_its_file_content() {
    let (mut s, probe) = probe_session();
    let id = probe.id.0;
    assert_decodes_for_the_photos_content("library.findSimilar", &mut s, &probe, thumb_source(&probe), |s| {
        // (a signature kept under the photo's content key is reused: the other content is a new one)
        s.signatures.clear();
        s.execute("library.findSimilar", &serde_json::json!({"id": id, "similarity": 0.5, "filter": false})).unwrap();
    });
}

/// The cull analysis (`photo.analyze`) decodes a photo for its file content.
#[test]
fn the_cull_analysis_decodes_a_photo_for_its_file_content() {
    let (mut s, probe) = probe_session();
    let ids = vec![probe.id.0];
    assert_decodes_for_the_photos_content("photo.analyze", &mut s, &probe, thumb_source(&probe), |s| {
        s.execute("photo.analyze", &serde_json::json!({"ids": ids, "wait": true, "rescan": true})).unwrap();
    });
}

/// Stack Bursts decodes a photo that has no kept signature for its file content.
#[test]
fn stack_bursts_decodes_a_photo_for_its_file_content() {
    let (mut s, probe) = probe_session();
    let ids = vec![probe.id.0];
    assert_decodes_for_the_photos_content("cull.stackBursts", &mut s, &probe, thumb_source(&probe), |s| {
        s.signatures.clear();
        s.execute("cull.stackBursts", &serde_json::json!({"ids": ids, "wait": true})).unwrap();
    });
}

/// Build Smart Previews decodes the original for the photo's file content: the proxy is never made from a still-held
/// decode of the file as it was.
#[test]
fn building_a_smart_preview_decodes_a_photo_for_its_file_content() {
    let (mut s, probe) = probe_session();
    let dir = lcc_testkit::TempDir::new("lcc-source-key-smart");
    s.media.smart_dir = Some(dir.join("Smart Previews"));
    let id = probe.id;
    assert_decodes_for_the_photos_content(
        "library.smartPreviews",
        &mut s,
        &probe,
        |s| {
            let p = (**s.catalog.photo(id).unwrap()).clone();
            s.media.source_ref(&p, media::SourceLevel::Preview)
        },
        |s| {
            // (made again: the proxy of an earlier call is current and is never decoded for)
            let dir = s.media.smart_dir.clone().unwrap();
            let _ = std::fs::remove_file(crate::smart::sharded_file_path(&dir, s.catalog.photo(id).unwrap()));
            let r = s.execute("library.smartPreviews", &serde_json::json!({"ids": [id.0]})).unwrap();
            assert_eq!(r["built"].as_u64(), Some(1), "{r}");
        },
    );
}
