//! Smooth Skin, Find Blemishes and Retouch ▸ Teeth through the commands: the sliders, the skin found for each photo
//! (stored without an undo step, kept through undo and redo, never copied to another photo), the
//! sidecar, and the errors without the models. With the real models (`LC_AI_MODELS_TEST_DIR`)
//! and a portrait (`LC_RETOUCH_TEST_PHOTO`), the whole path runs on it.

use lcc_develop::{AnalysisFrame, SegMask, SettingsGroup, SkinAnalysis, SkinArea, SkinFace, SkinSmoothing};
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
        frame: AnalysisFrame::Photo,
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
        frame: AnalysisFrame::Photo,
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

/// A grey picture with a skin-coloured oval face (`fw` wide, 1.3 times as high, off-centre), dark spots on its cheeks
/// (`dots`: in face sizes from the face's centre) and, when `teeth`, a patch of teeth under the nose.
fn face_picture(w: usize, h: usize, (cx, cy, fw): (f64, f64, f64), dots: &[(f64, f64)], teeth: bool) -> lcc_raster::Rgba8 {
    let fh = fw * 1.3;
    let mut img = lcc_raster::Rgba8::filled(w, h, [120, 120, 120, 255]);
    let in_oval = |px: f64, py: f64, (ex, ey, rx, ry): (f64, f64, f64, f64)| ((px - ex) / rx).powi(2) + ((py - ey) / ry).powi(2) <= 1.0;
    for y in 0..h {
        for x in 0..w {
            let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
            if in_oval(px, py, (cx, cy, fw * 0.5, fh * 0.5)) {
                img.data[y * w + x] = [222, 180, 160, 255];
            }
            if teeth && in_oval(px, py, (cx, cy + fh * 0.2, fw * 0.14, fh * 0.035)) {
                img.data[y * w + x] = [238, 234, 216, 255];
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
    img
}

/// The pixels of an 8-bit RGB picture `w × h` that `is` picks, as the stand-in models see them: their mask, bounding box
/// `[x0, y0, x1, y1]` (pixels) and centroid; `None` when there are none.
fn pixels_where(rgb: &[u8], w: usize, h: usize, is: impl Fn(u8, u8, u8) -> bool) -> Option<(Vec<bool>, [f64; 4], (f64, f64))> {
    let mask: Vec<bool> = rgb.as_chunks::<3>().0.iter().take(w * h).map(|p| is(p[0], p[1], p[2])).collect();
    let (mut x0, mut y0, mut x1, mut y1, mut n, mut sx, mut sy) = (usize::MAX, usize::MAX, 0usize, 0usize, 0f64, 0f64, 0f64);
    for (i, on) in mask.iter().enumerate() {
        if *on {
            let (x, y) = (i % w, i / w);
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
            (n, sx, sy) = (n + 1.0, sx + x as f64 + 0.5, sy + y as f64 + 0.5);
        }
    }
    (n > 0.0).then(|| (mask, [x0 as f64, y0 as f64, x1 as f64, y1 as f64], (sx / n, sy / n)))
}

fn is_skin(r: u8, g: u8, b: u8) -> bool {
    r > 190 && g < 200 && b < 175
}

fn is_teeth(r: u8, g: u8, b: u8) -> bool {
    r > 225 && g > 220 && b > 200
}

/// A stand-in segmentation grid of `side × side` cells over a `w × h` picture: 12 where `mask` is, else -12.
fn grid_of(mask: &[bool], w: usize, h: usize, side: usize) -> SegMask {
    let logits: Vec<f32> = (0..side * side)
        .map(|i| {
            let x = ((((i % side) as f64 + 0.5) / side as f64 * w as f64) as usize).min(w - 1);
            let y = ((((i / side) as f64 + 0.5) / side as f64 * h as f64) as usize).min(h - 1);
            if mask.get(y * w + x).copied().unwrap_or(false) { 12.0 } else { -12.0 }
        })
        .collect();
    SegMask::from_logits(side, &logits)
}

/// The face the models would report for an oval face of box `[x0, y0, x1, y1]` (pixels of a `w × h` picture): its
/// 478 landmarks (outline, eyes, brows, lips and nose placed as a face has them) and BlazeFace's keypoints.
fn face_landmarks(w: usize, h: usize, [x0, y0, x1, y1]: [f64; 4]) -> crate::segment::FoundFace {
    use lcc_pipeline::blemish::mesh;
    let (cx, cy, fw, fh) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0, x1 - x0, y1 - y0);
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
    crate::segment::FoundFace {
        rect: [x0 as f32 / w as f32, y0 as f32 / h as f32, x1 as f32 / w as f32, y1 as f32 / h as f32],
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
    }
}

/// The stand-in for the skin and face models: the skin-coloured face on the picture it is given, found wherever the
/// picture shows it, as a model finds a face in the picture it is shown.
fn skin_stub(rgb: &[u8], w: usize, h: usize, _: SkinArea, _: u32) -> crate::segment::SkinFound {
    match pixels_where(rgb, w, h, is_skin) {
        Some((mask, bounds, _)) => crate::segment::SkinFound { seg: Some(grid_of(&mask, w, h, 256)), faces: vec![face_landmarks(w, h, bounds)] },
        None => crate::segment::SkinFound::default(),
    }
}

/// The stand-in for the parts model: the teeth patch on the picture it is given.
fn parts_stub(rgb: &[u8], w: usize, h: usize, parts: &[lcc_develop::PartRequest]) -> Vec<lcc_develop::RetouchMask> {
    let seg = pixels_where(rgb, w, h, is_teeth).map(|(mask, _, _)| grid_of(&mask, w, h, 128));
    parts.iter().map(|r| lcc_develop::RetouchMask { part: r.part, person: r.person, seg: seg.clone() }).collect()
}

/// The photo's flips and corrections the analyses are checked under: each moves the render under what the models
/// found, the lens and the keystone by different amounts at different places.
const FRAMES: [(&str, fn(&mut lcc_develop::DevelopSettings)); 6] = [
    ("plain", |_| {}),
    ("flip h", |d| d.crop.flip_h = true),
    ("flip v", |d| d.crop.flip_v = true),
    ("lens distortion", |d| d.optics.distortion = 100.0),
    ("keystone, flip h", |d| {
        d.geometry.vertical = 25.0;
        d.crop.flip_h = true;
    }),
    ("transform turn and shift, flip v", |d| {
        d.geometry.rotate = 8.0;
        d.geometry.horizontal = 20.0;
        d.crop.flip_v = true;
    }),
];

/// A session with the face picture imported, the stand-in models in place of the real ones, and the photo's plain settings.
fn face_session(tag: &str, teeth: bool, dots: &[(f64, f64)]) -> (Session, PhotoId, lcc_develop::DevelopSettings, lcc_testkit::TempDir) {
    let dir = crate::tests_xmp::temp_dir(tag);
    let img = face_picture(800, 600, FACE, dots, teeth);
    let png = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &Default::default()).unwrap();
    std::fs::write(dir.join("face.png"), png).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [dir.join("face.png").to_string_lossy()]})).unwrap();
    s.segmenter.skin.stub = Some(skin_stub);
    s.segmenter.parts.stub = Some(parts_stub);
    let id = s.active().unwrap();
    let plain = (*s.develop_of(id).unwrap()).clone();
    (s, id, plain, dir)
}

