//! Auto Sync sets every selected photo to the active photo's value, and where white balance is a
//! mode or another scale, each photo applies it to itself. As Shot gives each photo its own camera
//! white, Auto each photo's own from its pixels, a light preset its numbers. A typed or dragged
//! Temp is the same number on each photo of the same scale (the same Kelvin on raws edited in
//! Kelvin; an old relative-scale value converted first, never read as Kelvin), moves a photo of
//! another scale (a JPEG beside a raw) by as much as the active photo, and leaves each photo's own
//! tint.

use lcc_catalog::PhotoId;
use lcc_develop::{WbMode, WbScale, WhiteBalance};
use serde_json::json;

use crate::Session;

/// Give photo `id` a decoded raw source (thumbnail and preview) with as-shot white `(temp, tint)`;
/// `legacy`: a camera whose settings without a scale were written on the relative scale; `warm`
/// tints its pixels, so Auto finds another white on each photo.
fn raw_as_shot(s: &mut Session, id: PhotoId, temp: f64, tint: f64, legacy: bool, warm: f32) {
    use crate::media::SourceLevel;
    let mut img = lcc_raster::Rgb32f::new(48, 32);
    for (i, px) in img.data.iter_mut().enumerate() {
        let v = 0.1 + 0.6 * ((i % 48) as f32 / 48.0);
        *px = [v * warm, v, v / warm];
    }
    let img = std::sync::Arc::new(img);
    let info = lcc_pipeline::SourceInfo { raw: true, legacy_relative_wb: legacy, as_shot_temp: temp, as_shot_tint: tint, ..Default::default() };
    s.media.insert_with_info(id, SourceLevel::Thumb, img.clone(), info.clone());
    s.media.insert_with_info(id, SourceLevel::Preview, img, info);
}

/// The white balance photo `id` renders with (Kelvin, tint).
fn wb(s: &Session, id: PhotoId) -> (f64, f64) {
    lcc_pipeline::local::effective_wb(&s.source_info(id), &s.develop_of(id).unwrap())
}

fn close(x: (f64, f64), y: (f64, f64)) -> bool {
    (x.0 - y.0).abs() < 1.0 && (x.1 - y.1).abs() < 0.5
}

/// Three demo photos (a active, b, c) selected, Auto Sync on, each a raw of another as-shot white;
/// c still holds an old relative-scale white (7000 there meant "a little warmer than as shot").
fn three_raws() -> (Session, [PhotoId; 3]) {
    let mut s = Session::with_demo();
    let ids: Vec<PhotoId> = s.visible_cloned().into_iter().take(3).collect();
    let (a, b, c) = (ids[0], ids[1], ids[2]);
    raw_as_shot(&mut s, a, 5200.0, 4.0, false, 1.0);
    raw_as_shot(&mut s, b, 3300.0, -12.0, false, 1.4);
    raw_as_shot(&mut s, c, 6100.0, 8.0, true, 0.7);
    let mut d = (*s.develop_of(c).unwrap()).clone();
    d.wb = WhiteBalance { mode: WbMode::Custom, temp: 7000.0, tint: 0.0, scale: WbScale::Legacy };
    s.catalog.apply(lcc_catalog::Op::SetDevelop { id: c, settings: std::sync::Arc::new(d), label: "x".into(), edited: None }).unwrap();
    s.execute("library.select", &json!({"ids": [a.0, b.0, c.0], "active": a.0})).unwrap();
    s.execute("develop.autoSync", &json!({"on": true})).unwrap();
    (s, [a, b, c])
}

/// As Shot and Auto are modes: each photo gets its own camera white, or its own Auto white worked
/// out on its own pixels, never the active photo's numbers. A light preset gives its numbers.
#[test]
fn auto_sync_white_balance_modes_apply_to_each_photo() {
    let (mut s, [a, b, c]) = three_raws();
    // As Shot: each photo's own camera white
    s.execute("develop.wb", &json!({"mode": "asShot"})).unwrap();
    for (id, own) in [(a, (5200.0, 4.0)), (b, (3300.0, -12.0)), (c, (6100.0, 8.0))] {
        assert!(close(wb(&s, id), own), "As Shot on photo {}: {:?}, its own is {own:?}", id.0, wb(&s, id));
        assert_eq!(s.develop_of(id).unwrap().wb.mode, WbMode::AsShot);
    }
    // a light preset: its numbers on every raw
    s.execute("develop.wb", &json!({"mode": "tungsten"})).unwrap();
    for id in [a, b, c] {
        assert!(close(wb(&s, id), (2850.0, 0.0)), "Tungsten on photo {}: {:?}", id.0, wb(&s, id));
    }
    // Auto: each photo's own, from its own pixels
    s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
    for id in [b, c] {
        let src = s.source_now(id, crate::media::SourceLevel::Thumb).unwrap();
        let own = lcc_pipeline::auto::auto_wb(&src, &s.source_info(id));
        assert!(close(wb(&s, id), own), "Auto on photo {}: {:?}, its own Auto is {own:?}", id.0, wb(&s, id));
        assert_eq!(s.develop_of(id).unwrap().wb.mode, WbMode::Auto);
    }
    assert!(!close(wb(&s, a), wb(&s, b)), "not the active photo's Auto copied over: {:?}", wb(&s, a));
    // one undo step puts every photo back
    s.execute("edit.undo", &json!({})).unwrap();
    for id in [a, b, c] {
        assert!(close(wb(&s, id), (2850.0, 0.0)), "undo, photo {}: {:?}", id.0, wb(&s, id));
    }
}

