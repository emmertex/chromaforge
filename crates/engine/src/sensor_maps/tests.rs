use super::*;

fn shot(k: u64, minute: i64, exposure: f64, iso: u32) -> Shot {
    let t = lcc_catalog::dates::iso_seconds("2026-09-27T15:00:00").unwrap_or(0) + minute * 60;
    Shot { fingerprint: k, captured: Some(lcc_catalog::dates::civil(t)), exposure: Some(exposure), iso: Some(iso), f_number: Some(8.0) }
}

impl PhotoSensor {
    fn with_place(self, place: Place) -> PhotoSensor {
        PhotoSensor { place, ..self }
    }
}

fn photo(model: &str, sensor: [usize; 2], origin: Option<[usize; 2]>) -> PhotoSensor {
    PhotoSensor { make: "Nikon".into(), model: model.into(), sensor, place: origin.into(), cpp: 1 }
}

/// Offer one photo's candidates to `body`'s map through the one entry the decode and the commands use.
fn learn(body: &str, make: &str, model: &str, sensor: [usize; 2], origin: Option<[usize; 2]>, shot: Shot, found: &[Defect]) -> PixelOutcome {
    let photo = PhotoSensor { make: make.into(), ..photo(model, sensor, origin) };
    learn_pixels_from(body, &photo, || shot, found, false)
}

fn hot(x: u32, y: u32) -> Defect {
    Defect { x, y, s: 0, kind: DefectKind::Hot, level: 0.03 }
}

#[test]
fn body_keys_follow_the_camera_profile_rule() {
    assert_eq!(body_key(Some(" 653499300171 "), Some("_71_1377.CR3")).as_deref(), Some("653499300171"));
    assert_eq!(body_key(None, Some("_SA94454.ARW")).as_deref(), Some("file:SA"));
    assert_eq!(body_key(Some(""), Some("__71_4940.CR3")).as_deref(), Some("file:71"));
    assert_eq!(body_key(None, Some("_S.ARW")), None);
    assert_eq!(body_key(None, Some("_-x123.ARW")), None);
    assert_eq!(body_key(None, None), None);
    assert_eq!(body_label("file:SA"), "SA");
    assert_eq!(body_label("653499300171"), "…0171");
    assert_eq!(file_name("file:71"), "file_71.json");
    assert_eq!(file_name("../../etc"), "______etc.json");
}

#[test]
fn a_pixel_is_confirmed_in_photos_of_different_scenes_only() {
    let mut m = BodyMap::new("file:71", "Canon", "Canon EOS R5 C", [8352, 5586]);
    // a burst of one scene (same minute) can't confirm it, however many frames
    for k in 0..5 {
        assert!(m.record_pixels(&shot(k, 0, 0.01, 100), &[hot(100, 200)]));
    }
    assert!(!m.pixels[0].confirmed && m.pixels[0].hits == 5 && m.pixels[0].buckets == 1);
    // photos of two scenes in any order (parallel workers): two periods, however they alternate
    let mut m2 = BodyMap::new("order", "", "M", [100, 100]);
    for (k, minute) in [0i64, 20, 0, 20, 0, 20].into_iter().enumerate() {
        m2.record_pixels(&shot(100 + k as u64, minute, 0.01, 100), &[hot(1, 1)]);
    }
    assert_eq!((m2.pixels[0].hits, m2.pixels[0].buckets, m2.pixels[0].confirmed), (6, 2, false));
    // the same frame decoded again is not counted again
    assert!(!m.record_pixels(&shot(4, 0, 0.01, 100), &[hot(100, 200)]));
    assert_eq!(m.pixels[0].hits, 5);
    // two more scenes, 20 and 40 minutes later
    m.record_pixels(&shot(10, 20, 0.01, 100), &[hot(100, 200)]);
    assert!(!m.pixels[0].confirmed);
    m.record_pixels(&shot(11, 40, 0.02, 400), &[hot(100, 200), hot(5, 5)]);
    assert!(m.pixels[0].confirmed);
    assert_eq!(m.fixes(), vec![Fix { x: 100, y: 200, s: 0 }]);
    let p = &m.pixels[0];
    assert_eq!((p.exp_min, p.exp_max, p.iso_min, p.iso_max), (Some(0.01), Some(0.02), Some(100), Some(400)));
    assert!(p.first < p.last);
}

#[test]
fn maps_grow_and_entries_expire() {
    let mut m = BodyMap::new("b", "", "M", [100, 100]);
    let mut k = 0u64;
    let mut take = |m: &mut BodyMap, minute: i64, exposure: f64, found: &[Defect]| {
        k += 1;
        m.record_pixels(&shot(k, minute, exposure, 100), found)
    };
    for i in 0..3 {
        take(&mut m, i * 30, 0.01, &[hot(10, 10)]);
    }
    assert!(m.pixels[0].confirmed);
    // a new hot pixel develops later: the map grows
    for i in 3..6 {
        take(&mut m, i * 30, 0.01, &[hot(10, 10), hot(50, 60)]);
    }
    assert_eq!(m.fixes().len(), 2);
    // a one-off candidate (a star the guard let through) is dropped after SINGLETON_TTL photos without it
    take(&mut m, 400, 0.01, &[hot(70, 70)]);
    assert!(m.pixels.iter().any(|p| p.x == 70));
    for i in 0..=SINGLETON_TTL as i64 {
        take(&mut m, 500 + i * 15, 2.0, &[hot(10, 10), hot(50, 60)]);
    }
    assert!(!m.pixels.iter().any(|p| p.x == 70));
    // photos at exposures where (10, 10) never showed don't count against it…
    assert_eq!(m.pixels.iter().find(|p| p.x == 50).map(|p| p.misses), Some(0));
    for i in 0..400 {
        take(&mut m, 20_000 + i * 15, 30.0, &[hot(50, 60)]);
    }
    assert!(m.pixels.iter().any(|p| p.x == 10 && p.confirmed), "never tested in its range (exposures 0.01–2 s)");
    // …photos in its range without it do: after EXPIRE_MISSES (and 20 × hits) it expires
    let hits = m.pixels.iter().find(|p| p.x == 10).map_or(0, |p| p.hits);
    for i in 0..EXPIRE_MISSES.max(hits * 20) as i64 {
        take(&mut m, 40_000 + i * 15, 0.5, &[hot(50, 60)]);
    }
    assert!(!m.pixels.iter().any(|p| p.x == 10), "{:?}", m.pixels.iter().find(|p| p.x == 10));
    assert!(m.pixels.iter().any(|p| p.x == 50 && p.confirmed));
}