/// The face picture's oval: centre and width (pixels of the 800 × 600 photo).
const FACE: (f64, f64, f64) = (280.0, 210.0, 300.0);

/// Find Blemishes puts each heal spot on the blemish it found, whatever the photo is flipped or lens-corrected with. The
/// skin and faces come from the producer, run on the render the session gives the models (a stand-in finds the face in
/// it, as the real models do), so the test follows the frame the producer stores them in: the photo before the flips and
/// the corrections, which the search then maps onto the picture that has them; a spot is stored on the picture without
/// the flips.
#[test]
fn find_blemishes_puts_the_spots_on_the_blemishes_whatever_the_photo_is_flipped_or_corrected_with() {
    let dots = [(-0.28, 0.08), (0.3, 0.12), (-0.2, 0.3)];
    let (mut s, id, plain, dir) = face_session("blemish-flips", false, &dots);
    let (w, h, (cx, cy, fw)) = (800.0, 600.0, FACE);
    for (name, edit) in FRAMES {
        let mut d = plain.clone();
        edit(&mut d);
        s.set_develop(id, d.clone(), "edit").unwrap();
        let found = s.segment_skin(id, SkinArea::Face, 0).unwrap();
        let r = crate::cmd::retouch::add_blemishes_with(&mut s, id, &found, &lcc_pipeline::blemish::Options::default(), true).unwrap();
        assert_eq!(r["added"], 3, "{name}: {r}");
        let frame = s.mask_frame(id, &d).expect("a frame");
        let spots = s.develop_of(id).unwrap().spots.clone();
        for (dx, dy) in dots {
            let at = lcc_geom::Point::new((cx + dx * fw) / w, (cy + dy * fw * 1.3) / h);
            let want = frame.source_to_transformed(at).expect("on the picture");
            assert!(
                spots.iter().any(|sp| (sp.points[0].x - want.x).abs() < 0.012 && (sp.points[0].y - want.y).abs() < 0.012),
                "{name}: no spot at ({:.3}, {:.3}): {:?}",
                want.x,
                want.y,
                spots.iter().map(|sp| sp.points[0]).collect::<Vec<_>>()
            );
        }
        // (each run adds its own: the next starts from the plain settings again)
    }
    drop(dir);
}

