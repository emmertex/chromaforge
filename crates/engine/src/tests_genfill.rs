//! Generative fill end to end against the local mock provider (never the internet): consent and
//! keys, Generate, the patch file, renders that show it under later white balance and exposure
//! edits, variations, a missing patch file, the activity row, and `spot.fromMask`.

use std::sync::Arc;

use serde_json::{Value, json};

use crate::Session;
use lcc_genfill::cloud::mock::{Filler, MockServer, mean_filler};

const KEY: &str = "test-genfill-key-0123456789";

fn temp(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("lc-genfill-test-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A demo session wired to a mock provider with `filler`, keys in `dir`.
fn session(dir: &std::path::Path, filler: Filler) -> (Session, MockServer) {
    let mock = MockServer::start(0, Some(KEY), filler).unwrap();
    let mut s = Session::with_demo();
    s.genfill.keys = crate::genfill::key_store(Some(dir.join("genfill-keys.json")));
    s.genfill.mock = Some(mock.base.clone());
    (s, mock)
}

/// The rendered sRGB pixel at normalized `(x, y)` of the active photo (uncropped, 400 px).
fn pixel(s: &mut Session, x: f64, y: f64) -> [u8; 4] {
    let id = s.active().unwrap();
    let img = s.render_job(id, 400, 400, false, false).unwrap().run().rendered.unwrap().image;
    let (px, py) = ((x * img.width as f64) as usize, (y * img.height as f64) as usize);
    img.data[py * img.width + px]
}

/// The mean rendered colour of the photo in a ring around (0.5, 0.5), clear of the patch a small spot there makes.
fn ring_mean(s: &mut Session) -> [f32; 3] {
    let id = s.active().unwrap();
    let img = s.render_job(id, 400, 400, false, false).unwrap().run().rendered.unwrap().image;
    let (cx, cy) = (img.width as f32 / 2.0, img.height as f32 / 2.0);
    let (mut sum, mut n) = ([0.0f32; 3], 0.0f32);
    for y in 0..img.height {
        for x in 0..img.width {
            let r = ((x as f32 - cx).powi(2) + (y as f32 - cy).powi(2)).sqrt() / img.width as f32;
            if (0.05..0.10).contains(&r)
                && let Some(p) = img.data.get(y * img.width + x)
            {
                for c in 0..3 {
                    sum[c] += f32::from(p[c]);
                }
                n += 1.0;
            }
        }
    }
    sum.map(|v| v / n.max(1.0))
}

/// A filler that paints the hole a strong blue, so the patch is easy to find in a render.
fn blue() -> Filler {
    Arc::new(|w, h, rgb, mask, var| {
        let mut out = rgb.to_vec();
        for i in 0..w * h {
            if mask[i] >= 128 {
                out[i * 3..i * 3 + 3].copy_from_slice(&[60, 80 + var as u8 * 25, 120]);
            }
        }
        out
    })
}

#[test]
fn a_send_needs_a_key_and_the_press_and_never_shows_the_key() {
    let dir = temp("consent");
    let (mut s, mock) = session(&dir, mean_filler());
    s.execute("spot.add", &json!({"mode": "generate", "points": [[0.5, 0.5]], "size": 0.03})).unwrap();
    let e = crate::genfill_send::testing::generate(&mut s, json!({"provider": "openai"})).unwrap_err();
    assert!(e.contains("API key"), "{e}");
    crate::genfill_send::set_key_by_user(&mut s, "openai", Some(KEY)).unwrap();
    let listing = s.execute("genfill.providers", &json!({})).unwrap();
    assert!(!listing.to_string().contains(KEY), "the key is never returned: {listing}");
    let local = listing["providers"].as_array().unwrap().iter().find(|p| p["local"] == true).unwrap();
    assert_eq!(local["configured"], false);
    assert_eq!(local["consented"], false);
    assert!(s.genfill.credentials(lcc_genfill::cloud::Provider::Local).is_err());
    let openai = listing["providers"].as_array().unwrap().iter().find(|p| p["id"] == "openai").unwrap().clone();
    assert_eq!(
        (openai["consented"].clone(), openai["keySource"].clone(), openai["keyHint"].clone()),
        (json!(false), json!("settings"), json!("6789"))
    );
    // planning sends nothing and accepts nothing
    let wanted = crate::genfill_send::testing::wanted(&s, &json!({"provider": "openai"}));
    s.genfill_plan_start(wanted).unwrap();
    s.genfill_plan_poll().unwrap().unwrap();
    let view = s.genfill_plan_view().unwrap();
    assert_eq!(view.key_hint, "6789");
    assert!(!format!("{view:?}").contains(KEY), "{view:?}");
    assert!(mock.seen().is_empty() && !s.genfill.consented("openai"));
    // the press accepts the terms and sends
    crate::genfill_send::send_by_user(&mut s, &view.id).unwrap();
    assert!(s.genfill.consented("openai"));
    assert_eq!(posts(&mock), 1);
    // nothing of it is journaled (the key stays out of every log)
    assert!(!s.journal.iter().any(|(_, p)| p.to_string().contains(KEY)));
    // a key the provider refuses: an error without the key in it
    crate::genfill_send::set_key_by_user(&mut s, "openai", Some("wrong-key-0000000000")).unwrap();
    s.execute("spot.add", &json!({"mode": "generate", "points": [[0.2, 0.2]], "size": 0.03})).unwrap();
    let e = crate::genfill_send::testing::generate(&mut s, json!({"provider": "openai"})).unwrap_err();
    assert!(e.contains("refused") && !e.contains("wrong-key-0000000000"), "{e}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_generated_patch_renders_under_later_white_balance_and_exposure() {
    let dir = temp("render");
    let (mut s, mock) = session(&dir, blue());
    crate::genfill_send::set_key_by_user(&mut s, "bfl", Some(KEY)).unwrap();
    s.genfill_consent("bfl", true).unwrap();
    s.execute("spot.add", &json!({"mode": "generate", "points": [[0.5, 0.5]], "size": 0.04})).unwrap();
    let before = pixel(&mut s, 0.5, 0.5);
    let plan = s.execute("genfill.plan", &json!({"provider": "bfl", "variations": 2})).unwrap();
    assert_eq!((plan["requests"].as_u64(), plan["soft"].as_bool()), (Some(2), Some(false)), "{plan}");
    let r = crate::genfill_send::testing::generate(&mut s, json!({"provider": "bfl", "variations": 2})).unwrap();
    assert_eq!(r["generated"]["variants"], 2, "{r}");
    let id = s.active().unwrap();
    let sp = s.develop_of(id).unwrap().spots[0].clone();
    let g = sp.shown_gen().expect("the spot shows its patch").clone();
    assert!(s.genfill_dir(id).join(g.file_name(0)).is_file() && s.genfill_dir(id).join(g.file_name(1)).is_file());
    // the crop sent was the native-size context crop, not the whole photo
    let sent = mock.seen().into_iter().find(|x| x.method == "POST" && x.path.starts_with("/v1/")).unwrap();
    let (pw, ph) = (s.catalog.photo(id).unwrap().width as usize, s.catalog.photo(id).unwrap().height as usize);
    let (cw, chh) = sent.image.unwrap();
    assert!(cw < pw || chh < ph, "a crop, not the photo ({cw}×{chh} of {pw}×{ph})");
    // the patch shows: blue in the middle of the spot
    let after = pixel(&mut s, 0.5, 0.5);
    assert!(after[2] > after[0] + 25 && after != before, "{before:?} → {after:?}");
    // white balance and exposure after generating still apply to the patch
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.0})).unwrap();
    let brighter = pixel(&mut s, 0.5, 0.5);
    assert!(brighter[2] > after[2] || brighter[2] == 255, "{after:?} → {brighter:?}");
    assert!(brighter[1] > after[1], "{after:?} → {brighter:?}");
    s.execute("develop.set", &json!({"control": "wb.temp", "value": 10000.0})).unwrap();
    let warmer = pixel(&mut s, 0.5, 0.5);
    assert!(warmer[0] > brighter[0] || warmer[2] < brighter[2], "{brighter:?} → {warmer:?}");
    // the second variation differs (the mock paints it greener)
    s.execute("spot.variation", &json!({"delta": 1})).unwrap();
    let other = pixel(&mut s, 0.5, 0.5);
    assert_ne!(other, warmer);
    // undo goes back to the first variation; moving the spot shows a content-aware fill instead
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(pixel(&mut s, 0.5, 0.5), warmer);
    // a missing patch file: no crash, the photo's own pixels in its place, and the session knows
    std::fs::remove_file(s.genfill_dir(id).join(g.file_name(0))).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(3100));
    let missing = pixel(&mut s, 0.5, 0.5);
    assert_ne!(missing, warmer, "the blue patch is gone");
    assert!(s.genfill_missing(id, 0));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_mask_becomes_a_spot_that_covers_it() {
    let mut s = Session::with_demo();
    let r = s.execute("mask.add", &json!({"kind": "radial", "center": [0.5, 0.5], "rx": 0.1, "ry": 0.1, "feather": 0})).unwrap();
    let mid = r["id"].as_u64().or(s.active_mask.map(u64::from)).unwrap();
    let r = s.execute("spot.fromMask", &json!({"mask": mid, "mode": "generate"})).unwrap();
    let id = s.active().unwrap();
    let d = s.develop_of(id).unwrap();
    assert!(d.masks.is_empty(), "the mask was used up");
    let sp = &d.spots[r["index"].as_u64().unwrap() as usize];
    assert_eq!(sp.mode, lcc_develop::SpotMode::Generate);
    assert!(sp.points.len() > 20 && sp.points.len() <= 900, "{}", sp.points.len());
    // the dabs lie inside the ellipse (normalized: rx is relative to the long edge, so check loosely)
    let (xs, ys): (Vec<f64>, Vec<f64>) = sp.points.iter().map(|p| (p.x, p.y)).unzip();
    let ext = |v: &[f64]| (v.iter().cloned().fold(f64::MAX, f64::min), v.iter().cloned().fold(f64::MIN, f64::max));
    let (ex, ey) = (ext(&xs), ext(&ys));
    assert!(ex.0 > 0.3 && ex.1 < 0.7 && ey.0 > 0.2 && ey.1 < 0.8 && (ex.0 + ex.1 - 1.0).abs() < 0.03, "{ex:?} {ey:?}");
    assert!(s.execute("spot.fromMask", &json!({"mask": 999})).is_err());
    let _: Value = s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.develop_of(id).unwrap().masks.len(), 1);
}

