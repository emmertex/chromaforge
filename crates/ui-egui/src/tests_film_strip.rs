//! The new look's filmstrip: its marks come from real catalog data, and a long wedding's worth of photos draws as
//! fast as the old Compact strip did.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use lcc_catalog::{MediaKind, Op, Photo, PhotoId, Source};
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::state::ViewMode;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(120);

fn run(h: &mut Headless, command: &str, params: Value) -> Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    r["result"].clone()
}

fn widget(h: &Headless, id: &str) -> Option<egui::Rect> {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r)
}

/// The demo library plus `extra` more photos (each from a demo scene, so every one has a picture).
fn library(extra: usize) -> Headless {
    let mut s = lcc_engine::Session::with_demo();
    for i in 0..extra {
        let id = s.catalog.alloc_photo_id();
        let p = Photo::new(id, Source::Demo { scene: (i % 12) as u32 }, &format!("W{i:05}.JPG"), "JPEG", 600, 400, "2026-09-28T09:30:00");
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).expect("add a photo");
    }
    let app = LccApp::new(s, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1920.0, 1080.0], 1.0);
    h.settle(T);
    h
}

#[test]
fn the_strip_shows_the_crop_video_and_virtual_copy_marks_from_the_catalog() {
    let mut h = library(0);
    let base = h.app.session.visible_cloned().first().map(|p| p.0).expect("a demo photo");
    let (cropped, video, copy) = {
        let c = &mut h.app.session.catalog;
        let mut ids = Vec::new();
        for n in 0..3 {
            let id = c.alloc_photo_id();
            let mut p = Photo::new(id, Source::Demo { scene: n }, &format!("MARK{n}.JPG"), "JPEG", 600, 400, "2026-09-28T09:30:00");
            match n {
                0 => {
                    let mut d = (*p.develop).clone();
                    d.crop.geometry.rect.x0 = 0.1;
                    p.develop = std::sync::Arc::new(d);
                }
                1 => {
                    p.kind = MediaKind::Video;
                    p.duration = Some(65.0);
                }
                _ => {
                    p.copy_of = Some(PhotoId(base));
                    p.copy_name = Some("Copy 1".into());
                }
            }
            c.apply(Op::AddPhoto { photo: Box::new(p) }).expect("add a photo");
            ids.push(id.0);
        }
        (ids[0], ids[1], ids[2])
    };
    run(&mut h, "view.compactLayout", json!({"on": true}));
    h.app.ui.view = ViewMode::Detail;
    h.app.ui.filmstrip = true;
    h.settle(T);
    for (id, kind) in [(cropped, "crop"), (video, "video"), (copy, "copy")] {
        run(&mut h, "library.select", json!({"ids": [id]}));
        h.settle(T);
        let cell = widget(&h, &format!("film:{id}")).unwrap_or_else(|| panic!("the cell of photo {id} is in the strip"));
        let mark = widget(&h, &format!("film{kind}:{id}")).unwrap_or_else(|| panic!("the {kind} mark of photo {id}"));
        assert!(cell.contains_rect(mark), "{kind}: {mark:?} in {cell:?}");
    }
    // a photo with none of it carries none of the three
    let plain = base;
    run(&mut h, "library.select", json!({"ids": [plain]}));
    h.settle(T);
    for kind in ["crop", "video", "copy"] {
        assert!(widget(&h, &format!("film{kind}:{plain}")).is_none(), "{kind} on a plain photo");
    }
}

/// Wall time of `frames` frames in Develop with the strip at 142 px, `old` or new.
fn timed(old: bool, scenario: &str) -> f64 {
    crate::panels::film::OLD_STRIP.store(old, Ordering::Relaxed);
    let mut h = library(1640);
    run(&mut h, "view.compactLayout", json!({"on": true}));
    run(&mut h, "module.develop", json!({}));
    h.request("ui.set", json!({"filmHeight": 142.0}), T);
    h.settle(T);
    assert!(h.app.session.visible_cloned().len() >= 1640, "a whole wedding is in the strip");
    let first = h.app.session.visible_cloned().first().map(|p| p.0).expect("a photo");
    run(&mut h, "library.select", json!({"ids": [first]}));
    h.settle(T);
    assert!(h.app.widgets.iter().filter(|(w, _)| w.starts_with("film:")).count() >= 5, "the strip draws its cells");
    let strip = widget(&h, &format!("film:{first}")).map_or(egui::pos2(900.0, 980.0), |r| r.center());
    for _ in 0..30 {
        h.step();
    }
    let t0 = Instant::now();
    match scenario {
        "idle" => {
            for _ in 0..120 {
                h.step();
            }
        }
        "scroll" => {
            h.app.synthetic.push(egui::Event::PointerMoved(strip));
            for _ in 0..120 {
                h.app.synthetic.push(egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, -40.0),
                    phase: egui::TouchPhase::Move,
                    modifiers: Default::default(),
                });
                h.step();
            }
        }
        _ => {
            for _ in 0..100 {
                h.request("ui.key", json!({"key": "Right"}), T);
                h.step();
                h.step();
            }
        }
    }
    let secs = t0.elapsed().as_secs_f64();
    crate::panels::film::OLD_STRIP.store(false, Ordering::Relaxed);
    secs
}

/// `cargo test -p lcc-ui-egui film_strip_speed -- --ignored --nocapture`: three runs each, the old Compact strip
/// against the new one, on 1,640 + the demo's photos.
#[test]
#[ignore = "a timing run, not a check"]
fn film_strip_speed_with_a_real_wedding() {
    for scenario in ["idle", "scroll", "step"] {
        let mut old = Vec::new();
        let mut new = Vec::new();
        for _ in 0..3 {
            old.push(timed(true, scenario));
            new.push(timed(false, scenario));
        }
        let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
        eprintln!("PERF {scenario}: old {old:.3?} s, new {new:.3?} s, ratio {:.2}", mean(&new) / mean(&old));
    }
}