/// A Temp typed or dragged from As Shot: the same Kelvin on every raw, each keeping its own tint;
/// the photo holding an old relative-scale value gets the Kelvin too, never read on that scale.
#[test]
fn auto_sync_temp_is_the_same_kelvin_and_keeps_each_photos_tint() {
    let (mut s, [a, b, c]) = three_raws();
    // A photo still holding an old relative-scale value: a Temp synced from a photo in Kelvin
    // reaches it as Kelvin, never as a number on the relative scale (where 6500 is as shot), which
    // turned photos blue. Main already got this right; the guard keeps it so.
    s.execute("develop.set", &json!({"control": "wb.temp", "value": 5600.0})).unwrap();
    assert!((wb(&s, c).0 - 5600.0).abs() < 1.0, "c renders at {:?}", wb(&s, c));
    assert_eq!(s.develop_of(c).unwrap().wb.scale, WbScale::Kelvin);
    s.execute("develop.wb", &json!({"mode": "asShot"})).unwrap();
    // typed
    s.execute("develop.set", &json!({"control": "wb.temp", "value": 5600.0})).unwrap();
    assert!(close(wb(&s, a), (5600.0, 4.0)), "a: {:?}", wb(&s, a));
    assert!(close(wb(&s, b), (5600.0, -12.0)), "b keeps its own tint: {:?}", wb(&s, b));
    assert!(close(wb(&s, c), (5600.0, 8.0)), "c keeps its own tint: {:?}", wb(&s, c));
    // a drag, synced on release
    s.execute("develop.beginInteraction", &json!({"label": "Temp"})).unwrap();
    for v in [5000.0, 4600.0] {
        s.execute("develop.set", &json!({"control": "wb.temp", "value": v})).unwrap();
    }
    s.execute("develop.endInteraction", &json!({})).unwrap();
    assert!(close(wb(&s, b), (4600.0, -12.0)) && close(wb(&s, c), (4600.0, 8.0)), "b {:?} c {:?}", wb(&s, b), wb(&s, c));
    // a Tint move: the same tint on every photo, each keeping its Kelvin (all at 4600 here)
    s.execute("develop.set", &json!({"control": "wb.tint", "value": 10.0})).unwrap();
    for id in [a, b, c] {
        assert!(close(wb(&s, id), (4600.0, 10.0)), "photo {}: {:?}", id.0, wb(&s, id));
    }
}

/// A JPEG selected with a raw has no "same" Kelvin (its white balance is relative to its own
/// colours): it moves by as much as the raw did. Before, it got the raw's Kelvin number, read on
/// its own scale.
#[test]
fn auto_sync_temp_moves_a_jpeg_by_as_much_as_the_raw() {
    let mut s = Session::with_demo();
    let ids: Vec<PhotoId> = s.visible_cloned().into_iter().take(2).collect();
    let (a, b) = (ids[0], ids[1]);
    raw_as_shot(&mut s, a, 5200.0, 4.0, false, 1.0);
    // b: a JPEG (no raw white balance scale: 6500 / 0 = its own colours)
    let img = std::sync::Arc::new(lcc_raster::Rgb32f::filled(48, 32, [0.4, 0.4, 0.4]));
    let info = lcc_pipeline::SourceInfo { raw: false, as_shot_temp: 6500.0, as_shot_tint: 0.0, ..Default::default() };
    s.media.insert_with_info(b, crate::media::SourceLevel::Thumb, img.clone(), info.clone());
    s.media.insert_with_info(b, crate::media::SourceLevel::Preview, img, info);
    assert!(!s.source_info(b).raw);
    s.execute("library.select", &json!({"ids": [a.0, b.0], "active": a.0})).unwrap();
    s.execute("develop.autoSync", &json!({"on": true})).unwrap();
    s.execute("develop.wb", &json!({"mode": "asShot"})).unwrap();
    let before = wb(&s, b);
    s.execute("develop.set", &json!({"control": "wb.temp", "value": 5600.0})).unwrap();
    assert!(close(wb(&s, b), (before.0 + 400.0, before.1)), "the JPEG: {:?}, was {before:?}", wb(&s, b));
}