#[test]
fn dark_frames_confirm_at_once_and_never_expire_by_misses() {
    let mut m = BodyMap::new("b", "", "M", [100, 100]);
    let df = lcc_raw::darkframe::DarkFrame {
        version: 1,
        make: None,
        model: Some("M".into()),
        serial: None,
        sensor: [100, 100],
        active: [0, 0, 100, 100],
        cfa: Some("RGGB".into()),
        iso: Some(800),
        exposure: Some(30.0),
        captured: None,
        range: 15_000.0,
        offset: [0.0; 3],
        noise: [0.001; 3],
        row_noise: 0.0,
        column_noise: 0.0,
        hot: vec![hot(3, 4), hot(7, 8)],
    };
    assert_eq!(m.record_dark_frame(&df), 2);
    assert_eq!(m.fixes().len(), 2);
    for k in 0..400 {
        m.record_pixels(&shot(k, k as i64 * 30, 30.0, 800), &[]);
    }
    assert_eq!(m.fixes().len(), 2);
}

#[test]
fn the_map_file_round_trips_and_damaged_files_are_set_aside() {
    let mut m = BodyMap::new("roundtrip", "Sony", "ILCE-9", [6048, 4024]);
    m.record_pixels(&shot(1, 0, 0.01, 100), &[hot(1, 2)]);
    let j = serde_json::to_string(&m).unwrap();
    let back: BodyMap = serde_json::from_str(&j).unwrap();
    assert_eq!(back, m);
    assert!(back.valid());
    // hostile values are refused
    let mut bad = m.clone();
    bad.pixels[0].x = 999_999;
    assert!(!bad.valid());
    let mut bad = m.clone();
    bad.dust.push(DustEntry { x: 7.0, y: 0.5, windows: vec![], apertures: vec![], confirmed: true });
    assert!(!bad.valid());
    // a damaged file: renamed .bad, a new map starts, nothing panics
    let d = dir().unwrap();
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join(file_name("damaged-body")), b"{not json").unwrap();
    assert!(get("damaged-body").is_none());
    assert_eq!(bad_files(&d, "damaged-body").len(), 1);
}

fn bad_files(d: &std::path::Path, stem: &str) -> Vec<String> {
    std::fs::read_dir(d)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(&format!("{stem}.json.")) && n.ends_with(".bad"))
        .collect()
}

// #1417: a second damage keeps the first backup
#[test]
fn a_second_damaged_file_never_overwrites_the_first_backup() {
    let d = dir().unwrap();
    std::fs::create_dir_all(&d).unwrap();
    let p = d.join(file_name("damaged-twice"));
    std::fs::write(&p, b"{first").unwrap();
    assert!(read_file("damaged-twice").is_none());
    std::fs::write(&p, b"{second").unwrap();
    assert!(read_file("damaged-twice").is_none());
    let kept = bad_files(&d, "damaged-twice");
    assert_eq!(kept.len(), 2, "{kept:?}");
    let texts: Vec<String> = kept.iter().map(|n| std::fs::read_to_string(d.join(n)).unwrap()).collect();
    assert!(texts.contains(&"{first".to_string()) && texts.contains(&"{second".to_string()), "{texts:?}");
}

// #1417: one entry of an unknown kind (or a null level) costs that entry, not the map
#[test]
fn one_damaged_entry_costs_only_that_entry() {
    let body = "lenient-body";
    let mut m = BodyMap::new(body, "Sony", "ILCE-9", [6048, 4024]);
    m.record_pixels(&shot(1, 0, 0.01, 100), &[hot(1, 2), hot(3, 4), hot(5, 6)]);
    let mut v = serde_json::to_value(&m).unwrap();
    v["pixels"][1]["kind"] = serde_json::json!("warm");
    v["pixels"][2]["level"] = serde_json::Value::Null;
    let d = dir().unwrap();
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join(file_name(body)), serde_json::to_vec(&v).unwrap()).unwrap();
    let back = read_file(body).expect("the map still reads");
    assert_eq!(back.pixels.len(), 1);
    assert_eq!((back.pixels[0].x, back.pixels[0].y), (1, 2));
    // the damaged original is kept aside
    assert_eq!(bad_files(&d, body).len(), 1);
    // not a JSON object at all: nothing to save
    assert!(read_leniently("[1, 2]").is_none());
    assert!(read_leniently("{not json").is_none());
}

// #1417: a non-finite level is never recorded (JSON would write it as null and the map would no longer load)
#[test]
fn a_non_finite_level_is_never_recorded() {
    let mut m = BodyMap::new("inf-body", "", "M", [100, 100]);
    let inf = Defect { x: 2, y: 2, s: 0, kind: DefectKind::Stuck, level: f32::INFINITY };
    let nan = Defect { x: 3, y: 3, s: 0, kind: DefectKind::Hot, level: f32::NAN };
    m.record_pixels(&shot(1, 0, 0.01, 100), &[hot(1, 1), inf, nan]);
    assert_eq!(m.pixels.len(), 1);
    let j = serde_json::to_string(&m).unwrap();
    assert!(serde_json::from_str::<BodyMap>(&j).is_ok());
}

