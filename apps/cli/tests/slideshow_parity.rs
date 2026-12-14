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

/// The listing: both hosts make `slideshow.export` and `slideshow.renderSlide`'s text from the same rows (every parameter
/// the parsers read, with the limits they hold), differing only in the words of the host.
#[test]
fn both_hosts_list_the_same_parameters_for_the_shared_commands() {
    use lcc_classic_slideshow::request::{HostWords, export_doc_rows, slide_doc_rows};
    let (mut a, mut w) = (app(), Windowless::demo());
    let list = |v: Value| -> std::collections::BTreeMap<String, String> {
        v.as_array().unwrap().iter().filter_map(|c| Some((c["id"].as_str()?.to_string(), c["params"].as_str()?.to_string()))).collect()
    };
    let in_app = list(a.request("engine.commands", json!({}), T)["result"].clone());
    let headless = list(w.call("engine.commands", json!({})).unwrap());
    for id in ["slideshow.export", "slideshow.renderSlide", "slideshow.exportStatus"] {
        assert!(in_app.contains_key(id) && headless.contains_key(id), "{id} is listed by both");
    }
    // the rows are the shared ones, text for text, with any host's words: take the words out of both listings and the rest is equal
    let strip =
        |text: &str, host: &HostWords<'_>| text.replace(host.ids, "").replace(host.templates, "").replace(host.wait, "").replace(host.reply, "");
    let app_words = HostWords {
        ids: "the module's photos: its Use setting, or the open saved slideshow's",
        templates: "built-in or yours",
        wait: "bool (true: run here and reply when done; otherwise in the background, see slideshow.exportStatus)",
        reply: "{format, dir, slides, frames, width, height, warning, taskId, background} or with wait {format, dir, frames, files, replaced, stale, warning}",
    };
    let headless_words = HostWords {
        ids: "the photos in view",
        templates: "a built-in template's name, or one of the retired templates folder (see `earlierTemplates` in the reply)",
        wait: "bool (accepted; an export here always runs to its end)",
        reply: "{format, dir, frames, files, replaced, stale, warning, earlierTemplates?}",
    };
    for (id, rows) in
        [("slideshow.export", export_doc_rows as fn(&HostWords<'_>) -> _), ("slideshow.renderSlide", slide_doc_rows as fn(&HostWords<'_>) -> _)]
    {
        assert_eq!(strip(&in_app[id], &app_words), strip(&headless[id], &headless_words), "{id}: the two hosts list different parameters or limits");
        for (words, listed) in [(&app_words, &in_app), (&headless_words, &headless)] {
            for (_, text) in rows(words) {
                assert!(listed[id].contains(&text), "{id}: `{text}` is not listed");
            }
        }
    }
}