/// The other photos' pixels for Auto are read together (in parallel): in the order asked, each
/// photo its own, and a photo the library doesn't have is an error, not a panic.
#[test]
fn sources_for_auto_come_back_in_order_and_per_photo() {
    let (mut s, [a, b, c]) = three_raws();
    let want: Vec<_> = [b, c, a].iter().map(|&x| s.source_now(x, crate::media::SourceLevel::Thumb).unwrap()).collect();
    let got = s.sources_now(&[b, PhotoId(u64::MAX), c, a], crate::media::SourceLevel::Thumb);
    assert_eq!(got.iter().map(|(x, _)| *x).collect::<Vec<_>>(), vec![b, PhotoId(u64::MAX), c, a]);
    assert!(got[1].1.is_err());
    for (i, k) in [0, 2, 3].into_iter().enumerate() {
        let (img, info) = got[k].1.as_ref().unwrap();
        assert!(std::sync::Arc::ptr_eq(img, &want[i]), "photo {k}");
        // the facts its decoder gave (the as-shot whites differ per photo here)
        assert_eq!(info.as_shot_temp, s.source_info(got[k].0).as_shot_temp, "photo {k}");
    }
    assert_eq!(got[0].1.as_ref().unwrap().1.as_shot_temp, 3300.0, "b's own");
}

/// A light preset given a tint of its own on a JPEG (where the stored numbers are what renders)
/// carries that tint to the other photos, as a Custom white balance would, not the preset's tint.
#[test]
fn a_preset_with_its_own_tint_on_a_jpeg_carries_that_tint() {
    let mut s = Session::with_demo();
    let ids: Vec<PhotoId> = s.visible_cloned().into_iter().take(2).collect();
    let (a, b) = (ids[0], ids[1]);
    let img = std::sync::Arc::new(lcc_raster::Rgb32f::filled(48, 32, [0.4, 0.4, 0.4]));
    let info = lcc_pipeline::SourceInfo { raw: false, as_shot_temp: 6500.0, as_shot_tint: 0.0, ..Default::default() };
    for id in [a, b] {
        s.media.insert_with_info(id, crate::media::SourceLevel::Thumb, img.clone(), info.clone());
        s.media.insert_with_info(id, crate::media::SourceLevel::Preview, img.clone(), info.clone());
    }
    s.execute("library.select", &json!({"ids": [a.0, b.0], "active": a.0})).unwrap();
    s.execute("develop.autoSync", &json!({"on": true})).unwrap();
    s.execute("develop.wb", &json!({"mode": "daylight", "tint": 30.0})).unwrap();
    assert!(close(wb(&s, a), (6500.0, 30.0)), "a: {:?}", wb(&s, a));
    assert!(close(wb(&s, b), wb(&s, a)), "b renders a's numbers: {:?}", wb(&s, b));
    // a plain preset still gives the preset's numbers
    s.execute("develop.wb", &json!({"mode": "shade"})).unwrap();
    assert!(close(wb(&s, b), (6500.0 * 7500.0 / 5500.0, 10.0)), "b: {:?}", wb(&s, b));
}