// #1417: a save that fails is tried again later
#[test]
fn a_failed_save_is_retried_by_flush() {
    let _maps = change_generation();
    let body = "retry-body";
    let d = dir().unwrap();
    std::fs::create_dir_all(&d).unwrap();
    let path = d.join(file_name(body));
    // the map is in memory first (a folder found when loading would be set aside as unreadable) …
    let _ = learn(body, "", "M", [100, 100], None, shot(499, -30, 0.01, 100), &[hot(1, 1)]);
    let _ = std::fs::remove_file(&path);
    // … then a folder where the file goes makes every write fail
    std::fs::create_dir_all(&path).unwrap();
    for k in 0..8 {
        let _ = learn(body, "", "M", [100, 100], None, shot(500 + k, k as i64 * 30, 0.01, 100), &[hot(1, 1)]);
    }
    assert!(!path.is_file());
    assert!(with(|r| r.unsaved.contains_key(body)), "still waiting to be saved");
    std::fs::remove_dir_all(&path).unwrap();
    flush();
    assert!(path.is_file(), "flush wrote it once the obstacle was gone");
    assert!(!with(|r| r.unsaved.contains_key(body)));
}

#[test]
fn records_through_the_registry_change_the_generation_on_confirmation_only() {
    let _maps = change_generation();
    let body = "registry-body";
    let g0 = generation();
    for k in 0..2 {
        assert_eq!(
            learn(body, "Canon", "R5", [100, 80], None, shot(100 + k, k as i64 * 20, 0.01, 100), &[hot(9, 9)]),
            PixelOutcome::Counted { changed: false }
        );
    }
    let r5 = photo("R5", [100, 80], None);
    assert!(fixes_for_photo(body, &r5).is_empty());
    assert_eq!(learn(body, "Canon", "R5", [100, 80], None, shot(102, 40, 0.01, 100), &[hot(9, 9)]), PixelOutcome::Counted { changed: true });
    assert_ne!(generation(), g0);
    assert_eq!(fixes_for_photo(body, &r5).as_slice(), &[Fix { x: 9, y: 9, s: 0 }]);
    // another model or sensor size under the same key is not touched or corrected, and the refusal says which
    assert!(fixes_for_photo(body, &photo("R6", [100, 80], None)).is_empty());
    assert_eq!(fixes_for_photo_checked(body, &photo("R6", [100, 80], None)), Err(Refusal::OtherSize));
    assert_eq!(learn(body, "Canon", "R5", [90, 80], None, shot(103, 60, 0.01, 100), &[hot(9, 9)]), PixelOutcome::Refused(Refusal::OtherSize));
    // the same shot again is counted already, which is not a refusal
    assert_eq!(learn(body, "Canon", "R5", [100, 80], None, shot(102, 40, 0.01, 100), &[hot(9, 9)]), PixelOutcome::AlreadyCounted);
    // it was saved: a file exists and reads back
    assert!(dir().unwrap().join(file_name(body)).exists());
    assert!(bodies().contains(&body.to_string()));
    clear(body, true, true).unwrap();
    assert!(fixes_for_photo(body, &r5).is_empty());
}

fn seen(x: f64, y: f64, radius: f64, strength: f32) -> DustSeen {
    DustSeen { x, y, radius, strength, dip: strength * 1.5 }
}

#[test]
fn dust_is_confirmed_across_photos_and_remembered_per_aperture() {
    let mut m = BodyMap::new("dusty", "", "M", [100, 100]);
    m.aspect = 1.5;
    let none = |_: f64, _: f64, _: f64| None;
    let mut s16 = shot(1, 0, 0.01, 100);
    s16.f_number = Some(16.0);
    assert!(m.record_dust(&s16, &[seen(0.30, 0.40, 0.003, 0.08)], none));
    assert!(!m.record_dust(&s16, &[seen(0.30, 0.40, 0.003, 0.08)], none), "the same photo again");
    let mut s8 = shot(2, 30, 0.01, 100);
    s8.f_number = Some(8.0);
    // found a little off (detection jitter): the same spot
    m.record_dust(&s8, &[seen(0.302, 0.401, 0.005, 0.05)], none);
    assert_eq!(m.dust.len(), 1);
    assert!(!m.dust[0].confirmed);
    let mut s11 = shot(3, 60, 0.01, 100);
    s11.f_number = Some(11.0);
    m.record_dust(&s11, &[seen(0.30, 0.40, 0.004, 0.06), seen(0.8, 0.2, 0.003, 0.05)], none);
    assert!(m.dust[0].confirmed && !m.dust[1].confirmed);
    assert_eq!(m.dust[0].apertures.len(), 3);
    // its look at f/16 is the f/16 one; at f/4 it is wider and fainter than at f/8
    let at16 = m.dust[0].look_at(Some(16.0)).unwrap();
    assert!((at16.0 - 0.003).abs() < 1e-9);
    let (a8, a4) = (m.dust[0].look_at(Some(8.0)).unwrap(), m.dust[0].look_at(Some(4.0)).unwrap());
    assert!(a4.0 > a8.0 && a4.1 < a8.1);
    // what a photo an hour later gets: the confirmed spot only (the other was seen once)
    let later = s11.time().map(|t| t + 3600);
    let spots = m.dust_for(later, Some(11.0));
    assert_eq!(spots.len(), 1);
    assert!(spots[0].4);
}

