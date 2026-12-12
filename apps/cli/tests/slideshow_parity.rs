//! The Slideshow module's commands in the app and in the windowless host (`lcc-mcp`'s `Headless`,
//! what `mcp` and `run` use) are one code path: the same request is parsed, resolved, rendered and
//! written by the same functions. This runs one request through both hosts and requires the same
//! answer (the same bytes and the same refusals), so a copy of that logic that drifts in either
//! host fails here. (The two hosts are in crates that may not depend on each other: the CLI is
//! the one place that has both.)

use std::time::Duration;

use lcc_mcp::{Backend, Headless as Windowless};
use lcc_ui_egui::headless::Headless as App;
use lcc_ui_egui::{LccApp, Services};
use serde_json::{Value, json};

const T: Duration = Duration::from_secs(120);

fn app() -> App {
    let services = Services { png: None, ..Default::default() };
    let mut h = App::new(LccApp::new(lcc_engine::Session::with_demo(), services), [1200.0, 800.0], 1.0);
    h.settle(Duration::from_secs(120));
    h
}

/// The command in the app: `Ok(result)` or `Err(message)`.
fn in_app(h: &mut App, id: &str, params: Value) -> Result<Value, String> {
    let r = h.request("engine.execute", json!({"command": id, "params": params}), T);
    h.step();
    match r["ok"].as_bool() {
        Some(true) => Ok(r["result"].clone()),
        _ => Err(r["error"].as_str().unwrap_or("no error text").to_string()),
    }
}

/// The command without a window.
fn headless(h: &mut Windowless, id: &str, params: Value) -> Result<Value, String> {
    h.call("engine.execute", json!({"command": id, "params": params}))
}

fn photo_ids(h: &mut Windowless) -> Vec<u64> {
    h.session.visible_cloned().iter().take(2).map(|p| p.0).collect()
}

#[test]
fn one_slide_is_the_same_picture_and_the_same_refusals_in_both_hosts() {
    let (mut a, mut w) = (app(), Windowless::demo());
    let ids = photo_ids(&mut w);
    for params in [
        json!({"id": ids[0], "width": 96, "height": 64}),
        json!({"id": ids[1], "size": 80, "template": "Simple"}),
        json!({"id": ids[0], "size": 80, "template": "exif metadata", "settings": {"backdrop": {"color": [10, 20, 30]}, "titles": {"intro": {"enabled": true}}}}),
        json!({"title": "intro", "size": 64, "settings": {"titles": {"intro": {"enabled": true, "text": "Hello"}}}}),
        json!({"title": "ending", "width": 64, "height": 48}),
    ] {
        let (x, y) = (in_app(&mut a, "slideshow.renderSlide", params.clone()), headless(&mut w, "slideshow.renderSlide", params.clone()));
        assert!(x.is_ok(), "{params}: {x:?}");
        assert_eq!(x, y, "{params}: the app and the windowless host differ");
    }
    // refusals: the same words
    for bad in [
        json!({"id": ids[0], "template": "Nope"}),
        json!({"id": ids[0], "settings": {"nonsense": 1}}),
        json!({"id": ids[0], "settings": {"layout": {"margins": "wide"}}}),
        json!({"id": ids[0], "templte": "Simple"}),
        json!({"id": ids[0], "size": -3}),
        json!({"id": ids[0], "title": "intro"}),
        json!({"id": u64::MAX}),
    ] {
        let (x, y) = (in_app(&mut a, "slideshow.renderSlide", bad.clone()), headless(&mut w, "slideshow.renderSlide", bad.clone()));
        assert!(x.is_err(), "{bad}: {x:?}");
        assert_eq!(x, y, "{bad}");
    }
}

