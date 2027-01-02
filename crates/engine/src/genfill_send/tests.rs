//! The gate (only the person's press sends), and what a run sends.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::testing::{self, set_up, wanted};
use super::{NEEDS_PRESS, PLAN_TTL, Wanted, WantedJob, send_by_user, set_key_by_user};
use crate::Session;
use lcc_genfill::cloud::mock::{MockServer, mean_filler, pixel_sum};

const KEY: &str = "test-genfill-key-0123456789";

fn temp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lc-genfill-gate-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A demo session wired to a mock service, with `areas` Generate spots and no key yet.
fn session(tag: &str, areas: usize) -> (Session, MockServer, PathBuf) {
    let dir = temp(tag);
    let mock = MockServer::start(0, Some(KEY), mean_filler()).unwrap();
    let mut s = Session::with_demo();
    s.genfill.keys = crate::genfill::key_store(Some(dir.join("genfill-keys.json")));
    s.genfill.mock = Some(mock.base.clone());
    for i in 0..areas {
        let at = 0.25 + 0.2 * i as f64;
        s.execute("spot.add", &json!({"mode": "generate", "points": [[at, at]], "size": 0.03})).unwrap();
    }
    (s, mock, dir)
}

/// The active photo's fills with requests on record.
fn on_record(s: &Session) -> usize {
    s.genfill_on_record(s.active().unwrap()).len()
}

fn posts(mock: &MockServer) -> usize {
    mock.seen().iter().filter(|x| x.method == "POST").count()
}

fn generate(s: &mut Session, p: Value) -> Result<Value, String> {
    testing::generate(s, p)
}

/// Plan `p` and leave it waiting for its press.
fn plan(s: &mut Session, p: Value) -> String {
    let w = wanted(s, &p);
    s.genfill_plan_start(w).unwrap();
    s.genfill_plan_poll().unwrap().unwrap();
    s.genfill_plan_view().unwrap().id
}