#[test]
fn dust_windows_close_when_the_spot_is_gone_and_reopen_when_it_is_back() {
    let mut m = BodyMap::new("windows", "", "M", [100, 100]);
    m.aspect = 1.5;
    let none = |_: f64, _: f64, _: f64| None;
    let mut k = 0;
    let mut at = |m: &mut BodyMap, minute: i64, found: &[DustSeen], gone: bool| {
        k += 1;
        let mut s = shot(k, minute, 0.01, 100);
        s.f_number = Some(11.0);
        if gone { m.record_dust(&s, found, |_, _, _| Some(DustCheck { dip: 0.0, testable: true })) } else { m.record_dust(&s, found, none) }
    };
    let spot = [seen(0.5, 0.5, 0.004, 0.06)];
    for i in 0..4 {
        at(&mut m, i * 20, &spot, false);
    }
    assert!(m.dust[0].confirmed);
    // a day later the sensor was cleaned: three smooth, bright photos at f/11 without it close the window
    for i in 0..3 {
        at(&mut m, 1440 + i * 20, &[], true);
    }
    assert!(m.dust[0].windows[0].closed);
    let t = |minute: i64| shot(0, minute, 0.01, 100).time();
    assert_eq!(m.dust_for(t(30), Some(11.0)).len(), 1, "inside the window");
    assert!(m.dust_for(t(2000), Some(11.0)).is_empty(), "after it closed");
    // photos where the place is textured or the aperture too wide don't close a window
    let mut m2 = m.clone();
    m2.dust[0].windows[0].closed = false;
    m2.dust[0].windows[0].misses = 0;
    let mut s = shot(999, 3000, 0.01, 100);
    s.f_number = Some(2.8);
    m2.record_dust(&s, &[], |_, _, _| Some(DustCheck { dip: 0.0, testable: true }));
    assert_eq!(m2.dust[0].windows[0].misses, 0);
    // it comes back a week later: a new window
    for i in 0..3 {
        at(&mut m, 10_080 + i * 30, &spot, false);
    }
    assert_eq!(m.dust[0].windows.len(), 2);
    assert_eq!(m.dust_for(t(10_200), Some(11.0)).len(), 1);
    assert!(m.dust_for(t(5000), Some(11.0)).is_empty(), "between the windows");
}

/// A map with `n` photos of dust at (0.3, 0.4) learnt on it, as the producer makes one.
fn dusty_map(body: &str, n: u64) -> BodyMap {
    let mut m = BodyMap::new(body, "", "M", [100, 100]);
    m.aspect = 1.5;
    for k in 0..n {
        assert!(m.record_dust(&shot(900 + k, 40 * k as i64, 0.01, 100), &[seen(0.30, 0.40, 0.003, 0.08)], |_, _, _| None));
    }
    m
}

/// `m` as a file written before the dust positions meant true sensor positions: the same JSON without `dustFrame`.
fn as_an_old_file(m: &BodyMap) -> Vec<u8> {
    let mut v = serde_json::to_value(m).unwrap();
    assert_eq!(v["dustFrame"], DUST_FRAME, "a new map says which convention its dust is in");
    assert!(v.as_object_mut().unwrap().remove("dustFrame").is_some());
    serde_json::to_vec(&v).unwrap()
}

/// Maps learnt before PIPE1-23 hold positions of the renders their photos were drawn as (mirrored by a flip, displaced by a
/// correction), which cannot be told from sensor positions in the file. Such a map is read and kept as it is, but its dust is
/// not given to any photo and no photo is added to it, until it is cleared (the rebuild does) and learnt again.
#[test]
fn a_map_learnt_under_the_old_dust_convention_is_kept_but_neither_used_nor_added_to() {
    let body = "old-dust-convention";
    let d = dir().unwrap();
    std::fs::create_dir_all(&d).unwrap();
    let fresh = dusty_map(body, 3);
    assert!(fresh.dust[0].confirmed && !fresh.dust_stale() && !fresh.dust_for(None, Some(8.0)).is_empty());
    let file = as_an_old_file(&fresh);
    std::fs::write(d.join(file_name(body)), &file).unwrap();
    // read from its file: valid, all its dust there, and stale
    let old = get(body).expect("an old map still reads");
    assert!(old.valid() && old.dust.len() == fresh.dust.len() && old.dust_photos == 3);
    assert!(old.dust_stale());
    assert_eq!(old.summary()["dust"]["stale"], true);
    assert!(old.dust_for(None, Some(8.0)).is_empty(), "its positions are not given to a photo");
    // a photo is not added to it, and nothing about it changes
    let learnt = update(body, "", "M", [100, 100], Half::Dust, None, |m| {
        m.record_dust(&shot(5000, 500, 0.01, 100), &[seen(0.7, 0.2, 0.003, 0.08)], |_, _, _| None)
    })
    .unwrap();
    assert!(!learnt, "sensor positions are never mixed into positions of the other kind");
    let kept = get(body).unwrap();
    assert_eq!((kept.dust.len(), kept.dust_photos, kept.dust_seen.len()), (old.dust.len(), 3, old.dust_seen.len()));
    // cleared (what camera.dustMap.rebuild does), it is a map of the new kind and learns
    clear(body, false, true).unwrap();
    let cleared = get(body).unwrap();
    assert!(!cleared.dust_stale() && cleared.dust_frame == DUST_FRAME && cleared.dust.is_empty());
    let learnt = update(body, "", "M", [100, 100], Half::Dust, None, |m| {
        m.record_dust(&shot(5001, 500, 0.01, 100), &[seen(0.7, 0.2, 0.003, 0.08)], |_, _, _| None)
    })
    .unwrap();
    assert!(learnt);
    assert_eq!(get(body).unwrap().dust.len(), 1);
    clear(body, true, true).unwrap();
}

