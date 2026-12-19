//! LRC-LIB-CATALOG-IMPORT: Import Lightroom Publish Services reads the catalog in the background, under a row in the
//! activity stack that can stop it, and says how it went.
#![cfg(not(target_arch = "wasm32"))]

use std::path::PathBuf;
use std::time::Duration;

use serde_json::json;

use crate::LccApp;

struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// An app on an empty library at `dir/lib`, and a file named like a catalog that isn't one.
fn app(tag: &str) -> (Dir, LccApp, PathBuf) {
    let dir = Dir(std::env::temp_dir().join(format!("lc-ui-lrpub-{tag}-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&dir.0);
    std::fs::create_dir_all(&dir.0).unwrap();
    let catalog = dir.0.join("Catalog.lrcat");
    std::fs::write(&catalog, b"not a catalog").unwrap();
    let mut session = lcc_engine::Session::new().with_fs();
    session.open_library(dir.0.join("lib"), false).unwrap();
    (dir, LccApp::new(session, Default::default()), catalog)
}

#[test]
fn the_catalog_is_read_in_the_background_and_a_failure_is_said() {
    let (_dir, mut app, catalog) = app("bg");
    let ctx = egui::Context::default();
    let r = app.run("library.importLightroomPublish", json!({"path": catalog.to_string_lossy()})).unwrap();
    assert_eq!(r["background"], true, "{r}");
    let row = app.session.activity.list().into_iter().find(|t| t.kind == "lightroom").expect("a Lightroom row");
    assert_eq!(row.label, crate::lightroom_publish::LABEL);
    assert!(row.cancellable, "the read can stop");
    // one Lightroom catalog task at a time
    let busy = app.run("library.importLightroom", json!({"path": catalog.to_string_lossy()})).unwrap_err();
    assert!(busy.contains("already running"), "{busy}");
    assert!(crate::tasks::wait(&mut app, &ctx, Duration::from_secs(10)));
    assert!(!app.session.activity.list().iter().any(|t| t.kind == "lightroom"), "the row is gone once it ends");
    assert!(app.ui.toast().is_some_and(|t| t.text.starts_with("Lightroom publish import failed")), "{:?}", app.ui.toasts);

    // agents get the engine's answer in place; no path is refused, not asked for, without a file dialog
    assert!(app.run("library.importLightroomPublish", json!({"path": catalog.to_string_lossy(), "wait": true})).is_err());
    assert!(app.run("library.importLightroomPublish", json!({})).unwrap_err().contains("missing path"));
    assert!(app.tasks.is_empty());
}

#[test]
fn the_rows_cancel_stops_the_read() {
    let (_dir, mut app, catalog) = app("stop");
    let ctx = egui::Context::default();
    app.tasks.start_delay = Some(Duration::from_millis(300));
    app.run("library.importLightroomPublish", json!({"path": catalog.to_string_lossy()})).unwrap();
    let row = app.session.activity.list().into_iter().find(|t| t.kind == "lightroom").unwrap();
    app.session.activity.cancel(row.id).unwrap();
    assert!(crate::tasks::wait(&mut app, &ctx, Duration::from_secs(10)));
    assert!(app.ui.toast().is_some_and(|t| t.text == "Lightroom import cancelled"), "{:?}", app.ui.toasts);
    assert!(app.session.execute("publish.services", &json!({})).unwrap()["services"].as_array().unwrap().is_empty());
}