/// What Find Blemishes finds on a photo does not depend on how the photo is edited: it looks at one render without the look
/// (tone curve, contrast, effects), as Remove Dust does, because its limits are fixed numbers on the picture's own
/// light. (It looked at the photo's own look minus Smooth Skin: a flat curve hid the blemishes a strong one showed.)
#[test]
fn find_blemishes_finds_the_same_blemishes_whatever_the_photo_looks_like() {
    let dots = [(-0.28, 0.08), (0.3, 0.12), (-0.2, 0.3)];
    let (mut s, id, plain, dir) = face_session("blemish-look", false, &dots);
    let found = s.segment_skin(id, SkinArea::Face, 0).unwrap();
    let opts = lcc_pipeline::blemish::Options::default();
    let spots_of = |s: &mut Session| {
        let r = crate::cmd::retouch::add_blemishes_with(s, id, &found, &opts, false).unwrap();
        let mut at: Vec<(f64, f64)> = r["spots"].as_array().unwrap().iter().map(|b| (b["x"].as_f64().unwrap(), b["y"].as_f64().unwrap())).collect();
        at.sort_by(|a, b| a.partial_cmp(b).unwrap());
        at
    };
    let baseline = spots_of(&mut s);
    assert_eq!(baseline.len(), 3, "the blemishes are found on the plain photo: {baseline:?}");
    let looks: [(&str, fn(&mut lcc_develop::DevelopSettings)); 4] = [
        ("flat contrast", |d| d.light.contrast = -90.0),
        ("exposure up three stops (the picture clips)", |d| d.light.exposure = 3.0),
        ("black and white", |d| d.treatment = lcc_develop::Treatment::Bw),
        ("noise reduction and grain", |d| {
            d.detail.nr_luminance = 100.0;
            d.grain.amount = 100.0;
        }),
    ];
    for (name, look) in looks {
        let mut d = plain.clone();
        look(&mut d);
        s.set_develop(id, d, "edit").unwrap();
        let got = spots_of(&mut s);
        assert_eq!(got.len(), baseline.len(), "{name}: {got:?} against {baseline:?}");
        for (g, b) in got.iter().zip(&baseline) {
            assert!((g.0 - b.0).abs() < 0.004 && (g.1 - b.1).abs() < 0.004, "{name}: {got:?} against {baseline:?}");
        }
    }
    drop(dir);
}