/// An old file with no dust has nothing of the other kind to mix with: it is not stale and its first dust is stamped with
/// the new convention (a map with only hot pixels is the common case).
#[test]
fn an_old_map_with_no_dust_is_not_stale_and_learns_in_the_new_convention() {
    let mut m = BodyMap::new("old-pixels-only", "Sony", "ILCE-9", [6048, 4024]);
    m.record_pixels(&shot(1, 0, 0.01, 100), &[hot(1, 2)]);
    m.dust_frame = 0;
    assert!(!m.dust_stale() && m.summary()["dust"]["stale"] == false);
    m.aspect = 1.5;
    assert!(m.record_dust(&shot(2, 0, 0.01, 100), &[seen(0.3, 0.4, 0.003, 0.08)], |_, _, _| None));
    assert_eq!(m.dust_frame, DUST_FRAME);
    // and one with a single photo counted but no spot found is stale all the same: photos were counted under the old rule
    let mut counted = BodyMap::new("old-counted", "", "M", [100, 100]);
    counted.dust_frame = 0;
    counted.dust_photos = 1;
    assert!(counted.dust_stale());
}

/// A dark frame of `model` with hot pixels at (3, 4) and (7, 8).
fn dark_frame(model: &str, sensor: [usize; 2]) -> lcc_raw::darkframe::DarkFrame {
    lcc_raw::darkframe::DarkFrame {
        version: 1,
        make: None,
        model: Some(model.into()),
        serial: None,
        sensor,
        active: [0, 0, sensor[0], sensor[1]],
        cfa: Some("RGGB".into()),
        iso: Some(800),
        exposure: Some(30.0),
        captured: None,
        range: 15_000.0,
        offset: [0.0; 3],
        noise: [0.001; 3],
        row_noise: 0.0,
        column_noise: 0.0,
        hot: vec![hot(3, 4), hot(7, 8)],
    }
}

/// Three photos of different scenes confirm the hot pixel at (9, 9) in `body`'s map from frames at `origin`.
fn learn_at(body: &str, origin: Option<[usize; 2]>, first_shot: u64) {
    for k in 0..3 {
        let _ = learn(body, "Nikon", "Z 7", [96, 64], origin, shot(first_shot + k, k as i64 * 20, 0.01, 100), &[hot(9, 9)]);
    }
}

fn z7(origin: Option<[usize; 2]>) -> PhotoSensor {
    photo("Z 7", [96, 64], origin)
}

/// Nikon's crop modes store different parts of one sensor (a 5:4 frame and the full one differ in size, but two
/// modes can also store the same number of pixels at different places): a map is for the place it was learnt at. A file
/// whose frame is somewhere else neither takes its corrections (they would land on the wrong photosites) nor teaches
/// it (its defects are other photosites'); files that don't say where their frame is (other makes) match as before.
#[test]
fn a_map_is_used_and_added_to_only_for_frames_at_its_own_place_on_the_sensor() {
    let _maps = change_generation();
    let body = "crop-origin-body";
    let (here, there) = (Some([688, 0]), Some([0, 0]));
    learn_at(body, here, 1000);
    assert_eq!(fixes_for_photo(body, &z7(here)).as_slice(), &[Fix { x: 9, y: 9, s: 0 }]);
    assert_eq!(get(body).unwrap().origin, here, "the map records where its frames sit");
    // the same stored size at another place: nothing is applied, and nothing is learnt
    assert!(fixes_for_photo(body, &z7(there)).is_empty(), "the other crop's coordinates are other photosites");
    assert_eq!(fixes_for_photo_checked(body, &z7(there)), Err(Refusal::OtherPlace));
    let before = get(body).unwrap();
    assert_eq!(
        learn(body, "Nikon", "Z 7", [96, 64], there, shot(2000, 90, 0.01, 100), &[hot(1, 1), hot(9, 9)]),
        PixelOutcome::Refused(Refusal::OtherPlace)
    );
    let after = get(body).unwrap();
    assert_eq!((after.photos, after.pixels.len(), after.origin), (before.photos, before.pixels.len(), before.origin), "the map is untouched");
    // a file that does not say where its frame is matches by size, as every file did before the origin existed
    assert_eq!(fixes_for_photo(body, &z7(None)).len(), 1);
    // and another size is refused whatever its place
    assert!(fixes_for_photo(body, &photo("Z 7", [90, 64], here)).is_empty());
    assert_eq!(learn(body, "Nikon", "Z 7", [90, 64], here, shot(2001, 100, 0.01, 100), &[hot(9, 9)]), PixelOutcome::Refused(Refusal::OtherSize));
    clear(body, true, true).unwrap();
}