/// A large selection of raws from two bodies where only some photos have been decoded (their scale
/// comes from the decoder) and the rest are known by their headers, which can say another scale
/// (a lens-calibrated camera decodes in Kelvin; its header once said relative): a Temp typed or
/// dragged on the active photo is the same Kelvin on EVERY raw, never the active photo's move added
/// to each photo's own value (which left a 200-photo selection spread over 2600 to 3000 K).
#[test]
fn auto_sync_temp_is_the_same_kelvin_on_a_large_mixed_selection() {
    let mut s = Session::with_demo();
    let ids: Vec<PhotoId> = s.visible_cloned().into_iter().take(60).collect();
    assert!(ids.len() >= 12, "a selection big enough to mix: {}", ids.len());
    let a = ids[0];
    raw_as_shot(&mut s, a, 2800.0, 3.0, false, 1.0);
    for (i, &id) in ids.iter().enumerate().skip(1) {
        match i % 3 {
            // body one, decoded: Kelvin, as-shot white of its own
            0 => raw_as_shot(&mut s, id, 2600.0 + ((i * 37) % 400) as f64, (i % 7) as f64 - 3.0, false, 1.0),
            // body two, decoded on the relative scale (6500 / 0 = as shot)
            1 => {
                let img = std::sync::Arc::new(lcc_raster::Rgb32f::filled(48, 32, [0.4, 0.4, 0.4]));
                let info = lcc_pipeline::SourceInfo { raw: true, relative_wb: true, as_shot_temp: 6500.0, as_shot_tint: 0.0, ..Default::default() };
                s.media.insert_with_info(id, crate::media::SourceLevel::Thumb, img.clone(), info.clone());
                s.media.insert_with_info(id, crate::media::SourceLevel::Preview, img, info);
            }
            // not decoded: its header gives the facts
            _ => {}
        }
    }
    let all: Vec<u64> = ids.iter().map(|x| x.0).collect();
    s.execute("library.select", &json!({"ids": all, "active": a.0})).unwrap();
    s.execute("develop.autoSync", &json!({"on": true})).unwrap();
    s.execute("develop.wb", &json!({"mode": "asShot"})).unwrap();
    let tints: Vec<f64> = ids.iter().map(|&id| wb(&s, id).1).collect();
    let check = |s: &Session, kelvin: f64, how: &str| {
        for (i, &id) in ids.iter().enumerate() {
            let (t, ti) = wb(s, id);
            assert!((t - kelvin).abs() < 1.0, "{how}: photo {i} reads {t} K, not {kelvin}");
            assert!((ti - tints[i]).abs() < 0.5, "{how}: photo {i} keeps its own tint {} (now {ti})", tints[i]);
        }
    };
    // typed
    s.execute("develop.set", &json!({"control": "wb.temp", "value": 2890.0})).unwrap();
    check(&s, 2890.0, "typed");
    // a drag, synced on release
    s.execute("develop.beginInteraction", &json!({"label": "Temp"})).unwrap();
    for v in [2950.0, 3100.0, 2750.0] {
        s.execute("develop.set", &json!({"control": "wb.temp", "value": v})).unwrap();
    }
    s.execute("develop.endInteraction", &json!({})).unwrap();
    check(&s, 2750.0, "dragged");
}

/// A raw file imported as preview-only (its header could not be read when it was probed, so its facts say "not a
/// raw") and a photo still holding an old relative-scale value are raws like the rest of a bulk selection: a typed
/// Temp gives them the same number, not the active photo's move on top of their own.
#[test]
fn auto_sync_temp_reaches_preview_only_raws_and_old_scale_photos_as_the_same_number() {
    use lcc_catalog::{MediaKind, Op, Photo, Source};
    let (mut s, [a, b, c]) = three_raws();
    let id = s.catalog.alloc_photo_id();
    let mut p = Photo::new(id, Source::File { path: "/no/such/place/X0001.CR3".into() }, "X0001.CR3", "CR3", 600, 400, "2026-10-01T00:00:00");
    p.kind = MediaKind::Raw;
    p.set_preview_only(Some("CR3 unsupported variant".into()));
    s.commit("Add", Op::AddPhoto { photo: Box::new(p) }).unwrap();
    assert!(!s.source_info(id).raw, "its facts say it is no raw");
    s.execute("library.select", &json!({"ids": [a.0, b.0, c.0, id.0], "active": a.0})).unwrap();
    s.execute("develop.autoSync", &json!({"on": true})).unwrap();
    s.execute("develop.wb", &json!({"mode": "asShot"})).unwrap();
    let own_tint = wb(&s, id).1;
    s.execute("develop.set", &json!({"control": "wb.temp", "value": 2890.0})).unwrap();
    for photo in [a, b, c, id] {
        assert!((wb(&s, photo).0 - 2890.0).abs() < 1.0, "photo {}: {:?}", photo.0, wb(&s, photo));
    }
    assert!((wb(&s, id).1 - own_tint).abs() < 0.5, "the preview-only raw keeps its own tint");
    // a drag
    s.execute("develop.beginInteraction", &json!({"label": "Temp"})).unwrap();
    for v in [3000.0, 2600.0] {
        s.execute("develop.set", &json!({"control": "wb.temp", "value": v})).unwrap();
    }
    s.execute("develop.endInteraction", &json!({})).unwrap();
    for photo in [a, b, c, id] {
        assert!((wb(&s, photo).0 - 2600.0).abs() < 1.0, "after the drag, photo {}: {:?}", photo.0, wb(&s, photo));
    }
}
