use std::path::{Path, PathBuf};
use std::time::Duration;

use lcc_catalog::{Op, PhotoId};
use serde_json::json;

use crate::LccApp;

struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn app_with_unread_photos(dir: &Path, count: usize) -> (LccApp, Vec<PhotoId>) {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir.join("files")).unwrap();
    let o = lcc_engine::export::ExportOptions { format: lcc_engine::export::ExportFormat::Png, ..Default::default() };
    let files: Vec<_> = (0..count)
        .map(|i| {
            let img = lcc_raster::Rgba8::from_fn(16, 12, |x, y| [(x * 9) as u8, (y * 11) as u8, i as u8, 255]);
            let file = dir.join("files").join(format!("photo-{i}.png"));
            std::fs::write(&file, lcc_engine::export::encode_image(&img, &o).unwrap()).unwrap();
            file
        })
        .collect();
    let mut session = lcc_engine::Session::new().with_fs();
    session.open_library(dir.join("lib"), false).unwrap();
    let r = session.execute("library.import", &json!({"paths": files.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>()})).unwrap();
    let ids: Vec<_> = r["imported"].as_array().unwrap().iter().map(|id| PhotoId(id.as_u64().unwrap())).collect();
    for id in &ids {
        let p = session.catalog.photo(*id).unwrap().clone();
        session
            .catalog
            .apply(Op::SetContent {
                id: *id,
                width: p.width,
                height: p.height,
                file_size: 0,
                content_hash: None,
                preview_only: None,
                preview_checked: p.preview_checked.clone(),
            })
            .unwrap();
    }
    std::fs::remove_file(files.last().unwrap()).unwrap();
    (LccApp::new(session, Default::default()), ids)
}

#[test]
fn unread_originals_are_read_in_the_background_and_an_offline_one_is_not_retried() {
    let dir = Dir(std::env::temp_dir().join(format!("lc-ui-read-originals-{}", std::process::id())));
    let (mut app, ids) = app_with_unread_photos(&dir.0, 3);
    let ctx = egui::Context::default();
    crate::read_originals::tick(&mut app);
    let rows = app.session.activity.list();
    assert!(rows.iter().any(|r| r.kind == "readOriginals" && r.label == crate::read_originals::LABEL && r.cancellable), "{rows:?}");
    assert!(crate::tasks::wait(&mut app, &ctx, Duration::from_secs(10)));
    assert!(app.session.activity.list().iter().all(|r| r.kind != "readOriginals"), "the row goes with the task");
    for id in &ids[..2] {
        let p = app.session.catalog.photo(*id).unwrap();
        assert!(p.content_hash.is_some() && p.file_size > 0, "photo {id:?} was read");
    }
    assert!(app.session.catalog.photo(ids[2]).unwrap().content_hash.is_none(), "the offline original stays unread");

    crate::read_originals::tick(&mut app);
    assert!(app.tasks.is_empty());
    crate::read_originals::wake(&mut app);
    crate::read_originals::tick(&mut app);
    assert!(app.tasks.is_empty(), "an import's wake-up doesn't retry it either");

    // issue #2236: nor does the next launch (the library is opened again: its reader starts afresh, and the record
    // of the original that is away is read back from the library folder)
    app.session.close_library().unwrap();
    app.session.open_library(dir.0.join("lib"), false).unwrap();
    let started = std::time::Instant::now();
    while !app.ui.originals.settled() {
        assert!(started.elapsed() < Duration::from_secs(10), "the record was never read back");
        crate::read_originals::tick(&mut app);
        assert!(app.tasks.is_empty(), "the original that is away is not read again at every launch");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(app.ui.originals.tried(ids[2]), "left out because it was away when last tried");
    assert!(app.session.catalog.photo(ids[2]).unwrap().content_hash.is_none());
}

#[test]
fn a_stopped_run_does_not_start_again_by_itself() {
    let dir = Dir(std::env::temp_dir().join(format!("lc-ui-read-originals-stop-{}", std::process::id())));
    let (mut app, _ids) = app_with_unread_photos(&dir.0, 2);
    let ctx = egui::Context::default();
    crate::read_originals::tick(&mut app);

    let row = app.session.activity.list().into_iter().find(|r| r.kind == "readOriginals").expect("a row");
    app.session.activity.cancel(row.id).unwrap();
    assert!(crate::tasks::wait(&mut app, &ctx, Duration::from_secs(10)));
    crate::read_originals::tick(&mut app);
    assert!(app.tasks.is_empty(), "a stopped run doesn't start again by itself");
}

#[test]
fn files_read_ahead_are_used_by_the_next_batches_each_read_once() {
    let dir = Dir(std::env::temp_dir().join(format!("lc-ui-read-originals-ahead-{}", std::process::id())));
    let (mut app, ids) = app_with_unread_photos(&dir.0, 9);
    let ctx = egui::Context::default();
    let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let real = app.session.media.file_probe.clone().expect("file access");
    let c = calls.clone();
    app.session.media.file_probe = Some(std::sync::Arc::new(move |path: &str| {
        c.lock().unwrap().push(path.to_string());
        real(path)
    }));
    crate::read_originals::use_batches_of(&mut app, 2);
    let mut batches = 0;
    loop {
        crate::read_originals::tick(&mut app);
        if app.tasks.is_empty() {
            break;
        }
        batches += 1;
        assert!(crate::tasks::wait(&mut app, &ctx, Duration::from_secs(10)));

        std::thread::sleep(Duration::from_millis(150));
    }
    assert_eq!(batches, 5, "batches of two");
    for id in &ids[..8] {
        assert!(app.session.catalog.photo(*id).unwrap().content_hash.is_some(), "photo {id:?} was read");
    }
    let mut read = calls.lock().unwrap().clone();
    read.sort();
    let n = read.len();
    read.dedup();
    assert_eq!((n, read.len()), (9, 9), "each original read once: {read:?}");
}

/// The background task compares each sidecar with the catalog's values as the command does (the sidecar is read with
/// the original, off the UI thread), and it writes no sidecar, with automatic writing on: what reading fills in (the
/// camera here) is not an edit.
#[test]
fn the_background_task_compares_sidecars_and_writes_none() {
    let dir = Dir(std::env::temp_dir().join(format!("lc-ui-read-originals-sidecars-{}", std::process::id())));
    let (mut app, ids) = app_with_unread_photos(&dir.0, 3);
    let ctx = egui::Context::default();
    let rating_in = |rating: u8| {
        format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="{rating}"/></rdf:RDF></x:xmpmeta>"#
        )
    };
    let rating = app.session.catalog.photo(ids[0]).unwrap().rating;
    let files = dir.0.join("files");
    std::fs::write(files.join("photo-0.xmp"), rating_in(rating)).unwrap();
    std::fs::write(files.join("photo-1.xmp"), rating_in(rating + 1)).unwrap();
    let before = (std::fs::read(files.join("photo-0.xmp")).unwrap(), std::fs::read(files.join("photo-1.xmp")).unwrap());
    let real = app.session.media.file_probe.clone().expect("file access");
    app.session.media.file_probe = Some(std::sync::Arc::new(move |path: &str| {
        let mut info = real(path)?;
        info.meta.camera = "Fixture Camera".into();
        Ok(info)
    }));
    app.session.xmp.auto_write = true;
    crate::read_originals::tick(&mut app);
    assert!(crate::tasks::wait(&mut app, &ctx, Duration::from_secs(10)));
    app.session.flush_sidecar_writes();
    assert_eq!(app.session.catalog.photo(ids[0]).unwrap().meta.camera, "Fixture Camera", "the read filled in the camera");
    let said = app.ui.toast().map(|t| t.text.to_string()).unwrap_or_default();
    assert!(said.contains("metadata conflicts") && said.contains(": 1."), "the disagreement is said: {said}");
    assert_eq!(app.session.xmp_status(ids[0]), lcc_catalog::XmpStatus::InSync);
    assert_eq!(app.session.xmp_status(ids[1]), lcc_catalog::XmpStatus::Conflict);
    assert_eq!(app.session.xmp_status(ids[2]), lcc_catalog::XmpStatus::Unknown, "the offline original is not read, nor compared");
    let after = (std::fs::read(files.join("photo-0.xmp")).unwrap(), std::fs::read(files.join("photo-1.xmp")).unwrap());
    assert!(after == before, "no sidecar was written");
    assert!(!files.join("photo-2.xmp").exists());
}

