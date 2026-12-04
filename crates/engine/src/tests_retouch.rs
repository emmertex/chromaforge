//! Smooth Skin, Find Blemishes and Retouch ▸ Teeth through the commands: the sliders, the skin found for each photo
//! (stored without an undo step, kept through undo and redo, never copied to another photo), the
//! sidecar, and the errors without the models. With the real models (`LC_AI_MODELS_TEST_DIR`)
//! and a portrait (`LC_RETOUCH_TEST_PHOTO`), the whole path runs on it.

use lcc_develop::{SegMask, SettingsGroup, SkinAnalysis, SkinArea, SkinFace, SkinSmoothing};
use lcc_geom::Orientation;
use serde_json::json;

use crate::{PhotoId, Session};

/// A skin over the middle of the photo, one face at its centre.
fn analysis() -> SkinAnalysis {
    let side = 64;
    let logits: Vec<f32> = (0..side * side)
        .map(|i| {
            let (x, y) = ((i % side) as f64 / side as f64, (i / side) as f64 / side as f64);
            if (x - 0.5).hypot(y - 0.5) < 0.3 { 12.0 } else { -12.0 }
        })
        .collect();
    SkinAnalysis {
        area: SkinArea::Face,
        person: 0,
        orientation: Orientation::Normal,
        seg: SegMask::from_logits(side, &logits),
        faces: vec![SkinFace { x: 0.5, y: 0.5, eyes: 0.1 }],
    }
}

/// A demo session without any AI models (an empty models folder).
fn demo() -> (Session, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("lc-retouch-{}-{}", std::process::id(), rand_suffix()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut s = Session::with_demo();
    s.segmenter.models_root = Some(dir.clone());
    (s, dir)
}

fn rand_suffix() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    N.fetch_add(1, Ordering::SeqCst)
}

fn skin_of(s: &Session, id: PhotoId) -> (SkinSmoothing, Option<SkinAnalysis>) {
    let d = s.develop_of(id).unwrap();
    (d.skin, d.skin_analysis.clone())
}