/// The place rule on both axes, in both directions. Two crop modes can store the same pixel count at places that differ on
/// one axis only (a 16:9 and a 1:1 frame on a Z 8 sit at the same x and different y), so a comparison of one axis lets the
/// other crop's photosites in. An unknown place on either side matches by size alone (the documented rule for cameras
/// that never say and for maps older than the field).
#[test]
fn the_place_rule_compares_both_axes_both_ways_and_unknown_matches_by_size() {
    let mut m = BodyMap::new("fits-window", "Nikon", "Z 7", [96, 64]);
    let mut place = |o: Option<[usize; 2]>, theirs: Option<[usize; 2]>| {
        m.origin = o;
        m.fits_window("Z 7", [96, 64], theirs)
    };
    // differing in x only, y only, and both
    assert!(!place(Some([688, 0]), Some([0, 0])));
    assert!(!place(Some([0, 0]), Some([688, 0])));
    assert!(!place(Some([688, 0]), Some([688, 440])), "same x, other y");
    assert!(!place(Some([688, 440]), Some([688, 0])), "same x, other y, the other way round");
    assert!(!place(Some([0, 0]), Some([0, 440])), "x is 0 on both: only y differs");
    assert!(!place(Some([0, 440]), Some([0, 0])));
    assert!(!place(Some([688, 0]), Some([0, 440])));
    // the same place fits, wherever it is
    for o in [[0, 0], [688, 0], [688, 440], [0, 440]] {
        assert!(place(Some(o), Some(o)), "{o:?}");
    }
    // an unknown place on one side or both is taken by size alone
    assert!(place(None, None));
    assert!(place(None, Some([688, 440])), "a map without a place takes any file's");
    assert!(place(Some([688, 440]), None), "a file without a place is taken by any map");
    // the size and model still decide first, whatever the place
    assert!(!m.fits_window("Z 7", [90, 64], None) && !m.fits_window("Z 8", [96, 64], None));
    // the dust half has its own place, by the same rule
    m.origin = None;
    m.dust_origin = Some([688, 0]);
    assert_eq!(m.refusal(Half::Dust, "Z 7", [96, 64], Some([688, 440])), Some(Refusal::OtherPlace));
    assert_eq!(m.refusal(Half::Pixels, "Z 7", [96, 64], Some([688, 440])), None, "the pixels' place is their own");
    assert_eq!(m.refusal(Half::Dust, "Z 7", [96, 64], Some([688, 0])), None);
}

/// A map written before maps knew where their frames sit (no `origin` in its file) loads, corrects the files it was learnt
/// from as before, and takes the place of the first file that states one; its file stays readable by the old reader (the
/// field is not written while unknown).
#[test]
fn a_map_written_before_the_origin_existed_still_loads_and_applies() {
    let _maps = change_generation();
    let body = "pre-origin-body";
    let mut old = BodyMap::new(body, "Nikon", "Z 7", [96, 64]);
    for k in 0..3 {
        old.record_pixels(&shot(300 + k, k as i64 * 20, 0.01, 100), &[hot(9, 9)]);
    }
    assert_eq!(old.fixes().len(), 1);
    let json = serde_json::to_string(&old).unwrap();
    assert!(!json.contains("\"origin\"") && !json.contains("dustOrigin"), "an unknown origin is not written: the file is what the old version wrote");
    assert_eq!(serde_json::from_str::<BodyMap>(&json).unwrap().origin, None);
    // the file goes where the registry reads it from
    let d = dir().unwrap();
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join(file_name(body)), &json).unwrap();
    // it applies to the files it was learnt from, with no origin known or with one
    assert_eq!(fixes_for_photo(body, &z7(None)).as_slice(), &[Fix { x: 9, y: 9, s: 0 }]);
    assert_eq!(fixes_for_photo(body, &z7(Some([688, 0]))).len(), 1);
    // the first file that says where its frame is gives the map its place, and then another place is refused
    assert!(learn(body, "Nikon", "Z 7", [96, 64], Some([688, 0]), shot(400, 0, 0.01, 100), &[hot(9, 9)]).is_taken());
    assert_eq!(get(body).unwrap().origin, Some([688, 0]));
    assert!(fixes_for_photo(body, &z7(Some([0, 0]))).is_empty());
    clear(body, true, true).unwrap();
    let _ = std::fs::remove_file(d.join(file_name(body)));
}

/// What the registry says about a photo it did not take is a typed outcome that tells "refused" from "counted already"
/// (both used to be `None`), and a three-sample file is refused before anything is created or counted.
#[test]
fn offering_a_photo_says_what_the_map_did_with_it() {
    let _maps = change_generation();
    let body = "outcome-body";
    let one = shot(7000, 0, 0.01, 100);
    assert_eq!(learn(body, "Nikon", "Z 7", [96, 64], None, one.clone(), &[hot(9, 9)]), PixelOutcome::Counted { changed: false });
    assert_eq!(learn(body, "Nikon", "Z 7", [96, 64], None, one, &[hot(9, 9)]), PixelOutcome::AlreadyCounted);
    // three samples a pixel: the guard is the registry's, so no caller can leave it out
    let linear = PhotoSensor { cpp: 3, ..z7(None) };
    let photos = get(body).unwrap().photos;
    assert_eq!(learn_pixels_from(body, &linear, || shot(7001, 5, 0.01, 100), &[hot(9, 9)], false), PixelOutcome::Refused(Refusal::ThreeSamples));
    assert_eq!(fixes_for_photo_checked(body, &linear), Err(Refusal::ThreeSamples));
    assert_eq!(get(body).unwrap().photos, photos);
    assert!(get("outcome-none").is_none() && !learn_pixels_from("outcome-none", &linear, || shot(1, 0, 0.01, 100), &[], false).is_taken());
    assert!(get("outcome-none").is_none(), "a three-sample file creates no map");
    // a detector that read the scene teaches nothing
    assert_eq!(learn_pixels_from(body, &z7(None), || shot(7002, 9, 0.01, 100), &[], true), PixelOutcome::Refused(Refusal::TooManyCandidates));
    assert_eq!(get(body).unwrap().photos, photos);
    // the names job output uses are a closed list
    let keys: Vec<&str> = [
        PixelOutcome::Counted { changed: true },
        PixelOutcome::AlreadyCounted,
        PixelOutcome::Refused(Refusal::ThreeSamples),
        PixelOutcome::Refused(Refusal::OtherSize),
        PixelOutcome::Refused(Refusal::OtherPlace),
        PixelOutcome::Refused(Refusal::TooManyCandidates),
    ]
    .iter()
    .map(|o| o.key())
    .collect();
    assert_eq!(keys, ["counted", "alreadyCounted", "threeSamples", "otherSize", "otherPlace", "tooManyCandidates"]);
    clear(body, true, true).unwrap();
}

