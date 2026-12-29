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

/// A decode through `source`, as a render job of the photo makes (what something holds while a caller decodes the same
/// pixels): for the file content the reference carries.
pub(crate) fn hold(source: &SourceRef) -> DecodedSource {
    source.load_source().expect("a decode")
}

/// What a caller that decodes photo `probe.id` through the source `source_of` gives, must do about the file content:
/// `call` is the caller (the real code path, not a copy of it).
///
/// 1. For the content a render's decode is held for, it takes that decode (the reference it decodes carries the photo's
///    own content key, so it shares with a decode held for that content and with no other).
/// 2. After the file was reloaded (the old decode still held), it decodes the new file, not the held old one.
pub(crate) fn assert_decodes_for_the_photos_content(
    name: &str,
    s: &mut Session,
    probe: &Probe,
    source_of: impl FnMut(&mut Session) -> SourceRef,
    call: impl FnMut(&mut Session),
) {
    assert_decodes_for_the_photos_content_n(name, 1, s, probe, source_of, call);
}

/// [`assert_decodes_for_the_photos_content`] for a caller that decodes the file `per_call` times when nothing holds a
/// decode for it (a command that renders the photo and also reads its source: each of the two decodes is made again
/// once the earlier one is let go).
pub(crate) fn assert_decodes_for_the_photos_content_n(
    name: &str,
    per_call: usize,
    s: &mut Session,
    probe: &Probe,
    mut source_of: impl FnMut(&mut Session) -> SourceRef,
    mut call: impl FnMut(&mut Session),
) {
    let at_start = probe.decodes.load(Ordering::SeqCst);
    let source = source_of(s);
    let before = hold(&source);
    assert_eq!(probe.decodes.load(Ordering::SeqCst), at_start + 1, "{name}: the render's decode ran once");
    call(s);
    assert_eq!(probe.decodes.load(Ordering::SeqCst), at_start + 1, "{name}: the same file content takes the decode held for it");
    reload(s, probe.id);
    call(s);
    assert_eq!(
        probe.decodes.load(Ordering::SeqCst),
        at_start + 1 + per_call,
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

/// The same, with what the test above cannot tell. There the reloaded file's decode is also told apart by its smart
/// preview's path (a file name made from the photo's content, which is part of what a decode is shared under), so a reference
/// that named no content, or the same one whatever the file, still passes. Here the decode held is made from the
/// reference the command will make for the reloaded photo, differing from it in the content alone: one held for the file
/// as it was is not taken (the build decodes the file as it is), and one held for the file as it is now is (the
/// reference the command makes names that content, and no other). Each in a session of its own: a build leaves a proxy
/// behind, which changes what the next one is built from.
#[test]
fn building_a_smart_preview_names_the_content_in_its_reference() {
    // (a reloaded photo, and the reference of its Preview-level decode with `content` for the file content it names)
    let reloaded = || {
        let (mut s, probe) = probe_session();
        let dir = lcc_testkit::TempDir::new("lcc-source-key-smart-named");
        s.media.smart_dir = Some(dir.join("Smart Previews"));
        let before = media::photo_source_key(&(**s.catalog.photo(probe.id).unwrap()).clone());
        reload(&mut s, probe.id);
        let now = media::photo_source_key(&(**s.catalog.photo(probe.id).unwrap()).clone());
        assert_ne!(before, now, "the reload is another file content");
        (s, probe, dir, before, now)
    };
    let reference = |s: &mut Session, id: PhotoId, content: lcc_preview::Hash128| {
        let p = (**s.catalog.photo(id).unwrap()).clone();
        let mut r = s.media.source_ref(&p, media::SourceLevel::Preview);
        let SourceRef::File { content: named, .. } = &mut r else { panic!("a file's reference") };
        *named = content;
        r
    };
    let build = |s: &mut Session, id: PhotoId| {
        let r = s.execute("library.smartPreviews", &serde_json::json!({"ids": [id.0]})).unwrap();
        assert_eq!(r["built"].as_u64(), Some(1), "{r}");
    };

    // a decode held for the file as it was is not taken by the build of the file as it is
    let (mut s, probe, _dir, before, _) = reloaded();
    let old = hold(&reference(&mut s, probe.id, before));
    assert_eq!(probe.decodes.load(Ordering::SeqCst), 1, "the old file's decode ran once");
    build(&mut s, probe.id);
    assert_eq!(probe.decodes.load(Ordering::SeqCst), 2, "the build decodes the file as it is, not the old one still held");
    assert!(old.image.width > 0);

    // a decode held for the file as it is now is taken
    let (mut s, probe, _dir, _, now) = reloaded();
    let current = hold(&reference(&mut s, probe.id, now));
    assert_eq!(probe.decodes.load(Ordering::SeqCst), 1, "the current file's decode ran once");
    build(&mut s, probe.id);
    assert_eq!(probe.decodes.load(Ordering::SeqCst), 1, "the build takes the decode held for the same file content");
    assert!(current.image.width > 0);
}

/// Make the probe photo the active one (the commands below act on it).
fn activate(s: &mut Session, id: PhotoId) {
    s.execute("library.select", &serde_json::json!({"ids": [id.0]})).expect("select the probe photo");
    assert_eq!(s.active(), Some(id), "the probe photo is active");
}

/// The preview-level source of the probe photo, taken fresh from the session (as the commands below resolve it).
fn preview_source(probe: &Probe) -> impl FnMut(&mut Session) -> SourceRef + use<> {
    let id = probe.id;
    move |s: &mut Session| {
        let p = (**s.catalog.photo(id).expect("the photo")).clone();
        s.media.source_ref(&p, media::SourceLevel::Preview)
    }
}

/// The full-size source of the probe photo, as a job that must not take a decode from memory resolves it.
fn full_source_uncached(probe: &Probe) -> impl FnMut(&mut Session) -> SourceRef + use<> {
    let id = probe.id;
    move |s: &mut Session| {
        let p = (**s.catalog.photo(id).expect("the photo")).clone();
        s.media.source_ref_uncached(&p, media::SourceLevel::Full)
    }
}

/// Find Film Dust and Hair reads the infrared pass from a preview-level decode made for the photo's file content
/// ([`crate::cmd::film_dust`]'s `read`): with the file replaced it decodes the new one.
#[test]
fn film_dust_decodes_a_photo_for_its_file_content() {
    let (mut s, probe) = probe_session();
    activate(&mut s, probe.id);
    // (the command renders the photo and then reads its preview-level source: two decodes of a file nothing holds)
    assert_decodes_for_the_photos_content_n("spot.findFilmDust", 2, &mut s, &probe, preview_source(&probe), |s| {
        // ("only": the preview decode is taken before the error that says the probe photo has no infrared pass)
        let e = s.execute("spot.findFilmDust", &serde_json::json!({"infrared": "only"})).unwrap_err().to_string();
        assert!(e.contains("infrared"), "it got as far as the infrared pass: {e}");
    });
}

/// Measuring with a plug-in filter (`develop.pluginFilter.analyze`) decodes the photo for its file content.
#[test]
fn a_plugin_filter_measurement_decodes_a_photo_for_its_file_content() {
    let (mut s, probe) = probe_session();
    activate(&mut s, probe.id);
    let id = "test.engine.source-key-measure";
    let manifest = format!(r#"{{"id":"{id}","name":"Measure","kind":"filter"}}"#);
    crate::tests_plugin_filters::install_bytes(&mut s, id, &crate::tests_plugin_filters::module(&manifest, Some(r#"{"base":[0.8,0.5,0.3]}"#)));
    let uid = s.execute("develop.pluginFilter.add", &serde_json::json!({"plugin": id})).unwrap()["uid"].as_u64().unwrap();
    assert_decodes_for_the_photos_content("develop.pluginFilter.analyze", &mut s, &probe, preview_source(&probe), |s| {
        let r = s.execute("develop.pluginFilter.analyze", &serde_json::json!({"uid": uid, "wait": true})).unwrap();
        assert_eq!(r["analysis"]["base"][0], 0.8, "the plug-in measured: {r}");
    });
    s.execute("plugin.uninstall", &serde_json::json!({"id": id})).unwrap();
}

/// Fill Edges (content-aware) decodes the full-size photo for its file content ([`crate::expand::run`]).
#[test]
fn an_edge_fill_decodes_a_photo_for_its_file_content() {
    let (mut s, probe) = probe_session();
    let id = probe.id;
    let mut d = (*s.develop_of(id).unwrap()).clone();
    d.crop.extend = true;
    d.crop.geometry.rect = lcc_geom::Rect::new(-0.25, 0.0, 1.0, 1.0);
    s.set_develop(id, d, "extend the crop").unwrap();
    assert_decodes_for_the_photos_content("crop.fillEdges", &mut s, &probe, full_source_uncached(&probe), |s| {
        // (what the fill makes of the probe's 16-pixel picture is not what is asked: only that it decoded for it)
        let _ = s.edge_fill_start(id, lcc_develop::EdgeFillKind::ContentAware, None);
    });
}

/// Generate (a generative fill) decodes the full-size photo for its file content ([`crate::genfill::run`]).
#[test]
fn a_generative_fill_decodes_a_photo_for_its_file_content() {
    use lcc_genfill::cloud::mock::{MockServer, mean_filler};
    const KEY: &str = "test-source-key-genfill-key-0123456789";
    let (mut s, probe) = probe_session();
    activate(&mut s, probe.id);
    let dir = lcc_testkit::TempDir::new("lcc-source-key-genfill");
    let mock = MockServer::start(0, Some(KEY), mean_filler()).unwrap();
    s.genfill.keys = lcc_genfill::cloud::keys::KeyStore::new(Some(dir.join("genfill-keys.json")));
    s.genfill.mock = Some(mock.base.clone());
    s.execute("genfill.consent", &serde_json::json!({"provider": "openai", "accept": true})).unwrap();
    s.execute("genfill.setKey", &serde_json::json!({"provider": "openai", "key": KEY})).unwrap();
    s.execute("spot.add", &serde_json::json!({"mode": "generate", "points": [[0.5, 0.5]], "size": 0.03})).unwrap();
    assert_decodes_for_the_photos_content("spot.generate", &mut s, &probe, full_source_uncached(&probe), |s| {
        // (what the service makes of the probe's 16-pixel picture is not what is asked: only that it decoded for it)
        let _ = s.execute("spot.generate", &serde_json::json!({"provider": "openai"}));
    });
}

/// The pixel-statistics decode ([`Session::source_now`]: auto tone, auto white balance) is made for the photo's file
/// content, and so is each of a selection's ([`Session::sources_now`]).
#[test]
fn the_pixel_statistics_decodes_are_made_for_the_photos_file_content() {
    let (mut s, probe) = probe_session();
    let id = probe.id;
    assert_decodes_for_the_photos_content("source_now", &mut s, &probe, thumb_source(&probe), |s| {
        s.source_now(id, media::SourceLevel::Thumb).expect("a decode");
    });
    let (mut s, probe) = probe_session();
    let id = probe.id;
    assert_decodes_for_the_photos_content("sources_now", &mut s, &probe, thumb_source(&probe), |s| {
        let got = s.sources_now(&[id], media::SourceLevel::Thumb);
        assert!(got.iter().all(|(_, r)| r.is_ok()), "a decode each");
    });
}

/// A file replaced under its path by one of the same size and different pixels, and reloaded, is read again by the
/// pixel-statistics decodes (`source_now`, `sources_now`) while a decode of the old file is still held: they give the
/// new pixels, and the held decode keeps the old ones. The loader here reads the file itself, so what is checked is
/// the picture and not a count.
#[test]
fn a_replaced_file_is_decoded_afresh_by_the_pixel_statistics_while_the_old_decode_is_held() {
    let dir = lcc_testkit::TempDir::new("lcc-source-key-replaced");
    let path = dir.join("photo.bin");
    let write = |level: u8| std::fs::write(&path, [level; 64]).unwrap();
    let set_content = |s: &mut Session, id: PhotoId, hash: &str| {
        s.catalog
            .apply(Op::SetContent {
                id,
                width: 16,
                height: 16,
                file_size: 64,
                content_hash: Some(hash.into()),
                preview_only: None,
                preview_checked: String::new(),
            })
            .unwrap();
        s.media.forget(id);
    };
    let level_of = |image: &Rgb32f| image.data.first().map(|p| (p[0] * 255.0).round() as u8);
    for via_sources_now in [false, true] {
        write(40);
        let mut s = Session::new();
        let id = PhotoId(1);
        let photo = Photo::new(id, Source::File { path: path.to_string_lossy().into_owned() }, "photo.bin", "JPEG", 16, 16, "2026-01-01");
        s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        s.media.file_loader = Some(Arc::new(|path, _, _| {
            let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
            let v = f32::from(bytes.first().copied().unwrap_or(0)) / 255.0;
            let mut image = Rgb32f::new(4, 4);
            image.data.fill([v; 3]);
            Ok((image, SourceInfo::default()))
        }));
        set_content(&mut s, id, "before");
        let p = (**s.catalog.photo(id).unwrap()).clone();
        let held = s.media.source_ref(&p, media::SourceLevel::Thumb).load_source().expect("the old file's decode");
        assert_eq!(level_of(&held.image), Some(40), "the old file");
        // replaced by a file of the same size, and reloaded (a new content hash under the same path)
        write(200);
        set_content(&mut s, id, "after");
        let now = if via_sources_now {
            let got = s.sources_now(&[id], media::SourceLevel::Thumb);
            got.into_iter().next().expect("one photo").1.expect("a decode").0
        } else {
            s.source_now(id, media::SourceLevel::Thumb).expect("a decode")
        };
        assert_eq!(level_of(&now), Some(200), "sources_now {via_sources_now}: the new file, not the old decode that is still held");
        assert_eq!(level_of(&held.image), Some(40), "the held decode is the old file's");
    }
}

/// A [`SourceRef::File`] built from a photo carries that photo's content key ([`media::photo_source_key`]), whichever
/// way it is built, so a caller that loads it names the content without being told to: with the photo as it was and
/// after its file was reloaded.
#[test]
fn a_file_source_built_from_a_photo_carries_that_photos_content_key() {
    let (mut s, probe) = probe_session();
    let id = probe.id;
    for reloaded in [false, true] {
        if reloaded {
            reload(&mut s, id);
        }
        let p = (**s.catalog.photo(id).unwrap()).clone();
        let want = media::photo_source_key(&p);
        let carried = |what: &str, r: SourceRef| match r {
            SourceRef::File { content, .. } => assert_eq!(content, want, "reloaded {reloaded}: {what}"),
            _ => panic!("reloaded {reloaded}: {what} is not a file source"),
        };
        for level in [media::SourceLevel::Thumb, media::SourceLevel::Preview, media::SourceLevel::Full] {
            carried(&format!("source_ref {level:?}"), s.media.source_ref(&p, level));
            carried(&format!("source_ref_uncached {level:?}"), s.media.source_ref_uncached(&p, level));
        }
        carried("origin_ref", s.media.origin_ref(&p, 64));
        carried("analysis_source_ref", s.media.analysis_source_ref(&p).expect("a file photo has one"));
        // and a job's own source says the same as the key the job is accepted by
        for (name, job) in [("render_job", s.render_job(id, 64, 64, false, true)), ("thumb_job", s.thumb_job(id, 256))] {
            let job = job.expect(name);
            assert_eq!(job.source_key(), Some(want), "reloaded {reloaded}: {name}");
            carried(name, job.source);
        }
    }
}

/// The content in a reference is the photo's as of when the reference was built, and one built before a reload is not
/// the one built after it: they name different content, so a decode held for one is never shared with the other.
#[test]
fn a_reload_changes_the_content_a_new_file_source_carries() {
    let (mut s, probe) = probe_session();
    let id = probe.id;
    let content_of = |s: &mut Session| {
        let p = (**s.catalog.photo(id).unwrap()).clone();
        match s.media.source_ref(&p, media::SourceLevel::Thumb) {
            SourceRef::File { content, .. } => content,
            _ => panic!("a file source"),
        }
    };
    let before = content_of(&mut s);
    assert_eq!(before, content_of(&mut s), "the same file, the same content");
    reload(&mut s, id);
    assert_ne!(before, content_of(&mut s), "a reloaded file is other content");
}

/// An import candidate's thumbnail decodes under the content of the file as scanned (its path and size), so a file
/// replaced under its path by one of another size is never decoded from the old file's still-held decode. A candidate has
/// no catalog photo, but its reference names the file's content, and that is the key of its job
/// ([`media::RenderJob::source_key`]): a result of it is held to a catalog photo that is not there, so the session does
/// not keep its decoded source under the candidate's made-up id (the job used to say `None`, which accepted it).
#[test]
fn an_import_candidates_thumbnail_decodes_under_the_file_as_scanned() {
    let mut s = Session::new();
    let candidate = |size: u64| crate::import::ImportCandidate {
        path: "/import-candidate-source-key/a.jpg".into(),
        name: "a.jpg".into(),
        format: "JPEG".into(),
        width: 600,
        height: 400,
        file_size: size,
        ..Default::default()
    };
    let content = |s: &mut Session, size: u64| {
        let job = s.candidate_thumb_job(&candidate(size), 192, 0).expect("a thumbnail job").small.expect("a render job");
        let content = match &job.source {
            SourceRef::File { content, .. } => *content,
            _ => panic!("a file source"),
        };
        assert_eq!(job.source_key(), Some(content), "the job is for the content its reference names");
        let result = media::RenderResult {
            request_id: 0,
            source_key: job.source_key(),
            photo: job.photo,
            level: job.level,
            key: job.key,
            rendered: Err(String::new()),
            gpu_fallback: None,
            loaded: Some(media::DecodedSource::new(std::sync::Arc::new(lcc_raster::Rgb32f::new(4, 4)), None)),
            quick: None,
            display: None,
            hdr_texels: None,
            frame: None,
            placement: None,
        };
        s.accept(&result);
        assert!(!s.media.has_source(job.photo, job.level), "no catalog photo to keep a decode for");
        content
    };
    assert_eq!(content(&mut s, 1000), content(&mut s, 1000), "the same file, the same content");
    assert_ne!(content(&mut s, 1000), content(&mut s, 1001), "a file of another size is other content");
}

/// A job's key is the content its file source names, whatever the job was made with: a source set on it afterwards
/// (a job built for one photo and pointed at the file of the same photo's other level, a worker's rebuilt reference)
/// decides it, so the key a result is accepted by and the key a shared decode is found by cannot differ from the file
/// that is actually decoded. A source with no file (a decoded one, a proxy) leaves the content the job was made with.
#[test]
fn a_jobs_key_follows_the_file_its_source_is_replaced_by() {
    let (mut s, probe) = probe_session();
    let id = probe.id;
    let made_with = media::photo_source_key(&(**s.catalog.photo(id).unwrap()).clone());
    let mut job = s.render_job(id, 64, 64, false, true).unwrap();
    assert_eq!(job.source_key(), Some(made_with));
    let other = lcc_preview::Hash128(made_with.0 ^ 1);
    match &mut job.source {
        SourceRef::File { content, .. } => *content = other,
        _ => panic!("a file source"),
    }
    assert_eq!(job.source_key(), Some(other), "the replaced reference decides, there is no second copy to disagree");
    let loaded = media::DecodedSource::new(std::sync::Arc::new(lcc_raster::Rgb32f::new(2, 2)), None);
    job.source = SourceRef::Loaded(Box::new(loaded));
    assert_eq!(job.source_key(), Some(made_with), "a source with no file takes the content the job was made for");
    job.content = None;
    assert_eq!(job.source_key(), None, "a job of no photo");
}
