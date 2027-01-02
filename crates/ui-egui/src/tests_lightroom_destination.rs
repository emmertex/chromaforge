use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::state::{Dialog, LightroomImport};
use crate::tests_lightroom_streamed::fixture;
use crate::{LccApp, Services, UiState};

const T: Duration = Duration::from_secs(20);

struct Fixture {
    root: PathBuf,

    lib: PathBuf,

    lrcat: PathBuf,
}

impl Fixture {
    fn new(tag: &str) -> Fixture {
        let root = std::env::temp_dir().join(format!("lc-ui-lrdest-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let lr = root.join("Lightroom");
        std::fs::create_dir_all(&lr).unwrap();
        let lrcat = lr.join("Travel.lrcat");
        std::fs::write(&lrcat, b"not really SQLite").unwrap();
        Fixture { lib: root.join("Library"), root, lrcat }
    }

    fn app(&self, empty: bool) -> App {
        let mut session = lcc_engine::Session::new().with_fs();
        session.open_library(&self.lib, !empty).unwrap();
        let png = |img: &lcc_raster::Rgba8| {
            lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(img), &lcc_codecs::EncodeMeta::default()).unwrap_or_default()
        };

        let services = Services {
            pick_folder: Some(Box::new(|| None)),
            png: Some(Box::new(png)),
            write: Some(Box::new(|p: &str, b: &[u8]| std::fs::write(p, b).map_err(|e| e.to_string()))),
            ..Default::default()
        };
        let mut h = Headless::new(LccApp::new(session, services), [1200.0, 800.0], 1.0);
        h.step();
        App(h)
    }

    fn lrcat(&self) -> String {
        self.lrcat.to_string_lossy().into_owned()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        lcc_testkit::remove_dir_settled(&self.root);
    }
}

pub(crate) struct App(Headless);

impl std::ops::Deref for App {
    type Target = Headless;
    fn deref(&self) -> &Headless {
        &self.0
    }
}

impl std::ops::DerefMut for App {
    fn deref_mut(&mut self) -> &mut Headless {
        &mut self.0
    }
}

impl Drop for App {
    fn drop(&mut self) {
        wait_for_background(&mut self.0);
    }
}

pub(crate) fn wait_for_background(h: &mut Headless) {
    h.settle(Duration::from_secs(60));
    h.step_until(Duration::from_secs(60), |h| {
        !h.busy() && h.app.session.activity.list().is_empty() && h.app.session.media.rendered.queued_bytes() == 0
    });
}

fn has(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

fn click(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.step();
}

fn open_dir(h: &Headless) -> Option<PathBuf> {
    h.app.session.library.as_ref().map(|l| l.dir.clone())
}

fn destination(h: &Headless) -> Option<(bool, String, String, bool)> {
    match &h.app.ui.dialog {
        Some(Dialog::LightroomDestination { new_library, name, location, dont_ask, .. }) => {
            Some((*new_library, name.clone(), location.clone(), *dont_ask))
        }
        _ => None,
    }
}

fn import_ends(h: &mut Headless, lrcat: &Path) -> Value {
    assert!(h.step_until(T, |h| h.app.lightroom.is_none()), "the import never ended");
    let last = h.app.lightroom_last.clone().unwrap_or_default();
    assert_eq!(last["path"], json!(lrcat), "the import was of this catalog: {last}");
    last
}

fn shot(h: &mut Headless, name: &str) {
    if let Some(p) = lcc_brand::env_os("TEST_SHOTS") {
        let r = h.request("ui.screenshot", json!({"path": Path::new(&p).join(name).to_string_lossy(), "headless": true}), T);
        assert_eq!(r["ok"], true, "{r}");
    }
}

#[test]
fn the_window_asks_and_merge_imports_into_the_open_library() {
    let f = Fixture::new("merge");
    let mut h = f.app(false);
    let photos = h.app.session.catalog.len();
    assert!(photos > 0);

    let r = h.app.run("file.importLightroom", json!({"path": f.lrcat()})).unwrap();
    assert_eq!(r, json!({"asking": true, "path": f.lrcat(), "into": "new"}));
    h.step();
    h.step();

    assert_eq!(destination(&h), Some((true, "Travel".into(), f.root.to_string_lossy().into_owned(), false)));
    for id in [
        "radio:lightroomDestination-open",
        "radio:lightroomDestination-new",
        "field:lightroomLibraryName",
        "field:lightroomLibraryLocation",
        "button:lightroomLibraryChoose",
        "check:lightroomDontAsk",
        "button:dialogOk",
        "button:dialogCancel",
    ] {
        assert!(has(&h, id), "{id} is missing");
    }
    assert!(h.app.lightroom.is_none() && h.app.lightroom_last.is_none(), "nothing starts before the answer");
    shot(&mut h, "lightroom-destination-2672.png");

    click(&mut h, "radio:lightroomDestination-open");
    assert_eq!(destination(&h).map(|d| d.0), Some(false));
    click(&mut h, "button:dialogOk");
    assert!(destination(&h).is_none());
    assert!(h.app.lightroom.is_some() || h.app.lightroom_last.is_some(), "the import started");
    import_ends(&mut h, &f.lrcat);
    assert_eq!(open_dir(&h), Some(f.lib.clone()), "into the library open before");
    assert_eq!(h.app.session.catalog.len(), photos);
    assert!(!f.root.join("Travel").exists(), "no library was made");
    assert_eq!(h.app.ui.settings.lightroom_import, LightroomImport::Ask, "it asks again next time");
}

#[test]
fn create_a_new_library_opens_it_before_the_import_starts() {
    let f = Fixture::new("new");
    fixture::catalog(&f.root.join("Lightroom"), "Travel", 1);
    let mut h = f.app(false);
    h.app.run("file.importLightroom", json!({"path": f.lrcat()})).unwrap();
    h.step();
    h.step();
    assert_eq!(destination(&h).map(|d| d.0), Some(true));

    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
    let new = f.root.join("Travel");
    assert_eq!(r["result"]["path"], json!(f.lrcat()), "{r}");
    // (the catalog's label names are read first, and there is nothing to ask about them)
    assert!(h.step_until(T, |h| open_dir(h) == Some(new.clone())), "{:?}", h.app.lightroom_last);
    assert!(lcc_engine::library::is_library(&new));
    assert_eq!(h.app.ui.settings.library_path, new.to_string_lossy(), "opened at the next launch");
    assert!(h.app.ui.settings.recent_libraries.contains(&f.lib.to_string_lossy().into_owned()), "the old one is a recent library");
    import_ends(&mut h, &f.lrcat);
    assert_eq!(open_dir(&h), Some(new));
}

#[test]
fn cancel_does_nothing() {
    let f = Fixture::new("cancel");
    let mut h = f.app(false);
    h.app.run("file.importLightroom", json!({"path": f.lrcat()})).unwrap();
    h.step();
    h.step();
    assert!(destination(&h).is_some());
    click(&mut h, "button:dialogCancel");
    assert!(h.app.ui.dialog.is_none());
    assert!(h.app.lightroom.is_none() && h.app.lightroom_last.is_none());
    assert_eq!(open_dir(&h), Some(f.lib.clone()));
    assert!(!f.root.join("Travel").exists());
}

#[test]
fn an_empty_library_opens_the_window_on_merge() {
    if lcc_engine::fonts::BUILD_LANGUAGE.is_some() {
        lcc_testkit::skip!(Fonts, "a single-language build offers only its language and English");
        return;
    }
    let f = Fixture::new("empty");
    let mut h = f.app(true);
    let r = h.app.run("file.importLightroom", json!({"path": f.lrcat()})).unwrap();
    assert_eq!(r["into"], "open", "{r}");
    h.step();
    assert!(matches!(&h.app.ui.dialog, Some(Dialog::LightroomDestination { new_library: false, photos: 0, .. })), "{:?}", h.app.ui.dialog);

    if lcc_brand::env_os("TEST_SHOTS").is_some() {
        h.app.run("app.language.french", json!({})).unwrap();
        h.step();
        h.step();
        shot(&mut h, "lightroom-destination-empty-fr-2672.png");
        h.app.run("app.language.english", json!({})).unwrap();
    }
}

#[test]
fn dont_ask_again_merges_from_then_on_and_is_saved() {
    let f = Fixture::new("dontask");
    let mut h = f.app(false);
    h.app.run("file.importLightroom", json!({"path": f.lrcat()})).unwrap();
    h.step();
    h.step();

    click(&mut h, "check:lightroomDontAsk");
    assert_eq!(destination(&h).map(|d| d.3), Some(false));
    click(&mut h, "radio:lightroomDestination-open");
    click(&mut h, "check:lightroomDontAsk");
    assert_eq!(destination(&h).map(|d| d.3), Some(true));
    click(&mut h, "button:dialogOk");
    assert_eq!(h.app.ui.settings.lightroom_import, LightroomImport::AlwaysMerge);
    import_ends(&mut h, &f.lrcat);

    let saved = serde_json::to_string(&h.app.ui).unwrap();
    assert!(saved.contains(r#""lightroomImport":"alwaysMerge""#), "{saved}");
    let back: UiState = serde_json::from_str(&saved).unwrap();
    assert_eq!(back.settings.lightroom_import, LightroomImport::AlwaysMerge);

    let r = h.app.run("file.importLightroom", json!({"path": f.lrcat()})).unwrap();
    assert_eq!(r["running"], true, "{r}");
    assert!(destination(&h).is_none());
    import_ends(&mut h, &f.lrcat);
}

#[test]
fn old_and_odd_settings_files_ask() {
    let old: UiState = serde_json::from_str(r#"{"settings": {"startupView": "detail"}}"#).unwrap();
    assert_eq!(old.settings.lightroom_import, LightroomImport::Ask);
    let odd: UiState = serde_json::from_str(r#"{"settings": {"lightroomImport": "sometimes", "startupView": "detail"}}"#).unwrap();
    assert_eq!(odd.settings.lightroom_import, LightroomImport::Ask);
    assert_eq!(odd.settings.startup_view, crate::state::StartupView::Detail, "the rest of the file still loads");
}

#[test]
fn settings_general_switches_the_question_off_and_on() {
    let f = Fixture::new("settings");
    let mut h = f.app(false);
    h.app.run("app.settings", json!({})).unwrap();
    h.step();
    h.step();
    click(&mut h, "button:settingsLightroomImport-1");
    assert_eq!(h.app.ui.settings.lightroom_import, LightroomImport::AlwaysMerge);
    shot(&mut h, "settings-lightroom-import-2672.png");
    click(&mut h, "button:settingsLightroomImport-0");
    assert_eq!(h.app.ui.settings.lightroom_import, LightroomImport::Ask);
}

#[test]
fn a_folder_that_isnt_empty_is_refused_and_the_window_stays() {
    let f = Fixture::new("notempty");
    std::fs::create_dir_all(f.root.join("Travel")).unwrap();
    std::fs::write(f.root.join("Travel").join("notes.txt"), b"mine").unwrap();
    let mut h = f.app(false);
    h.app.run("file.importLightroom", json!({"path": f.lrcat()})).unwrap();
    h.step();
    h.step();

    assert_eq!(destination(&h).map(|d| d.1), Some("Travel 2".to_string()));

    if let Some(Dialog::LightroomDestination { name, .. }) = h.app.ui.dialog.as_mut() {
        *name = "Travel".into();
    }
    click(&mut h, "button:dialogOk");
    assert!(destination(&h).is_some(), "the window stays to be corrected");
    let toast = h.app.ui.toast().cloned().map(|t| t.text).unwrap_or_default();
    assert!(toast.contains("isn't empty"), "{toast}");
    assert_eq!(open_dir(&h), Some(f.lib.clone()));
    assert!(h.app.lightroom.is_none() && h.app.lightroom_last.is_none());

    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], false, "{r}");
    assert!(destination(&h).is_some());
}

#[test]
fn into_acts_without_the_window() {
    let f = Fixture::new("into");
    let mut h = f.app(false);
    for bad in [json!({"path": f.lrcat(), "into": "elsewhere"}), json!({"path": f.lrcat(), "into": "new", "location": "relative/dir"})] {
        let err = h.app.run("file.importLightroom", bad.clone()).unwrap_err();
        assert!(err.contains("file.importLightroom"), "{bad}: {err}");
    }

    let missing = f.root.join("Gone.lrcat");
    let err = h.app.run("file.importLightroom", json!({"path": missing.to_string_lossy(), "into": "new"})).unwrap_err();
    assert!(err.contains("no Lightroom catalog"), "{err}");
    assert!(!f.root.join("Gone").exists());
    assert!(destination(&h).is_none() && h.app.lightroom_last.is_none());

    let elsewhere = f.root.join("Libraries");
    let r = h
        .app
        .run("file.importLightroom", json!({"path": f.lrcat(), "into": "new", "name": "Trips", "location": elsewhere.to_string_lossy()}))
        .unwrap();
    assert_eq!(r["library"]["name"], "Trips", "{r}");
    assert_eq!(open_dir(&h), Some(elsewhere.join("Trips")));
    assert!(destination(&h).is_none());
    import_ends(&mut h, &f.lrcat);

    let r = h.app.run("file.importLightroom", json!({"path": f.lrcat(), "into": "open"})).unwrap();
    assert_eq!(r["running"], true, "{r}");
    let err = h.app.run("file.importLightroom", json!({"path": f.lrcat(), "into": "new", "name": "Again"})).unwrap_err();
    assert!(err.contains("already running"), "{err}");
    assert!(!elsewhere.join("Again").exists());

    assert!(h.app.run("file.importLightroom", json!({"path": f.lrcat()})).is_err());
    assert!(destination(&h).is_none());
    import_ends(&mut h, &f.lrcat);
    assert_eq!(open_dir(&h), Some(elsewhere.join("Trips")));
}

#[test]
fn a_library_in_memory_merges_without_asking() {
    let f = Fixture::new("memory");
    let mut h = Headless::new(LccApp::new(lcc_engine::Session::with_demo(), Services::default()), [1200.0, 800.0], 1.0);
    h.step();
    let r = h.app.run("file.importLightroom", json!({"path": f.lrcat()})).unwrap();
    assert_eq!(r["running"], true, "{r}");
    assert!(destination(&h).is_none());
    import_ends(&mut h, &f.lrcat);
}

#[test]
fn merge_is_refused_when_another_library_was_opened_meanwhile() {
    let f = Fixture::new("stale");
    let mut h = f.app(false);
    h.app.run("file.importLightroom", json!({"path": f.lrcat()})).unwrap();
    h.step();
    click(&mut h, "radio:lightroomDestination-open");
    let other = f.root.join("Other");
    let dialog = h.app.ui.dialog.take();
    h.app.run("app.openLibrary", json!({"path": other.to_string_lossy()})).unwrap();
    let stale = dialog.clone();
    h.app.ui.dialog = dialog;
    h.step();
    click(&mut h, "button:dialogOk");
    assert!(h.app.ui.dialog.is_none(), "the window closes: the library it named is gone");
    // confirm's own error, not the last toast: another notice (the library switch's, on macOS)

    let stale = stale.unwrap();
    let err = crate::lightroom_destination::confirm(&mut h.app, &stale).unwrap_err();
    assert!(err.contains("nothing was imported"), "{err}");
    assert!(h.app.lightroom.is_none() && h.app.lightroom_last.is_none());
    assert_eq!(open_dir(&h), Some(other));
}

#[test]
fn a_new_library_is_refused_when_another_library_was_opened_meanwhile() {
    let f = Fixture::new("stale-new");
    let mut h = f.app(false);
    h.app.run("file.importLightroom", json!({"path": f.lrcat()})).unwrap();
    h.step();
    click(&mut h, "radio:lightroomDestination-new");
    let other = f.root.join("Other");
    let dialog = h.app.ui.dialog.take();
    let target = match &dialog {
        Some(crate::state::Dialog::LightroomDestination { name, location, .. }) => std::path::Path::new(location).join(name),
        _ => panic!("the destination window is up"),
    };
    h.app.run("app.openLibrary", json!({"path": other.to_string_lossy()})).unwrap();
    let stale = dialog.clone();
    h.app.ui.dialog = dialog;
    h.step();
    click(&mut h, "button:dialogOk");
    assert!(h.app.ui.dialog.is_none(), "the window closes: the library it named is gone");
    // confirm's own error, not the last toast: another notice (the library switch's, on macOS)

    let stale = stale.unwrap();
    let err = crate::lightroom_destination::confirm(&mut h.app, &stale).unwrap_err();
    assert!(err.contains("nothing was imported"), "{err}");
    assert!(h.app.lightroom.is_none() && h.app.lightroom_last.is_none());
    assert_eq!(open_dir(&h), Some(other));
    assert!(!target.exists(), "no library was made at {}", target.display());
}

/// The window asking, at `size`, with or without a folder picker; and the window's rect once it has settled.
fn asking(f: &Fixture, size: crate::theme::UiFontSize, picker: bool) -> (App, egui::Id, egui::Rect) {
    let mut h = f.app(true);
    h.app.ui.settings.ui_font_size = size;
    if !picker {
        h.app.services.pick_folder = None;
    }
    h.app.run("file.importLightroom", json!({"path": f.lrcat()})).unwrap();
    for _ in 0..7 {
        h.step();
    }
    let Some(dlg) = h.app.ui.dialog.clone() else { panic!("the window is up") };
    let id = crate::panels::dialogs::window_id(&dlg);
    let rect = window_rect(&h, id);
    (h, id, rect)
}

fn window_rect(h: &Headless, id: egui::Id) -> egui::Rect {
    h.view.ctx.memory(|m| m.area_rect(id)).expect("the window")
}

fn widget_rect(h: &Headless, id: &str) -> egui::Rect {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r).unwrap_or_else(|| panic!("{id} is missing"))
}

#[test]
fn the_window_keeps_its_size_while_the_pointer_moves() {
    for picker in [true, false] {
        for size in crate::theme::UiFontSize::ALL {
            let f = Fixture::new("size");
            let (mut h, id, before) = asking(&f, size, picker);
            for i in 0..60 {
                h.app.synthetic.push(egui::Event::PointerMoved(egui::pos2(300.0 + (i % 7) as f32, 300.0 + (i % 5) as f32)));
                h.step();
            }
            assert_eq!(window_rect(&h, id), before, "{size:?}, folder picker {picker}: the window doesn't grow by itself");
        }
    }
}

#[test]
fn the_location_field_fills_the_row_beside_choose() {
    for size in crate::theme::UiFontSize::ALL {
        let f = Fixture::new("row");
        let (mut h, _, window) = asking(&f, size, true);
        shot(&mut h, &format!("lightroom-destination-{size:?}.png"));
        let name = widget_rect(&h, "field:lightroomLibraryName");
        let field = widget_rect(&h, "field:lightroomLibraryLocation");
        let button = widget_rect(&h, "button:lightroomLibraryChoose");
        assert!(window.contains_rect(field) && window.contains_rect(button), "{size:?}: both are inside {window:?}: {field:?}, {button:?}");
        assert!((field.left() - name.left()).abs() < 1.0, "{size:?}: the fields line up: {name:?}, {field:?}");
        assert!((button.right() - name.right()).abs() < 1.0, "{size:?}: the row ends where the one above does: {name:?}, {button:?}");
        let nth = |id: &str| h.app.widgets.iter().position(|(w, _)| w == id);
        assert!(nth("field:lightroomLibraryLocation") < nth("button:lightroomLibraryChoose"), "Tab goes from the field to the button");
        let gap = button.left() - field.right();
        assert!((0.0..=12.0).contains(&gap), "{size:?}: the button sits right after the field: {field:?}, {button:?}");
        assert!((field.center().y - button.center().y).abs() < 2.0, "{size:?}: on one line: {field:?}, {button:?}");

        let f = Fixture::new("row-bare");
        let (h, _, bare) = asking(&f, size, false);
        assert!(!has(&h, "button:lightroomLibraryChoose"), "no picker, no button");
        let field = widget_rect(&h, "field:lightroomLibraryLocation");
        assert!((field.right() - name.right()).abs() < 1.0, "{size:?}: without a button the field takes the row: {name:?}, {field:?}");
        assert_eq!(bare.width(), window.width(), "{size:?}: the window is as wide either way");
    }
}

/// A Capture One catalog is a folder, a package or its database: the window asks where it goes as for a `.lrcat`.
#[test]
fn a_capture_one_catalog_folder_is_asked_about() {
    let f = Fixture::new("c1-folder");
    let folder = f.root.join("Work.cocatalog");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("Work.cocatalogdb"), b"not really SQLite").unwrap();
    let mut h = f.app(false);
    let r = h.app.run("file.importLightroom", json!({"path": folder.to_string_lossy()})).unwrap();
    assert_eq!(r["asking"], true, "{r}");
    let params = json!({"path": folder.to_string_lossy(), "into": "new", "name": "Taken over", "location": f.root.to_string_lossy(), "labelColors": {"Keeper": "red"}});
    let refused = h.app.run("file.importLightroom", params);
    assert!(refused.as_ref().is_err_and(|e| e.contains("labelColors")), "{refused:?}");
    assert!(!f.root.join("Taken over").exists(), "no empty library is left behind");
    let missing = f.root.join("Gone.cocatalog");
    assert!(h.app.run("file.importLightroom", json!({"path": missing.to_string_lossy()})).is_err());
}