/// A map that takes its place from a file changes which photos it corrects: the previews cached under the old corrections
/// are out of date, so the body's number in the preview keys moves; a repeated or refused photo stamps nothing; the place
/// is in `camera.pixelMap.status`; clearing the pixels forgets it so a rebuild can learn another crop mode.
#[test]
fn the_place_is_taken_when_a_photo_is_counted_and_moves_the_keys_and_clear_forgets_it() {
    let _maps = change_generation();
    let body = "stamp-body";
    let (here, there) = (Some([688, 0]), Some([688, 440]));
    // an old map: confirmed pixels, no place
    let mut old = BodyMap::new(body, "Nikon", "Z 7", [96, 64]);
    for k in 0..3 {
        old.record_pixels(&shot(8000 + k, k as i64 * 20, 0.01, 100), &[hot(9, 9)]);
    }
    let d = dir().unwrap();
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join(file_name(body)), serde_json::to_string(&old).unwrap()).unwrap();
    let key = |m: &BodyMap| body_term(body, m);
    let unplaced = get(body).unwrap();
    assert_eq!(unplaced.origin, None);
    assert!(unplaced.summary()["origin"].is_null());
    // a photo already counted (its shot is in the old map) stamps nothing and saves nothing
    assert_eq!(learn(body, "Nikon", "Z 7", [96, 64], here, shot(8000, 0, 0.01, 100), &[hot(9, 9)]), PixelOutcome::AlreadyCounted);
    assert_eq!(get(body).unwrap().origin, None, "a photo that was not counted gives the map no place");
    // a new photo at `here` places it, and that counts as a change of corrections: the keys move
    let outcome = learn(body, "Nikon", "Z 7", [96, 64], here, shot(8100, 60, 0.01, 100), &[hot(9, 9)]);
    assert_eq!(outcome, PixelOutcome::Counted { changed: true });
    let placed = get(body).unwrap();
    assert_eq!(placed.origin, here);
    assert_ne!(key(&placed), key(&unplaced), "photos of other crop modes stop being corrected: their cached previews are stale");
    assert_eq!(placed.summary()["origin"], serde_json::json!([688, 0]));
    // the place is part of what the keys are made of
    let mut other_place = placed.clone();
    other_place.origin = there;
    assert_ne!(key(&other_place), key(&placed));
    // a map without confirmed pixels has no corrections, whatever its place
    let mut empty = BodyMap::new("stamp-empty", "Nikon", "Z 7", [96, 64]);
    empty.origin = here;
    assert_eq!(body_term("stamp-empty", &empty), 0);
    // another place is now refused; clearing the pixels forgets the place (and keeps the dust's)
    assert_eq!(learn(body, "Nikon", "Z 7", [96, 64], there, shot(8200, 90, 0.01, 100), &[hot(9, 9)]), PixelOutcome::Refused(Refusal::OtherPlace));
    update(body, "", "Z 7", [96, 64], Half::Dust, here, |m| m.dust_photos = 1).unwrap();
    clear(body, true, false).unwrap();
    let cleared = get(body).unwrap();
    assert_eq!((cleared.origin, cleared.dust_origin, cleared.pixels.len(), cleared.photos), (None, here, 0, 0));
    assert!(learn(body, "Nikon", "Z 7", [96, 64], there, shot(8300, 100, 0.01, 100), &[hot(9, 9)]).is_taken());
    assert_eq!(get(body).unwrap().origin, there, "a rebuilt map is learnt from whatever mode its photos are in");
    clear(body, false, true).unwrap();
    assert_eq!(get(body).unwrap().dust_origin, None, "clearing the dust forgets the dust's place");
    clear(body, true, true).unwrap();
    let _ = std::fs::remove_file(d.join(file_name(body)));
}

/// A dark frame goes through the same checks as a photo: it is refused when it is of three samples, of another size or of
/// another crop mode than the map's, the refusal says which, and the first frame an unplaced map takes gives it its place.
#[test]
fn a_dark_frame_is_checked_like_a_photo_and_places_an_unplaced_map() {
    let _maps = change_generation();
    let body = "dark-place-body";
    let (here, there) = (Some([688, 0]), Some([688, 440]));
    let df = dark_frame("Z 7", [96, 64]);
    let refused = |r: Result<usize, UpdateError>| match r {
        Err(UpdateError::Refused { why, detail }) => (why, detail),
        other => panic!("expected a refusal, got {other:?}"),
    };
    assert_eq!(refused(learn_dark_frame(body, &PhotoSensor { cpp: 3, ..z7(here) }, &df)).0, Refusal::ThreeSamples);
    assert!(get(body).is_none(), "a three-sample dark frame creates no map");
    assert_eq!(learn_dark_frame(body, &z7(here), &df).unwrap(), 2);
    let m = get(body).unwrap();
    assert_eq!((m.origin, m.fixes().len()), (here, 2), "the first frame gives the map its place");
    let (why, detail) = refused(learn_dark_frame(body, &z7(there), &df));
    assert_eq!(why, Refusal::OtherPlace);
    assert!(detail.contains("another crop mode"), "{detail}");
    assert_eq!(refused(learn_dark_frame(body, &photo("Z 7", [90, 64], here), &dark_frame("Z 7", [90, 64]))).0, Refusal::OtherSize);
    assert_eq!(get(body).unwrap().fixes().len(), 2, "nothing was added by the refused frames");
    // a frame whose place is not known is taken by size alone, like a photo
    assert_eq!(learn_dark_frame(body, &z7(None), &df).unwrap(), 2);
    clear(body, true, true).unwrap();
}