/// How many generation requests reached the mock (not counting anything else it was asked).
fn generations(mock: &MockServer) -> usize {
    mock.seen().iter().filter(|x| x.image.is_some()).count()
}

/// Also: a background generation holds a cancellable activity row until it is applied.
///
/// Never several pieces (decided): a normal area goes in exactly one request, with its cost known
/// before; an area too large for one request sends nothing, starts no activity and says so in the
/// decided words, from the estimate and from Generate alike.
#[test]
fn a_fill_is_one_request_or_none() {
    let dir = temp("onerequest");
    // slow enough that the job is still running when its activity row is looked at
    let slow: Filler = Arc::new(|w, h, rgb, mask, v| {
        std::thread::sleep(std::time::Duration::from_millis(300));
        (mean_filler())(w, h, rgb, mask, v)
    });
    let (mut s, mock) = session(&dir, slow);
    s.genfill.background = true;
    crate::genfill_send::set_key_by_user(&mut s, "openai", Some(KEY)).unwrap();
    s.genfill_consent("openai", true).unwrap();
    let id = s.active().unwrap();
    let (pw, ph) = (s.catalog.photo(id).unwrap().width, s.catalog.photo(id).unwrap().height);
    assert!(pw.max(ph) >= 3000, "the demo photo is large enough to test this ({pw}×{ph})");
    // too large: a broad stroke across most of the photo
    let pts: Vec<[f64; 2]> = (0..40).map(|i| [0.1 + i as f64 * 0.02, 0.2 + (i % 5) as f64 * 0.15]).collect();
    s.execute("spot.add", &json!({"mode": "generate", "points": pts, "size": 0.2})).unwrap();
    let e = s.execute("genfill.plan", &json!({"provider": "openai"})).unwrap_err().to_string();
    assert!(e.ends_with(crate::genfill::TOO_LARGE), "{e}");
    let e = crate::genfill_send::testing::generate(&mut s, json!({"provider": "openai"})).unwrap_err();
    assert!(e.ends_with("The model can't take an area this large. Please select a smaller area."), "{e}");
    assert_eq!(generations(&mock), 0, "nothing was sent");
    assert!(s.genfill.job.is_none() && !s.activity.list().iter().any(|t| t.kind == "genfill"), "no job, no activity row");
    // a normal area: one request, its cost known first
    s.execute("spot.delete", &json!({})).unwrap();
    s.execute("spot.add", &json!({"mode": "generate", "points": [[0.4, 0.5], [0.45, 0.5]], "size": 0.03})).unwrap();
    let plan = s.execute("genfill.plan", &json!({"provider": "openai"})).unwrap();
    assert_eq!(plan["requests"], 1, "{plan}");
    assert!(plan["usd"].as_f64().unwrap() > 0.0 && plan["crop"]["w"].as_u64().unwrap() > 0, "{plan}");
    assert_eq!(
        crate::genfill_send::testing::generate(&mut s, serde_json::json!({"provider": "openai", "prompt": "a lawn"})).unwrap()["started"],
        true
    );
    // a background generation holds a cancellable activity row until it is applied, one at a time
    let rows = s.activity.list();
    assert!(rows.iter().any(|t| t.kind == "genfill" && t.cancellable), "{:?}", rows.iter().map(|t| t.kind).collect::<Vec<_>>());
    assert!(crate::genfill_send::testing::generate(&mut s, serde_json::json!({"provider": "openai"})).is_err(), "one at a time");
    let t0 = std::time::Instant::now();
    let done = loop {
        if let Some(r) = s.genfill_poll() {
            break r;
        }
        assert!(t0.elapsed().as_secs() < 60, "the generation never finished");
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    assert!(done.is_ok(), "{done:?}");
    assert_eq!(generations(&mock), 1, "exactly one request");
    assert!(!s.activity.list().iter().any(|t| t.kind == "genfill"), "the row goes with the job");
    assert!(s.develop_of(id).unwrap().spots[0].shown_gen().is_some());
    let st = s.execute("genfill.status", &json!({})).unwrap();
    assert_eq!(st["last"]["ok"], true, "{st}");
    let _ = std::fs::remove_dir_all(dir);
}

/// A session set up for `provider` with a 1-variation generation on a spot at (0.5, 0.5) done.
fn generated(tag: &str, provider: &str) -> (Session, MockServer, std::path::PathBuf) {
    let dir = temp(tag);
    let (mut s, mock) = session(&dir, blue());
    crate::genfill_send::set_key_by_user(&mut s, provider, Some(KEY)).unwrap();
    s.genfill_consent(provider, true).unwrap();
    s.execute("spot.add", &json!({"mode": "generate", "points": [[0.5, 0.5]], "size": 0.04})).unwrap();
    crate::genfill_send::testing::generate(&mut s, serde_json::json!({"provider": provider})).unwrap();
    (s, mock, dir)
}

fn shown(s: &Session, i: usize) -> Option<String> {
    let id = s.active().unwrap();
    s.develop_of(id).unwrap().spots.get(i).and_then(|sp| sp.shown_gen().map(|g| g.id.clone()))
}

fn posts(mock: &MockServer) -> usize {
    mock.seen().iter().filter(|x| x.method == "POST").count()
}

/// One paid generation, then everything that must never lose it (one test: each generation renders the full-size
/// demo photo, so the fixture is the cost).
///
/// - Test note 5: the brush size changed with the generated spot still selected resized it and hid the paid fill. The
///   spot keeps its size; the fill stays.
/// - A spot an older build let be resized (its fill hidden) is put back where the fill was made, from the photo's
///   history when the fill has no record of its stroke.
/// - Every generation stays in the library and can be put on the photo again, also once no spot refers to it: from
///   its record, or (fills made before records were kept) from the photo's history.
/// - Generate Again keeps the earlier paid result: both are offered as variations, either can be shown.
#[test]
fn a_paid_generation_is_never_lost() {
    let (mut s, _mock, dir) = generated("keep", "bfl");
    let id = s.active().unwrap();
    let g = shown(&s, 0).expect("generated");
    let blue_px = pixel(&mut s, 0.5, 0.5);
    let made = (*s.develop_of(id).unwrap()).clone();

    // a brush size never hides it (a move is allowed and shows the fill as stale: below)
    for p in [json!({"index": 0, "size": 0.004}), json!({"size": 0.01, "feather": 20})] {
        let e = s.execute("spot.update", &p).unwrap_err().to_string();
        assert!(e.contains("stays where it was made"), "{e}");
    }
    assert_eq!(shown(&s, 0), Some(g.clone()));
    assert_eq!(pixel(&mut s, 0.5, 0.5), blue_px, "refused updates leave the fill");
    // opacity and feather alone still apply
    s.execute("spot.update", &json!({"index": 0, "opacity": 80})).unwrap();

    // as an older build left it: resized, and no stroke kept in the fill
    let mut d = made.clone();
    d.spots[0].size = 0.004;
    d.spots[0].generated.as_mut().unwrap().made_for = None;
    s.set_develop(id, d, "Edit Spot").unwrap();
    assert!(shown(&s, 0).is_none());
    let r = s.execute("spot.putBack", &json!({"index": 0})).unwrap();
    assert_eq!(r["shown"], true, "{r}");
    assert_eq!(pixel(&mut s, 0.5, 0.5), blue_px, "put back");

    // restored from the library once no spot refers to it
    s.set_develop(id, made.clone(), "Edit Spot").unwrap();
    assert!(s.genfill_dir(id).join(format!("{g}.json")).is_file(), "the record is written with the patch");
    s.execute("spot.delete", &json!({"index": 0})).unwrap();
    assert_ne!(pixel(&mut s, 0.5, 0.5), blue_px);
    let list = s.execute("genfill.results", &json!({})).unwrap();
    // (the demo library is not on disk: its fills share a temporary folder with other tests)
    let one = list["results"].as_array().unwrap().iter().find(|r| r["id"] == g.as_str()).expect("listed");
    assert_eq!((one["spot"].is_null(), one["provider"].as_str()), (true, Some("bfl")), "{one}");
    let r = s.execute("spot.restoreGenerated", &json!({"id": g})).unwrap();
    assert_eq!(shown(&s, r["index"].as_u64().unwrap() as usize), Some(g.clone()));
    assert_eq!(pixel(&mut s, 0.5, 0.5), blue_px, "restored from its record");
    // without its record: found in the photo's history
    std::fs::remove_file(s.genfill_dir(id).join(format!("{g}.json"))).unwrap();
    s.execute("spot.delete", &json!({})).unwrap();
    s.execute("spot.restoreGenerated", &json!({"id": g})).unwrap();
    assert_eq!(pixel(&mut s, 0.5, 0.5), blue_px, "restored from the history");
    assert!(s.execute("spot.restoreGenerated", &json!({"id": "../../etc/passwd"})).is_err());
    assert!(s.execute("spot.restoreGenerated", &json!({"id": "00000000000000ff"})).is_err());

    // Generate Again keeps the earlier result
    s.set_develop(id, made, "Edit Spot").unwrap();
    crate::genfill_send::testing::generate(&mut s, serde_json::json!({"provider": "bfl"})).unwrap();
    let second = shown(&s, 0).unwrap();
    assert_ne!(g, second);
    let r = s.execute("spot.variation", &json!({"delta": -1})).unwrap();
    assert_eq!((r["results"].as_u64(), r["result"].as_u64(), r["id"].as_str()), (Some(2), Some(0), Some(g.as_str())), "{r}");
    assert_eq!(shown(&s, 0), Some(g));
    s.execute("spot.variation", &json!({"result": 1})).unwrap();
    assert_eq!(shown(&s, 0), Some(second));
    let _ = std::fs::remove_dir_all(dir);
}

/// Dragging a generated spot's pin moves it on purpose: its fill shows as stale, nothing is generated or paid
/// for again, and Put Back shows the fill where it was made.
#[test]
fn a_generated_spot_moved_on_purpose_shows_its_fill_as_stale_and_pays_nothing() {
    let (mut s, mock, dir) = generated("stale", "bfl");
    let id0 = shown(&s, 0).expect("generated");
    let paid = posts(&mock);
    s.execute("spot.update", &json!({"index": 0, "move": [0.1, 0.0]})).unwrap();
    assert_eq!(shown(&s, 0), None, "the fill is stale where the spot now is");
    assert_eq!(posts(&mock), paid, "nothing was sent to the service");
    let d = s.develop_of(s.active().unwrap()).unwrap();
    assert!((d.spots[0].points[0].x - 0.6).abs() < 1e-9, "the spot moved");
    assert!(d.spots[0].generated.is_some(), "the paid result is kept");
    s.execute("spot.putBack", &json!({"index": 0})).unwrap();
    assert_eq!(shown(&s, 0), Some(id0), "Put Back shows it again where it was made");
    assert_eq!(posts(&mock), paid);
    let _ = std::fs::remove_dir_all(dir);
}

/// A generation that finishes after its spot was moved or deleted still lands (it is paid for): back on its stroke,
/// or on a spot of its own again.
#[test]
fn a_finished_generation_lands_whatever_happened_to_its_spot() {
    let dir = temp("lands");
    let slow: Filler = Arc::new(|w, h, rgb, mask, v| {
        std::thread::sleep(std::time::Duration::from_millis(150));
        (blue())(w, h, rgb, mask, v)
    });
    let (mut s, mock) = session(&dir, slow);
    s.genfill.background = true;
    crate::genfill_send::set_key_by_user(&mut s, "bfl", Some(KEY)).unwrap();
    s.genfill_consent("bfl", true).unwrap();
    // the run asks the session before it sends: poll until the request is at the service
    let sent = |s: &mut Session, n: usize| {
        let t0 = std::time::Instant::now();
        while posts(&mock) < n {
            assert!(s.genfill_poll().is_none(), "finished before it was sent");
            assert!(t0.elapsed().as_secs() < 60, "never sent");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    };
    let wait = |s: &mut Session| {
        let t0 = std::time::Instant::now();
        loop {
            if let Some(r) = s.genfill_poll() {
                break r;
            }
            assert!(t0.elapsed().as_secs() < 60, "never finished");
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
    };
    // moved while generating
    s.execute("spot.add", &json!({"mode": "generate", "points": [[0.5, 0.5]], "size": 0.04})).unwrap();
    crate::genfill_send::testing::generate(&mut s, serde_json::json!({"provider": "bfl"})).unwrap();
    sent(&mut s, 1);
    s.execute("spot.update", &json!({"index": 0, "move": [0.05, 0.0]})).unwrap();
    let r = wait(&mut s).unwrap();
    assert!(r.warnings.iter().any(|w| w.contains("back where the fill was made")), "{:?}", r.warnings);
    assert_eq!(shown(&s, 0).as_deref(), Some(r.fill.id.as_str()));
    // deleted while generating
    s.execute("spot.add", &json!({"mode": "generate", "points": [[0.2, 0.3]], "size": 0.03})).unwrap();
    crate::genfill_send::testing::generate(&mut s, serde_json::json!({"provider": "bfl", "index": 1})).unwrap();
    sent(&mut s, 2);
    s.execute("spot.delete", &json!({"index": 1})).unwrap();
    let r = wait(&mut s).unwrap();
    assert_eq!(shown(&s, 1).as_deref(), Some(r.fill.id.as_str()), "the spot came back with its fill");
    let _ = std::fs::remove_dir_all(dir);
}

/// Test note 5: a request failed after the service accepted it. Retry fetches that generation instead of paying for
/// a new one.
#[test]
fn retry_fetches_an_accepted_generation_instead_of_paying_again() {
    let dir = temp("resume");
    let (mut s, mock) = session(&dir, blue());
    crate::genfill_send::set_key_by_user(&mut s, "bfl", Some(KEY)).unwrap();
    s.genfill_consent("bfl", true).unwrap();
    s.execute("spot.add", &json!({"mode": "generate", "points": [[0.5, 0.5]], "size": 0.04})).unwrap();
    mock.drop_next("/v1/get_result", 3);
    let e = crate::genfill_send::testing::generate(&mut s, json!({"provider": "bfl"})).unwrap_err();
    assert!(e.contains("Retry") && e.contains("without paying again"), "{e}");
    assert_eq!(posts(&mock), 1);
    crate::genfill_send::testing::generate(&mut s, serde_json::json!({"provider": "bfl"})).unwrap();
    assert_eq!(posts(&mock), 1, "fetched, not bought again");
    assert!(shown(&s, 0).is_some());
    assert!(s.genfill_on_record(s.active().unwrap()).is_empty());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_large_or_unnamed_mask_is_confirmed_before_it_is_removed() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    // a mask over a third of the photo: refused with the question, nothing changed
    let r = s.execute("mask.add", &json!({"kind": "radial", "center": [0.5, 0.5], "rx": 0.35, "ry": 0.45, "feather": 0})).unwrap();
    let big = r["id"].as_u64().or(s.active_mask.map(u64::from)).unwrap();
    let e = s.execute("spot.fromMask", &json!({"mask": big})).unwrap_err().to_string();
    assert!(e.contains("Remove the whole") && e.contains("% of the photo"), "{e}");
    assert!(s.develop_of(id).unwrap().spots.is_empty() && s.develop_of(id).unwrap().masks.len() == 1);
    // the app is told what to ask
    let pending = s.genfill.pending_removal.clone().unwrap();
    assert_eq!((pending.mask as u64, pending.mode.as_str()), (big, "fill"));
    assert!(pending.question.contains("Remove the whole"));
    // confirmed, it goes through
    s.execute("spot.fromMask", &json!({"mask": big, "confirm": true})).unwrap();
    assert_eq!(s.develop_of(id).unwrap().spots.len(), 1);
    // a small selected mask is not assumed: with no `mask` given it asks first
    let r = s.execute("mask.add", &json!({"kind": "radial", "center": [0.5, 0.5], "rx": 0.05, "ry": 0.05, "feather": 0})).unwrap();
    let small = r["id"].as_u64().or(s.active_mask.map(u64::from)).unwrap();
    s.active_mask = Some(small as u32);
    let e = s.execute("spot.fromMask", &json!({})).unwrap_err().to_string();
    assert!(e.contains("Choose the area to remove"), "{e}");
    s.execute("spot.fromMask", &json!({"mask": small})).unwrap();
}

#[test]
fn the_question_names_the_mask_and_its_share() {
    use crate::cmd::genfill::large_removal;
    assert!(large_removal("Subject", 0.38, true).unwrap().contains("'Subject' mask area, 38% of the photo"));
    assert!(large_removal("Subject", 0.02, true).is_none());
    assert!(large_removal("Subject", 0.02, false).is_some());
}

#[test]
fn every_selected_area_is_generated_not_only_the_first() {
    let dir = temp("two-areas");
    let (mut s, mock) = session(&dir, blue());
    crate::genfill_send::set_key_by_user(&mut s, "bfl", Some(KEY)).unwrap();
    s.genfill_consent("bfl", true).unwrap();
    s.execute("spot.add", &json!({"mode": "generate", "points": [[0.25, 0.3]], "size": 0.03})).unwrap();
    s.execute("spot.add", &json!({"mode": "generate", "points": [[0.75, 0.7]], "size": 0.03})).unwrap();
    let id = s.active().unwrap();
    let plan = s.execute("genfill.plan", &json!({"provider": "bfl", "index": 0})).unwrap();
    assert_eq!(plan["areas"], 2, "the estimate counts both areas: {plan}");
    crate::genfill_send::testing::generate(&mut s, json!({"provider": "bfl", "index": 0, "all": true})).unwrap();
    let d = s.develop_of(id).unwrap();
    assert!(
        d.spots.iter().all(|sp| sp.shown_gen().is_some()),
        "both areas should show a generated fill: {:?}",
        d.spots.iter().map(|sp| sp.generated.is_some()).collect::<Vec<_>>()
    );
    let sent = mock.seen().into_iter().filter(|x| x.method == "POST" && x.path.starts_with("/v1/")).count();
    assert!(sent >= 2, "one request per area, saw {sent}");
}

#[test]
fn remove_and_generate_route_by_mode_never_by_the_words() {
    let dir = temp("instruction");
    let words = "Remove red patch from skin. Leave the necklace as it is";
    let run = |params: Value| {
        let (mut s, mock) = session(&dir, blue());
        crate::genfill_send::set_key_by_user(&mut s, "bfl", Some(KEY)).unwrap();
        s.genfill_consent("bfl", true).unwrap();
        s.execute("spot.add", &json!({"mode": "generate", "points": [[0.5, 0.5]], "size": 0.04})).unwrap();
        crate::genfill_send::testing::generate(&mut s, params.clone()).unwrap();
        mock.seen().into_iter().map(|x| x.path).collect::<Vec<String>>()
    };
    // Remove with text: instruction edit (FLUX.2 [pro]), never erase or the old FLUX.1 Fill inpaint
    let paths = run(json!({"provider": "bfl", "prompt": words}));
    assert!(paths.iter().any(|p| p.contains("flux-2-pro")), "{paths:?}");
    assert!(!paths.iter().any(|p| p.contains("erase") || p.contains("flux-pro-1.0-fill")), "{paths:?}");
    // Generate with the same words: also FLUX.2 [pro]; the button, not the text, picked it
    let paths = run(json!({"provider": "bfl", "prompt": words, "mode": "fill"}));
    assert!(paths.iter().any(|p| p.contains("flux-2-pro")), "{paths:?}");
    // Remove with an empty box: the service's own erase, never the local fill
    let paths = run(json!({"provider": "bfl", "prompt": ""}));
    assert!(paths.iter().any(|p| p.contains("erase")), "{paths:?}");
    // a service with no instruction edit says so before anything is sent
    let (mut s, mock) = session(&dir, blue());
    crate::genfill_send::set_key_by_user(&mut s, "fal", Some(KEY)).unwrap();
    s.genfill_consent("fal", true).unwrap();
    s.execute("spot.add", &json!({"mode": "generate", "points": [[0.5, 0.5]], "size": 0.04})).unwrap();
    assert!(crate::genfill_send::testing::generate(&mut s, serde_json::json!({"provider": "fal", "prompt": words})).is_err());
    assert!(mock.seen().is_empty(), "nothing sent");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn an_instruction_edit_changes_the_photo_only_inside_the_spot() {
    let dir = temp("instruction-inside");
    let (mut s, _mock) = session(&dir, blue());
    crate::genfill_send::set_key_by_user(&mut s, "bfl", Some(KEY)).unwrap();
    s.genfill_consent("bfl", true).unwrap();
    let far = pixel(&mut s, 0.1, 0.1);
    let near_before = pixel(&mut s, 0.5, 0.5);
    s.execute("spot.add", &json!({"mode": "generate", "points": [[0.5, 0.5]], "size": 0.04})).unwrap();
    // (the service returns the whole picture blue: only the spot may show it)
    crate::genfill_send::testing::generate(&mut s, serde_json::json!({"provider": "bfl", "prompt": "make it blue"})).unwrap();
    assert_eq!(pixel(&mut s, 0.1, 0.1), far, "far from the spot nothing changes");
    assert_ne!(pixel(&mut s, 0.5, 0.5), near_before, "inside the spot the edit shows");
    let _ = std::fs::remove_dir_all(dir);
}

/// Our side of a generation is right: what the service is sent has no overlay colour in it, and what it returns is
/// applied in display space as it was returned (no dark blob from a wrong transfer curve, no swapped channels).
#[test]
fn a_returned_patch_is_applied_as_returned_and_the_request_holds_no_overlay() {
    let dir = temp("round-trip");
    let sent: Arc<std::sync::Mutex<Option<(usize, usize, Vec<u8>, Vec<u8>)>>> = Arc::default();
    let seen = sent.clone();
    // the surroundings' own mean colour: a correct application leaves no visible patch
    let filler: Filler = Arc::new(move |w, h, rgb, mask, v| {
        *seen.lock().unwrap() = Some((w, h, rgb.to_vec(), mask.to_vec()));
        (mean_filler())(w, h, rgb, mask, v)
    });
    let (mut s, _mock) = session(&dir, filler);
    crate::genfill_send::set_key_by_user(&mut s, "bfl", Some(KEY)).unwrap();
    s.genfill_consent("bfl", true).unwrap();
    let before = pixel(&mut s, 0.5, 0.5);
    let around = ring_mean(&mut s);
    s.execute("spot.add", &json!({"mode": "generate", "points": [[0.5, 0.5]], "size": 0.03})).unwrap();
    crate::genfill_send::testing::generate(&mut s, serde_json::json!({"provider": "bfl"})).unwrap();
    let (w, h, rgb, mask) = sent.lock().unwrap().clone().expect("the provider was sent a request");
    assert_eq!((rgb.len(), mask.len()), (w * h * 3, w * h));
    // the mask marks a hole (white = fill), and a small one
    let hole = mask.iter().filter(|m| **m >= 128).count();
    assert!(hole > 0 && hole < w * h / 2, "hole {hole} of {}", w * h);
    // no overlay colour in the image: the mask's red must not be baked into the crop
    let red = rgb.as_chunks::<3>().0.iter().filter(|p| p[0] > 200 && p[1] < 60 && p[2] < 60).count();
    assert!(red * 200 < w * h, "{red} strongly red pixels in the request image");
    // the patch, applied: it is scene-linear light matched to the photo around the hole, so in whatever look the photo
    // has (every process draws the same scene light its own way, for the patch and for the photo around it alike) the
    // middle of the hole is the colour of the render just outside it
    let after = pixel(&mut s, 0.5, 0.5);
    for c in 0..3 {
        assert!(
            (f32::from(after[c]) - around[c]).abs() < 40.0,
            "channel {c}: patch {after:?} vs the rendered surroundings {around:?} (before {before:?})"
        );
    }
    assert!(after.iter().take(3).map(|v| u32::from(*v)).sum::<u32>() > 60, "a near-black patch: {after:?}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_model_openai_will_not_give_falls_back_to_the_next_and_says_so() {
    let dir = temp("model-fallback");
    let (mut s, mock) = session(&dir, blue());
    crate::genfill_send::set_key_by_user(&mut s, "openai", Some(KEY)).unwrap();
    s.genfill_consent("openai", true).unwrap();
    s.execute("spot.add", &json!({"mode": "generate", "points": [[0.5, 0.5]], "size": 0.04})).unwrap();
    let first = lcc_genfill::cloud::OPENAI_MODELS[0];
    let second = lcc_genfill::cloud::OPENAI_MODELS[1];
    mock.reject_model(first);
    let r = crate::genfill_send::testing::generate(&mut s, serde_json::json!({"provider": "openai"})).unwrap();
    let models: Vec<Option<String>> = mock.seen().into_iter().filter(|x| x.path == "/v1/images/edits").map(|x| x.model).collect();
    assert_eq!(models, vec![Some(first.to_string()), Some(second.to_string())], "one refused try, one that worked: {models:?}");
    let note = r["warnings"].to_string();
    assert!(note.contains(first) && note.contains(second), "the user is told which model made it: {note}");
    assert!(s.develop_of(s.active().unwrap()).unwrap().spots[0].shown_gen().is_some());
    let _ = std::fs::remove_dir_all(dir);
}

/// Stability AI retired the endpoints the app called (10 December 2026): it is not offered, and asking for it by
/// name says so.
#[test]
fn stability_is_retired_and_says_so() {
    let dir = temp("retired");
    let (mut s, mock) = session(&dir, blue());
    let list = s.execute("genfill.providers", &json!({})).unwrap();
    let ids: Vec<&str> = list["providers"].as_array().unwrap().iter().filter_map(|p| p["id"].as_str()).collect();
    assert_eq!(ids, ["local", "openai", "bfl", "fal"]);
    s.execute("spot.add", &json!({"mode": "generate", "points": [[0.5, 0.5]], "size": 0.04})).unwrap();
    for (cmd, params) in [
        ("genfill.consent", json!({"provider": "stability", "accept": true})),
        ("genfill.plan", json!({"provider": "stability"})),
        ("spot.generate", json!({"provider": "stability"})),
    ] {
        let e = s.execute(cmd, &params).unwrap_err().to_string();
        assert!(e.contains("retired"), "{cmd}: {e}");
    }
    let e = crate::genfill_send::set_key_by_user(&mut s, "stability", Some(KEY)).unwrap_err();
    assert!(e.contains("retired"), "{e}");
    s.execute("crop.extend", &json!({"on": true})).unwrap();
    s.execute("crop.drag", &json!({"handle": "left", "from": [0.0, 0.5], "to": [-0.3, 0.5]})).unwrap();
    let e = s.execute("crop.fillEdges", &json!({"mode": "generative", "provider": "stability"})).unwrap_err().to_string();
    assert!(e.contains("retired"), "{e}");
    // an unknown name is still unknown, not retired
    let e = s.execute("genfill.plan", &json!({"provider": "nobody"})).unwrap_err().to_string();
    assert!(e.contains("unknown provider"), "{e}");
    assert!(mock.seen().is_empty(), "nothing was sent");
    let _ = std::fs::remove_dir_all(dir);
}

/// A key and a consent saved for the retired service stay where they are: no error, and the other services' entries
/// still read and write.
#[test]
fn a_stored_stability_key_and_consent_are_ignored() {
    let dir = temp("retired-stored");
    std::fs::write(dir.join("genfill-keys.json"), format!(r#"{{"stability":"sk-old-key-123456","openai":"{KEY}"}}"#)).unwrap();
    std::fs::write(dir.join("genfill-consent.json"), r#"{"accepted":{"stability":"2026-10-15","openai":"2026-10-15"},"text":{"openai":2}}"#).unwrap();
    let (mut s, _mock) = session(&dir, blue());
    s.genfill.consent_path = Some(dir.join("genfill-consent.json"));
    let list = s.execute("genfill.providers", &json!({})).unwrap();
    let openai = list["providers"].as_array().unwrap().iter().find(|p| p["id"] == "openai").unwrap().clone();
    assert_eq!((openai["configured"].as_bool(), openai["consented"].as_bool()), (Some(true), Some(true)), "{openai}");
    crate::genfill_send::set_key_by_user(&mut s, "bfl", Some(KEY)).unwrap();
    s.genfill_consent("bfl", true).unwrap();
    s.execute("spot.add", &json!({"mode": "generate", "points": [[0.5, 0.5]], "size": 0.04})).unwrap();
    crate::genfill_send::testing::generate(&mut s, serde_json::json!({"provider": "openai"})).unwrap();
    assert!(shown(&s, 0).is_some());
    for (file, has) in [("genfill-keys.json", ["openai", "bfl"]), ("genfill-consent.json", ["openai", "bfl"])] {
        let v: Value = serde_json::from_slice(&std::fs::read(dir.join(file)).unwrap()).unwrap();
        let map = v.get("accepted").unwrap_or(&v);
        assert!(has.iter().all(|k| map.get(*k).is_some()), "{file}: {map}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// An acceptance from before consents were numbered is asked again, and can still be seen and withdrawn.
#[test]
fn an_earlier_acceptance_is_listed_until_it_is_withdrawn() {
    let dir = temp("earlier-consent");
    std::fs::write(dir.join("genfill-consent.json"), r#"{"accepted":{"openai":"2026-10-15"}}"#).unwrap();
    let (mut s, _mock) = session(&dir, blue());
    s.genfill.consent_path = Some(dir.join("genfill-consent.json"));
    let openai = |s: &mut Session| {
        let list = s.execute("genfill.providers", &json!({})).unwrap();
        let p = list["providers"].as_array().unwrap().iter().find(|p| p["id"] == "openai").unwrap().clone();
        (p["consented"].as_bool(), p["accepted"].as_bool())
    };
    assert_eq!(openai(&mut s), (Some(false), Some(true)));
    s.execute("genfill.consent", &json!({"provider": "openai", "accept": false})).unwrap();
    assert_eq!(openai(&mut s), (Some(false), Some(false)));
    let _ = std::fs::remove_dir_all(dir);
}

/// An edit generated with the retired service opens and renders as before: its name is only a label on the patch.
#[test]
fn an_edit_made_with_stability_looks_the_same() {
    let (mut s, mock, dir) = generated("retired-edit", "bfl");
    let id = s.active().unwrap();
    let g = shown(&s, 0).expect("generated");
    let before = pixel(&mut s, 0.5, 0.5);
    let sent = posts(&mock);
    // as an older version left it: the spot and the record of the generation name Stability
    let mut d = (*s.develop_of(id).unwrap()).clone();
    d.spots[0].generated.as_mut().unwrap().provider = "stability".into();
    s.set_develop(id, d, "Edit Spot").unwrap();
    let saved = serde_json::to_string(&*s.develop_of(id).unwrap()).unwrap();
    let back: lcc_develop::DevelopSettings = serde_json::from_str(&saved).unwrap();
    assert_eq!(back.spots[0].generated.as_ref().unwrap().provider, "stability");
    assert_eq!(pixel(&mut s, 0.5, 0.5), before);
    let record = s.genfill_dir(id).join(format!("{g}.json"));
    let text = std::fs::read_to_string(&record).unwrap();
    assert!(text.contains("\"bfl\""), "{text}");
    std::fs::write(&record, text.replace("\"bfl\"", "\"stability\"")).unwrap();
    s.execute("spot.delete", &json!({"index": 0})).unwrap();
    let list = s.execute("genfill.results", &json!({})).unwrap();
    let one = list["results"].as_array().unwrap().iter().find(|r| r["id"] == g.as_str()).expect("listed");
    assert_eq!(one["provider"].as_str(), Some("stability"), "{one}");
    s.execute("spot.restoreGenerated", &json!({"id": g})).unwrap();
    assert_eq!(pixel(&mut s, 0.5, 0.5), before);
    assert_eq!(posts(&mock), sent, "nothing was sent again");
    let _ = std::fs::remove_dir_all(dir);
}

/// A session with OpenAI set up and one Generate spot on the active photo.
fn ready(tag: &str) -> (Session, MockServer, std::path::PathBuf) {
    let dir = temp(tag);
    let (mut s, mock) = session(&dir, blue());
    crate::genfill_send::set_key_by_user(&mut s, "openai", Some(KEY)).unwrap();
    s.genfill_consent("openai", true).unwrap();
    s.execute("spot.add", &json!({"mode": "generate", "points": [[0.5, 0.5]], "size": 0.04})).unwrap();
    (s, mock, dir)
}

#[test]
fn a_preview_is_written_to_new_png_files_only() {
    let (mut s, _mock, dir) = ready("preview-new");
    let plan = |s: &mut Session, path: &std::path::Path| s.execute("genfill.plan", &json!({"provider": "openai", "previewPath": path}));
    let (image, mask) = (dir.join("sent.png"), dir.join("sent.mask.png"));
    plan(&mut s, &image).unwrap();
    let written = (std::fs::read(&image).unwrap(), std::fs::read(&mask).unwrap());
    // either name taken: refused, and neither file is touched or added
    assert!(plan(&mut s, &image).unwrap_err().to_string().contains("already exists"));
    assert_eq!((std::fs::read(&image).unwrap(), std::fs::read(&mask).unwrap()), written);
    let other = dir.join("other.png");
    std::fs::write(dir.join("other.mask.png"), b"mine").unwrap();
    assert!(plan(&mut s, &other).unwrap_err().to_string().contains("already exists"));
    assert!(!other.exists());
    assert_eq!(std::fs::read(dir.join("other.mask.png")).unwrap(), b"mine");
    for bad in [dir.join("sent.jpg"), dir.join("sent"), dir.clone(), std::path::PathBuf::new()] {
        assert!(plan(&mut s, &bad).unwrap_err().to_string().contains(".png"), "{bad:?}");
    }
    assert!(plan(&mut s, &dir.join("missing-folder").join("x.png")).is_err());
    #[cfg(unix)]
    {
        // a link, even one that leads nowhere, is not written through
        std::os::unix::fs::symlink(dir.join("target.png"), dir.join("link.png")).unwrap();
        assert!(plan(&mut s, &dir.join("link.png")).is_err());
        assert!(!dir.join("target.png").exists());
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_broken_key_is_named_and_nothing_is_sent() {
    let (mut s, mock, dir) = ready("broken-key");
    std::fs::write(dir.join("genfill-keys.json"), b"{damaged").unwrap();
    let list = s.execute("genfill.providers", &json!({})).unwrap();
    for p in list["providers"].as_array().unwrap().iter().filter(|p| p["local"] == false) {
        // still this service's, so nothing moves on to another
        assert_eq!(p["configured"], true, "{p}");
        assert!(p["keyProblem"].as_str().is_some_and(|e| e.contains("can't be read")), "{p}");
    }
    let e = crate::genfill_send::testing::generate(&mut s, json!({"provider": "openai"})).unwrap_err();
    assert!(e.contains("genfill-keys.json"), "{e}");
    assert!(crate::genfill_send::set_key_by_user(&mut s, "bfl", Some(KEY)).is_err());
    assert_eq!(std::fs::read(dir.join("genfill-keys.json")).unwrap(), b"{damaged");
    assert!(mock.seen().is_empty());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn an_unusable_mock_setting_sends_nothing() {
    let (mut s, mock, dir) = ready("bad-mock");
    for bad in ["127.0.0.1:1", "http://localhost.example.com", "nonsense"] {
        s.genfill.mock = Some(bad.into());
        let list = s.execute("genfill.providers", &json!({})).unwrap();
        assert!(list["mock"] == false && list["mockError"].is_string(), "{bad}: {list}");
        let plan = s.execute("genfill.plan", &json!({"provider": "openai"})).unwrap();
        assert!(!plan["warnings"].as_array().unwrap().is_empty(), "{bad}: {plan}");
        assert!(crate::genfill_send::testing::generate(&mut s, serde_json::json!({"provider": "openai"})).is_err(), "{bad}");
    }
    assert!(mock.seen().is_empty());
    s.genfill.mock = Some(mock.base.clone());
    let plan = s.execute("genfill.plan", &json!({"provider": "openai"})).unwrap();
    assert!(plan["warnings"].to_string().contains("mock server"), "{plan}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_short_reply_is_said_and_not_asked_for_again() {
    let (mut s, mock, dir) = ready("short-reply");
    mock.send_at_most(1);
    let r = crate::genfill_send::testing::generate(&mut s, serde_json::json!({"provider": "openai", "variations": 3})).unwrap();
    assert_eq!(r["generated"]["variants"], 1, "{r}");
    assert!(r["warnings"].to_string().contains("1 of the 3"), "{r}");
    assert_eq!(posts(&mock), 1);
    let _ = std::fs::remove_dir_all(dir);
}

/// The total covers every area Generate sends, each at its own size.
#[test]
fn the_total_price_adds_up_the_areas_at_their_own_sizes() {
    let dir = temp("total-price");
    let (mut s, _mock) = session(&dir, blue());
    let plan = |s: &mut Session, provider: &str, index: usize| s.execute("genfill.plan", &json!({"index": index, "provider": provider})).unwrap();
    let add = |s: &mut Session, at: f64, size: f64| {
        s.execute("spot.add", &json!({"mode": "generate", "points": [[at, at]], "size": size})).unwrap();
    };
    add(&mut s, 0.3, 0.01);
    let small = plan(&mut s, "fal", 0);
    assert!(small["upTo"] == false && small["usd"] == small["usdTotal"], "one erase: {small}");
    add(&mut s, 0.7, 0.03);
    for provider in ["bfl", "fal"] {
        let (a, b) = (plan(&mut s, provider, 0), plan(&mut s, provider, 1));
        assert_eq!(a["areas"], 2, "{a}");
        assert_eq!(a["usdTotal"], b["usdTotal"], "the same areas from either: {a} {b}");
        let (total, sum) = (a["usdTotal"].as_f64().unwrap(), a["usd"].as_f64().unwrap() + b["usd"].as_f64().unwrap());
        // (the parts are each rounded up to the cent)
        assert!(total <= sum + 1e-9 && total > sum - 0.02, "{provider}: {total} vs {sum}");
    }
    assert_eq!(plan(&mut s, "bfl", 0)["upTo"], true, "BFL's erase is a bound");
    // 0.034 is shown as 0.04: a price is rounded up, never to the nearest cent
    assert_eq!(plan(&mut s, "bfl", 0)["usd"], 0.04);
    // nothing to pay for this computer, and no minus zero
    let list = s.execute("genfill.providers", &json!({})).unwrap();
    assert_eq!(list["providers"][0]["usdPerImage"].to_string(), "0.0", "{list}");
    let _ = std::fs::remove_dir_all(dir);
}

/// The app writes the keys file private from the start.
#[cfg(unix)]
#[test]
fn a_saved_key_file_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp("key-mode");
    let (mut s, _mock) = session(&dir, blue());
    let file = dir.join("genfill-keys.json");
    std::fs::write(&file, b"{}").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    crate::genfill_send::set_key_by_user(&mut s, "openai", Some(KEY)).unwrap();
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    let _ = std::fs::remove_dir_all(dir);
}