/// Everything that is not in the table of what a host hands the shared code differently is the same: the status of the last
/// export, a slide written to a file, a movie, a retired template (named, with its notes, in both) and the plate.
#[test]
fn the_hosts_agree_on_the_status_a_written_slide_a_movie_and_the_retired_templates() {
    let (mut a, mut w) = (app(), Windowless::demo());
    let ids = photo_ids(&mut w);
    let dir = temp("agree");

    // the retired templates folder, the same one for both hosts
    let folder = dir.join("templates");
    std::fs::create_dir_all(&folder).unwrap();
    let format = lcc_engine::legacy::SLIDESHOW_TEMPLATE_FORMAT;
    std::fs::write(
        folder.join("night.json"),
        json!({"format": format, "version": 1, "name": "Night", "description": "d", "layout": {"backdropColor": "#102030"}}).to_string(),
    )
    .unwrap();
    std::fs::write(
        folder.join("simple.json"),
        json!({"format": format, "version": 1, "name": "Simple", "layout": {"backdropColor": "#304050"}}).to_string(),
    )
    .unwrap();
    a.app.session.legacy_slideshow.templates_dir = Some(folder.clone());
    w.session.legacy_slideshow.templates_dir = Some(folder.clone());
    // (the app has these as the module's templates once it has brought them over: its first slideshow command does it)
    in_app(&mut a, "slideshow.get", json!({})).unwrap();
    assert_eq!(
        a.app.ui.slides.templates.iter().map(|t| t.name.clone()).collect::<Vec<_>>(),
        ["Night", "Simple (2)"],
        "a retired template named like a built-in is named the same way in both hosts"
    );
    for template in ["Night", "night", "Simple", "Simple (2)", "simple (2)"] {
        let p = json!({"id": ids[0], "size": 80, "template": template});
        let (x, y) = (in_app(&mut a, "slideshow.renderSlide", p.clone()), headless(&mut w, "slideshow.renderSlide", p));
        let mut y = y.unwrap();
        assert!(
            y.as_object_mut().is_some_and(|o| o.remove("earlierTemplates").is_some() || template.eq_ignore_ascii_case("simple")),
            "{template}: {y}"
        );
        assert_eq!(x.unwrap(), y, "{template}");
    }
    // the headless reply says what the retired template lost
    let r = headless(&mut w, "slideshow.renderSlide", json!({"id": ids[0], "size": 64, "template": "Night"})).unwrap();
    assert!(r["earlierTemplates"]["notes"].to_string().contains("TemplateDescription"), "{r}");

    // a slide written to a file: the same reply and the same bytes
    let (fa, fw) = (dir.join("app.png"), dir.join("headless.png"));
    let slide = |f: &std::path::Path| json!({"id": ids[1], "size": 72, "template": "Simple", "path": f.to_string_lossy()});
    let (x, y) = (in_app(&mut a, "slideshow.renderSlide", slide(&fa)).unwrap(), headless(&mut w, "slideshow.renderSlide", slide(&fw)).unwrap());
    assert_eq!((x["width"].clone(), x["height"].clone(), x["id"].clone()), (y["width"].clone(), y["height"].clone(), y["id"].clone()));
    assert_eq!(std::fs::read(&fa).unwrap(), std::fs::read(&fw).unwrap(), "the same PNG file");
    // an empty `path` is no path: the same reply in both
    let (x, y) = (
        in_app(&mut a, "slideshow.renderSlide", json!({"id": ids[0], "path": ""})),
        headless(&mut w, "slideshow.renderSlide", json!({"id": ids[0], "path": ""})),
    );
    assert_eq!(x, y);

    // a movie, and what each host's `exportStatus` says about it afterwards
    let movie = |name: &str, d: &std::path::Path| json!({"format": "video", "dir": d.to_string_lossy(), "name": name, "ids": ids, "width": 64, "height": 64, "fps": 2, "template": "Night", "wait": true});
    let (da, dw) = (dir.join("movie-app"), dir.join("movie-headless"));
    let x = in_app(&mut a, "slideshow.export", movie("Clip", &da)).unwrap();
    let y = headless(&mut w, "slideshow.export", movie("Clip", &dw)).unwrap();
    assert_eq!((x["frames"].clone(), x["format"].clone(), x["warning"].clone()), (y["frames"].clone(), y["format"].clone(), y["warning"].clone()));
    assert_eq!(x["files"].as_array().map(Vec::len), Some(1));
    assert_eq!(files_under(&da).len(), 1);
    assert_eq!(files_under(&da).iter().map(|f| f.0.clone()).collect::<Vec<_>>(), files_under(&dw).iter().map(|f| f.0.clone()).collect::<Vec<_>>());
    let shape = |st: &Value| {
        let o = st.as_object().unwrap();
        let mut keys: Vec<&str> = o.keys().map(String::as_str).filter(|k| *k != "earlierTemplates").collect();
        keys.sort_unstable();
        (keys.join(","), st["running"].clone(), st["format"].clone(), st["done"].clone(), st["total"].clone(), st["cancelled"].clone())
    };
    let (sa, sw) = (in_app(&mut a, "slideshow.exportStatus", json!({})).unwrap(), headless(&mut w, "slideshow.exportStatus", json!({})).unwrap());
    assert_eq!(shape(&sa), shape(&sw), "app {sa} / headless {sw}");
    assert_eq!(sa["result"]["files"].as_array().map(Vec::len), sw["result"]["files"].as_array().map(Vec::len));
    assert!(sw["earlierTemplates"]["used"] == "Night", "{sw}");
    let _ = std::fs::remove_dir_all(dir);
}

/// What the hosts hand the shared code differently, as `docs/slideshow.md` lists it: the identity plate's text (the app's
/// setting, else the product name), the settings a request starts from, and the photos when `ids` is not given.
#[test]
fn the_documented_differences_between_the_hosts_are_the_only_ones() {
    let (mut a, mut w) = (app(), Windowless::demo());
    let intro = json!({"title": "intro", "size": 96, "settings": {"titles": {"intro": {"enabled": true, "plate": true, "text": ""}}}});
    // no identity plate set: the product name in both
    let (x, y) = (in_app(&mut a, "slideshow.renderSlide", intro.clone()).unwrap(), headless(&mut w, "slideshow.renderSlide", intro.clone()).unwrap());
    assert_eq!(x, y);
    // the app's identity plate text is the app's own (a host without a window has none)
    a.app.ui.identity_plate.text = "My Studio".into();
    let (x, y) = (in_app(&mut a, "slideshow.renderSlide", intro.clone()).unwrap(), headless(&mut w, "slideshow.renderSlide", intro.clone()).unwrap());
    assert_ne!(x["png"], y["png"], "the plate text is the one difference of this request");
    // given the text in the request, the hosts agree again
    let said = json!({"title": "intro", "size": 96, "settings": {"titles": {"intro": {"enabled": true, "text": "Said"}}}});
    let (x, y) = (in_app(&mut a, "slideshow.renderSlide", said.clone()).unwrap(), headless(&mut w, "slideshow.renderSlide", said).unwrap());
    assert_eq!(x, y);
    // the app starts from the module's settings, the other from the defaults; `settings` in the request brings them level
    in_app(&mut a, "slideshow.set", json!({"backdrop": {"color": [200, 10, 10]}})).unwrap();
    let id = photo_ids(&mut w)[0];
    let p = json!({"id": id, "size": 64});
    let (x, y) = (in_app(&mut a, "slideshow.renderSlide", p.clone()).unwrap(), headless(&mut w, "slideshow.renderSlide", p).unwrap());
    assert_ne!(x["png"], y["png"], "the module's settings are the app's");
    let level = json!({"id": id, "size": 64, "settings": {"backdrop": {"color": [200, 10, 10]}}});
    let (x, y) = (in_app(&mut a, "slideshow.renderSlide", level.clone()).unwrap(), headless(&mut w, "slideshow.renderSlide", level).unwrap());
    assert_eq!(x, y);
}