/// A frame whose place is not known (its file states a window that is not its own, or one that cannot be read) is served by
/// no map, old or new, and teaches none anything, through every entry the maps have: the rule is `BodyMap::refusal`'s, and
/// the writers refuse before they make a map. An unstated place still matches by size, and a stated one by its origin.
#[test]
fn an_unplaced_frame_matches_no_map_and_gives_none_a_place() {
    let _maps = change_generation();
    let unplaced = |model: &str, sensor: [usize; 2]| photo(model, sensor, None).with_place(Place::Unplaced);
    // the rule on a map with a place, a map without (an old one), and each half
    let mut placed = BodyMap::new("p", "Nikon", "Z 7", [96, 64]);
    placed.origin = Some([688, 0]);
    placed.dust_origin = Some([688, 0]);
    let old = BodyMap::new("o", "Nikon", "Z 7", [96, 64]);
    for (name, m) in [("a map with a place", &placed), ("a map without", &old)] {
        for half in [Half::Pixels, Half::Dust] {
            assert_eq!(m.refusal(half, "Z 7", [96, 64], Place::Unplaced), Some(Refusal::UnplacedFrame), "{name} {half:?}");
            assert_eq!(m.refusal(half, "Z 7", [96, 64], Place::Unstated), None, "{name} {half:?}: no place stated matches by size");
            // (another model or size is the first thing wrong with a file, placed or not)
            assert_eq!(m.refusal(half, "Z 8", [96, 64], Place::Unplaced), Some(Refusal::OtherSize), "{name} {half:?}");
            assert_eq!(m.refusal(half, "Z 7", [90, 64], Place::Unplaced), Some(Refusal::OtherSize), "{name} {half:?}");
        }
        assert!(!m.fits_window("Z 7", [96, 64], Place::Unplaced), "{name}");
        assert!(m.fits_window("Z 7", [96, 64], None), "{name}");
    }
    assert_eq!(placed.refusal(Half::Pixels, "Z 7", [96, 64], Some([688, 0])), None);
    assert_eq!(placed.refusal(Half::Pixels, "Z 7", [96, 64], Some([688, 440])), Some(Refusal::OtherPlace));
    // the keys and notes of the refusal, for the jobs that print them
    assert_eq!(Refusal::UnplacedFrame.key(), "unplacedFrame");
    assert!(Refusal::UnplacedFrame.note().contains("not known"));
    // the origins that may be unknown convert as before, and an unplaced one has no origin to take
    assert_eq!((Place::from(None), Place::from(Some([1, 2]))), (Place::Unstated, Place::At([1, 2])));
    assert_eq!((Place::Unplaced.origin(), Place::Unstated.origin(), Place::At([1, 2]).origin()), (None, None, Some([1, 2])));
    assert_eq!(Place::from_parts(Some([1, 2]), true), Place::Unplaced);
    assert_eq!(Place::from_parts(Some([1, 2]), false), Place::At([1, 2]));
    assert_eq!(Place::from_parts(None, false), Place::Unstated);

    // the readers: a body with a map that has a place, and one with an old map without
    let body = "unplaced-body";
    let here = Some([688, 0]);
    for k in 0..3 {
        assert!(learn(body, "Nikon", "Z 7", [96, 64], here, shot(9000 + k, k as i64 * 20, 0.01, 100), &[hot(9, 9)]).is_taken());
    }
    assert_eq!(fixes_for_photo(body, &z7(here)).len(), 1);
    assert_eq!(fixes_for_photo_checked(body, &unplaced("Z 7", [96, 64])), Err(Refusal::UnplacedFrame));
    assert!(fixes_for_photo(body, &unplaced("Z 7", [96, 64])).is_empty());
    assert_eq!(
        fixes_for_photo_checked(body, &PhotoSensor { cpp: 3, ..unplaced("Z 7", [96, 64]) }),
        Err(Refusal::ThreeSamples),
        "three samples first"
    );
    // the writers refuse, and say it, and change nothing
    let before = get(body).unwrap();
    let outcome = learn_pixels_from(body, &unplaced("Z 7", [96, 64]), || shot(9100, 600, 0.01, 100), &[hot(9, 9)], false);
    assert_eq!(outcome, PixelOutcome::Refused(Refusal::UnplacedFrame));
    assert_eq!(get(body).unwrap(), before, "an unplaced photo added nothing");
    let df = dark_frame("Z 7", [96, 64]);
    let err = learn_dark_frame(body, &unplaced("Z 7", [96, 64]), &df).unwrap_err();
    assert_eq!(err.refusal(), Some(Refusal::UnplacedFrame));
    assert!(err.to_string().contains("not known"), "{err}");
    assert_eq!(get(body).unwrap(), before);
    let dust = update(body, "", "Z 7", [96, 64], Half::Dust, Place::Unplaced, |m| m.dust_photos += 1);
    assert_eq!(dust.unwrap_err().refusal(), Some(Refusal::UnplacedFrame));
    assert_eq!(get(body).unwrap(), before);
    // ... and make no map for a body that has none (nothing is counted, nothing exists to be counted into)
    let fresh = "unplaced-fresh-body";
    assert_eq!(
        learn_pixels_from(fresh, &unplaced("Z 7", [96, 64]), || shot(9200, 0, 0.01, 100), &[hot(9, 9)], false),
        PixelOutcome::Refused(Refusal::UnplacedFrame)
    );
    assert!(learn_dark_frame(fresh, &unplaced("Z 7", [96, 64]), &df).is_err());
    assert!(update(fresh, "", "Z 7", [96, 64], Half::Dust, Place::Unplaced, |_| ()).is_err());
    assert!(get(fresh).is_none(), "no empty map was made for a photo nobody can place");
    clear(body, true, true).unwrap();
}