/// Smooth Skin's coverage lies on the face the render shows, whatever the photo is flipped or corrected with: the skin
/// the producer stored (found on the photo before them) goes through the frame once. Where the face is on the render is
/// read off the render itself.
#[test]
fn smooth_skin_covers_the_face_whatever_the_photo_is_flipped_or_corrected_with() {
    let (mut s, id, plain, dir) = face_session("skin-flips", false, &[]);
    for (name, edit) in FRAMES {
        let mut d = plain.clone();
        edit(&mut d);
        s.set_develop(id, d.clone(), "edit").unwrap();
        // the edit's own render, without Smooth Skin: where the face is
        let img = s.preview_job(id, 400, 400, false, &d).unwrap().run().rendered.unwrap().image;
        let rgb: Vec<u8> = img.data.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
        let (_, _, (fx, fy)) = pixels_where(&rgb, img.width, img.height, is_skin).expect("the face is on the render");
        // Smooth Skin on: the commit finds the skin (the stand-in models) and stores it
        d.skin = SkinSmoothing::SUBTLE;
        s.set_develop(id, d, "Smooth Skin").unwrap();
        let on = s.develop_of(id).unwrap();
        assert_eq!(on.skin_analysis.as_ref().map(|a| a.frame), Some(AnalysisFrame::Photo), "{name}: the skin was found and stored");
        let frame = s.mask_frame(id, &on).unwrap();
        let ppl = frame.px_per_long(img.width);
        let work = lcc_pipeline::skin::plan(img.width, img.height, &on, &frame, ppl).expect("a plan");
        let (mut n, mut sx, mut sy) = (0.0, 0.0, 0.0);
        for (i, c) in work.cover.data.iter().enumerate() {
            if *c > 0.5 {
                n += 1.0;
                sx += (work.origin.0 + i % work.cover.width) as f64 + 0.5;
                sy += (work.origin.1 + i / work.cover.width) as f64 + 0.5;
            }
        }
        assert!(n > 100.0, "{name}: the coverage is over the face, not nowhere ({n} px)");
        let (mx, my) = (sx / n, sy / n);
        assert!(
            (mx - fx).hypot(my - fy) < 3.0,
            "{name}: the coverage's centre ({mx:.1}, {my:.1}) is not on the face ({fx:.1}, {fy:.1}) the render shows"
        );
        // and the face it measures its bands by is the one there (its centre is the box's, the centroid a little off it under a lens)
        let face = work.faces.first().expect("a face");
        assert!(
            (face.x - fx).hypot(face.y - fy) < 8.0,
            "{name}: the face's centre ({:.1}, {:.1}) is not on the face ({fx:.1}, {fy:.1})",
            face.x,
            face.y
        );
    }
    drop(dir);
}

/// Retouch ▸ Teeth changes the teeth the render shows, whatever the photo is flipped or corrected with.
#[test]
fn the_teeth_retouch_changes_the_teeth_whatever_the_photo_is_flipped_or_corrected_with() {
    let (mut s, id, plain, dir) = face_session("teeth-flips", true, &[]);
    for (name, edit) in FRAMES {
        let mut d = plain.clone();
        edit(&mut d);
        s.set_develop(id, d.clone(), "edit").unwrap();
        let render = |s: &mut Session| s.render_job(id, 400, 300, false, true).unwrap().run().rendered.unwrap().image;
        let before = render(&mut s);
        let rgb: Vec<u8> = before.data.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
        let (_, _, (tx, ty)) = pixels_where(&rgb, before.width, before.height, is_teeth).expect("the teeth are on the render");
        // Teeth on: the commit finds the part (the stand-in models) and stores it
        d.retouch.teeth = lcc_develop::RetouchTeeth { person: 0, whiten: 100.0, brighten: 100.0 };
        s.set_develop(id, d, "Teeth").unwrap();
        let a = s.develop_of(id).unwrap().retouch_analysis.clone();
        assert_eq!(a.map(|a| a.frame), Some(AnalysisFrame::Photo), "{name}: the teeth were found and stored");
        let after = render(&mut s);
        assert_eq!((after.width, after.height), (before.width, before.height));
        let (mut n, mut sx, mut sy) = (0.0, 0.0, 0.0);
        for (i, (a, b)) in after.data.iter().zip(&before.data).enumerate() {
            if a.iter().zip(b).any(|(p, q)| p.abs_diff(*q) > 3) {
                n += 1.0;
                sx += (i % after.width) as f64 + 0.5;
                sy += (i / after.width) as f64 + 0.5;
            }
        }
        assert!(n > 20.0, "{name}: the teeth changed ({n} px)");
        let (mx, my) = (sx / n, sy / n);
        assert!(
            (mx - tx).hypot(my - ty) < 3.0,
            "{name}: the change's centre ({mx:.1}, {my:.1}) is not on the teeth ({tx:.1}, {ty:.1}) the render shows"
        );
    }
    drop(dir);
}

