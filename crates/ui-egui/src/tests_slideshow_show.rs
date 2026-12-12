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
        json!({"format": "video", "path": mp4.to_string_lossy(), "ids": ids, "width": 128, "height": 72, "fps": 4, "wait": true,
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

// ---------------------------------------------------------------------------------------------
// The review of PR #2198 (UI side): the one-time move of the retired settings, the originals guard
// and a dying worker as the module's hosts see them, the caps, and the commands' edges.

use lcc_catalog::{Op, Photo, PhotoId, Source};

/// A session with no library and no photos: nothing is loaded yet.
fn empty() -> Headless {
    let services = Services { png: None, ..Default::default() };
    let app = LccApp::new(lcc_engine::Session::new(), services);
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.settle(Duration::from_secs(120));
    h
}

/// Make `path` (a file there) the original of a new photo of the session's catalog.
fn add_original(app: &mut LccApp, path: &std::path::Path, id: u64) -> PhotoId {
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let photo = Photo::new(PhotoId(id), Source::File { path: path.display().to_string() }, &name, "JPEG", 10, 10, "2026-01-01");
    app.session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    PhotoId(id)
}

fn template_names(h: &Headless) -> Vec<String> {
    h.app.ui.slides.templates.iter().map(|t| t.name.clone()).collect()
}

#[test]
fn nothing_is_brought_over_until_a_library_is_loaded_and_each_library_is_read_once() {
    let dir = lcc_testkit::TempDir::new("lc-slideshow-libraries");
    let mut h = empty();
    h.app.session.legacy_slideshow.playback = Some(json!({"slideDuration": 7.0}));
    // no library, no photos: the settings name photos by id, so nothing is read and nothing is marked done
    ok(&mut h, "slideshow.get", json!({}));
    ok(&mut h, "module.slideshow", json!({}));
    h.step();
    assert!(template_names(&h).is_empty(), "{:?}", template_names(&h));
    assert!(!h.app.ui.slides.legacy_migrated && h.app.ui.slides.legacy_migrated_libraries.is_empty());

    // the library opens: the next entry brings its settings over
    h.app.session.open_library(dir.join("A"), false).unwrap();
    h.app.session.legacy_slideshow.playback = Some(json!({"slideDuration": 7.0}));
    ok(&mut h, "slideshow.get", json!({}));
    assert_eq!(template_names(&h), ["Earlier Slideshow Settings"]);
    assert_eq!(h.app.ui.slides.legacy_migrated_libraries.len(), 1);

    // another library has its own: it is read too, once
    h.app.session.open_library(dir.join("B"), false).unwrap();
    h.app.session.legacy_slideshow.titles = Some(json!({"intro": {"enabled": true, "content": "text", "text": "B"}}));
    ok(&mut h, "slideshow.get", json!({}));
    ok(&mut h, "slideshow.get", json!({}));
    assert_eq!(template_names(&h), ["Earlier Slideshow Settings", "Earlier Slideshow Settings (2)"]);
    assert_eq!(h.app.ui.slides.legacy_migrated_libraries.len(), 2);

    // back to the first: it was done
    h.app.session.open_library(dir.join("A"), false).unwrap();
    h.app.session.legacy_slideshow.playback = Some(json!({"slideDuration": 9.0}));
    ok(&mut h, "slideshow.get", json!({}));
    assert_eq!(h.app.ui.slides.templates.len(), 2);
}

#[test]
fn every_way_into_the_slideshow_brings_the_earlier_settings_over() {
    for entry in ["command", "module", "impromptu"] {
        let mut h = demo();
        h.app.session.legacy_slideshow.playback = Some(json!({"slideDuration": 7.0}));
        match entry {
            "command" => drop(ok(&mut h, "slideshow.get", json!({}))),
            "module" => {
                ok(&mut h, "module.slideshow", json!({}));
                h.step();
                h.step();
            }
            _ => drop(ok(&mut h, "view.slideshow", json!({"seed": 1}))),
        }
        assert_eq!(template_names(&h), ["Earlier Slideshow Settings"], "{entry}");
    }
    // the impromptu show plays with the earlier settings, not with defaults
    let mut h = demo();
    h.app.session.legacy_slideshow.playback = Some(json!({"slideDuration": 7.0}));
    ok(&mut h, "view.slideshow", json!({"seed": 1}));
    // (a slide lasts its time plus its fade: 7 seconds and the default 1-second fade leave 6 to hold)
    assert_eq!(h.app.ui.slides.playing.as_ref().map(|p| p.plan.hold), Some(6.0));
}

#[test]
fn settings_already_changed_are_kept_and_empty_sections_make_no_template() {
    let mut h = demo();
    h.app.ui.slides.settings.playback.slide_secs = 9.0;
    h.app.session.legacy_slideshow.playback = Some(json!({"slideDuration": 7.0}));
    h.app.session.legacy_slideshow.overlays = Some(json!({}));
    ok(&mut h, "slideshow.get", json!({}));
    // the module's own settings were not replaced by the earlier ones …
    assert_eq!(h.app.ui.slides.settings.playback.slide_secs, 9.0);
    // … which still became a template
    let t = h.app.ui.slides.templates.first().unwrap();
    assert_eq!((t.name.as_str(), t.settings.playback.slide_secs), ("Earlier Slideshow Settings", 6.0));

    // nothing in any section: no template, though the library counts as done
    let mut h = demo();
    h.app.session.legacy_slideshow.playback = Some(json!({}));
    h.app.session.legacy_slideshow.layout = Some(json!({}));
    ok(&mut h, "slideshow.get", json!({}));
    assert!(template_names(&h).is_empty());
    assert_eq!(h.app.ui.slides.legacy_migrated_libraries.len(), 1);
}

#[test]
fn a_background_photo_comes_over_as_its_file_and_what_cannot_is_reported() {
    let mut h = demo();
    let file = std::env::temp_dir().join("lc-slideshow-backdrop.jpg");
    add_original(&mut h.app, &file, 900_001);
    h.app.session.legacy_slideshow.layout = Some(json!({"backgroundImage": 900_001}));
    h.app.session.legacy_slideshow.overlays = Some(json!({"texts": [{"text": "{folder} {date:YYYY}"}]}));
    let r = ok(&mut h, "slideshow.get", json!({}));
    let t = h.app.ui.slides.templates.first().unwrap();
    assert_eq!(t.settings.backdrop.image, file.display().to_string(), "the photo id became its file");
    // a token the module does not have is said, in the user's words
    let notes = r["earlierSettingsNotes"].as_array().unwrap();
    assert!(notes.iter().filter_map(Value::as_str).any(|n| n.contains("{folder}")), "{notes:?}");
    assert!(h.app.ui.toast().is_some_and(|t| !t.text.is_empty()), "the user is told");

    // a photo the library does not have: no picture, and the note
    let mut h = demo();
    h.app.session.legacy_slideshow.layout = Some(json!({"backgroundImage": 424_242}));
    let r = ok(&mut h, "slideshow.get", json!({}));
    assert_eq!(h.app.ui.slides.templates.first().unwrap().settings.backdrop.image, "");
    assert!(r["earlierSettingsNotes"].to_string().contains("424242"), "{r}");
}

#[test]
fn every_note_has_its_own_words() {
    use lcc_classic_slideshow::legacy::{Note, Place};
    let notes = [
        Note::PlateColor,
        Note::PlateBehind,
        Note::PlateImage,
        Note::RatingPlace,
        Note::TextShadowStrength { text: 3 },
        Note::WatermarkImage,
        Note::WatermarkStyling,
        Note::TemplateDescription,
        Note::BackgroundImage { photo: 77 },
        Note::DateFormat { place: Place::Text(2), format: "YYYY".into() },
        Note::NameKeepsExtension { place: Place::Watermark },
        Note::NoCounterpart { place: Place::Text(1), tag: "folder".into() },
    ];
    let texts: Vec<String> = notes.iter().map(crate::slideshow_show::note_text).collect();
    for (n, t) in notes.iter().zip(&texts) {
        assert!(!t.trim().is_empty(), "{n:?}");
        assert_eq!(texts.iter().filter(|x| *x == t).count(), 1, "{n:?} says what another note says: {t}");
    }
    assert!(texts[4].contains('3') && texts[8].contains("77") && texts[9].contains("YYYY") && texts[11].contains("{folder}"), "{texts:?}");
}

#[test]
fn the_user_template_cap_refuses_the_one_past_it_and_the_move_of_the_earlier_ones_says_how_many_were_left() {
    use crate::slideshow_show::MAX_USER_TEMPLATES;
    let dir = lcc_testkit::TempDir::new("lc-slideshow-cap");
    let format = lcc_engine::legacy::SLIDESHOW_TEMPLATE_FORMAT;
    for n in ["a", "b", "c"] {
        std::fs::write(dir.join(format!("{n}.json")), json!({"format": format, "version": 1, "name": n}).to_string()).unwrap();
    }
    let one = dir.join("one.json");
    std::fs::write(&one, json!({"format": format, "version": 1, "name": "One"}).to_string()).unwrap();
    let fill = |h: &mut Headless, n: usize| {
        h.app.ui.slides.templates =
            (0..n).map(|i| lcc_classic_slideshow::Template { name: format!("t{i}"), folder: None, settings: Default::default() }).collect();
    };

    // import: the template that makes MAX is taken, the next is refused
    let mut h = demo();
    fill(&mut h, MAX_USER_TEMPLATES - 1);
    h.app.ui.slides.legacy_migrated = true;
    ok(&mut h, "slideshow.importTemplate", json!({"path": one.to_string_lossy()}));
    assert_eq!(h.app.ui.slides.templates.len(), MAX_USER_TEMPLATES);
    let e = exec(&mut h, "slideshow.importTemplate", json!({"path": one.to_string_lossy()}));
    assert_eq!(e["ok"], false, "{e}");
    assert!(e["error"].as_str().is_some_and(|m| m.contains(&MAX_USER_TEMPLATES.to_string())), "{e}");
    assert_eq!(h.app.ui.slides.templates.len(), MAX_USER_TEMPLATES);

    // the move: one place is left, the earlier settings take it, the three files are left out and counted
    let mut h = demo();
    fill(&mut h, MAX_USER_TEMPLATES - 1);
    h.app.session.legacy_slideshow.playback = Some(json!({"slideDuration": 7.0}));
    h.app.session.legacy_slideshow.templates_dir = Some(dir.to_path_buf());
    // (the file named one.json is a fourth)
    let r = ok(&mut h, "slideshow.get", json!({}));
    assert_eq!(h.app.ui.slides.templates.len(), MAX_USER_TEMPLATES);
    assert_eq!(h.app.ui.slides.templates.last().map(|t| t.name.as_str()), Some("Earlier Slideshow Settings"));
    let notes = r["earlierSettingsNotes"].to_string();
    assert!(notes.contains("4 earlier templates were left out"), "{notes}");
}

#[test]
fn a_saved_slideshow_template_is_replaced_only_when_asked_and_names_match_any_case() {
    let mut h = demo();
    ok(&mut h, "slideshow.set", json!({"playback": {"slideSecs": 3.0}}));
    ok(&mut h, "slideshow.saveTemplate", json!({"name": "Mine"}));
    ok(&mut h, "slideshow.set", json!({"playback": {"slideSecs": 8.0}}));
    let e = exec(&mut h, "slideshow.saveTemplate", json!({"name": "Mine"}));
    assert_eq!(e["ok"], false, "{e}");
    assert!(e["error"].as_str().is_some_and(|m| m.contains("already exists") && m.contains("replace")), "{e}");
    assert_eq!(h.app.ui.slides.templates[0].settings.playback.slide_secs, 3.0, "refused, so unchanged");
    assert_eq!(exec(&mut h, "slideshow.saveTemplate", json!({"name": "Mine", "replace": "yes"}))["ok"], false);
    ok(&mut h, "slideshow.saveTemplate", json!({"name": "Mine", "replace": true}));
    assert_eq!(h.app.ui.slides.templates[0].settings.playback.slide_secs, 8.0);

    // a template is applied by its name in any case, and the settings show the name it has
    ok(&mut h, "slideshow.applyTemplate", json!({"name": "exif metadata"}));
    assert_eq!(h.app.ui.slides.template, "Exif Metadata");
    ok(&mut h, "slideshow.applyTemplate", json!({"name": "mine"}));
    assert_eq!((h.app.ui.slides.template.as_str(), h.app.ui.slides.settings.playback.slide_secs), ("Mine", 8.0));
}

#[test]
fn renaming_a_template_checks_the_name_it_ends_with() {
    let mut h = demo();
    ok(&mut h, "slideshow.saveTemplate", json!({"name": "Mine"}));
    ok(&mut h, "slideshow.saveTemplate", json!({"name": "Other"}));
    // only control characters, or only blanks, is no name
    for to in ["\u{7}\u{7}", "   ", "\t\u{1}"] {
        assert_eq!(exec(&mut h, "slideshow.renameTemplate", json!({"name": "Mine", "to": to}))["ok"], false, "{to:?}");
    }
    assert_eq!(template_names(&h), ["Mine", "Other"]);
    // a case-only change is the same template, not a clash with itself
    ok(&mut h, "slideshow.renameTemplate", json!({"name": "Mine", "to": "MINE"}));
    assert_eq!(template_names(&h), ["MINE", "Other"]);
    assert_eq!(exec(&mut h, "slideshow.renameTemplate", json!({"name": "MINE", "to": "other"}))["ok"], false);
    // a long name is cut at the name limit, at and just past it
    let at: String = "n".repeat(crate::slideshow_ui::MAX_NAME_CHARS);
    ok(&mut h, "slideshow.renameTemplate", json!({"name": "MINE", "to": format!("{at}xyz")}));
    assert_eq!(h.app.ui.slides.templates[0].name, at);
}

#[test]
fn an_imported_name_that_is_taken_counts_up_past_two() {
    let dir = lcc_testkit::TempDir::new("lc-slideshow-names");
    let file = dir.join("t.json");
    std::fs::write(&file, json!({"format": lcc_engine::legacy::SLIDESHOW_TEMPLATE_FORMAT, "version": 1, "name": "Default"}).to_string()).unwrap();
    let mut h = demo();
    h.app.ui.slides.legacy_migrated = true;
    let mut got = Vec::new();
    for _ in 0..3 {
        let r = ok(&mut h, "slideshow.importTemplate", json!({"path": file.to_string_lossy()}));
        got.push(r["imported"].as_str().unwrap().to_string());
    }
    assert_eq!(got, ["Default (2)", "Default (3)", "Default (4)"]);
}

#[test]
fn the_caps_on_overlays_tracks_and_text_match_what_the_settings_keep() {
    use crate::slideshow_ui::{MAX_OVERLAY_CHARS, MAX_TEXT_OVERLAYS, MAX_TRACKS};
    let mut h = demo();
    // `slideshow.addText`: the last one that fits, then the one past it
    for n in 0..MAX_TEXT_OVERLAYS {
        ok(&mut h, "slideshow.addText", json!({"text": format!("t{n}")}));
    }
    assert_eq!(h.app.ui.slides.settings.overlays.texts.len(), MAX_TEXT_OVERLAYS);
    let e = exec(&mut h, "slideshow.addText", json!({"text": "one too many"}));
    assert_eq!(e["ok"], false, "{e}");
    assert!(e["error"].as_str().is_some_and(|m| m.contains(&MAX_TEXT_OVERLAYS.to_string())), "{e}");
    assert_eq!(h.app.ui.slides.settings.overlays.texts.len(), MAX_TEXT_OVERLAYS);
    // one below the cap still takes one
    h.app.ui.slides.settings.overlays.texts.truncate(MAX_TEXT_OVERLAYS - 1);
    ok(&mut h, "slideshow.addText", json!({"text": "fits"}));
    assert_eq!(h.app.ui.slides.settings.overlays.texts.len(), MAX_TEXT_OVERLAYS);

    // blank text and the text length: 2000 characters stay, 2001 are cut to 2000
    let mut h = demo();
    for bad in [json!({}), json!({"text": ""}), json!({"text": " \n\t "}), json!({"text": 5})] {
        assert_eq!(exec(&mut h, "slideshow.addText", bad.clone())["ok"], false, "{bad}");
    }
    assert!(h.app.ui.slides.settings.overlays.texts.is_empty());
    for (len, kept) in
        [(MAX_OVERLAY_CHARS - 1, MAX_OVERLAY_CHARS - 1), (MAX_OVERLAY_CHARS, MAX_OVERLAY_CHARS), (MAX_OVERLAY_CHARS + 1, MAX_OVERLAY_CHARS)]
    {
        ok(&mut h, "slideshow.addText", json!({"text": "é".repeat(len)}));
        assert_eq!(h.app.ui.slides.settings.overlays.texts.last().map(|t| t.text.chars().count()), Some(kept), "{len}");
    }

    // the settings keep the same numbers: more texts or tracks in a `slideshow.set` are cut to them
    let mut h = demo();
    let texts: Vec<Value> = (0..MAX_TEXT_OVERLAYS + 8).map(|n| json!({"text": format!("t{n}")})).collect();
    let tracks: Vec<String> = (0..MAX_TRACKS + 6).map(|n| format!("/music/{n}.wav")).collect();
    ok(&mut h, "slideshow.set", json!({"overlays": {"texts": texts}, "music": {"tracks": tracks}}));
    assert_eq!(h.app.ui.slides.settings.overlays.texts.len(), MAX_TEXT_OVERLAYS);
    assert_eq!(h.app.ui.slides.settings.music.tracks.len(), MAX_TRACKS);

    // `slideshow.addMusic`: the track that makes the cap, then the one past it
    let dir = lcc_testkit::TempDir::new("lc-slideshow-music");
    let wav = dir.join("tone.wav");
    let mut bytes = Vec::new();
    let data = vec![0u8; 1600];
    bytes.extend(b"RIFF");
    bytes.extend((36 + data.len() as u32).to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend(16u32.to_le_bytes());
    for v in [1u16, 1] {
        bytes.extend(v.to_le_bytes());
    }
    bytes.extend(8000u32.to_le_bytes());
    bytes.extend(16000u32.to_le_bytes());
    for v in [2u16, 16] {
        bytes.extend(v.to_le_bytes());
    }
    bytes.extend(b"data");
    bytes.extend((data.len() as u32).to_le_bytes());
    bytes.extend(&data);
    std::fs::write(&wav, bytes).unwrap();
    h.app.ui.slides.settings.music.tracks = vec![wav.display().to_string(); MAX_TRACKS - 1];
    ok(&mut h, "slideshow.addMusic", json!({"path": wav.to_string_lossy()}));
    assert_eq!(h.app.ui.slides.settings.music.tracks.len(), MAX_TRACKS);
    let e = exec(&mut h, "slideshow.addMusic", json!({"path": wav.to_string_lossy()}));
    assert_eq!(e["ok"], false, "{e}");
    assert_eq!(h.app.ui.slides.settings.music.tracks.len(), MAX_TRACKS);
}

#[test]
fn old_saved_slideshows_move_into_the_catalog_and_are_kept_when_they_cannot() {
    use lcc_classic_slideshow::SavedSlideshow;
    let mut h = empty();
    let old = |name: &str, photos: Vec<u64>| SavedSlideshow { name: name.into(), settings: Default::default(), photos };
    h.app.ui.slides.saved = vec![old("Trip", vec![])];
    // no library: they stay where they are (they used to be dropped here)
    ok(&mut h, "slideshow.get", json!({}));
    assert_eq!(h.app.ui.slides.saved.len(), 1);

    let mut h = demo();
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(2).map(|p| p.0).collect();
    // one that exists already (a second with the same photos is the earlier move), one blank, one clashing
    ok(&mut h, "creation.save", json!({"kind": "slideshow", "name": "Done", "settings": {}, "ids": ids}));
    h.app.ui.slides.saved = vec![old("Done", ids.clone()), old("  ", ids.clone()), old("Done", ids[..1].to_vec())];
    ok(&mut h, "slideshow.get", json!({}));
    let names: Vec<String> = h.app.session.catalog.albums().filter(|a| a.creation.is_some()).map(|a| a.name.clone()).collect();
    assert_eq!(names, ["Done", "Saved Slideshow", "Done (2)"], "the same one is not repeated, the blank and the clash are renamed");
    assert!(h.app.ui.slides.saved.is_empty());

    // a save that fails keeps its entry (the others still move), says why once, and is tried again
    h.app.ui.slides.saved = vec![old("Broken", ids.clone()), old("Fine", ids.clone())];
    let mut tries = Vec::new();
    crate::slideshow_ui::migrate_saved_with(&mut h.app, &mut |app, name, s| {
        tries.push(name.to_string());
        if name == "Broken" {
            return Err("the catalog is read-only".into());
        }
        app.run("creation.save", json!({"kind": "slideshow", "name": name, "settings": s.settings, "ids": s.photos})).map(|_| ())
    });
    assert_eq!(tries, ["Broken", "Fine"]);
    assert_eq!(h.app.ui.slides.saved.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["Broken"], "what failed stays to be tried again");
    assert_eq!(h.app.ui.slides.saved_error.as_deref(), Some("the catalog is read-only"));
    assert_eq!(ok(&mut h, "slideshow.get", json!({}))["savedPending"], 0, "the real save works: it is moved now");
    assert!(h.app.ui.slides.saved.is_empty() && h.app.ui.slides.saved_error.is_none());
    assert!(lcc_engine::creations::find_creation(&h.app.session, lcc_layout::CreationKind::Slideshow, "Broken").is_some());
}

#[test]
fn a_dying_export_worker_frees_the_next_export() {
    let dir = lcc_testkit::TempDir::new("lc-slideshow-dies");
    let ids: Vec<u64> = demo().app.session.visible_cloned().iter().take(2).map(|p| p.0).collect();
    let pdf = |name: &str| json!({"format": "pdf", "path": dir.join(name).to_string_lossy(), "ids": ids, "size": 96});

    // in the background
    let mut h = demo();
    h.app.tasks.worker_dies = true;
    ok(&mut h, "slideshow.export", pdf("a.pdf"));
    assert!(h.step_until(T, |h| !h.app.ui.slides.export_busy), "the busy flag is still held");
    assert!(h.app.session.activity.list().is_empty(), "its row is gone");
    let st = ok(&mut h, "slideshow.exportStatus", json!({}));
    assert_eq!(st["running"], false, "{st}");
    assert!(st["error"].as_str().is_some_and(|e| e.contains("stopped unexpectedly")), "{st}");
    assert!(h.app.ui.slides.export_status.as_deref().is_some_and(|s| s.contains("stopped unexpectedly")));
    assert!(h.app.ui.toast().is_some_and(|t| t.kind == crate::ToastKind::Error));
    assert!(!dir.join("a.pdf").exists());
    h.app.tasks.worker_dies = false;
    let r = ok(&mut h, "slideshow.export", pdf("b.pdf"));
    assert_eq!(r["background"], true, "the next export starts: {r}");
    assert!(h.step_until(Duration::from_secs(300), |h| !h.app.ui.slides.export_busy));
    assert!(std::fs::read(dir.join("b.pdf")).unwrap().starts_with(b"%PDF"));

    // and waited for, on the calling thread
    let mut h = demo();
    h.app.tasks.worker_dies = true;
    let mut wait = pdf("c.pdf");
    wait["wait"] = json!(true);
    let e = exec(&mut h, "slideshow.export", wait.clone());
    assert!(e["error"].as_str().is_some_and(|m| m.contains("stopped unexpectedly")), "{e}");
    assert!(h.app.session.activity.list().is_empty());
    assert!(h.app.ui.slides.export_run.as_ref().is_none_or(|r| !r.running()), "a run that never ended is not left 'running'");
    h.app.tasks.worker_dies = false;
    ok(&mut h, "slideshow.export", wait);
    assert!(dir.join("c.pdf").exists());
}

#[test]
fn an_export_never_replaces_an_original_in_the_app() {
    let dir = lcc_testkit::TempDir::new("lc-slideshow-originals-ui");
    let mut h = demo();
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(2).map(|p| p.0).collect();
    for (n, f) in ["Show-002.jpg", "Show.pdf", "Show.mp4"].iter().enumerate() {
        std::fs::write(dir.join(f), b"ORIGINAL").unwrap();
        add_original(&mut h.app, &dir.join(f), 900_100 + n as u64);
    }
    let base = |format: &str| json!({"format": format, "dir": dir.to_string_lossy(), "name": "Show", "ids": ids, "size": 128, "wait": true});
    for (format, file) in [("jpeg", "Show-002.jpg"), ("pdf", "Show.pdf"), ("video", "Show.mp4")] {
        let e = exec(&mut h, "slideshow.export", base(format));
        assert_eq!(e["ok"], false, "{format}: {e}");
        assert!(e["error"].as_str().is_some_and(|m| m.contains("original") && m.contains(file)), "{format}: {e}");
        assert_eq!(std::fs::read(dir.join(file)).unwrap(), b"ORIGINAL", "{file}");
    }
    assert!(!dir.join("Show-001.jpg").exists(), "refused before the first frame was written");
    // the toolbar's wrapper goes through the same command
    let e = exec(&mut h, "slideshow.exportPdf", json!({"dir": dir.to_string_lossy(), "name": "Show", "ids": ids, "size": 96, "wait": true}));
    assert_eq!(e["ok"], false, "{e}");
    assert_eq!(std::fs::read(dir.join("Show.pdf")).unwrap(), b"ORIGINAL");
}

#[test]
fn the_show_commands_name_what_they_cannot_use() {
    let mut h = demo();
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().map(|p| p.0).collect();
    // a photo that is not in the catalog is named, as `slideshow.export` names it (it was dropped without a word)
    let e = exec(&mut h, "view.slideshow", json!({"ids": [ids[0], 777_777_777u64]}));
    assert_eq!(e["ok"], false, "{e}");
    assert!(e["error"].as_str().is_some_and(|m| m.contains("no photo 777777777")), "{e}");
    assert!(h.app.ui.slides.playing.is_none());
    // `ids: []` is no photos; a missing `ids` is the view
    assert_eq!(exec(&mut h, "view.slideshow", json!({"ids": []}))["ok"], false);
    ok(&mut h, "view.slideshow", json!({"seed": 1}));
    ok(&mut h, "slideshow.end", json!({}));
    // the seed is a whole number
    for bad in [json!({"seed": 1.5}), json!({"seed": 1.0}), json!({"seed": "7"})] {
        assert_eq!(exec(&mut h, "view.slideshow", bad.clone())["ok"], false, "{bad}");
    }
    // `interval`: 0 and NaN-like text are refused, a huge one is cut to the longest slide, `slideSecs` is its alias,
    // and a null `interval` does not hide it
    for bad in [json!({"interval": 0}), json!({"interval": "NaN"}), json!({"interval": -0.5}), json!({"interval": [1]})] {
        assert_eq!(exec(&mut h, "view.slideshow", bad.clone())["ok"], false, "{bad}");
    }
    ok(&mut h, "view.slideshow", json!({"interval": 1e9}));
    assert_eq!(h.app.ui.slides.playing.as_ref().map(|p| p.plan.hold), Some(600.0));
    ok(&mut h, "view.slideshow", json!({"slideSecs": 4.0}));
    assert_eq!(h.app.ui.slides.playing.as_ref().map(|p| p.plan.hold), Some(4.0));
    ok(&mut h, "view.slideshow", json!({"interval": null, "slideSecs": 3.0}));
    assert_eq!(h.app.ui.slides.playing.as_ref().map(|p| p.plan.hold), Some(3.0));
    // the show starts from the active photo: the first one, one outside the view, and with the order shuffled
    ok(&mut h, "library.select", json!({"ids": [ids[0]]}));
    ok(&mut h, "view.slideshow", json!({}));
    assert_eq!(h.app.ui.slides.playing.as_ref().map(|p| p.photos[0].0), Some(ids[0]));
    ok(&mut h, "slideshow.set", json!({"playback": {"random": true}}));
    ok(&mut h, "library.select", json!({"ids": [ids[2]]}));
    ok(&mut h, "view.slideshow", json!({"seed": 5}));
    assert_eq!(h.app.ui.slides.playing.as_ref().map(|p| p.photos.len()), Some(ids.len()), "a shuffled show keeps its order and all photos");
    assert_eq!(h.app.ui.slides.playing.as_ref().map(|p| p.photos[0].0), Some(ids[0]), "the list is as the view has it when the order is shuffled");
}

#[test]
fn the_toolbar_exports_forward_what_slideshow_export_takes_and_report_the_size_made() {
    let dir = lcc_testkit::TempDir::new("lc-slideshow-wrappers");
    let mut h = demo();
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(2).map(|p| p.0).collect();
    // a misspelled parameter is refused by the one parser, not forwarded as a default
    let e = exec(&mut h, "slideshow.exportPdf", json!({"dir": dir.to_string_lossy(), "qualtiy": 5}));
    assert!(e["error"].as_str().is_some_and(|m| m.contains("qualtiy")), "{e}");
    // `template` and `path` reach the export (they were dropped by the wrapper's own key list)
    let r = ok(
        &mut h,
        "slideshow.exportJpeg",
        json!({"path": dir.join("slides").to_string_lossy(), "ids": ids, "size": 96, "template": "Simple", "wait": true}),
    );
    assert_eq!(r["files"].as_array().map(Vec::len), Some(2), "{r}");
    // a video's size is the long side, rounded down to even, and the start reply says so
    let r =
        ok(&mut h, "slideshow.exportVideo", json!({"dir": dir.to_string_lossy(), "name": "Clip", "ids": ids, "width": 101, "height": 67, "fps": 4}));
    assert_eq!((r["width"].as_u64(), r["height"].as_u64()), (Some(100), Some(66)), "{r}");
    assert!(r.get("warning").is_some() && r.get("music").is_none(), "an export's start reply says `warning` like its end reply: {r}");
    assert!(h.step_until(Duration::from_secs(300), |h| !h.app.ui.slides.export_busy));
}

#[test]
fn the_command_listing_documents_the_slideshow_exports_from_the_parsers_keys() {
    let h = demo();
    let all = crate::control::all_commands(&h.app);
    let params_of = |id: &str| {
        all.as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == id)
            .and_then(|c| c["params"].as_str())
            .unwrap_or_else(|| panic!("{id} lists no params"))
            .to_string()
    };
    // the keys the parsers take, from the parsers' own refusal (`one of a, b, …`)
    let keys_of = |refusal: String| -> Vec<String> {
        let list = refusal.split("one of ").nth(1).unwrap().trim_end_matches(')').to_string();
        list.split(", ").map(str::to_string).collect()
    };
    let export_keys = keys_of(lcc_classic_slideshow::request::parse_export(&json!({"zzz": 1})).unwrap_err());
    let slide_keys = keys_of(lcc_classic_slideshow::request::parse_slide(&json!({"zzz": 1})).unwrap_err());
    assert!(export_keys.len() > 10 && slide_keys.len() > 5, "{export_keys:?} {slide_keys:?}");
    let export = params_of("slideshow.export");
    for k in &export_keys {
        assert!(export.contains(k.as_str()), "slideshow.export's listing does not name `{k}`");
    }
    let render = params_of("slideshow.renderSlide");
    for k in &slide_keys {
        assert!(render.contains(k.as_str()), "slideshow.renderSlide's listing does not name `{k}`");
    }
    for wrapper in ["slideshow.exportJpeg", "slideshow.exportPdf", "slideshow.exportVideo"] {
        let p = params_of(wrapper);
        assert!(p.contains("long side") && p.contains("slideshow.export"), "{wrapper}: {p}");
    }
    assert!(params_of("slideshow.exportStatus").contains("running"));
    assert!(params_of("slideshow.saveTemplate").contains("replace"));
}

#[test]
fn template_files_are_written_where_asked_never_over_an_original_and_imports_say_what_was_left() {
    let dir = lcc_testkit::TempDir::new("lc-slideshow-template-files");
    let mut h = demo();
    let original = dir.join("photo.jpg");
    std::fs::write(&original, b"ORIGINAL").unwrap();
    add_original(&mut h.app, &original, 900_200);
    let e = exec(&mut h, "slideshow.exportTemplate", json!({"name": "Default", "path": original.to_string_lossy()}));
    assert_eq!(e["ok"], false, "{e}");
    assert!(e["error"].as_str().is_some_and(|m| m.contains("original")), "{e}");
    assert_eq!(std::fs::read(&original).unwrap(), b"ORIGINAL");
    let out = dir.join("default.json");
    ok(&mut h, "slideshow.exportTemplate", json!({"name": "default", "path": out.to_string_lossy()}));
    assert!(out.exists(), "a built-in is found in any case and written");

    // an import says what the file had that the module has no place for (with the name the template got)
    let old = dir.join("old.json");
    let format = lcc_engine::legacy::SLIDESHOW_TEMPLATE_FORMAT;
    std::fs::write(
        &old,
        json!({"format": format, "version": 1, "name": "Old", "description": "text", "layout": {"backgroundImage": 424_242}}).to_string(),
    )
    .unwrap();
    h.app.ui.slides.legacy_migrated = true;
    let r = ok(&mut h, "slideshow.importTemplate", json!({"path": old.to_string_lossy()}));
    let notes = r["notes"].to_string();
    assert!(notes.contains("Old") && notes.contains("424242") && notes.contains("description"), "{notes}");
    // a template with nothing lost says nothing
    let r = ok(&mut h, "slideshow.importTemplate", json!({"path": out.to_string_lossy()}));
    assert_eq!(r["notes"], json!([]), "{r}");
}