#[test]
fn smooth_skin_switches_on_subtly_and_says_which_model_it_needs() {
    let (mut s, dir) = demo();
    let id = s.active().unwrap();
    let undo = s.undo.len();
    let r = s.execute("skin.smooth", &json!({})).unwrap();
    assert_eq!(skin_of(&s, id).0, SkinSmoothing::SUBTLE);
    assert_eq!(r["active"], true);
    assert_eq!(r["analysis"], "missing", "{r}");
    if crate::segment::Segmenter::AVAILABLE {
        let e = r["error"].as_str().unwrap();
        assert!(e.contains("ai.models.download"), "names the model to download: {e}");
    }
    assert_eq!(s.undo.len(), undo + 1, "one step");
    // a failure is not asked again on every command (no repeated messages), until Find Skin
    s.segment_poll();
    s.execute("skin.set", &json!({"amount": 50})).unwrap();
    assert!(s.segment_poll().messages.is_empty());
    // Find Skin without the models: the error a frontend offers the download on
    match s.execute("skin.find", &json!({})) {
        Err(e) if crate::segment::Segmenter::AVAILABLE => assert!(matches!(e.kind(), crate::ErrorKind::ModelMissing(_)), "{e}"),
        r => assert!(r.is_err() || r.as_ref().is_ok_and(|v| v["error"].is_string()), "{r:?}"),
    }
    // area and person, and bad values
    s.execute("skin.set", &json!({"area": "both", "person": 2, "texture": -500})).unwrap();
    let k = skin_of(&s, id).0;
    assert_eq!((k.area, k.person, k.texture, k.amount), (SkinArea::Both, 2, -100.0, 50.0));
    for p in [json!({"area": "knees"}), json!({"person": 9}), json!({"person": -1}), json!({"person": "two"})] {
        assert!(s.execute("skin.set", &p).is_err(), "{p}");
    }
    // the sliders are develop controls too
    s.execute("develop.set", &json!({"control": "skin.redness", "value": 70})).unwrap();
    assert_eq!(skin_of(&s, id).0.redness, 70.0);
    // off, and undo brings it back
    s.execute("skin.smooth", &json!({"off": true})).unwrap();
    assert!(!skin_of(&s, id).0.active());
    assert_eq!(s.execute("skin.status", &json!({})).unwrap()["analysis"], "off");
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(skin_of(&s, id).0.active());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_skin_found_is_no_undo_step_and_stays_through_undo_and_redo() {
    let (mut s, dir) = demo();
    let id = s.active().unwrap();
    s.execute("skin.smooth", &json!({})).unwrap();
    let a = analysis();
    let undo = s.undo.len();
    s.store_skin_analysis(id, &a).unwrap();
    assert_eq!(s.undo.len(), undo, "finding the skin is not an edit");
    assert_eq!(skin_of(&s, id).1.as_ref(), Some(&a));
    assert_eq!(s.execute("skin.status", &json!({})).unwrap()["analysis"], "found");
    // later edits, undone and redone, keep it
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.5})).unwrap();
    s.execute("skin.set", &json!({"amount": 60})).unwrap();
    for _ in 0..2 {
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(skin_of(&s, id).1.as_ref(), Some(&a));
    }
    // undoing Smooth Skin itself switches it off; redoing it brings it back with its skin
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(!skin_of(&s, id).0.active());
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(skin_of(&s, id), (SkinSmoothing::SUBTLE, Some(a.clone())));
    // another person needs another analysis: the old one is kept but not used
    s.execute("skin.set", &json!({"person": 1})).unwrap();
    assert_eq!(s.execute("skin.status", &json!({})).unwrap()["analysis"], "missing");
    // and a stored analysis that doesn't fit is never put into settings
    let mut other = a.clone();
    other.area = SkinArea::Body;
    s.store_skin_analysis(id, &other).unwrap();
    assert_ne!(skin_of(&s, id).1.as_ref(), Some(&other));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn copy_paste_carries_the_sliders_never_another_photos_skin() {
    let (mut s, dir) = demo();
    let ids: Vec<PhotoId> = s.visible().to_vec();
    let (a, b) = (ids[0], ids[1]);
    s.execute("library.select", &json!({"ids": [a.0], "active": a.0})).unwrap();
    s.execute("skin.set", &json!({"amount": 40, "evenTone": 10, "area": "both"})).unwrap();
    s.store_skin_analysis(a, &SkinAnalysis { area: SkinArea::Both, ..analysis() }).unwrap();
    assert!(skin_of(&s, a).1.is_some());
    // not copied by default
    s.execute("develop.copy", &json!({})).unwrap();
    s.execute("library.select", &json!({"ids": [b.0], "active": b.0})).unwrap();
    s.execute("develop.paste", &json!({})).unwrap();
    assert!(!skin_of(&s, b).0.active());
    // copied when chosen: the sliders, not the skin
    s.execute("library.select", &json!({"ids": [a.0], "active": a.0})).unwrap();
    s.execute("develop.copy", &json!({"groups": [SettingsGroup::SmoothSkin]})).unwrap();
    s.execute("library.select", &json!({"ids": [b.0], "active": b.0})).unwrap();
    s.execute("develop.paste", &json!({})).unwrap();
    let (k, found) = skin_of(&s, b);
    assert_eq!((k.amount, k.even_tone, k.area), (40.0, 10.0, SkinArea::Both));
    assert!(found.is_none(), "photo b gets its own skin, never photo a's");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_skin_found_renders_and_rides_in_the_sidecar() {
    let (mut s, dir) = demo();
    let id = s.active().unwrap();
    let render = |s: &mut Session| s.render_job(id, 320, 320, false, true).unwrap().run().rendered.unwrap().image;
    let plain = render(&mut s);
    s.execute("skin.set", &json!({"amount": 100, "evenTone": 100, "redness": 100})).unwrap();
    assert_eq!(render(&mut s).data, plain.data, "no skin found yet: nothing changes");
    s.store_skin_analysis(id, &analysis()).unwrap();
    assert_ne!(render(&mut s).data, plain.data, "smoothed where the skin is");
    // the photo's own data travels with it in the sidecar
    let xmp = crate::sidecar::sidecar_packet(s.catalog.photo(id).unwrap(), &s.catalog);
    let back = crate::sidecar::parse_sidecar(&xmp, crate::crs::Target::Rendered).unwrap();
    let Some(crate::sidecar::DevelopPatch::Full(d)) = back.develop else { panic!("lc:settings") };
    assert_eq!(d.skin, skin_of(&s, id).0);
    assert_eq!(d.skin_analysis, Some(analysis()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn find_blemishes_without_the_models_says_which_to_download() {
    let (mut s, dir) = demo();
    if !crate::segment::Segmenter::AVAILABLE {
        assert!(s.execute("spot.findBlemishes", &json!({})).is_err());
        return;
    }
    for p in [json!({}), json!({"body": true, "sensitivity": 1e9, "maxPerFace": -4})] {
        let e = s.execute("spot.findBlemishes", &p).unwrap_err();
        // the app offers the download on the kind (#1046)
        assert!(matches!(e.kind(), crate::ErrorKind::ModelMissing(crate::AiModel::FaceDetector | crate::AiModel::People)), "{e}");
        assert!(e.to_string().contains("ai.models.download"), "{e}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The whole path on a real portrait with the real models: `LC_AI_MODELS_TEST_DIR` (a models folder holding
/// MediaPipe's people and face models) and `LC_RETOUCH_TEST_PHOTO` (a photo with a face). Skipped without them.
#[cfg(feature = "sam")]
#[test]
fn on_a_real_portrait_with_the_real_models() {
    let (Some(root), Some(photo)) = (std::env::var_os("LC_AI_MODELS_TEST_DIR"), std::env::var_os("LC_RETOUCH_TEST_PHOTO")) else {
        lcc_testkit::skip!(Model, "set LC_AI_MODELS_TEST_DIR and LC_RETOUCH_TEST_PHOTO");
        return;
    };
    let mut s = Session::new().with_fs();
    s.segmenter.models_root = Some(root.into());
    let r = s.execute("library.import", &json!({"paths": [photo.to_string_lossy()]})).unwrap();
    let id = PhotoId(r["imported"][0].as_u64().unwrap());
    s.execute("library.select", &json!({"ids": [id.0], "active": id.0})).unwrap();
    let r = s.execute("skin.smooth", &json!({})).unwrap();
    assert_eq!(r["analysis"], "found", "{r}");
    assert!(r["faces"].as_u64().unwrap() >= 1, "{r}");
    let found = s.develop_of(id).unwrap().skin_analysis.clone().unwrap();
    assert!(found.faces.iter().all(|f| f.eyes > 0.005 && f.eyes < 0.5), "{:?}", found.faces);
    let r = s.execute("spot.findBlemishes", &json!({"add": false})).unwrap();
    assert!(r["facesWithLandmarks"].as_u64().unwrap() >= 1, "{r}");
    eprintln!("blemishes: {r}");
    let r = s.execute("faces.detect", &json!({"apply": false})).unwrap();
    assert!(!r["photos"][0]["faces"].as_array().unwrap().is_empty(), "{r}");
}

/// Teeth over the middle of the photo, of everyone.
fn teeth_found() -> lcc_develop::RetouchAnalysis {
    let side = 64;
    let logits: Vec<f32> = (0..side * side)
        .map(|i| {
            let (x, y) = ((i % side) as f64 / side as f64, (i / side) as f64 / side as f64);
            if (x - 0.5).hypot(y - 0.5) < 0.2 { 12.0 } else { -12.0 }
        })
        .collect();
    lcc_develop::RetouchAnalysis {
        orientation: Orientation::Normal,
        masks: vec![lcc_develop::RetouchMask { part: lcc_develop::RetouchPart::Teeth, person: 0, seg: Some(SegMask::from_logits(side, &logits)) }],
    }
}

#[test]
fn retouch_set_changes_one_section_and_says_which_model_it_needs() {
    let (mut s, dir) = demo();
    let id = s.active().unwrap();
    let undo = s.undo.len();
    let r = s.execute("retouch.set", &json!({"section": "teeth", "whiten": 40, "brighten": 500, "person": 2})).unwrap();
    let t = s.develop_of(id).unwrap().retouch.teeth;
    assert_eq!((t.whiten, t.brighten, t.person), (40.0, 100.0, 2));
    assert_eq!(s.undo.len(), undo + 1, "one step");
    assert_eq!(r["sections"]["teeth"]["active"], true, "{r}");
    assert_eq!(r["sections"]["teeth"]["parts"][0]["found"], serde_json::Value::Null, "not looked for yet: {r}");
    if crate::segment::Segmenter::AVAILABLE {
        let e = r["error"].as_str().unwrap();
        assert!(e.contains("ai.models.download"), "names the model to download: {e}");
        // Find Again without the models: the error a frontend offers the download on
        let e = s.execute("retouch.find", &json!({})).unwrap_err();
        assert!(matches!(e.kind(), crate::ErrorKind::ModelMissing(crate::AiModel::FaceDetector | crate::AiModel::People)), "{e}");
    }
    for p in [
        json!({"section": "elbows", "whiten": 1}),
        json!({"whiten": 1}),
        json!({"section": "teeth", "person": 7}),
        json!({"section": "teeth", "person": "two"}),
    ] {
        assert!(s.execute("retouch.set", &p).is_err(), "{p}");
    }
    // the sliders are develop controls too
    s.execute("develop.set", &json!({"control": "retouch.teethBrighten", "value": 20})).unwrap();
    assert_eq!(s.develop_of(id).unwrap().retouch.teeth.brighten, 20.0);
    // off keeps the person
    s.execute("retouch.off", &json!({"section": "teeth"})).unwrap();
    let t = s.develop_of(id).unwrap().retouch.teeth;
    assert!(!t.active() && t.person == 2);
    assert_eq!(s.execute("retouch.status", &json!({})).unwrap()["sections"]["teeth"]["active"], false);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_teeth_found_render_ride_in_the_sidecar_and_are_never_copied() {
    let (mut s, dir) = demo();
    let ids: Vec<PhotoId> = s.visible().to_vec();
    let (a, b) = (ids[0], ids[1]);
    s.execute("library.select", &json!({"ids": [a.0], "active": a.0})).unwrap();
    let render = |s: &mut Session| s.render_job(a, 320, 320, false, true).unwrap().run().rendered.unwrap().image;
    let plain = render(&mut s);
    s.execute("retouch.set", &json!({"section": "teeth", "whiten": 100, "brighten": 100})).unwrap();
    assert_eq!(render(&mut s).data, plain.data, "nothing found yet: nothing changes");
    let undo = s.undo.len();
    s.store_retouch_analysis(a, &teeth_found()).unwrap();
    assert_eq!(s.undo.len(), undo, "finding the parts is not an edit");
    let done = render(&mut s);
    assert_ne!(done.data, plain.data, "the teeth change");
    // only inside the part: the first row is as it was
    assert_eq!(done.data[0..8], plain.data[0..8]);
    let st = s.execute("retouch.status", &json!({})).unwrap();
    assert_eq!(st["sections"]["teeth"]["parts"][0]["found"], true, "{st}");
    // its eye switches it off for a before/after
    s.execute("develop.sectionEnabled", &json!({"section": "teeth", "enabled": false})).unwrap();
    assert_eq!(render(&mut s).data, plain.data, "eye off");
    s.execute("develop.sectionEnabled", &json!({"section": "teeth", "enabled": true})).unwrap();
    // undone and redone, it keeps the parts
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.3})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.develop_of(a).unwrap().retouch_analysis.as_ref(), Some(&teeth_found()));
    // the sidecar carries them
    let xmp = crate::sidecar::sidecar_packet(s.catalog.photo(a).unwrap(), &s.catalog);
    let back = crate::sidecar::parse_sidecar(&xmp, crate::crs::Target::Rendered).unwrap();
    let Some(crate::sidecar::DevelopPatch::Full(d)) = back.develop else { panic!("lc:settings") };
    assert_eq!(d.retouch_analysis, Some(teeth_found()));
    // copied with the Retouch group: the sliders, never photo a's teeth
    s.execute("develop.copy", &json!({"groups": [SettingsGroup::SmoothSkin]})).unwrap();
    s.execute("library.select", &json!({"ids": [b.0], "active": b.0})).unwrap();
    s.execute("develop.paste", &json!({})).unwrap();
    let db = s.develop_of(b).unwrap();
    assert_eq!(db.retouch.teeth.whiten, 100.0);
    assert!(db.retouch_analysis.is_none(), "photo b gets its own");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A grey picture with a skin-coloured face (an off-centre oval `fw` wide) and dark spots on its cheeks (`dots`: in face
/// sizes from the face's centre), the landmarks and the skin the models would have found on it (normalized to the picture:
/// the photo before any flip or correction).
fn face_photo(w: usize, h: usize, (cx, cy, fw): (f64, f64, f64), dots: &[(f64, f64)]) -> (lcc_raster::Rgba8, crate::segment::FoundFace, SegMask) {
    use lcc_pipeline::blemish::mesh;
    let fh = fw * 1.3;
    let mut img = lcc_raster::Rgba8::filled(w, h, [120, 120, 120, 255]);
    let mut skin = vec![false; w * h];
    for y in 0..h {
        for x in 0..w {
            let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
            if ((px - cx) / (fw * 0.5)).powi(2) + ((py - cy) / (fh * 0.5)).powi(2) <= 1.0 {
                img.data[y * w + x] = [222, 180, 160, 255];
                skin[y * w + x] = true;
            }
        }
    }
    for &(dx, dy) in dots {
        let (sx, sy, r) = (cx + dx * fw, cy + dy * fh, (0.012 * fw).max(1.5));
        for y in 0..h {
            for x in 0..w {
                if (x as f64 + 0.5 - sx).powi(2) + (y as f64 + 0.5 - sy).powi(2) <= r * r {
                    img.data[y * w + x] = [150, 90, 85, 255];
                }
            }
        }
    }
    let n = |x: f64, y: f64| [(x / w as f64) as f32, (y / h as f64) as f32];
    let mut lm = vec![n(cx, cy); 478];
    let ring = |idx: &[usize], ex: f64, ey: f64, rx: f64, ry: f64, lm: &mut Vec<[f32; 2]>| {
        for (k, i) in idx.iter().enumerate() {
            let a = k as f64 / idx.len() as f64 * std::f64::consts::TAU;
            lm[*i] = n(ex + rx * a.cos(), ey + ry * a.sin());
        }
    };
    ring(&mesh::FACE_OVAL, cx, cy, fw * 0.48, fh * 0.48, &mut lm);
    ring(&mesh::EYES[0], cx - fw * 0.2, cy - fh * 0.12, fw * 0.08, fh * 0.025, &mut lm);
    ring(&mesh::EYES[1], cx + fw * 0.2, cy - fh * 0.12, fw * 0.08, fh * 0.025, &mut lm);
    for (b, sx) in [(0usize, -1.0), (1, 1.0)] {
        let (upper, lower) = mesh::BROWS[b];
        for (k, i) in upper.iter().enumerate() {
            lm[*i] = n(cx + sx * fw * (0.1 + 0.05 * k as f64), cy - fh * 0.2);
        }
        for (k, i) in lower.iter().enumerate() {
            lm[*i] = n(cx + sx * fw * (0.1 + 0.05 * k as f64), cy - fh * 0.18);
        }
    }
    ring(&mesh::LIPS_OUTER, cx, cy + fh * 0.28, fw * 0.15, fh * 0.05, &mut lm);
    ring(&mesh::NOSE, cx, cy + fh * 0.06, fw * 0.08, fh * 0.06, &mut lm);
    let face = crate::segment::FoundFace {
        rect: [
            (cx - fw / 2.0) as f32 / w as f32,
            (cy - fh / 2.0) as f32 / h as f32,
            (cx + fw / 2.0) as f32 / w as f32,
            (cy + fh / 2.0) as f32 / h as f32,
        ],
        score: 0.99,
        keypoints: [
            n(cx - fw * 0.2, cy - fh * 0.12),
            n(cx + fw * 0.2, cy - fh * 0.12),
            n(cx, cy + fh * 0.08),
            n(cx, cy + fh * 0.28),
            n(cx, cy),
            n(cx, cy),
        ],
        mesh: Some(lm),
        aspect: w as f32 / h as f32,
    };
    let side = 256;
    let logits: Vec<f32> = (0..side * side)
        .map(|i| {
            let (x, y) =
                ((((i % side) as f64 + 0.5) / side as f64 * w as f64) as usize, (((i / side) as f64 + 0.5) / side as f64 * h as f64) as usize);
            if skin[y.min(h - 1) * w + x.min(w - 1)] { 12.0 } else { -12.0 }
        })
        .collect();
    (img, face, SegMask::from_logits(side, &logits))
}

/// Find Blemishes puts each heal spot on the blemish it found, whatever the photo is flipped or lens-corrected with: the faces
/// and the skin are on the photo before the flips and the corrections, the search is on the picture that has them, and a
/// spot is stored on the picture without the flips. (A flipped photo's blemishes were searched with its face mirrored and
/// its spots stored mirrored.)
#[test]
fn find_blemishes_puts_the_spots_on_the_blemishes_whatever_the_photo_is_flipped_or_corrected_with() {
    let dir = crate::tests_xmp::temp_dir("blemish-flips");
    let (w, h) = (800usize, 600usize);
    let (cx, cy, fw) = (280.0, 300.0, 300.0);
    let dots = [(-0.28, 0.08), (0.3, 0.12), (-0.2, 0.3)];
    let (img, face, seg) = face_photo(w, h, (cx, cy, fw), &dots);
    let png = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &Default::default()).unwrap();
    std::fs::write(dir.join("face.png"), png).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [dir.join("face.png").to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    let plain = (*s.develop_of(id).unwrap()).clone();
    let found = crate::segment::SkinFound { seg: Some(seg), faces: vec![face] };
    let edits: [(&str, fn(&mut lcc_develop::DevelopSettings)); 4] = [
        ("flip h", |d| d.crop.flip_h = true),
        ("flip v", |d| d.crop.flip_v = true),
        ("lens distortion", |d| d.optics.distortion = 40.0),
        ("keystone, flip h", |d| {
            d.geometry.vertical = 25.0;
            d.crop.flip_h = true;
        }),
    ];
    for (name, edit) in edits {
        let mut d = plain.clone();
        edit(&mut d);
        s.set_develop(id, d.clone(), "edit").unwrap();
        let r = crate::cmd::retouch::add_blemishes_with(&mut s, id, &found, &lcc_pipeline::blemish::Options::default(), true).unwrap();
        assert_eq!(r["added"], 3, "{name}: {r}");
        let frame = s.mask_frame(id, &d).expect("a frame");
        for (dx, dy) in dots {
            let at = lcc_geom::Point::new((cx + dx * fw) / w as f64, (cy + dy * fw * 1.3) / h as f64);
            let want = frame.source_to_transformed(at).expect("on the picture");
            let spots = s.develop_of(id).unwrap().spots.clone();
            assert!(
                spots.iter().any(|sp| (sp.points[0].x - want.x).abs() < 0.012 && (sp.points[0].y - want.y).abs() < 0.012),
                "{name}: no spot at ({:.3}, {:.3}): {:?}",
                want.x,
                want.y,
                spots.iter().map(|sp| sp.points[0]).collect::<Vec<_>>()
            );
        }
        // (each run adds its own: start the next from the plain settings again)
    }
    let _ = std::fs::remove_dir_all(&dir);
}