/// What a version of the app that did not record the coordinates stored: the same data without the `frame` field.
fn as_stored_before_frames<T: serde::Serialize + serde::de::DeserializeOwned>(a: &T) -> T {
    let mut v = serde_json::to_value(a).unwrap();
    assert!(v.as_object_mut().unwrap().remove("frame").is_some(), "the analysis records its coordinates");
    serde_json::from_value(v).unwrap()
}

/// An analysis stored before its coordinates were recorded was found on the developed render, with whatever flips and
/// corrections the photo had then: it is never applied, and the commit that brings the photo's settings (or the next
/// edit) finds the skin again, on the photo.
#[test]
fn a_skin_analysis_stored_before_the_frame_was_recorded_is_found_again_never_applied() {
    let (mut s, id, plain, dir) = face_session("skin-old", false, &[]);
    let old = as_stored_before_frames(&analysis());
    assert_eq!(old.frame, AnalysisFrame::Render, "no field: the old frame");
    let mut d = plain.clone();
    d.skin = SkinSmoothing::SUBTLE;
    d.skin_analysis = Some(old.clone());
    // not applied: Smooth Skin renders nothing for it, and the app says it has no skin yet
    let render = |s: &mut Session, d: &lcc_develop::DevelopSettings| s.preview_job(id, 400, 400, false, d).unwrap().run().rendered.unwrap().image;
    assert!(render(&mut s, &d).data == render(&mut s, &plain).data, "an old analysis changes nothing");
    s.segmenter.skin.stub = None;
    s.apply_unrecorded(lcc_catalog::Op::SetDevelop { id, settings: std::sync::Arc::new(d.clone()), label: "old".into(), edited: None }).unwrap();
    assert_eq!(s.execute("skin.status", &json!({})).unwrap()["analysis"], "missing");
    assert!(s.skin_wanted(id).is_some(), "wanted again");
    assert_eq!(s.develop_of(id).unwrap().skin_analysis.as_ref(), Some(&old), "kept until the new one is there");
    // an edit commits: it is found again (by the stand-in models), and replaces the old one
    s.segmenter.skin.stub = Some(skin_stub);
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.2})).unwrap();
    let now = s.develop_of(id).unwrap().skin_analysis.clone().expect("found again");
    assert_eq!(now.frame, AnalysisFrame::Photo);
    assert_ne!(now, old);
    assert_eq!(s.execute("skin.status", &json!({})).unwrap()["analysis"], "found");
    assert!(s.skin_wanted(id).is_none());
    // and a stale one is not put back by a late result of the old kind
    s.store_skin_analysis(id, &old).unwrap();
    assert_eq!(s.develop_of(id).unwrap().skin_analysis.as_ref(), Some(&now));
    drop(dir);
}

/// The same for the parts of the Retouch sections.
#[test]
fn a_retouch_analysis_stored_before_the_frame_was_recorded_is_found_again_never_applied() {
    let (mut s, id, plain, dir) = face_session("parts-old", true, &[]);
    let old = as_stored_before_frames(&teeth_found());
    assert_eq!(old.frame, AnalysisFrame::Render);
    let mut d = plain.clone();
    d.retouch.teeth = lcc_develop::RetouchTeeth { person: 0, whiten: 100.0, brighten: 100.0 };
    d.retouch_analysis = Some(old.clone());
    let render = |s: &mut Session, d: &lcc_develop::DevelopSettings| s.preview_job(id, 400, 400, false, d).unwrap().run().rendered.unwrap().image;
    assert!(render(&mut s, &d).data == render(&mut s, &plain).data, "an old analysis changes nothing");
    s.segmenter.parts.stub = None;
    s.apply_unrecorded(lcc_catalog::Op::SetDevelop { id, settings: std::sync::Arc::new(d.clone()), label: "old".into(), edited: None }).unwrap();
    assert!(s.retouch_wanted(id).is_some(), "wanted again");
    assert_eq!(s.execute("retouch.status", &json!({})).unwrap()["sections"]["teeth"]["parts"][0]["found"], serde_json::Value::Null);
    s.segmenter.parts.stub = Some(parts_stub);
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.2})).unwrap();
    let now = s.develop_of(id).unwrap().retouch_analysis.clone().expect("found again");
    assert_eq!(now.frame, AnalysisFrame::Photo);
    assert!(now.masks.iter().all(|m| m.seg.is_some()), "the teeth, on the photo");
    assert!(s.retouch_wanted(id).is_none());
    drop(dir);
}

