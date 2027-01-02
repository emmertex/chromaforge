use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::state::Dialog;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);

fn has(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

fn names(dir: &std::path::Path) -> Vec<std::ffi::OsString> {
    let mut v: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name()).collect();
    v.sort();
    v
}

#[test]
fn open_library_on_a_lightroom_catalog_offers_its_import() {
    let dir = lcc_testkit::TempDir::new("lc-ui-openlrcat");
    let _ = std::fs::remove_dir_all(&dir);
    let lib = dir.join(lcc_brand::LIBRARY_DEFAULT);
    let lr = dir.join("Lightroom");
    std::fs::create_dir_all(lr.join("Lightroom Catalog Previews.lrdata")).unwrap();
    std::fs::create_dir_all(lr.join("Lightroom Catalog.lrcat-data")).unwrap();
    std::fs::create_dir_all(lr.join("Backups")).unwrap();
    let lrcat = lr.join("Lightroom Catalog.lrcat");
    std::fs::write(&lrcat, b"not really SQLite").unwrap();
    let before = names(&lr);

    let mut session = lcc_engine::Session::new().with_fs();
    session.open_library(&lib, true).unwrap();
    let photos = session.catalog.len();
    assert!(photos > 0);
    let picked = lr.to_string_lossy().to_string();
    let png = |img: &lcc_raster::Rgba8| {
        lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(img), &lcc_codecs::EncodeMeta::default()).unwrap_or_default()
    };
    let services = Services {
        pick_folder: Some(Box::new(move || Some(picked.clone()))),
        png: Some(Box::new(png)),
        write: Some(Box::new(|p: &str, b: &[u8]| std::fs::write(p, b).map_err(|e| e.to_string()))),
        ..Default::default()
    };
    let mut h = Headless::new(LccApp::new(session, services), [1200.0, 800.0], 1.0);
    h.step();

    let r = h.app.run("app.openLibrary", json!({})).unwrap();
    assert_eq!(r["opened"], false, "{r}");
    assert_eq!(r["lightroomCatalog"], json!(lrcat.to_string_lossy()), "{r}");
    h.step();
    h.step();
    assert!(
        matches!(&h.app.ui.dialog, Some(Dialog::LightroomCatalog { catalog: Some(c), .. }) if *c == lrcat.to_string_lossy()),
        "{:?}",
        h.app.ui.dialog
    );
    assert!(has(&h, "button:dialogOk") && has(&h, "button:dialogCancel"));

    assert_eq!(h.app.session.library.as_ref().map(|l| l.dir.clone()), Some(lib.clone()));
    assert_eq!(h.app.session.catalog.len(), photos);
    assert_eq!(names(&lr), before);
    if let Some(p) = lcc_brand::env_os("TEST_SHOTS") {
        let r = h.request("ui.screenshot", json!({"path": std::path::Path::new(&p).join("prompt-891.png").to_string_lossy(), "headless": true}), T);
        assert_eq!(r["ok"], true, "{r}");
    }

    assert_eq!(h.request("ui.clickWidget", json!({"id": "button:dialogCancel"}), T)["ok"], true);
    h.step();
    assert!(h.app.ui.dialog.is_none());
    assert!(h.app.lightroom.is_none() && h.app.lightroom_last.is_none());

    let r = h.app.run("app.openLibrary", json!({"path": lr.join("Lightroom Catalog Previews.lrdata").to_string_lossy()})).unwrap();
    assert_eq!(r["lightroomCatalog"], json!(lrcat.to_string_lossy()), "{r}");
    h.step();
    h.step();

    assert_eq!(h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), T)["ok"], true);
    h.step();
    assert!(
        matches!(&h.app.ui.dialog, Some(Dialog::LightroomDestination { catalog, .. }) if *catalog == lrcat.to_string_lossy()),
        "{:?}",
        h.app.ui.dialog
    );

    assert_eq!(h.request("ui.clickWidget", json!({"id": "radio:lightroomDestination-open"}), T)["ok"], true);
    h.step();
    assert_eq!(h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), T)["ok"], true);
    h.step();

    assert!(!matches!(h.app.ui.dialog, Some(Dialog::LightroomCatalog { .. } | Dialog::LightroomDestination { .. })));
    assert!(h.step_until(T, |h| h.app.lightroom.is_none()));
    assert!(matches!(&h.app.ui.dialog, Some(Dialog::LightroomResult { summary, first: None, .. }) if summary.contains("failed")));
    let last = h.app.lightroom_last.clone().unwrap_or_default();
    assert_eq!(last["path"], json!(lrcat), "{last}");
    assert_eq!(h.app.session.library.as_ref().map(|l| l.dir.clone()), Some(lib.clone()));
    assert_eq!(names(&lr), before, "the catalog is only read");

    crate::tests_lightroom_destination::wait_for_background(&mut h);
    drop(h);
    lcc_testkit::remove_dir_settled(&dir);
}

/// A Capture One catalog is refused in its own name, with the button that imports it.
#[test]
fn open_library_on_a_capture_one_catalog_says_capture_one() {
    let root = lcc_testkit::TempDir::new("open-c1");
    let folder = root.join("Work.cocatalog");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("Work.cocatalogdb"), b"").unwrap();
    let mut h = Headless::new(LccApp::new(lcc_engine::Session::new().with_fs(), Services { png: None, ..Default::default() }), [1200.0, 800.0], 1.0);
    h.step();
    let r = h.app.run("app.openLibrary", json!({"path": folder.to_string_lossy()})).unwrap();
    assert_eq!(r["opened"], false, "{r}");
    h.step();
    h.step();
    assert!(matches!(&h.app.ui.dialog, Some(Dialog::LightroomCatalog { .. })), "{:?}", h.app.ui.dialog);
    let shown = h.painted_text().join(" ");
    assert!(shown.contains("This is a Capture One catalog") && !shown.contains("This is a Lightroom catalog"), "{shown}");
}