/// What an export wrote under `dir`: each file's name and bytes, in name order.
fn files_under(dir: &std::path::Path) -> Vec<(String, Vec<u8>)> {
    let mut v: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir)
        .map(|r| {
            r.filter_map(Result::ok).map(|e| (e.file_name().to_string_lossy().to_string(), std::fs::read(e.path()).unwrap_or_default())).collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

fn temp(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("lc-slideshow-parity-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn one_export_writes_the_same_files_and_refuses_the_same_requests_in_both_hosts() {
    let (mut a, mut w) = (app(), Windowless::demo());
    let ids = photo_ids(&mut w);
    let (da, dw) = (temp("app"), temp("headless"));
    let request = |dir: &std::path::Path| {
        json!({"format": "jpeg", "dir": dir.to_string_lossy(), "name": "Show", "ids": ids, "size": 96, "quality": 80, "template": "Simple",
        "settings": {"titles": {"intro": {"enabled": true}}}, "wait": true})
    };
    let x = in_app(&mut a, "slideshow.export", request(&da)).unwrap();
    let y = headless(&mut w, "slideshow.export", request(&dw)).unwrap();
    // the same reply (the folders aside) and the same bytes
    let names = |r: &Value, dir: &std::path::Path| -> Vec<String> {
        r["files"].as_array().unwrap().iter().map(|f| f.as_str().unwrap().replace(&*dir.to_string_lossy(), "")).collect()
    };
    assert_eq!(names(&x, &da), names(&y, &dw));
    assert_eq!(
        (x["frames"].as_u64(), x["format"].as_str(), x["warning"].clone()),
        (y["frames"].as_u64(), y["format"].as_str(), y["warning"].clone())
    );
    let (fa, fw) = (files_under(&da), files_under(&dw));
    assert_eq!(fa.len(), 3, "an intro and two slides");
    assert_eq!(fa, fw, "the same JPEG files, byte for byte");

    // a PDF too (same page count: the document's own bytes carry no clock, but compare what matters)
    let pdf = |dir: &std::path::Path| json!({"format": "pdf", "path": dir.join("Show.pdf").to_string_lossy(), "ids": ids, "size": 96, "wait": true});
    let (x, y) = (in_app(&mut a, "slideshow.export", pdf(&da)).unwrap(), headless(&mut w, "slideshow.export", pdf(&dw)).unwrap());
    assert_eq!((x["frames"].as_u64(), x["format"].as_str()), (y["frames"].as_u64(), y["format"].as_str()));
    assert!(std::fs::read(da.join("Show.pdf")).unwrap().starts_with(b"%PDF") && std::fs::read(dw.join("Show.pdf")).unwrap().starts_with(b"%PDF"));

    // the same refusals, in the same words
    for bad in [
        json!({"format": "gif", "path": "/tmp/x.gif"}),
        json!({"format": "pdf", "path": da.join("a.pdf").to_string_lossy(), "template": "Nope"}),
        json!({"format": "pdf", "path": da.join("a.pdf").to_string_lossy(), "settings": {"nonsense": 1}}),
        json!({"format": "pdf", "path": da.join("a.pdf").to_string_lossy(), "qualtiy": 5}),
        json!({"format": "pdf", "path": da.join("a.pdf").to_string_lossy(), "size": 5}),
        json!({"format": "video", "path": da.join("a.mp4").to_string_lossy(), "width": 10, "height": 10}),
        json!({"format": "pdf", "path": da.join("a.pdf").to_string_lossy(), "ids": [u64::MAX]}),
        json!({"format": "pdf", "dir": da.to_string_lossy(), "name": "../x"}),
    ] {
        let (x, y) = (in_app(&mut a, "slideshow.export", bad.clone()), headless(&mut w, "slideshow.export", bad.clone()));
        assert!(x.is_err(), "{bad}: {x:?}");
        assert_eq!(x, y, "{bad}");
    }
    let _ = (std::fs::remove_dir_all(da), std::fs::remove_dir_all(dw));
}

#[test]
fn both_hosts_refuse_to_replace_an_original() {
    use lcc_engine::catalog::{Op, Photo, PhotoId, Source};
    let (mut a, mut w) = (app(), Windowless::demo());
    let ids = photo_ids(&mut w);
    let dir = temp("originals");
    let file = dir.join("Show.pdf");
    std::fs::write(&file, b"ORIGINAL").unwrap();
    let photo = || Photo::new(PhotoId(900_000), Source::File { path: file.display().to_string() }, "Show.pdf", "JPEG", 10, 10, "2026-01-01");
    a.app.session.catalog.apply(Op::AddPhoto { photo: Box::new(photo()) }).unwrap();
    w.session.catalog.apply(Op::AddPhoto { photo: Box::new(photo()) }).unwrap();
    let request = json!({"format": "pdf", "path": file.to_string_lossy(), "ids": ids, "size": 96, "wait": true});
    let (x, y) = (in_app(&mut a, "slideshow.export", request.clone()), headless(&mut w, "slideshow.export", request));
    assert!(x.as_ref().is_err_and(|e| e.contains("original")), "{x:?}");
    assert_eq!(x, y);
    assert_eq!(std::fs::read(&file).unwrap(), b"ORIGINAL");
    let _ = std::fs::remove_dir_all(dir);
}