/// Import Alternatives brings a browsed frame in without reading it (issue #2522: a browse may leave it
/// without hashes): the reply's `originalsToRead` wakes the reader, which reads it now, not at the
/// next launch.
#[test]
fn importing_an_alternative_wakes_the_reader_for_a_frame_browsed_without_hashes() {
    let dir = Dir(std::env::temp_dir().join(format!("lc-ui-read-originals-add-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&dir.0);
    let card = dir.0.join("card");
    std::fs::create_dir_all(&card).unwrap();
    let o = lcc_engine::export::ExportOptions { format: lcc_engine::export::ExportFormat::Png, ..Default::default() };
    let img = lcc_raster::Rgba8::from_fn(16, 12, |x, y| [(x * 9) as u8, (y * 11) as u8, 40, 255]);
    std::fs::write(card.join("c.png"), lcc_engine::export::encode_image(&img, &o).unwrap()).unwrap();
    let mut other = img.clone();
    other.data[0][1] = 200;
    std::fs::write(card.join("o.png"), lcc_engine::export::encode_image(&other, &o).unwrap()).unwrap();
    let mut session = lcc_engine::Session::new().with_fs();
    session.open_library(dir.0.join("lib"), false).unwrap();
    session.execute("library.import", &json!({"paths": [card.to_string_lossy()], "mode": "add", "local": true})).unwrap();
    session.execute("library.import", &json!({"paths": [card.join("o.png").to_string_lossy()]})).unwrap();
    let original = session.catalog.photos().find(|p| !p.local).expect("the photo in the library").id;
    let p = session.catalog.photos().find(|p| p.local).expect("a browsed record").clone();
    // as a sparse read leaves a raw: no hashes
    session
        .catalog
        .apply(Op::SetContent {
            id: p.id,
            width: p.width,
            height: p.height,
            file_size: p.file_size,
            content_hash: None,
            preview_only: None,
            preview_checked: p.preview_checked.clone(),
        })
        .unwrap();
    let mut app = LccApp::new(session, Default::default());
    let ctx = egui::Context::default();
    let started = std::time::Instant::now();
    while !app.ui.originals.settled() {
        assert!(started.elapsed() < Duration::from_secs(10), "the reader never settled");
        crate::read_originals::tick(&mut app);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(app.tasks.is_empty(), "a browsed record is not the reader's");
    app.run("photo.showAlternatives", json!({"id": original.0})).unwrap();
    let r = app.run("photo.importAlternatives", json!({"ids": [p.id.0], "sameEdit": false})).unwrap();
    assert_eq!(r["originalsToRead"], 1, "{r}");
    assert!(!app.ui.originals.settled(), "the reply woke the reader");
    crate::read_originals::tick(&mut app);
    assert!(crate::tasks::wait(&mut app, &ctx, Duration::from_secs(10)));
    assert!(app.session.catalog.photo(p.id).unwrap().content_hash.is_some(), "read now, not at the next launch");
}
