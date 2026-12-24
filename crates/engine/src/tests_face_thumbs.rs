//! `faces.buildThumbnails`: the library's face tiles built ahead of the People view (issue #1691) —
//! one tile per named and unnamed face, none for the ignored ones, the edge kept on the step the
//! People view's tiles ask for, the on-disk face index loaded before computing keys (issue #2294),
//! larger cached tiles reused for smaller edges, and the tiles found in the cache on a run again.

use serde_json::json;

use crate::Session;
use crate::tests_face_recognize::{region, set_regions, temp, two_photos};

#[test]
fn building_makes_a_tile_of_every_face_shown_in_people_and_none_of_the_ignored_ones() {
    let d = temp("face-thumbs");
    let mut s = Session::with_demo();
    let (a, b) = two_photos(&s);
    set_regions(&mut s, a, vec![region(0.1, Some("Ann")), region(0.5, None)]);
    // an ignored face is left out of People, so its tile is never asked for
    let mut ignored = region(0.6, Some("Ann"));
    ignored.kind = lcc_meta::RegionKind::IgnoredFace;
    set_regions(&mut s, b, vec![region(0.3, Some("Ann")), ignored]);
    // `edge` lands on the 16 px step the tiles are rendered at
    let r = s.execute("faces.buildThumbnails", &json!({"wait": true, "edge": 100})).unwrap();
    assert_eq!(r["edge"], 112, "{r}");
    assert_eq!((r["done"].clone(), r["failed"].clone()), (json!(true), json!(0)), "{r}");
    // a's two faces and b's one; the ignored face is not built
    assert_eq!((r["total"].clone(), r["built"].clone()), (json!(3), json!(3)), "{r}");
    assert_eq!((r["rendered"].clone(), r["cached"].clone(), r["reused"].clone()), (json!(3), json!(0), json!(0)), "{r}");
    assert!(r["lanes"].as_u64().is_some_and(|n| n >= 1), "{r}");
    // every tile built is in the cache under the key the People view asks for
    for (id, x) in [(a, 0.1), (a, 0.5), (b, 0.3)] {
        let job = s.face_job(id, region(x, None).rect, 112).unwrap();
        let (cache, key) = job.cache.expect("a face tile job caches its picture").asking();
        assert!(cache.get(key).is_some(), "photo {}'s tile is cached", id.0);
    }
    // a run again: the tiles are found in the cache, and nothing fails or re-renders
    let again = s.execute("faces.buildThumbnails", &json!({"wait": true, "edge": 100})).unwrap();
    assert_eq!((again["total"].clone(), again["built"].clone(), again["failed"].clone()), (json!(3), json!(3), json!(0)), "{again}");
    assert_eq!((again["cached"].clone(), again["rendered"].clone(), again["reused"].clone()), (json!(3), json!(0), json!(0)), "{again}");
    let _ = std::fs::remove_dir_all(&d);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn build_loads_on_disk_face_index_so_cli_and_ui_share_cache_keys() {
    use lcc_geom::Rect;

    let d = temp("face-thumbs-index");
    let lib = d.join("lib");
    let models = d.join("models");
    let raw_rect = Rect { x0: 0.10, y0: 0.20, x1: 0.45, y1: 0.65 };
    let view_rect = Rect { x0: 0.15, y0: 0.25, x1: 0.38, y1: 0.58 };
    let photo_id = {
        let mut s = Session::new().with_fs();
        s.face_models_dir = Some(models.clone());
        s.open_library(&lib, true).unwrap();
        let (a, _) = two_photos(&s);
        let mut r = region(0.1, Some("Ann"));
        r.rect = raw_rect;
        set_regions(&mut s, a, vec![r]);
        let model = d.join("tiny8.onnx");
        std::fs::write(&model, lcc_faces::synthetic::tiny_embedder_model(8)).unwrap();
        let installed = s.execute("faces.models.install", &json!({"path": model.to_string_lossy(), "acknowledged": true, "enable": true})).unwrap();
        let id = installed["installed"]["id"].as_str().unwrap().to_string();
        s.execute("faces.models.select", &json!({"id": id})).unwrap();
        s.execute("faces.index", &json!({"budgetMs": 0})).unwrap();
        let dim = s.faces.index.dim;
        assert!(dim > 0, "face index should be initialized for the selected model");
        s.faces.index.insert_with_view(a.0, &raw_rect, vec![0.25; dim], &view_rect);
        s.faces.index.save().unwrap();
        s.close_library().unwrap();
        a
    };

    // Fresh session (matching CLI or UI before opening People): index starts empty.
    {
        let mut s2 = Session::new().with_fs();
        s2.face_models_dir = Some(models.clone());
        s2.open_library(&lib, false).unwrap();
        assert_eq!(s2.faces.index.len(), 0);
        let r = s2.execute("faces.buildThumbnails", &json!({"wait": true, "edge": 240})).unwrap();
        assert_eq!(r["indexEntries"], 1, "{r}");
        assert_eq!(
            (
                r["total"].clone(),
                r["built"].clone(),
                r["rendered"].clone(),
                r["cached"].clone(),
                r["reused"].clone(),
                r["failed"].clone(),
                r["edge"].clone()
            ),
            (json!(1), json!(1), json!(1), json!(0), json!(0), json!(0), json!(240)),
            "{r}"
        );
        let view_job = s2.face_job(photo_id, view_rect, 240).unwrap();
        let (cache, view_key) = view_job.cache.expect("face tile job has a cache key").asking();
        assert!(cache.dims(view_key).is_some(), "cached under detector view box key");
        let raw_job = s2.face_job(photo_id, raw_rect, 240).unwrap();
        let (_, raw_key) = raw_job.cache.expect("face tile job has a cache key").asking();
        assert_ne!(view_key, raw_key);
        assert!(cache.dims(raw_key).is_none(), "not cached under raw region box key");
        s2.close_library().unwrap();
    }

    // Third fresh session reuses the tile built by the second session.
    let mut s3 = Session::new().with_fs();
    s3.face_models_dir = Some(models);
    s3.open_library(&lib, false).unwrap();
    let again = s3.execute("faces.buildThumbnails", &json!({"wait": true, "edge": 240})).unwrap();
    assert_eq!(
        (
            again["indexEntries"].clone(),
            again["total"].clone(),
            again["cached"].clone(),
            again["rendered"].clone(),
            again["reused"].clone(),
            again["failed"].clone()
        ),
        (json!(1), json!(1), json!(1), json!(0), json!(0), json!(0)),
        "{again}"
    );
    s3.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn smaller_edge_reuses_larger_cached_face_tile() {
    let mut s = Session::with_demo();
    let (a, b) = two_photos(&s);
    set_regions(&mut s, a, vec![region(0.1, Some("Ann")), region(0.5, None)]);
    set_regions(&mut s, b, vec![region(0.3, Some("Ann"))]);

    let first = s.execute("faces.buildThumbnails", &json!({"wait": true, "edge": 256})).unwrap();
    assert_eq!((first["rendered"].clone(), first["cached"].clone(), first["reused"].clone()), (json!(3), json!(0), json!(0)), "{first}");

    // Shrinking 256 -> 240 reuses the cached 256 px tiles without re-rendering.
    let smaller = s.execute("faces.buildThumbnails", &json!({"wait": true, "edge": 240})).unwrap();
    assert_eq!(
        (smaller["built"].clone(), smaller["reused"].clone(), smaller["rendered"].clone(), smaller["cached"].clone(), smaller["failed"].clone()),
        (json!(3), json!(3), json!(0), json!(0), json!(0)),
        "{smaller}"
    );

    // Running the smaller face job serves a 240x240 image downscaled from the 256 px cache entry
    // without writing a duplicate 240 px entry.
    let job = s.face_job(a, region(0.1, None).rect, 240).unwrap();
    let (cache, key_240) = job.cache.as_ref().expect("face tile job has a cache key").asking();
    let res = job.run();
    let img = res.rendered.expect("smaller face tile should succeed").image;
    assert_eq!((img.width, img.height), (240, 240));
    assert!(cache.dims(key_240).is_none(), "reused tile should not duplicate a 240 px entry");

    // Asking for a larger size than cached must render afresh.
    let larger = s.execute("faces.buildThumbnails", &json!({"wait": true, "edge": 320})).unwrap();
    assert_eq!((larger["rendered"].clone(), larger["reused"].clone(), larger["cached"].clone()), (json!(3), json!(0), json!(0)), "{larger}");
}

/// Enough tiles that a background run is in the middle of its work for a moment.
fn many_faces(s: &mut Session) {
    let (a, b) = two_photos(s);
    for id in [a, b] {
        let regions: Vec<_> = (0..48).map(|i| region(0.01 * i as f64, Some("Ann"))).collect();
        set_regions(s, id, regions);
    }
}

#[test]
fn a_run_started_in_the_background_reports_itself_and_finishes() {
    let mut s = Session::with_demo();
    many_faces(&mut s);
    // nothing is running yet
    let st = s.execute("faces.buildThumbnails", &json!({"status": true})).unwrap();
    assert_eq!((st["active"].clone(), st["done"].clone()), (json!(false), json!(false)), "{st}");
    let r = s.execute("faces.buildThumbnails", &json!({"edge": 256, "lanes": 4})).unwrap();
    assert_eq!(r["total"], 96, "{r}");
    // while it works, another start is refused
    let st = s.execute("faces.buildThumbnails", &json!({"status": true})).unwrap();
    if st["done"] == false {
        assert!(s.execute("faces.buildThumbnails", &json!({})).is_err(), "a run in progress is not started again");
    }
    // and it finishes, reporting what it did
    for _ in 0..1200 {
        let st = s.execute("faces.buildThumbnails", &json!({"status": true})).unwrap();
        if st["done"] == true {
            assert_eq!(
                (st["total"].clone(), st["failed"].clone(), st["cancelled"].clone(), st["edge"].clone()),
                (json!(96), json!(0), json!(false), json!(256)),
                "{st}"
            );
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("the background run did not finish in six seconds");
}

#[test]
fn cancelling_stops_a_run_and_its_status_says_so() {
    let mut s = Session::with_demo();
    many_faces(&mut s);
    let r = s.execute("faces.buildThumbnails", &json!({"edge": 256, "lanes": 4})).unwrap();
    assert_eq!(r["total"], 96, "{r}");
    // the run may already be finished (it is only tiles); the cancel answers either way, and it is
    // over soon, with the run's own answer available afterwards
    let _ = s.execute("faces.buildThumbnails", &json!({"cancel": true})).unwrap();
    for _ in 0..1200 {
        let st = s.execute("faces.buildThumbnails", &json!({"status": true})).unwrap();
        if st["done"] == true {
            assert_eq!(st["cancelled"], true, "{st}");
            assert_eq!(st["total"], 96, "{st}");
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("the cancelled run did not finish in six seconds");
}