// --- an import that brings Smooth Skin to hundreds of photos (6 Dec: 748 photos, 748 threads, 748 rows) ---------------

/// The flood tests share the gate and the counters: one at a time.
static FLOOD_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
static FLOOD_GATE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static FLOOD_RUNNING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static FLOOD_PEAK: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// [`skin_stub`] held at a gate, counting how many analyses are inside it at once.
fn gated_skin_stub(rgb: &[u8], w: usize, h: usize, area: SkinArea, person: u32) -> crate::segment::SkinFound {
    use std::sync::atomic::Ordering;
    let now = FLOOD_RUNNING.fetch_add(1, Ordering::SeqCst) + 1;
    FLOOD_PEAK.fetch_max(now, Ordering::SeqCst);
    let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !FLOOD_GATE.load(Ordering::SeqCst) && std::time::Instant::now() < end {
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    FLOOD_RUNNING.fetch_sub(1, Ordering::SeqCst);
    skin_stub(rgb, w, h, area, person)
}

/// A session with `n` different face photos imported (the stand-in models in place of the real ones).
fn many_face_session(tag: &str, n: usize) -> (Session, Vec<PhotoId>, lcc_testkit::TempDir) {
    let dir = crate::tests_xmp::temp_dir(tag);
    let mut paths = Vec::new();
    for i in 0..n {
        let mut img = face_picture(200, 150, (70.0, 52.5, 75.0), &[], false);
        // (a corner pixel of its own: the library skips a photo it already holds)
        if let Some(p) = img.data.first_mut() {
            *p = [(i % 251) as u8, (i / 251) as u8, 7, 255];
        }
        let png = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &Default::default()).unwrap();
        let path = dir.join(format!("face-{i}.png"));
        std::fs::write(&path, png).unwrap();
        paths.push(path.to_string_lossy().to_string());
    }
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": paths})).unwrap();
    s.segmenter.skin.stub = Some(gated_skin_stub);
    s.segmenter.parts.stub = Some(parts_stub);
    let ids: Vec<PhotoId> = s.catalog.photos().map(|p| p.id).collect();
    assert_eq!(ids.len(), n, "every photo was imported");
    (s, ids, dir)
}

fn skin_rows(s: &Session) -> Vec<crate::activity::TaskInfo> {
    s.activity.list().into_iter().filter(|t| t.kind == "retouch").collect()
}

