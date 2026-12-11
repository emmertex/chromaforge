//! One slideshow (#2065): the impromptu show plays on the Slideshow module from any module,
//! `slideshow.export` works without a window, the retired settings come over once (and hostile
//! files never stop it), and every slideshow command id is registered once.

use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);

fn demo() -> Headless {
    let services = Services { png: None, ..Default::default() };
    let app = LccApp::new(lcc_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.settle(Duration::from_secs(120));
    h
}

fn exec(h: &mut Headless, id: &str, params: Value) -> Value {
    let r = h.request("engine.execute", json!({"command": id, "params": params}), T);
    h.step();
    r
}

fn ok(h: &mut Headless, id: &str, params: Value) -> Value {
    let r = exec(h, id, params);
    assert_eq!(r["ok"], true, "{id}: {r}");
    r["result"].clone()
}

fn has_widget(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

#[test]
fn the_impromptu_show_plays_the_view_on_the_slideshow_module_from_the_library() {
    let mut h = demo();
    ok(&mut h, "module.library", json!({}));
    let view = h.app.session.visible_cloned();
    assert!(view.len() >= 2);
    ok(&mut h, "library.select", json!({"ids": [view[1].0]}));
    // the module's settings drive it: a template applied there shows in the impromptu show
    ok(&mut h, "slideshow.applyTemplate", json!({"name": "Exif Metadata"}));
    let r = ok(&mut h, "view.slideshow", json!({"interval": 2.5, "seed": 7}));
    assert_eq!(r["full"], true, "{r}");
    assert_eq!(r["photos"].as_u64(), Some(view.len() as u64));
    let playing = h.app.ui.slides.playing.clone().unwrap();
    assert_eq!(playing.photos[0], view[1], "from the selected photo on");
    assert_eq!(playing.plan.hold, 2.5, "the interval is this show's slide time");
    assert_eq!(h.app.ui.slides.settings.playback.slide_secs, lcc_classic_slideshow::Settings::default().playback.slide_secs, "…not the module's");
    assert_eq!(h.app.ui.module, crate::module::ModuleId::Library, "it plays where the user is");
    assert!(h.step_until(T, |h| has_widget(h, "view:slideshow:play")), "the full-screen show is not drawn over the Library");
    assert!(crate::slideshow_show::full_screen_playing(&h.app));
    ok(&mut h, "slideshow.next", json!({}));
    assert_eq!(ok(&mut h, "slideshow.togglePause", json!({}))["paused"], true);
    ok(&mut h, "slideshow.end", json!({}));
    assert!(h.app.ui.slides.playing.is_none());
    h.step();
    assert!(!has_widget(&h, "view:slideshow:play"));
    // hostile parameters are refused, never a crash
    for bad in [json!({"interval": "soon"}), json!({"interval": -1}), json!({"seed": -3}), json!({"ids": "all"}), json!({"ids": [u64::MAX]})] {
        assert_eq!(exec(&mut h, "view.slideshow", bad.clone())["ok"], false, "{bad}");
    }
    assert!(h.app.ui.slides.playing.is_none());
}

#[test]
fn slideshow_export_writes_files_without_a_window_and_reports_its_status() {
    let dir = lcc_testkit::TempDir::new("lc-slideshow-export-ui");
    let mut h = demo();
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(2).map(|p| p.0).collect();
    assert_eq!(ok(&mut h, "slideshow.exportStatus", json!({})), json!({"running": false}));

    let pdf = dir.join("Show.pdf");
    let r = ok(&mut h, "slideshow.export", json!({"format": "pdf", "path": pdf.to_string_lossy(), "ids": ids, "size": 160, "wait": true}));
    assert_eq!(r["files"][0].as_str().map(|f| f.ends_with("Show.pdf")), Some(true), "{r}");
    assert!(std::fs::read(&pdf).unwrap().starts_with(b"%PDF"));

    let jpegs = dir.join("slides");
    // started and asked again within one frame (an export ends, and frees the next, only in a
    // frame; so small a one could end in the first): one at a time
    let r = h.app.run("slideshow.export", json!({"format": "jpeg", "path": jpegs.to_string_lossy(), "ids": ids, "size": 96})).unwrap();
    assert!(r["background"] == true && r["taskId"].is_u64(), "{r}");
    assert!(h.app.run("slideshow.export", json!({"format": "jpeg", "path": jpegs.to_string_lossy()})).is_err(), "one at a time");
    assert!(h.step_until(Duration::from_secs(300), |h| !h.app.ui.slides.export_busy), "the export did not end");
    let st = ok(&mut h, "slideshow.exportStatus", json!({}));
    assert_eq!((st["running"].as_bool(), st["taskId"].as_u64()), (Some(false), r["taskId"].as_u64()), "{st}");
    assert_eq!(st["result"]["files"].as_array().map(Vec::len), Some(2), "{st}");
    assert!(std::fs::read_dir(&*jpegs).unwrap().flatten().any(|e| e.file_name().to_string_lossy() == "slides-001.jpg"));

    let mp4 = dir.join("Show.mp4");
    let r = ok(
        &mut h,
        "slideshow.export",
        json!({"format": "video", "path": mp4.to_string_lossy(), "ids": ids, "width": 64, "height": 36, "fps": 4, "wait": true,
            "settings": {"playback": {"slideSecs": 0.5, "fadeSecs": 0.25}}}),
    );
    assert!(r["files"][0].as_str().is_some_and(|f| f.ends_with("Show.mp4")), "{r}");
    assert_eq!(std::fs::read(&mp4).unwrap().get(4..8), Some(&b"ftyp"[..]));

    // one slide as the export composes it
    let r = ok(&mut h, "slideshow.renderSlide", json!({"id": ids[0], "width": 80, "height": 60}));
    assert!(r["png"].is_string() && r["width"] == 80, "{r}");
    let r = ok(&mut h, "slideshow.renderSlide", json!({"title": "intro", "size": 64}));
    assert_eq!(r["title"], "intro");

    for bad in [
        json!({"format": "gif", "path": pdf.to_string_lossy()}),
        json!({"format": "pdf", "path": pdf.to_string_lossy(), "size": -5, "wait": true}),
        json!({"format": "video", "path": dir.join("a.webm").to_string_lossy()}),
        json!({"format": "pdf", "path": pdf.to_string_lossy(), "ids": [u64::MAX], "wait": true}),
        json!({"format": "pdf", "path": pdf.to_string_lossy(), "template": "Nope", "wait": true}),
    ] {
        assert_eq!(exec(&mut h, "slideshow.export", bad.clone())["ok"], false, "{bad}");
    }
}

#[test]
fn the_retired_settings_come_over_once_and_damaged_files_are_skipped() {
    let dir = lcc_testkit::TempDir::new("lc-slideshow-legacy-ui");
    let format = lcc_engine::legacy::SLIDESHOW_TEMPLATE_FORMAT;
    std::fs::write(
        dir.join("dark.json"),
        json!({"format": format, "version": 1, "name": "Dark", "layout": {"backdropColor": "#000000"}}).to_string(),
    )
    .unwrap();
    std::fs::write(dir.join("broken.json"), b"{\"format\": 3, ").unwrap();
    std::fs::write(dir.join("future.json"), json!({"format": format, "version": 99, "name": "Later"}).to_string()).unwrap();
    std::fs::write(dir.join("huge.json"), vec![b' '; 300 * 1024]).unwrap();
    // a template named like a built-in is renamed, not lost
    std::fs::write(dir.join("default.json"), json!({"format": format, "version": 1, "name": "Default"}).to_string()).unwrap();

    let mut h = demo();
    let legacy = &mut h.app.session.legacy_slideshow;
    legacy.playback = Some(json!({"slideDuration": 7.0, "fadeDuration": 2.0, "repeat": false}));
    legacy.titles = Some(json!({"intro": {"enabled": true, "content": "text", "text": "Hello"}}));
    legacy.templates_dir = Some(dir.to_path_buf());
    assert!(!h.app.ui.slides.legacy_migrated);

    let r = ok(&mut h, "slideshow.get", json!({}));
    let names: Vec<String> = h.app.ui.slides.templates.iter().map(|t| t.name.clone()).collect();
    assert_eq!(names, ["Earlier Slideshow Settings", "Dark", "Default (2)"], "{r}");
    assert!(h.app.ui.slides.templates.iter().all(|t| t.folder.as_deref() == Some(crate::slideshow_show::IMPORTED_FOLDER)));
    // untouched module settings take the earlier ones
    let s = &h.app.ui.slides.settings;
    assert_eq!((s.playback.slide_secs, s.playback.fade_secs, s.playback.repeat), (5.0, 2.0, false));
    assert!(s.titles.intro.enabled && s.titles.intro.text == "Hello");
    assert!(h.app.ui.slides.legacy_migrated);
    // the old files are left as they were
    assert_eq!(std::fs::read(dir.join("broken.json")).unwrap(), b"{\"format\": 3, ");

    // once: later commands and a restart (the flag is saved) bring nothing again
    ok(&mut h, "slideshow.get", json!({}));
    let saved: crate::state::UiState = serde_json::from_value(serde_json::to_value(&h.app.ui).unwrap()).unwrap();
    assert!(saved.slides.legacy_migrated);
    assert_eq!(h.app.ui.slides.templates.len(), 3);

    // a template file exported and imported again (the retired kind is read the same way)
    let file = dir.join("out").join("dark-copy.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    ok(&mut h, "slideshow.exportTemplate", json!({"name": "Dark", "path": file.to_string_lossy()}));
    let r = ok(&mut h, "slideshow.importTemplate", json!({"path": file.to_string_lossy()}));
    assert_eq!((r["imported"].as_str(), r["renamed"].as_bool()), (Some("Dark (2)"), Some(true)), "{r}");
    ok(&mut h, "slideshow.renameTemplate", json!({"name": "Dark (2)", "to": "Night"}));
    assert!(h.app.ui.slides.templates.iter().any(|t| t.name == "Night"));
    for (id, bad) in [
        ("slideshow.importTemplate", json!({"path": dir.join("broken.json").to_string_lossy()})),
        ("slideshow.importTemplate", json!({"path": dir.join("huge.json").to_string_lossy()})),
        ("slideshow.importTemplate", json!({})),
        ("slideshow.exportTemplate", json!({"name": "Nope", "path": file.to_string_lossy()})),
        ("slideshow.renameTemplate", json!({"name": "Night", "to": "Default"})),
        ("slideshow.renameTemplate", json!({"name": "Simple", "to": "Mine"})),
    ] {
        assert_eq!(exec(&mut h, id, bad.clone())["ok"], false, "{id} {bad}");
    }
}

#[test]
fn every_slideshow_command_is_registered_once() {
    let h = demo();
    let all = crate::control::all_commands(&h.app);
    let ids: Vec<&str> = all.as_array().unwrap().iter().filter_map(|c| c["id"].as_str()).collect();
    let slideshow: Vec<&str> = ids.iter().copied().filter(|id| id.starts_with("slideshow.") || id.contains("lideshow")).collect();
    for id in &slideshow {
        assert_eq!(ids.iter().filter(|x| *x == id).count(), 1, "{id} is registered more than once");
    }
    for id in [
        "slideshow.preview",
        "slideshow.play",
        "slideshow.export",
        "slideshow.exportStatus",
        "slideshow.renderSlide",
        "slideshow.togglePause",
        "slideshow.end",
        "view.slideshow",
        "view.slideshowOptions",
        "dialog.slideshowExport",
        "app.slideshowExport",
    ] {
        assert!(slideshow.contains(&id), "{id} is not registered");
    }
    // the retired stack's ids are gone
    for id in ["slideshow.layout", "slideshow.playback", "slideshow.overlays", "slideshow.titles", "slideshow.templates.list"] {
        assert!(!ids.contains(&id), "{id} is still registered");
    }
}
