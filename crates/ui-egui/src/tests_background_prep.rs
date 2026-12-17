use std::time::Duration;

use lcc_catalog::PhotoId;
use serde_json::json;

use crate::headless::Headless;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn demo(size: [f32; 2]) -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, size, 1.0);
    h.settle(SETTLE);
    h
}

fn ask(h: &mut Headless, method: &str, params: serde_json::Value) -> serde_json::Value {
    let r = h.request(method, params.clone(), T);
    assert_eq!(r["ok"], true, "{method} {params}: {r}");
    r
}

fn prep(h: &mut Headless, settings: serde_json::Value) {
    ask(h, "engine.execute", json!({"command": "prefs.setBackgroundPrep", "params": {"settings": settings}}));
}

fn loupe_on(h: &mut Headless, at: PhotoId) {
    ask(h, "engine.execute", json!({"command": "library.select", "params": {"ids": [at.0], "active": at.0}}));
    ask(h, "ui.set", json!({"view": "detail", "right": "none"}));
    for _ in 0..60 {
        h.step();
    }
    h.settle(SETTLE);
}

fn asked_around(h: &mut Headless, at: PhotoId) -> Vec<u64> {
    loupe_on(h, at);
    h.app.renderer.forget_all();
    for _ in 0..60 {
        h.step();
    }
    h.settle(SETTLE);
    h.app.renderer.prefetch_keys()
}

#[test]
fn the_photos_ahead_and_only_the_marked_ones_are_prepared() {
    let mut h = demo([1000.0, 700.0]);

    {
        let ids = h.app.session.visible_cloned();
        assert!(ids.len() >= 9, "the demo has photos on both sides: {}", ids.len());
        let mid = ids.len() / 2;
        prep(&mut h, json!({"library": {"ahead": 3}}));
        let before = asked_around(&mut h, ids[mid]);
        assert_eq!(before.len(), 6, "three each way");

        loupe_on(&mut h, ids[mid + 1]);
        assert!(!h.app.prep_backward, "stepping forward");
        let after = asked_around(&mut h, ids[mid + 1]);
        assert_eq!(after.len(), 6, "three each way again");
        assert!(after.iter().any(|k| !before.contains(k)), "the photo three ahead of the new one is prepared");

        prep(&mut h, json!({"library": {"ahead": 0}}));
        assert!(asked_around(&mut h, ids[mid]).is_empty(), "off: nothing prepared ahead");
    }

    {
        let ids = h.app.session.visible_cloned();
        assert!(ids.len() >= 9);
        let mid = ids.len() / 2;

        let around: Vec<u64> = (mid - 3..=mid + 3).map(|i| ids[i].0).collect();
        ask(&mut h, "engine.execute", json!({"command": "library.select", "params": {"ids": around, "active": ids[mid].0}}));
        ask(&mut h, "engine.execute", json!({"command": "photo.flag", "params": {"ids": around, "flag": "none"}}));
        ask(&mut h, "engine.execute", json!({"command": "photo.rate", "params": {"ids": around, "rating": 0}}));
        ask(&mut h, "engine.execute", json!({"command": "photo.label", "params": {"ids": around, "label": "none"}}));
        ask(&mut h, "engine.execute", json!({"command": "photo.flag", "params": {"ids": [ids[mid + 2].0], "flag": "pick"}}));
        ask(&mut h, "engine.execute", json!({"command": "photo.rate", "params": {"ids": [ids[mid - 1].0], "rating": 2}}));
        prep(&mut h, json!({"library": {"ahead": 3, "scope": "marked"}}));
        let asked = asked_around(&mut h, ids[mid]);
        let marked_near = (mid - 3..=mid + 3).filter(|i| *i != mid && lcc_engine::prep::marked(&h.app.session, ids[*i])).count();
        assert!((1..6).contains(&marked_near), "some of the six around it are marked, not all: {marked_near}");
        assert_eq!(asked.len(), marked_near, "only the marked photos are prepared");
        prep(&mut h, json!({"library": {"scope": "onScreen"}}));
        assert!(asked_around(&mut h, ids[mid]).is_empty(), "only the photo on screen");
    }
}

#[test]
fn background_work_waits_while_the_loupe_photo_renders() {
    let mut h = demo([1000.0, 700.0]);
    let ids = h.app.session.visible_cloned();
    ask(&mut h, "ui.set", json!({"view": "detail", "right": "none"}));
    ask(&mut h, "engine.execute", json!({"command": "library.select", "params": {"ids": [ids[1].0], "active": ids[1].0}}));
    let mut held = false;
    for _ in 0..200 {
        h.step();
        if h.app.renderer.wanted(crate::render::Slot::Main).is_some() && lcc_engine::prep::foreground_busy() {
            held = true;
            break;
        }
    }
    assert!(held, "the photo on screen being made holds background work back");
    h.settle(SETTLE);
}

#[test]
fn the_loupe_waits_for_the_photo_the_preparation_is_making() {
    let mut h = demo([1000.0, 700.0]);
    let ids = h.app.session.visible_cloned();
    loupe_on(&mut h, ids[1]);
    let held = lcc_engine::cmd::previews::hold_as_building(&h.app.session, ids[2]).expect("no build holds it");
    ask(&mut h, "engine.execute", json!({"command": "library.select", "params": {"ids": [ids[2].0], "active": ids[2].0}}));
    for _ in 0..40 {
        h.step();
        assert!(!h.app.renderer.is_pending(crate::render::Slot::Main), "no render of its own while the build makes it");
        assert!(h.app.renderer.textures.get(&crate::render::Slot::Main).is_none_or(|t| t.photo != ids[2]));
    }
    drop(held);
    h.settle(SETTLE);
    assert!(h.app.renderer.textures.get(&crate::render::Slot::Main).is_some_and(|t| t.photo == ids[2]), "rendered once the build let go");
}