fn wait_for(what: &str, secs: u64, mut done: impl FnMut() -> bool) {
    let end = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    while !done() && std::time::Instant::now() < end {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(done(), "{what}");
}

/// Importing hundreds of photos whose preset has Smooth Skin asks for one skin analysis per photo at once. They must
/// wait in a queue behind ONE activity row (with the count) and run a few at a time: one thread, one row and one
/// render each started 748 threads, listed "748 operations in progress…", and ran 748 renders and model runs on the
/// two graphics cards together until the window's device ran out of memory.
#[test]
fn hundreds_of_skin_analyses_queue_behind_one_row_and_run_a_few_at_a_time() {
    let _serial = FLOOD_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    use std::sync::atomic::Ordering;
    const N: usize = 300;
    let (mut s, ids, dir) = many_face_session("skin-flood", N);
    FLOOD_GATE.store(false, Ordering::SeqCst);
    FLOOD_PEAK.store(0, Ordering::SeqCst);
    for id in &ids {
        let key = crate::segment::SkinKey { photo: *id, area: SkinArea::Face, person: 0, orientation: Orientation::default() };
        s.segment_skin_later(key, crate::segment::SkinPurpose::Smooth).unwrap();
    }
    let rows = skin_rows(&s);
    assert_eq!(rows.len(), 1, "one row for {N} photos, not one each: {} rows", rows.len());
    assert_eq!((rows[0].label.as_str(), rows[0].total, rows[0].cancellable), ("Finding skin", N as u64, true));
    FLOOD_GATE.store(true, Ordering::SeqCst);
    wait_for("the row goes when the queue is empty", 90, || s.activity.list().is_empty());
    let peak = FLOOD_PEAK.load(Ordering::SeqCst);
    assert!((1..=2).contains(&peak), "at most two at a time, saw {peak}");
    let (_, rx) = s.segmenter.skin.results.as_ref().unwrap();
    assert_eq!(rx.try_iter().count(), N, "every request is answered");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A look change that asks again for a photo still waiting (another person, another area) replaces its request: the
/// row does not count it twice, and the replaced one is answered as skipped so the photo can be asked again.
#[test]
fn a_new_request_for_a_waiting_photo_replaces_the_old_one() {
    let _serial = FLOOD_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    use std::sync::atomic::Ordering;
    let (mut s, ids, dir) = many_face_session("skin-replace", 6);
    FLOOD_GATE.store(false, Ordering::SeqCst);
    let ask = |s: &mut Session, id: PhotoId, person: u32| {
        let key = crate::segment::SkinKey { photo: id, area: SkinArea::Face, person, orientation: Orientation::default() };
        s.segment_skin_later(key, crate::segment::SkinPurpose::Smooth).unwrap();
    };
    for id in &ids {
        ask(&mut s, *id, 0);
    }
    // the last photo still waits (two workers hold two photos): it asks again twice, for other people
    let last = ids[ids.len() - 1];
    ask(&mut s, last, 1);
    ask(&mut s, last, 2);
    let rows = skin_rows(&s);
    assert_eq!((rows.len(), rows[0].total), (1, ids.len() as u64), "six photos, however often one asked: {rows:?}");
    FLOOD_GATE.store(true, Ordering::SeqCst);
    wait_for("done", 60, || s.activity.list().is_empty());
    let (_, rx) = s.segmenter.skin.results.as_ref().unwrap();
    let all: Vec<_> = rx.try_iter().collect();
    let skipped: Vec<u32> = all.iter().filter(|d| d.result.as_ref().is_err_and(|e| e == crate::segment::SKIPPED)).map(|d| d.key.person).collect();
    assert_eq!(skipped, vec![0, 1], "the two older requests for the last photo never ran");
    assert_eq!(all.len(), ids.len() + 2, "every request is answered once");
    assert!(all.iter().any(|d| d.key.photo == last && d.key.person == 2 && d.result.is_ok()), "the newest one ran");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Auto Sync with one slider dragged over hundreds of photos that have Smooth Skin on (6 Dec: 195 to 940 threads, the app
/// frozen): every drag step is a `SetDevelop` over all of them. One row and two workers however many steps, and no new
/// request for a photo that still waits.
#[test]
fn dragging_a_slider_across_hundreds_of_photos_with_smooth_skin_queues_each_photo_once() {
    let _serial = FLOOD_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    use std::sync::atomic::Ordering;
    const N: usize = 250;
    let (mut s, ids, dir) = many_face_session("skin-autosync", N);
    s.segmenter.background = true;
    FLOOD_GATE.store(false, Ordering::SeqCst);
    FLOOD_PEAK.store(0, Ordering::SeqCst);
    for id in &ids {
        let mut d = (*s.develop_of(*id).unwrap()).clone();
        d.skin = SkinSmoothing::SUBTLE;
        s.set_develop(*id, d, "Smooth Skin").unwrap();
    }
    // (the polls hand the asked-for analyses to the pool a few at a time, never all in one frame)
    let mut polls = 0;
    while !s.segmenter.skin.queued.is_empty() {
        s.segment_poll();
        polls += 1;
        assert!(polls < 100_000, "the queue drains");
    }
    assert_eq!(skin_rows(&s).len(), 1, "one row for {N} photos");
    // the drag: ten steps of one tone slider on every photo
    for step in 1..=10 {
        for id in &ids {
            let mut d = (*s.develop_of(*id).unwrap()).clone();
            d.light.exposure = f64::from(step) * 0.1;
            s.set_develop(*id, d, "drag").unwrap();
        }
        assert!(s.segmenter.skin.queued.is_empty(), "step {step}: nothing new is asked for");
        let rows = skin_rows(&s);
        assert_eq!(rows.len(), 1, "step {step}: still one row");
        assert_eq!(rows[0].total, N as u64, "step {step}: no photo is asked for again while it waits");
    }
    FLOOD_GATE.store(true, Ordering::SeqCst);
    wait_for("the row goes", 90, || s.activity.list().is_empty());
    assert!(FLOOD_PEAK.load(Ordering::SeqCst) <= 2);
    let (_, rx) = s.segmenter.skin.results.as_ref().unwrap();
    assert_eq!(rx.try_iter().count(), N, "each photo was analysed once");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Stop all (`activity.cancel` with `all`): the queued analyses of an import finish are dropped within a second, each is
/// answered as skipped, and the finish's plan is forgotten so a restart does not take it up again.
#[test]
fn stop_all_empties_the_skin_queue_within_a_second() {
    let _serial = FLOOD_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    use std::sync::atomic::Ordering;
    const N: usize = 300;
    let (mut s, ids, dir) = many_face_session("skin-stop", N);
    FLOOD_GATE.store(false, Ordering::SeqCst);
    for id in &ids {
        let key = crate::segment::SkinKey { photo: *id, area: SkinArea::Face, person: 0, orientation: Orientation::default() };
        s.segment_skin_later(key, crate::segment::SkinPurpose::Smooth).unwrap();
    }
    wait_for("two analyses are running", 20, || FLOOD_RUNNING.load(Ordering::SeqCst) == 2);
    let t0 = std::time::Instant::now();
    let r = s.execute("activity.cancel", &json!({"all": true})).unwrap();
    assert!(t0.elapsed() < std::time::Duration::from_secs(1), "stopped within a second: {:?}", t0.elapsed());
    assert!(r["cancelled"].as_u64().unwrap_or(0) >= 1, "{r}");
    // what waited is answered at once; the two that run finish their step
    let (_, rx) = s.segmenter.skin.results.as_ref().unwrap();
    assert_eq!(rx.try_iter().filter(|d| d.result.as_ref().is_err_and(|e| e == crate::segment::SKIPPED)).count(), N - 2);
    FLOOD_GATE.store(true, Ordering::SeqCst);
    wait_for("the row goes", 30, || s.activity.list().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

fn gated_parts_stub(rgb: &[u8], w: usize, h: usize, parts: &[lcc_develop::PartRequest]) -> Vec<lcc_develop::RetouchMask> {
    use std::sync::atomic::Ordering;
    let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !FLOOD_GATE.load(Ordering::SeqCst) && std::time::Instant::now() < end {
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    parts_stub(rgb, w, h, parts)
}

/// Retouch's teeth finder starts a thread, a render and an activity row for every photo that asks. Smooth Skin doing
/// the same took an import of 240 raws past 25 GB and the app died.
#[test]
fn hundreds_of_teeth_analyses_queue_behind_one_row() {
    let _serial = FLOOD_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    use std::sync::atomic::Ordering;
    const N: usize = 300;
    let (mut s, ids, dir) = many_face_session("teeth-flood", N);
    s.segmenter.parts.stub = Some(gated_parts_stub);
    FLOOD_GATE.store(false, Ordering::SeqCst);
    for id in &ids {
        let parts = vec![lcc_develop::PartRequest { part: lcc_develop::RetouchPart::Teeth, person: 0 }];
        let key = crate::segment::RetouchKey { photo: *id, parts, orientation: Orientation::default() };
        s.segment_parts_later(&key).unwrap();
    }
    let rows = skin_rows(&s);
    FLOOD_GATE.store(true, Ordering::SeqCst);
    assert_eq!(rows.len(), 1, "one row for {N} photos, not one each: {} rows", rows.len());
    assert_eq!((rows[0].label.as_str(), rows[0].total, rows[0].cancellable), ("Finding teeth", N as u64, true));
    wait_for("the row goes when the queue is empty", 90, || s.activity.list().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}