/// Poll the run until `done` says so.
fn poll_until(s: &mut Session, what: &str, mut done: impl FnMut(&mut Session) -> bool) {
    let started = Instant::now();
    while !done(s) {
        assert!(started.elapsed() < Duration::from_secs(60), "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn no_command_sends_accepts_terms_or_saves_a_key() {
    let (mut s, mock, dir) = session("commands", 1);
    set_key_by_user(&mut s, "openai", Some(KEY)).unwrap();
    let refused = |s: &mut Session, id: &str, p: Value| s.execute(id, &p).unwrap_err().to_string();
    for accepted in [false, true] {
        if accepted {
            s.genfill_consent("openai", true).unwrap();
        }
        for p in [json!({}), json!({"provider": "openai"}), json!({"provider": "openai", "confirm": true, "all": true})] {
            let e = refused(&mut s, "spot.generate", p.clone());
            assert!(e.contains(NEEDS_PRESS), "{p}: {e}");
        }
        assert_eq!(s.genfill.consented("openai"), accepted);
    }
    s.genfill_consent("openai", false).unwrap();
    let e = refused(&mut s, "genfill.consent", json!({"provider": "openai", "accept": true}));
    assert!(e.contains("in the app"), "{e}");
    assert!(!s.genfill.consented("openai"));
    for p in [json!({"provider": "openai", "key": "another-key-000000000"}), json!({"provider": "openai", "key": ""})] {
        let e = refused(&mut s, "genfill.setKey", p);
        assert!(e.contains("in Settings"), "{e}");
    }
    assert_eq!(s.execute("genfill.providers", &json!({})).unwrap()["providers"][1]["keyHint"], "6789");
    s.execute("crop.set", &json!({"rect": [-0.25, 0.0, 1.0, 1.0]})).unwrap_or_default();
    s.execute("crop.extend", &json!({"on": true})).unwrap();
    s.execute("crop.set", &json!({"rect": [-0.25, 0.0, 1.0, 1.0]})).unwrap();
    let e = refused(&mut s, "crop.fillEdges", json!({"mode": "generative", "provider": "openai"}));
    assert!(e.contains(NEEDS_PRESS), "{e}");
    assert!(s.edge_fill.job.is_none() && s.genfill.job.is_none());
    assert_eq!(posts(&mock), 0, "{:?}", mock.seen());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_plan_is_sent_once_and_only_as_it_was_shown() {
    let (mut s, mock, dir) = session("stale", 1);
    set_key_by_user(&mut s, "openai", Some(KEY)).unwrap();
    let refused = |s: &mut Session, id: &str, why: &str| {
        let e = send_by_user(s, id).unwrap_err();
        assert!(e.contains(why), "{why}: {e}");
        assert!(!s.genfill.consented("openai"), "a refused press accepts nothing");
    };
    // another id
    plan(&mut s, json!({}));
    refused(&mut s, "0000", "not waiting");
    // the photo changed since
    let id = plan(&mut s, json!({}));
    s.execute("spot.update", &json!({"index": 0, "move": [0.1, 0.0]})).unwrap();
    refused(&mut s, &id, "the photo changed");
    // the key changed since
    let id = plan(&mut s, json!({}));
    set_key_by_user(&mut s, "openai", Some("another-key-000000000")).unwrap();
    refused(&mut s, &id, "the API key changed");
    set_key_by_user(&mut s, "openai", Some(KEY)).unwrap();
    // another library since
    let id = plan(&mut s, json!({}));
    s.library_generation += 1;
    refused(&mut s, &id, "the photo changed");
    // dropped
    let id = plan(&mut s, json!({}));
    s.genfill_plan_drop();
    refused(&mut s, &id, "not waiting");
    assert_eq!(posts(&mock), 0);
    // as shown: sent, and not a second time
    let id = plan(&mut s, json!({}));
    send_by_user(&mut s, &id).unwrap();
    assert!(send_by_user(&mut s, &id).is_err());
    assert_eq!(posts(&mock), 1);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_plan_lasts_a_quarter_of_an_hour() {
    let made = web_time::Instant::now();
    assert!(!super::native::expired(made, made));
    assert!(!super::native::expired(made, made + PLAN_TTL - Duration::from_millis(1)));
    assert!(super::native::expired(made, made + PLAN_TTL));
    // (a clock read before the plan was made is not "expired")
    assert!(!super::native::expired(made + Duration::from_secs(1), made));
    assert_eq!(PLAN_TTL, Duration::from_secs(900));
}

#[test]
fn one_send_takes_at_most_sixteen_requests() {
    use lcc_genfill::cloud::{Intent, Provider};
    let mut t = super::native::Tally::new();
    for _ in 0..4 {
        assert!(t.add(Provider::Bfl, Intent::Erase, (1024, 1024), 4));
    }
    assert!(!t.add(Provider::Bfl, Intent::Erase, (1024, 1024), 1), "the 17th request");
    assert!(!t.add(Provider::Bfl, Intent::Erase, (1024, 1024), 1), "nothing is added once an area was left out");
    assert_eq!((t.totals.requests, t.totals.areas, t.totals.left_out), (16, 4, 2));
    // the model on this computer has no limit: nothing is paid for
    let mut t = super::native::Tally::new();
    for _ in 0..17 {
        assert!(t.add(Provider::Local, Intent::Erase, (512, 512), 1));
    }
    assert_eq!((t.totals.areas, t.totals.left_out), (17, 0));
}

#[test]
fn every_area_is_in_the_plan_and_its_price() {
    let (mut s, mock, dir) = session("totals", 2);
    set_key_by_user(&mut s, "bfl", Some(KEY)).unwrap();
    let index = s.active_spot.unwrap();
    plan(&mut s, json!({"provider": "bfl", "index": index}));
    let one = s.genfill_plan_view().unwrap();
    plan(&mut s, json!({"provider": "bfl", "index": index, "all": true}));
    let two = s.genfill_plan_view().unwrap();
    assert_eq!((one.totals.areas, one.totals.requests, one.pictures), (1, 1, 1), "{one:?}");
    assert_eq!((two.totals.areas, two.totals.requests, two.pictures), (2, 2, 2), "{two:?}");
    assert!(two.totals.cents.unwrap() > one.totals.cents.unwrap(), "{:?} {:?}", two.totals, one.totals);
    assert_eq!(posts(&mock), 0, "planning sends nothing");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn what_is_posted_is_what_the_plan_shows() {
    let (mut s, mock, dir) = session("pictures", 0);
    set_key_by_user(&mut s, "openai", Some(KEY)).unwrap();
    s.execute("crop.extend", &json!({"on": true})).unwrap();
    s.execute("crop.set", &json!({"rect": [-0.25, 0.0, 1.0, 1.0]})).unwrap();
    let photo = s.active().unwrap();
    let edges = super::Wanted { photo, job: super::WantedJob::Edges, provider: "openai".into(), prompt: String::new(), fill: false, variations: 1 };
    s.genfill_plan_start(edges).unwrap();
    s.genfill_plan_poll().unwrap().unwrap();
    let view = s.genfill_plan_view().unwrap();
    assert!(view.edges && view.pictures == 1, "{view:?}");
    let shown = {
        let (w, h, rgb, mask) = s.genfill_plan_picture(0).unwrap();
        ((w, h), pixel_sum(rgb, mask))
    };
    assert!(mock.seen().is_empty(), "nothing is sent before the press");
    send_by_user(&mut s, &view.id).unwrap();
    let sent = mock.seen().into_iter().find(|x| x.method == "POST").unwrap();
    assert_eq!((sent.image.unwrap(), sent.sum.unwrap()), shown);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_service_without_a_key_is_not_swapped_for_another() {
    let (mut s, mock, dir) = session("swap", 1);
    set_up(&mut s, "openai", KEY);
    let e = generate(&mut s, json!({"provider": "bfl"})).unwrap_err();
    assert!(e.contains("API key"), "{e}");
    assert_eq!(posts(&mock), 0);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn after_cancel_nothing_more_is_sent() {
    let (mut s, mock, dir) = session("cancel", 3);
    set_up(&mut s, "bfl", KEY);
    s.genfill.background = true;
    let photo = s.active().unwrap();
    generate(&mut s, json!({"provider": "bfl", "all": true})).unwrap();
    poll_until(&mut s, "never sent", |s| {
        assert!(s.genfill_poll().is_none());
        posts(&mock) == 1
    });
    assert!(s.genfill_cancel());
    let mut out = None;
    poll_until(&mut s, "never finished", |s| {
        out = s.genfill_poll();
        out.is_some()
    });
    assert_eq!(posts(&mock), 1);
    // what was sent is still used, and the rest can be tried again
    let filled = s.develop_of(photo).unwrap().spots.iter().filter(|x| x.shown_gen().is_some()).count();
    assert_eq!(filled, 1, "{out:?}");
    let retry = s.genfill_retry().expect("two areas were not sent");
    assert!(matches!(&retry.job, super::WantedJob::Areas(a) if a.len() == 2), "{retry:?}");
    assert_eq!(posts(&mock), 1, "asking what to try again sends nothing");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_refused_key_stops_the_run() {
    let (mut s, mock, dir) = session("bad-key", 3);
    set_up(&mut s, "bfl", "wrong-key-0000000000");
    let e = generate(&mut s, json!({"provider": "bfl", "all": true})).unwrap_err();
    assert!(e.contains("refused"), "{e}");
    assert_eq!(posts(&mock), 1, "{e}");
    let retry = s.genfill_retry().unwrap();
    assert!(matches!(&retry.job, super::WantedJob::Areas(a) if a.len() == 3), "{retry:?}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_change_to_the_photo_stops_what_was_not_sent_yet() {
    let (mut s, mock, dir) = session("changed", 2);
    set_up(&mut s, "bfl", KEY);
    s.genfill.background = true;
    generate(&mut s, json!({"provider": "bfl", "all": true})).unwrap();
    poll_until(&mut s, "never sent", |s| {
        assert!(s.genfill_poll().is_none());
        posts(&mock) == 1
    });
    s.execute("crop.set", &json!({"rect": [0.1, 0.1, 0.9, 0.9]})).unwrap();
    let mut out = None;
    poll_until(&mut s, "never finished", |s| {
        out = s.genfill_poll();
        out.is_some()
    });
    assert_eq!(posts(&mock), 1);
    assert!(format!("{out:?}").contains("the photo changed"), "{out:?}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn an_area_given_a_fill_during_the_run_is_not_sent_on_top_of_it() {
    let (mut s, mock, dir) = session("filled-mid-run", 2);
    set_up(&mut s, "bfl", KEY);
    s.genfill.background = true;
    generate(&mut s, json!({"provider": "bfl", "all": true})).unwrap();
    until_it_asks_again(&mut s, &mock);
    // the active area (the last added) goes first; the one still to come is given a fill (as restoring a saved one does)
    let photo = s.active().unwrap();
    let mut d = (*s.develop_of(photo).unwrap()).clone();
    let stroke = d.spots[0].stroke_key();
    d.spots[0].generated = Some(lcc_develop::GenFill { id: "0123456789abcdef".into(), variants: 1, stroke, ..Default::default() });
    s.set_develop(photo, d, "test").unwrap();
    let out = finish(&mut s);
    assert_eq!(posts(&mock), 1, "{out:?}");
    assert!(format!("{out:?}").contains("given a fill meanwhile"), "{out:?}");
    assert_eq!(s.develop_of(photo).unwrap().spots[0].generated.as_ref().unwrap().id, "0123456789abcdef");
    // and Retry does not offer to buy it on top of that fill
    assert!(s.genfill_retry().is_none(), "{:?}", s.genfill_retry().map(|w| w.job));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn showing_an_earlier_result_during_generate_again_does_not_stop_it() {
    let (mut s, mock, dir) = session("again", 1);
    set_up(&mut s, "bfl", KEY);
    generate(&mut s, json!({"provider": "bfl"})).unwrap();
    generate(&mut s, json!({"provider": "bfl"})).unwrap();
    s.genfill.background = true;
    generate(&mut s, json!({"provider": "bfl", "variations": 2})).unwrap();
    poll_until(&mut s, "never sent", |s| {
        assert!(s.genfill_poll().is_none());
        posts(&mock) == 3
    });
    poll_until(&mut s, "never asked again", |s| super::native::asking(s.genfill.job.as_ref().unwrap()));
    s.execute("spot.variation", &json!({"delta": -1})).unwrap();
    let out = finish(&mut s);
    assert_eq!(posts(&mock), 4, "{out:?}");
    assert_eq!(out.unwrap().fill.variants, 2);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn taking_back_consent_or_changing_the_key_cancels_the_fill_that_service_is_making() {
    use std::sync::atomic::Ordering;
    let (mut s, _mock, dir) = session("edge-consent", 0);
    let photo = s.active().unwrap();
    let running = |s: &mut Session, to| crate::expand::running_for_test(s, photo, to);
    let c = running(&mut s, Some("openai"));
    s.genfill_consent("openai", true).unwrap();
    assert!(!c.load(Ordering::Relaxed), "giving consent stops nothing");
    s.genfill_consent("bfl", false).unwrap();
    set_key_by_user(&mut s, "bfl", Some(KEY)).unwrap();
    assert!(!c.load(Ordering::Relaxed), "another service's consent and key are not this one's");
    s.genfill_consent("openai", false).unwrap();
    assert!(c.load(Ordering::Relaxed));
    let c = running(&mut s, Some("openai"));
    set_key_by_user(&mut s, "openai", Some(KEY)).unwrap();
    assert!(c.load(Ordering::Relaxed));
    // the fill made on this computer sends nothing
    let c = running(&mut s, None);
    s.genfill_consent("openai", false).unwrap();
    set_key_by_user(&mut s, "openai", None).unwrap();
    assert!(!c.load(Ordering::Relaxed));
    // turning the model on this computer off stops it, and nothing that a service is making
    let sending = running(&mut s, Some("openai"));
    s.genfill_consent("local", false).unwrap();
    assert!(!sending.load(Ordering::Relaxed));
    let c = running(&mut s, None);
    s.genfill_consent("local", false).unwrap();
    assert!(c.load(Ordering::Relaxed));
    // and an area being filled, on this computer only
    let asked = || Wanted { photo, job: WantedJob::Edges, provider: String::new(), prompt: String::new(), fill: false, variations: 1 };
    let sending = super::native::running_for_test(&mut s, photo, "openai", asked());
    s.genfill_consent("local", false).unwrap();
    assert!(!sending.load(Ordering::Relaxed));
    let local = super::native::running_for_test(&mut s, photo, "local", asked());
    s.genfill_consent("local", false).unwrap();
    assert!(local.load(Ordering::Relaxed));
    let _ = std::fs::remove_dir_all(dir);
}

/// A request on record is as old as the record says: a service that no longer knows an old one ends it, and a recent
/// one stays to be fetched.
#[test]
fn a_request_the_service_does_not_know_is_judged_by_its_record_s_age() {
    for (age, said, left) in [(60, "stays on record", 1), (2 * 60 * 60, "no longer has", 0)] {
        let (mut s, mock, dir) = session("record-age", 2);
        set_up(&mut s, "bfl", KEY);
        mock.drop_next("/v1/get_result", 3);
        generate(&mut s, json!({"provider": "bfl"})).unwrap_err();
        let records = s.genfill_dir(s.active().unwrap()).join("requests");
        let record = std::fs::read_dir(&records).unwrap().flatten().map(|e| e.path()).find(|p| p.to_string_lossy().ends_with("-0.json")).unwrap();
        let mut on_disk: Value = serde_json::from_slice(&std::fs::read(&record).unwrap()).unwrap();
        on_disk["time"] = json!(on_disk["time"].as_u64().unwrap() - age);
        std::fs::write(&record, serde_json::to_vec(&on_disk).unwrap()).unwrap();
        mock.end_next("Task not found");
        let e = generate(&mut s, json!({"provider": "bfl"})).unwrap_err();
        assert!(e.contains(said), "{age}: {e}");
        assert_eq!((posts(&mock), s.genfill_on_record(s.active().unwrap()).iter().filter(|f| f.fetchable).count()), (1, left), "{age}");
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Poll a background run to its end.
fn finish(s: &mut Session) -> Result<crate::genfill::Generated, String> {
    let mut out = None;
    poll_until(s, "never finished", |s| {
        out = s.genfill_poll();
        out.is_some()
    });
    out.unwrap()
}

/// Poll until the first request has gone, then wait, without answering, for the run to ask for its second.
fn until_it_asks_again(s: &mut Session, mock: &MockServer) {
    poll_until(s, "never sent", |s| {
        assert!(s.genfill_poll().is_none());
        posts(mock) == 1
    });
    poll_until(s, "never asked again", |s| super::native::asking(s.genfill.job.as_ref().unwrap()));
}

#[test]
fn cancel_while_the_run_waits_to_send_sends_nothing() {
    let (mut s, mock, dir) = session("cancel-asking", 3);
    set_up(&mut s, "bfl", KEY);
    s.genfill.background = true;
    generate(&mut s, json!({"provider": "bfl", "all": true})).unwrap();
    until_it_asks_again(&mut s, &mock);
    assert!(s.genfill_cancel());
    let out = finish(&mut s);
    assert_eq!(posts(&mock), 1, "{out:?}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_result_still_owed_for_part_of_an_area_is_fetched_not_bought_again() {
    let (mut s, mock, dir) = session("partial", 1);
    set_up(&mut s, "bfl", KEY);
    s.genfill.background = true;
    let photo = s.active().unwrap();
    generate(&mut s, json!({"provider": "bfl", "variations": 3})).unwrap();
    until_it_asks_again(&mut s, &mock);
    // the second request is accepted, and its picture does not arrive (every try of it)
    mock.drop_next("/mock/sample/", 3);
    let e = finish(&mut s).unwrap_err();
    assert!(e.contains("without paying again"), "{e}");
    assert_eq!(posts(&mock), 2, "{e}");
    let filled = |s: &Session| s.develop_of(photo).unwrap().spots[0].generated.clone().unwrap();
    assert_eq!(filled(&s).variants, 1);
    let first = filled(&s).id;
    let retry = s.genfill_retry().expect("one picture is still at the service");
    // what was paid for is fetched also when the terms have to be accepted again (or were withdrawn)
    s.genfill_consent("bfl", false).unwrap();
    testing::send(&mut s, retry).unwrap();
    let out = finish(&mut s).unwrap();
    assert_eq!(posts(&mock), 2, "fetched: nothing is posted");
    assert!(out.warnings.iter().any(|w| w.contains("2 of the 3")), "the third was never asked for: {:?}", out.warnings);
    let fill = filled(&s);
    assert_eq!((fill.id, fill.variants, fill.earlier.len()), (first, 2, 0), "one generation");
    assert_eq!(on_record(&s), 0);
    let _ = std::fs::remove_dir_all(dir);
}

/// Each area that did not arrive is kept for itself: a later one takes no earlier one's place.
#[test]
fn two_areas_that_did_not_arrive_are_both_fetched_later() {
    let (mut s, mock, dir) = session("two-owed", 2);
    set_up(&mut s, "bfl", KEY);
    let photo = s.active().unwrap();
    for index in [0, 1] {
        mock.drop_next("/v1/get_result", 3);
        let e = generate(&mut s, json!({"provider": "bfl", "index": index})).unwrap_err();
        assert!(e.contains("without paying again"), "{e}");
    }
    assert_eq!(posts(&mock), 2);
    for index in [0, 1] {
        generate(&mut s, json!({"provider": "bfl", "index": index})).unwrap();
    }
    assert_eq!(posts(&mock), 2, "both fetched, neither bought again");
    assert!(s.develop_of(photo).unwrap().spots.iter().all(|x| x.generated.is_some()));
    assert_eq!(on_record(&s), 0);
    let _ = std::fs::remove_dir_all(dir);
}

/// A demo session whose crop reaches past the photo, ready for Fill Edges with `provider`.
fn edges(tag: &str, provider: &str) -> (Session, MockServer, PathBuf) {
    let (mut s, mock, dir) = session(tag, 0);
    set_up(&mut s, provider, KEY);
    extend_crop(&mut s, 0.1);
    (s, mock, dir)
}

fn extend_crop(s: &mut Session, past: f64) {
    let photo = s.active().unwrap();
    let mut d = (*s.develop_of(photo).unwrap()).clone();
    d.crop.extend = true;
    d.crop.geometry = lcc_geom::CropGeometry { rect: lcc_geom::Rect::new(-past, 0.0, 1.0 + 2.0 * past, 1.0), angle: 0.0 };
    s.set_develop(photo, d, "test").unwrap();
}

#[test]
fn fill_edges_that_did_not_arrive_is_fetched_not_bought_again() {
    let (mut s, mock, dir) = edges("edge-owed", "bfl");
    let photo = s.active().unwrap();
    mock.drop_next("/v1/get_result", 3);
    let e = testing::fill_edges(&mut s, "bfl", "").unwrap_err();
    assert!(e.contains("without paying again"), "{e}");
    assert_eq!(posts(&mock), 1);
    testing::fill_edges(&mut s, "bfl", "").unwrap();
    assert_eq!(posts(&mock), 1, "fetched, not bought again");
    assert!(s.develop_of(photo).unwrap().edge_fill.is_some());
    assert_eq!(on_record(&s), 0);
    let _ = std::fs::remove_dir_all(dir);
}

/// What was paid for is had first, even when the crop has grown since; only the next press sends again.
#[test]
fn a_waiting_fill_edges_is_fetched_before_anything_new_is_sent() {
    let (mut s, mock, dir) = edges("edge-recrop", "bfl");
    mock.drop_next("/v1/get_result", 3);
    testing::fill_edges(&mut s, "bfl", "").unwrap_err();
    extend_crop(&mut s, 0.2);
    testing::fill_edges(&mut s, "bfl", "").unwrap();
    assert_eq!(posts(&mock), 1);
    testing::fill_edges(&mut s, "bfl", "").unwrap();
    assert_eq!(posts(&mock), 2);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_job_the_service_gave_up_on_is_not_kept() {
    for status in ["Content Moderated", "Request Moderated", "Error", "Failed"] {
        let (mut s, mock, dir) = session("ended", 1);
        set_up(&mut s, "bfl", KEY);
        mock.end_next(status);
        let e = generate(&mut s, json!({"provider": "bfl"})).unwrap_err();
        assert!(!e.contains("without paying again"), "{status}: {e}");
        generate(&mut s, json!({"provider": "bfl"})).unwrap();
        assert_eq!(posts(&mock), 2, "{status}: sent anew");
        let _ = std::fs::remove_dir_all(dir);

        let (mut s, mock, dir) = edges("edge-ended", "bfl");
        mock.end_next(status);
        let e = testing::fill_edges(&mut s, "bfl", "").unwrap_err();
        assert!(!e.contains("without paying again"), "{status}: {e}");
        testing::fill_edges(&mut s, "bfl", "").unwrap();
        assert_eq!(posts(&mock), 2, "{status}: sent anew");
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[test]
fn a_fal_request_that_completed_with_an_error_is_not_kept() {
    let (mut s, mock, dir) = session("fal-ended", 1);
    set_up(&mut s, "fal", KEY);
    mock.end_next("runner crashed");
    let e = generate(&mut s, json!({"provider": "fal"})).unwrap_err();
    assert!(e.contains("runner crashed") && !e.contains("without paying again"), "{e}");
    generate(&mut s, json!({"provider": "fal"})).unwrap();
    assert_eq!(posts(&mock), 2);
    let _ = std::fs::remove_dir_all(dir);
}

/// One filtered picture of a batch takes none of the others with it (the first and last place too).
#[test]
fn a_fal_result_that_is_refused_for_good_is_not_kept() {
    let (mut s, mock, dir) = session("fal-refused", 1);
    set_up(&mut s, "fal", KEY);
    mock.refuse_result_next(422);
    let e = generate(&mut s, json!({"provider": "fal"})).unwrap_err();
    assert!(!e.contains("without paying again"), "{e}");
    generate(&mut s, json!({"provider": "fal"})).unwrap();
    assert_eq!(posts(&mock), 2);
    let _ = std::fs::remove_dir_all(dir);
}

/// Corrected for the lens since, the stroke is on other pixels of the file: what was made for the old ones is not put there.
#[test]
fn a_kept_area_is_not_fetched_for_another_frame() {
    let (mut s, mock, dir) = session("reframed", 1);
    set_up(&mut s, "bfl", KEY);
    let photo = s.active().unwrap();
    mock.drop_next("/v1/get_result", 3);
    generate(&mut s, json!({"provider": "bfl"})).unwrap_err();
    let mut d = (*s.develop_of(photo).unwrap()).clone();
    d.optics.distortion = 40.0;
    s.set_develop(photo, d, "test").unwrap();
    generate(&mut s, json!({"provider": "bfl"})).unwrap();
    assert_eq!(posts(&mock), 2);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn what_is_owed_outlives_opening_another_catalog() {
    let (mut s, mock, dir) = session("switched", 1);
    set_up(&mut s, "bfl", KEY);
    s.genfill.background = true;
    mock.drop_next("/v1/get_result", 3);
    generate(&mut s, json!({"provider": "bfl"})).unwrap();
    poll_until(&mut s, "never sent", |s| {
        assert!(s.genfill_poll().is_none());
        posts(&mock) == 1
    });
    s.library_generation += 1;
    finish(&mut s).unwrap_err();
    s.genfill.background = false;
    generate(&mut s, json!({"provider": "bfl"})).unwrap();
    assert_eq!(posts(&mock), 1, "fetched, not bought again");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_filtered_picture_leaves_the_rest_of_its_batch() {
    for place in [0, 1, 3] {
        let (mut s, mock, dir) = session("flag", 1);
        set_up(&mut s, "fal", KEY);
        mock.flag(&[place]);
        let out = generate(&mut s, json!({"provider": "fal", "mode": "fill", "prompt": "grass", "variations": 4})).unwrap();
        assert_eq!(out["generated"]["variants"], 3, "{out}");
        assert!(out["warnings"].to_string().contains("1 of 4 pictures"), "{out}");
        assert!(s.genfill_retry().is_none() && on_record(&s) == 0, "there is nothing left to fetch");
        assert_eq!(posts(&mock), 1);
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[test]
fn a_batch_filtered_whole_is_not_kept() {
    let (mut s, mock, dir) = session("flag-all", 1);
    set_up(&mut s, "fal", KEY);
    mock.flag(&[0, 1]);
    let p = json!({"provider": "fal", "mode": "fill", "prompt": "grass", "variations": 2});
    let e = generate(&mut s, p.clone()).unwrap_err();
    assert!(e.contains("2 of 2 pictures") && !e.contains("without paying again"), "{e}");
    mock.flag(&[]);
    generate(&mut s, p).unwrap();
    assert_eq!(posts(&mock), 2);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn an_unreadable_picture_of_a_batch_is_fetched_again_and_the_rest_kept() {
    let (mut s, mock, dir) = session("spoiled", 1);
    set_up(&mut s, "fal", KEY);
    s.genfill.background = true;
    let photo = s.active().unwrap();
    mock.spoil_once(2);
    generate(&mut s, json!({"provider": "fal", "mode": "fill", "prompt": "grass", "variations": 4})).unwrap();
    let e = finish(&mut s).unwrap_err();
    assert!(e.contains("without paying again"), "{e}");
    let filled = |s: &Session| s.develop_of(photo).unwrap().spots[0].generated.clone().unwrap();
    assert_eq!(filled(&s).variants, 3);
    let first = filled(&s).id;
    let retry = s.genfill_retry().expect("the area is short of what was asked");
    testing::send(&mut s, retry).unwrap();
    finish(&mut s).unwrap();
    assert_eq!((posts(&mock), filled(&s).variants), (1, 4));
    assert_eq!(filled(&s).id, first, "one generation, now whole");
    assert_eq!(on_record(&s), 0);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn an_unreadable_picture_from_openai_leaves_the_ones_after_it() {
    let (mut s, mock, dir) = session("spoiled-openai", 1);
    set_up(&mut s, "openai", KEY);
    mock.spoil_once(0);
    let out = generate(&mut s, json!({"variations": 3})).unwrap();
    assert_eq!(out["generated"]["variants"], 2, "{out}");
    assert_eq!(posts(&mock), 1);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_run_over_many_areas_finishes_in_the_app_and_says_what_it_left() {
    let (mut s, mock, dir) = session("many", 0);
    set_up(&mut s, "bfl", KEY);
    for i in 0..5 {
        let at = 0.15 + 0.17 * i as f64;
        s.execute("spot.add", &json!({"mode": "generate", "points": [[at, at]], "size": 0.02})).unwrap();
    }
    s.genfill.background = true;
    let photo = s.active().unwrap();
    generate(&mut s, json!({"provider": "bfl", "all": true, "variations": 4})).unwrap();
    let g = finish(&mut s).unwrap();
    assert_eq!(posts(&mock), 16, "{:?}", g.warnings);
    assert_eq!(s.develop_of(photo).unwrap().spots.iter().filter(|x| x.shown_gen().is_some()).count(), 4);
    let first = g.warnings.first().unwrap();
    assert!(first.contains("1 area more to send"), "what was left is the line a toast shows: {:?}", g.warnings);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn an_area_that_cannot_be_planned_is_named_when_the_run_ends() {
    let (mut s, mock, dir) = session("skipped", 1);
    set_up(&mut s, "bfl", KEY);
    s.execute("spot.add", &json!({"mode": "generate", "points": [[0.02, 0.02], [0.98, 0.98]], "size": 0.5})).unwrap();
    s.execute("spot.select", &json!({"index": 0})).unwrap();
    let out = generate(&mut s, json!({"provider": "bfl", "all": true})).unwrap();
    assert_eq!(posts(&mock), 1);
    assert!(out["warnings"][0].as_str().unwrap().starts_with("left out: "), "{out}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn retry_is_for_the_photo_in_front_and_not_for_an_area_filled_since() {
    let (mut s, mock, dir) = session("retry", 3);
    set_up(&mut s, "bfl", "wrong-key-0000000000");
    generate(&mut s, json!({"provider": "bfl", "all": true})).unwrap_err();
    let photo = s.active().unwrap();
    let areas = |s: &Session| match s.genfill_retry().map(|r| r.job) {
        Some(super::WantedJob::Areas(a)) => a.len(),
        _ => 0,
    };
    assert_eq!(areas(&s), 3);
    let other = s.catalog.photos().map(|p| p.id).find(|id| *id != photo).unwrap();
    s.execute("library.select", &json!({"ids": [other.0]})).unwrap();
    assert_eq!(areas(&s), 0, "not while another photo is in front");
    s.execute("library.select", &json!({"ids": [photo.0]})).unwrap();
    assert_eq!(areas(&s), 3);
    // one is given a fill (as restoring a saved one does)
    let mut d = (*s.develop_of(photo).unwrap()).clone();
    let stroke = d.spots[1].stroke_key();
    d.spots[1].generated = Some(lcc_develop::GenFill { id: "0123456789abcdef".into(), variants: 1, stroke, ..Default::default() });
    s.set_develop(photo, d, "test").unwrap();
    assert_eq!(areas(&s), 2);
    assert_eq!(posts(&mock), 1);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_finished_run_is_read_before_the_next_one_starts() {
    let (mut s, mock, dir) = session("unread", 1);
    set_up(&mut s, "openai", KEY);
    s.genfill.background = true;
    generate(&mut s, json!({})).unwrap();
    poll_until(&mut s, "never finished", |s| {
        s.genfill_answer_waiting();
        !s.genfill.running()
    });
    assert!(generate(&mut s, json!({})).unwrap_err().contains("still being put"));
    assert_eq!(posts(&mock), 1);
    finish(&mut s).unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

/// A generation with one request accepted and its result not fetched: `(id, the records folder)`.
fn owed(s: &mut Session, mock: &MockServer) -> (String, PathBuf) {
    mock.drop_next("/v1/get_result", 3);
    generate(s, json!({"provider": "bfl"})).unwrap_err();
    let photo = s.active().unwrap();
    let id = s.genfill_on_record(photo)[0].id.clone();
    (id, s.genfill_dir(photo).join("requests"))
}

fn edit_json(path: &Path, change: impl FnOnce(&mut Value)) {
    let mut v: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    change(&mut v);
    std::fs::write(path, serde_json::to_vec(&v).unwrap()).unwrap();
}

#[test]
fn a_waiting_result_is_listed_fetched_by_command_and_gone_from_the_list() {
    let (mut s, mock, dir) = session("listed", 1);
    set_up(&mut s, "bfl", KEY);
    let (id, records) = owed(&mut s, &mock);
    let list = s.execute("genfill.records", &json!({})).unwrap();
    assert_eq!((list["records"][0]["id"].as_str(), &list["records"][0]["fetchable"]), (Some(id.as_str()), &json!(true)), "{list}");
    assert_eq!(list["records"][0]["keyHint"], "6789");
    assert!(!list.to_string().contains(KEY));
    for f in std::fs::read_dir(&records).unwrap() {
        let bytes = std::fs::read(f.unwrap().path()).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains(KEY), "the key is never written down");
    }
    // another account's key does not ask for it
    set_key_by_user(&mut s, "bfl", Some("another-key-000000000")).unwrap();
    let asked = mock.seen().len();
    let e = s.execute("genfill.fetch", &json!({})).unwrap_err().to_string();
    assert!(e.contains("key ending 6789"), "{e}");
    assert_eq!(mock.seen().len(), asked);
    set_key_by_user(&mut s, "bfl", Some(KEY)).unwrap();
    s.execute("genfill.fetch", &json!({})).unwrap();
    assert_eq!((posts(&mock), on_record(&s)), (1, 0));
    assert!(std::fs::read_dir(&records).unwrap().next().is_none(), "nothing is left behind");
    assert!(s.execute("genfill.fetch", &json!({})).is_err());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn only_dismiss_throws_a_waiting_result_away() {
    let (mut s, mock, dir) = session("dismissed", 1);
    set_up(&mut s, "bfl", KEY);
    let (id, records) = owed(&mut s, &mock);
    let photo = s.active().unwrap();
    for bad in ["", "../../x", "0123456789abcdef"] {
        super::dismiss_by_user(&mut s, photo, bad).unwrap();
    }
    assert_eq!(on_record(&s), 1);
    super::dismiss_by_user(&mut s, photo, &id).unwrap();
    assert_eq!(on_record(&s), 0);
    assert!(std::fs::read_dir(&records).unwrap().next().is_none());
    generate(&mut s, json!({"provider": "bfl"})).unwrap();
    assert_eq!(posts(&mock), 2);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_result_lands_where_it_was_cut_whatever_the_feather_is_now() {
    let (mut s, mock, dir) = session("feather", 1);
    set_up(&mut s, "bfl", KEY);
    let photo = s.active().unwrap();
    owed(&mut s, &mock);
    let mut d = (*s.develop_of(photo).unwrap()).clone();
    d.spots[0].feather = 100.0;
    s.set_develop(photo, d, "test").unwrap();
    generate(&mut s, json!({"provider": "bfl"})).unwrap();
    assert_eq!((posts(&mock), on_record(&s)), (1, 0));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_picture_of_another_size_is_kept_and_applied_only_when_asked() {
    let (mut s, mock, dir) = session("sized", 1);
    set_up(&mut s, "bfl", KEY);
    let photo = s.active().unwrap();
    let (id, records) = owed(&mut s, &mock);
    let plan: Value = serde_json::from_slice(&std::fs::read(records.join(format!("{id}.plan.json"))).unwrap()).unwrap();
    let (w, h) = (plan["sent"][0].as_u64().unwrap() as usize, plan["sent"][1].as_u64().unwrap() as usize);
    let short = lcc_genfill::cloud::util::png_encode(w - 1, h, 3, &vec![90; (w - 1) * h * 3]).unwrap();
    std::fs::write(records.join(format!("{id}-0.0.img")), short).unwrap();
    edit_json(&records.join(format!("{id}-0.json")), |r| {
        r["state"] = json!("received");
        r["billed"] = json!("yes");
    });
    let e = s.execute("genfill.applyRecord", &json!({"id": id})).unwrap_err().to_string();
    assert!(e.contains(&format!("{}×{h}", w - 1)) && e.contains("Apply resized"), "{e}");
    assert!(s.develop_of(photo).unwrap().spots[0].generated.is_none());
    assert_eq!(on_record(&s), 1, "kept");
    s.execute("genfill.applyRecord", &json!({"id": id, "resize": true})).unwrap();
    assert!(s.develop_of(photo).unwrap().spots[0].generated.is_some());
    assert_eq!((posts(&mock), on_record(&s)), (1, 0));
    let _ = std::fs::remove_dir_all(dir);
}

/// A library can come from someone else: whatever its records say, no key goes anywhere but the service, nothing is
/// sized by an unchecked number and nothing panics.
#[test]
fn records_are_not_trusted() {
    let (mut s, mock, dir) = session("hostile", 1);
    set_up(&mut s, "bfl", KEY);
    let photo = s.active().unwrap();
    let elsewhere = MockServer::start(0, None, mean_filler()).unwrap();
    // an address that is not the service's
    let (id, records) = owed(&mut s, &mock);
    edit_json(&records.join(format!("{id}-0.json")), |r| r["addresses"] = json!({"polling": format!("{}/v1/get_result?id=x", elsewhere.base)}));
    let e = s.execute("genfill.fetch", &json!({})).unwrap_err().to_string();
    assert!(e.contains("unexpected address"), "{e}");
    assert!(elsewhere.seen().is_empty(), "{:?}", elsewhere.seen());
    super::dismiss_by_user(&mut s, photo, &id).unwrap();
    // numbers that would size huge buffers, and reference data that is not what the plan says
    type Damage = fn(&Path, &str);
    let damage: [Damage; 6] = [
        |r, id| edit_json(&r.join(format!("{id}.plan.json")), |p| p["kind"]["area"]["plan"]["rect"] = json!([0, 0, u32::MAX, u32::MAX])),
        |r, id| edit_json(&r.join(format!("{id}.plan.json")), |p| p["kind"]["area"]["plan"]["tile"]["pad"] = json!([u64::MAX, 0, 0, 0])),
        |r, id| edit_json(&r.join(format!("{id}.plan.json")), |p| p["kind"]["area"]["gain"] = json!(0)),
        |r, id| std::fs::write(r.join(format!("{id}.ref")), [0x78, 0x01, 1, 2, 3]).unwrap(),
        |r, id| std::fs::write(r.join(format!("{id}.ref")), miniz_oxide::deflate::compress_to_vec_zlib(&vec![0; 1 << 24], 1)).unwrap(),
        |r, id| std::fs::write(r.join(format!("{id}.plan.json")), b"{\"version\":1,").unwrap(),
    ];
    for (n, spoil) in damage.iter().enumerate() {
        let (id, records) = owed(&mut s, &mock);
        spoil(&records, &id);
        let e = s.execute("genfill.fetch", &json!({})).unwrap_err().to_string();
        assert!(s.develop_of(photo).unwrap().spots[0].generated.is_none(), "{n}: {e}");
        assert_eq!(on_record(&s), 1, "{n}: still listed");
        super::dismiss_by_user(&mut s, photo, &id).unwrap();
        assert_eq!(on_record(&s), 0, "{n}");
    }
    // stray and oversize files
    let (_, records) = owed(&mut s, &mock);
    for name in ["x", "0123456789abcdef", "0123456789abcdef-99.json", "ééééééééé.plan.json", "0123456789abcdef-0.9999999999.img"] {
        std::fs::write(records.join(name), b"{}").unwrap();
    }
    std::fs::write(records.join("fedcba9876543210-0.json"), vec![b' '; 1 << 20]).unwrap();
    let list = s.genfill_on_record(photo);
    assert_eq!(list.len(), 2, "{list:?}");
    assert!(list.iter().any(|r| r.maybe_billed && !r.fetchable), "a state that cannot be read may have been billed: {list:?}");
    let _ = std::fs::remove_dir_all(dir);
}

/// A request that got no result and may have been billed is not sent again without the person being told.
#[test]
fn a_request_that_may_have_been_billed_says_so_before_it_is_sent_again() {
    let (mut s, mock, dir) = session("maybe", 1);
    set_up(&mut s, "openai", KEY);
    mock.drop_next("/v1/images/edits", 1);
    generate(&mut s, json!({})).unwrap_err();
    plan(&mut s, json!({}));
    let view = s.genfill_plan_view().unwrap();
    assert_eq!((view.open, view.maybe_billed), (1, 1), "{view:?}");
    assert_eq!(posts(&mock), 1);
    send_by_user(&mut s, &view.id).unwrap();
    assert_eq!((posts(&mock), on_record(&s)), (2, 0));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_fill_that_cannot_be_read_stops_the_next_upload() {
    let (mut s, mock, dir) = session("unreadable-fill", 2);
    set_up(&mut s, "openai", KEY);
    let photo = s.active().unwrap();
    generate(&mut s, json!({"index": 0})).unwrap();
    for f in std::fs::read_dir(s.genfill_dir(photo)).unwrap().map(|f| f.unwrap().path()) {
        if f.extension().is_some_and(|x| x == "lcpatch") {
            std::fs::remove_file(&f).unwrap();
            s.genfill.cache.forget(&f);
        }
    }
    let e = generate(&mut s, json!({"index": 1})).unwrap_err();
    assert!(e.contains("Nothing was sent"), "{e}");
    assert_eq!(posts(&mock), 1);
    // its own is made again from the photo
    generate(&mut s, json!({"index": 0})).unwrap();
    assert_eq!(posts(&mock), 2);
    let _ = std::fs::remove_dir_all(dir);
}

/// A picture that cannot be written or read is still paid for: nothing is thrown away, and it is had later.
#[test]
fn a_picture_that_cannot_be_saved_leaves_its_request_to_be_had_again() {
    use lcc_genfill::cloud::Journal;
    let (mut s, mock, dir) = session("unsaved", 1);
    set_up(&mut s, "openai", KEY);
    let photo = s.active().unwrap();
    // (a request with no reply, to stand for one whose reply arrived)
    mock.drop_next("/v1/images/edits", 1);
    generate(&mut s, json!({})).unwrap_err();
    let id = s.genfill_on_record(photo)[0].id.clone();
    let records = s.genfill_dir(photo).join("requests");
    let plan: Value = serde_json::from_slice(&std::fs::read(records.join(format!("{id}.plan.json"))).unwrap()).unwrap();
    let (w, h) = (plan["sent"][0].as_u64().unwrap() as usize, plan["sent"][1].as_u64().unwrap() as usize);
    let png = lcc_genfill::cloud::util::png_encode(w, h, 3, &vec![90; w * h * 3]).unwrap();
    // (as it is while the request is out)
    edit_json(&records.join(format!("{id}-0.json")), |r| r["state"] = json!("sending"));
    // something is in the way of the picture's file
    let picture = records.join(format!("{id}-0.0.img"));
    std::fs::create_dir(&picture).unwrap();
    let writer = crate::genfill_records::Writer::new(&s.genfill_dir(photo), &id, 1);
    writer.picture(0, 0, &png);
    writer.received(0);
    assert!(writer.broken().is_some());
    let state = || serde_json::from_slice::<Value>(&std::fs::read(records.join(format!("{id}-0.json"))).unwrap()).unwrap()["state"].clone();
    assert_eq!(state(), "sending", "not received: not all of it is here");
    // the reply is here: it is not a lost request, and it is not thrown away
    let reply = json!({"data": [{"b64_json": lcc_genfill::cloud::util::b64_encode(&png)}]});
    std::fs::write(records.join(format!("{id}-0.reply")), serde_json::to_vec(&reply).unwrap()).unwrap();
    assert!(!s.genfill_on_record(photo)[0].maybe_billed);
    let e = s.execute("genfill.applyRecord", &json!({"id": id})).unwrap_err().to_string();
    assert!(e.contains("could not be read"), "{e}");
    assert_eq!(on_record(&s), 1);
    std::fs::remove_dir(&picture).unwrap();
    let list = s.genfill_on_record(photo);
    assert!(list[0].ready && !list[0].maybe_billed, "the reply alone can be applied: {list:?}");
    s.execute("genfill.applyRecord", &json!({"id": id})).unwrap();
    assert!(s.develop_of(photo).unwrap().spots[0].generated.is_some());
    assert_eq!((posts(&mock), on_record(&s)), (1, 0));
    let _ = std::fs::remove_dir_all(dir);
}

/// A request whose reply is on disk, as after the app stopped before its pictures were saved: `(id, records folder,
/// the asked picture)`.
fn replied(s: &mut Session, mock: &MockServer, more: &[String]) -> (String, PathBuf) {
    mock.drop_next("/v1/images/edits", 1);
    generate(s, json!({})).unwrap_err();
    let photo = s.active().unwrap();
    let id = s.genfill_on_record(photo)[0].id.clone();
    let records = s.genfill_dir(photo).join("requests");
    let plan: Value = serde_json::from_slice(&std::fs::read(records.join(format!("{id}.plan.json"))).unwrap()).unwrap();
    let (w, h) = (plan["sent"][0].as_u64().unwrap() as usize, plan["sent"][1].as_u64().unwrap() as usize);
    let png = lcc_genfill::cloud::util::png_encode(w, h, 3, &vec![90; w * h * 3]).unwrap();
    let mut data = vec![lcc_genfill::cloud::util::b64_encode(&png)];
    data.extend_from_slice(more);
    let data: Vec<Value> = data.into_iter().map(|b| json!({"b64_json": b})).collect();
    std::fs::write(records.join(format!("{id}-0.reply")), serde_json::to_vec(&json!({"data": data})).unwrap()).unwrap();
    edit_json(&records.join(format!("{id}-0.json")), |r| {
        r["state"] = json!("sending");
        r["asked"] = json!(data.len());
    });
    (id, records)
}

#[test]
fn a_reply_not_wholly_saved_stays_for_the_rest_of_its_pictures() {
    let (mut s, mock, dir) = session("half-saved", 1);
    set_up(&mut s, "openai", KEY);
    // the second picture is one that cannot be saved
    let (id, records) = replied(&mut s, &mock, &[lcc_genfill::cloud::util::b64_encode(&vec![0; (64 << 20) + 1])]);
    let e = s.execute("genfill.applyRecord", &json!({"id": id})).unwrap_err().to_string();
    assert!(e.contains("could not all be saved"), "{e}");
    assert!(s.develop_of(s.active().unwrap()).unwrap().spots[0].generated.is_some(), "what was saved is on the photo");
    assert_eq!(on_record(&s), 1);
    assert!(records.join(format!("{id}-0.reply")).exists());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_reply_with_no_picture_is_a_request_that_may_have_been_billed() {
    let (mut s, mock, dir) = session("empty-reply", 1);
    set_up(&mut s, "openai", KEY);
    let (id, records) = replied(&mut s, &mock, &[]);
    std::fs::write(records.join(format!("{id}-0.reply")), b"{\"data\": []}").unwrap();
    s.execute("genfill.applyRecord", &json!({"id": id})).unwrap_err();
    let list = s.genfill_on_record(s.active().unwrap());
    assert!(list.len() == 1 && list[0].maybe_billed && !list[0].ready && !list[0].fetchable, "{list:?}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn bytes_that_are_no_picture_are_set_aside_not_deleted() {
    let (mut s, mock, dir) = session("set-aside", 1);
    set_up(&mut s, "bfl", KEY);
    let (id, records) = owed(&mut s, &mock);
    std::fs::write(records.join(format!("{id}-0.0.img")), b"not a picture").unwrap();
    edit_json(&records.join(format!("{id}-0.json")), |r| r["state"] = json!("received"));
    s.execute("genfill.applyRecord", &json!({"id": id})).unwrap_err();
    assert_eq!(std::fs::read(records.join(format!("{id}-0.0.bad"))).unwrap(), b"not a picture");
    let list = s.genfill_on_record(s.active().unwrap());
    assert!(list.len() == 1 && list[0].maybe_billed && !list[0].ready, "{list:?}");
    let _ = std::fs::remove_dir_all(dir);
}

/// The warning that a request may have been billed goes only when its replacement has left.
#[test]
fn a_send_that_never_leaves_keeps_the_warning() {
    let (mut s, mock, dir) = session("still-warned", 1);
    set_up(&mut s, "openai", KEY);
    mock.drop_next("/v1/images/edits", 1);
    generate(&mut s, json!({})).unwrap_err();
    // refused for its key: certainly not billed, and no replacement
    set_key_by_user(&mut s, "openai", Some("another-key-000000000")).unwrap();
    generate(&mut s, json!({})).unwrap_err();
    assert_eq!(on_record(&s), 1);
    set_key_by_user(&mut s, "openai", Some(KEY)).unwrap();
    plan(&mut s, json!({}));
    let view = s.genfill_plan_view().unwrap();
    assert_eq!(view.maybe_billed, 1, "{view:?}");
    send_by_user(&mut s, &view.id).unwrap();
    assert_eq!(on_record(&s), 0);
    let _ = std::fs::remove_dir_all(dir);
}

/// A result that cannot be fetched does not hold up the area for good: the next press asks to send, saying so.
#[test]
fn a_fetch_that_got_nothing_does_not_block_the_next_press() {
    let (mut s, mock, dir) = session("stuck", 1);
    set_up(&mut s, "bfl", KEY);
    let elsewhere = MockServer::start(0, None, mean_filler()).unwrap();
    let (id, records) = owed(&mut s, &mock);
    edit_json(&records.join(format!("{id}-0.json")), |r| r["addresses"] = json!({"polling": format!("{}/v1/get_result?id=x", elsewhere.base)}));
    let e = generate(&mut s, json!({"provider": "bfl"})).unwrap_err();
    assert_eq!(posts(&mock), 1, "the press fetched, and sent nothing");
    assert!(e.contains("asks first") && !e.contains("without paying again"), "{e}");
    plan(&mut s, json!({"provider": "bfl"}));
    let view = s.genfill_plan_view().unwrap();
    assert_eq!(view.maybe_billed, 1, "{view:?}");
    send_by_user(&mut s, &view.id).unwrap();
    assert_eq!(posts(&mock), 2);
    assert_eq!(on_record(&s), 1, "the old one is still there to be fetched by hand");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_fill_edges_record_stays_until_the_fill_is_on_the_photo() {
    let (mut s, mock, dir) = edges("edge-unlanded", "bfl");
    let photo = s.active().unwrap();
    s.genfill.background = true;
    testing::fill_edges(&mut s, "bfl", "").unwrap();
    poll_until(&mut s, "never made", |s| !s.edge_fill.running());
    // another library is opened before the fill is put on the photo
    s.library_generation += 1;
    assert!(s.edge_fill_poll().unwrap().is_err());
    assert!(s.develop_of(photo).unwrap().edge_fill.is_none());
    assert_eq!(on_record(&s), 1);
    s.library_generation -= 1;
    s.genfill.background = false;
    testing::fill_edges(&mut s, "bfl", "").unwrap();
    assert_eq!((posts(&mock), on_record(&s)), (1, 0));
    assert!(s.develop_of(photo).unwrap().edge_fill.is_some());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn fill_edges_of_a_photo_on_its_side_takes_the_reply() {
    let (mut s, mock, dir) = session("edge-turned", 0);
    set_up(&mut s, "openai", KEY);
    let photo = s.active().unwrap();
    let mut d = (*s.develop_of(photo).unwrap()).clone();
    d.orientation = lcc_geom::Orientation::Rotate90;
    s.set_develop(photo, d, "test").unwrap();
    // (wide enough that a picture with its sides swapped is not the size asked for)
    extend_crop(&mut s, 0.7);
    s.genfill.background = true;
    testing::fill_edges(&mut s, "openai", "").unwrap();
    poll_until(&mut s, "never made", |s| !s.edge_fill.running());
    // another library is opened before the fill is put on the photo: the next press takes the saved picture
    s.library_generation += 1;
    assert!(s.edge_fill_poll().unwrap().is_err());
    s.library_generation -= 1;
    s.genfill.background = false;
    testing::fill_edges(&mut s, "openai", "").unwrap();
    assert!(s.develop_of(photo).unwrap().edge_fill.is_some());
    assert_eq!((posts(&mock), on_record(&s)), (1, 0));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_plan_too_large_to_read_back_is_not_started() {
    let (mut s, mock, dir) = session("too-large", 1);
    set_up(&mut s, "bfl", KEY);
    let (id, records) = owed(&mut s, &mock);
    let bytes = std::fs::read(records.join(format!("{id}.plan.json"))).unwrap();
    let mut sent: crate::genfill_records::Sent = serde_json::from_slice(&bytes).unwrap();
    sent.id = "0123456789abcdef".into();
    sent.prompt = "x".repeat(17 << 20);
    let e = crate::genfill_records::start(records.parent().unwrap(), &sent, &[]).unwrap_err();
    assert!(e.contains("too detailed"), "{e}");
    assert!(!records.join("0123456789abcdef.plan.json").exists());
    let _ = std::fs::remove_dir_all(dir);
}

/// Every Rust source file under `dir`.
fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let path = e.path();
        if path.is_dir() {
            if path.file_name().is_some_and(|n| n != "target") {
                sources(&path, out);
            }
        } else if path.extension().is_some_and(|x| x == "rs") {
            out.push(path);
        }
    }
}

/// The gate holds only while these have no other callers. A new one is a way to spend money, upload a photo, accept
/// terms or change a key without the person: put it through a plan and their press, or their own button, instead.
#[test]
fn the_post_and_the_press_have_no_other_callers() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    let mut files = Vec::new();
    sources(&root.join("crates"), &mut files);
    sources(&root.join("apps"), &mut files);
    assert!(files.len() > 100, "the sources were not found under {}", root.display());
    let calls = |name: &str, allowed: &[&[&str]]| {
        for f in &files {
            let Ok(text) = std::fs::read(f) else { continue };
            let text = String::from_utf8_lossy(&text);
            if !text.contains(&format!("{name}(")) {
                continue;
            }
            let ok = allowed.iter().any(|parts| {
                let tail: PathBuf = parts.iter().collect();
                f.ancestors().any(|a| a.ends_with(&tail))
            });
            assert!(ok, "{name} is called from {}", f.display());
        }
    };
    calls("post_generation", &[&["crates", "genfill"], &["crates", "engine", "src", "genfill_send"], &["genfill_send", "native.rs"]]);
    calls(
        "send_by_user",
        &[
            &["crates", "engine", "src", "genfill_send"],
            &["genfill_send.rs"],
            &["engine", "src", "tests_genfill.rs"],
            &["ui-egui", "src", "panels", "genfill.rs"],
            &["ui-egui", "src", "panels", "genfill_send.rs"],
            &["engine", "examples", "genfill_check.rs"],
        ],
    );
    calls("dismiss_by_user", &[&["genfill_send.rs"], &["crates", "engine", "src", "genfill_send"], &["ui-egui", "src", "panels", "genfill.rs"]]);
    calls(
        "set_key_by_user",
        &[
            &["crates", "engine", "src", "genfill_send"],
            &["genfill_send.rs"],
            &["engine", "src", "tests_genfill.rs"],
            &["engine", "src", "tests_expand.rs"],
            &["engine", "src", "tests_source_key.rs"],
            &["ui-egui", "src", "panels", "genfill.rs"],
            &["ui-egui", "src", "tests_genfill_send.rs"],
            &["ui-egui", "src", "tests_genfill_retired.rs"],
            &["engine", "examples", "genfill_check.rs"],
        ],
    );
    // (the command refuses `accept: true` for a service: `no_command_sends_accepts_terms_or_saves_a_key`)
    calls(
        "genfill_consent",
        &[
            &["crates", "engine", "src"],
            &["ui-egui", "src", "panels", "genfill.rs"],
            &["ui-egui", "src", "tests_genfill_send.rs"],
            &["ui-egui", "src", "tests_genfill_retired.rs"],
        ],
    );
}