#[test]
fn the_loupe_renders_itself_when_the_preparation_takes_too_long() {
    let mut h = demo([1000.0, 700.0]);
    let ids = h.app.session.visible_cloned();
    loupe_on(&mut h, ids[1]);
    let _held = lcc_engine::cmd::previews::hold_as_building(&h.app.session, ids[2]).expect("no build holds it");
    ask(&mut h, "engine.execute", json!({"command": "library.select", "params": {"ids": [ids[2].0], "active": ids[2].0}}));
    let t0 = h.time;
    assert!(
        h.step_until(T, |h| h.app.renderer.textures.get(&crate::render::Slot::Main).is_some_and(|t| t.photo == ids[2])),
        "rendered by the loupe while the build still holds it"
    );
    let waited = h.time - t0;
    assert!(waited >= crate::panels::detail::PREP_WAIT_MAX_S * 0.9, "it waited first ({waited:.2} s)");
    assert!(waited < 3.5, "not much longer than the wait ({waited:.2} s)");
}

#[test]
fn holding_a_step_key_makes_thumbnails_further_ahead() {
    let mut h = demo([1000.0, 700.0]);
    let ids = h.app.session.visible_cloned();
    assert!(ids.len() > 12, "the demo has enough photos ({})", ids.len());
    loupe_on(&mut h, ids[0]);

    ask(&mut h, "ui.set", json!({"fullscreen": true}));
    h.app.renderer.forget_all();
    for _ in 0..30 {
        h.step();
    }
    let wanted = |h: &Headless, id: PhotoId| h.app.renderer.thumb(id).is_some() || h.app.renderer.is_pending(crate::render::Slot::Thumb(id));
    ask(&mut h, "ui.key", json!({"key": "ArrowRight"}));
    for _ in 0..30 {
        h.step();
    }
    assert!(!wanted(&h, ids[1 + 9]), "not asked for after a slow step");
    for _ in 0..3 {
        ask(&mut h, "ui.key", json!({"key": "ArrowRight"}));
        h.step();
    }
    let at = ids.iter().position(|id| Some(*id) == h.app.session.active()).unwrap();
    assert!(h.app.loupe_timing.holding(), "steps two frames apart are a held key");
    let far = (at + 9).min(ids.len() - 1);
    assert!(far > at + 5, "a photo further than five ahead");
    assert!(wanted(&h, ids[far]), "the thumbnail {} ahead is asked for while the key is held", far - at);
}

#[test]
fn an_unfinished_background_build_is_taken_up_again_in_the_grid() {
    let root = lcc_testkit::TempDir::new("lcc-prep-resume-grid");
    let _ = std::fs::remove_dir_all(&root);
    let paths: Vec<String> = (0..3usize)
        .map(|n| {
            let img = lcc_raster::Rgba8::from_fn(600, 400, |x, y| [((x + n) % 251) as u8, (y % 241) as u8, (n * 40) as u8, 255]);
            let options = lcc_engine::export::ExportOptions { format: lcc_engine::export::ExportFormat::Png, ..Default::default() };
            let bytes = lcc_engine::export::encode_image(&img, &options).unwrap();
            let path = root.join("shoot").join(format!("p{n}.png"));
            std::fs::create_dir_all(root.join("shoot")).unwrap();
            std::fs::write(&path, bytes).unwrap();
            path.to_string_lossy().into_owned()
        })
        .collect();
    let mut session = lcc_engine::Session::new().with_fs();
    session.open_library(root.join("lib"), false).unwrap();
    session.execute("library.import", &json!({"paths": paths})).unwrap();
    let mut h = Headless::new(LccApp::new(session, Services { png: None, ..Default::default() }), [1000.0, 700.0], 1.0);
    h.settle(SETTLE);

    ask(&mut h, "ui.set", json!({"view": "photoGrid", "right": "none"}));
    for _ in 0..5 {
        h.step();
    }
    assert!(h.app.session.preview_build.is_none(), "nothing unfinished: the grid starts nothing");

    h.app.session.prep.unfinished = true;
    h.app.session.prep.settle = Some(Duration::ZERO);
    h.app.session.prep.not_before = None;
    for _ in 0..10 {
        h.step();
    }
    let state = format!(
        "mode={:?} wake={:?} prep={:?} fg={}",
        crate::panels::detail::prep_mode(&h.app),
        h.app.session.prep_wake_in(),
        h.app.session.prep,
        lcc_engine::prep::foreground_busy()
    );
    let build = h.app.session.preview_build.clone().unwrap_or_else(|| panic!("the unfinished build is taken up again: {state}"));
    assert!(build.background);
    assert_eq!(build.total, 3, "the photos in view");

    build.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    let until = std::time::Instant::now() + T;
    while build.running() && std::time::Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!build.running(), "a cancelled build stops");
    drop(h);
    let _ = std::fs::remove_dir_all(&root);
}
