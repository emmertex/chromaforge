//! `faces.buildThumbnails`: the library's face tiles built ahead of the People view (issue #1691) —
//! one tile per named and unnamed face, none for the ignored ones, the edge kept on the step the
//! People view's tiles ask for, and the tiles found in the cache on a run again.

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
    assert!(r["lanes"].as_u64().is_some_and(|n| n >= 1), "{r}");
    // every tile built is in the cache under the key the People view asks for
    for (id, x) in [(a, 0.1), (a, 0.5), (b, 0.3)] {
        let job = s.face_job(id, region(x, None).rect, 112).unwrap();
        let (cache, key) = job.cache.expect("a face tile job caches its picture");
        assert!(cache.get(key).is_some(), "photo {}'s tile is cached", id.0);
    }
    // a run again: the tiles are found in the cache, and nothing fails
    let again = s.execute("faces.buildThumbnails", &json!({"wait": true, "edge": 100})).unwrap();
    assert_eq!((again["total"].clone(), again["failed"].clone()), (json!(3), json!(0)), "{again}");
    let _ = std::fs::remove_dir_all(&d);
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
