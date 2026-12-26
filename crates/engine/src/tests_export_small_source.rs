//! A small export (thumbnail-level source, up to 520 px) is the same file whatever of the photo was in memory.

use serde_json::json;

use crate::Session;
use crate::export::{ExportOptions, ExportedBody, export_photo};
use crate::media::SourceLevel;
use lcc_catalog::PhotoId;

fn small() -> ExportOptions {
    ExportOptions::from_json(&json!({"format": "jpeg", "quality": 90, "longEdge": 72, "sharpen": "screen"}))
}

fn export(s: &mut Session, id: PhotoId, o: &ExportOptions) -> Vec<u8> {
    match export_photo(s, id, o, 1).unwrap().body {
        ExportedBody::Bytes(b) => b,
        _ => panic!("not an encoded file"),
    }
}

fn load_thumb(s: &mut Session, id: PhotoId) {
    let r = s.thumb_job(id, 256).unwrap().run();
    assert!(r.rendered.is_ok());
    s.accept(&r);
}

fn load_preview(s: &mut Session, id: PhotoId) {
    let r = s.render_job(id, 2000, 2000, false, true).unwrap().run();
    assert!(r.rendered.is_ok());
    s.accept(&r);
}

/// A full-size picture, as after a zoom.
fn load_full(s: &mut Session, id: PhotoId) {
    let job = s.render_job(id, 4000, 4000, false, true).unwrap();
    assert_eq!(job.level, SourceLevel::Full);
    let r = job.run();
    assert!(r.rendered.is_ok());
    s.accept(&r);
}

type Load = fn(&mut Session, PhotoId);

fn same_whatever_is_loaded(open: impl Fn() -> (Session, PhotoId), also: &[(&str, &[Load])]) {
    let (mut s, id) = open();
    let fresh = export(&mut s, id, &small());
    let cases: [(&str, &[Load]); 3] =
        [("the thumbnail", &[load_thumb]), ("the preview", &[load_preview]), ("the preview, then the thumbnail", &[load_preview, load_thumb])];
    for (what, loads) in cases.iter().chain(also) {
        let (mut s, id) = open();
        for load in *loads {
            load(&mut s, id);
        }
        assert!(export(&mut s, id, &small()) == fresh, "with {what} loaded the file should be the same as with nothing loaded");
    }
}

fn scratch(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("lcc-export-small-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A library of one JPEG file with fine detail, in `dir`.
fn with_jpeg(dir: &std::path::Path) -> (Session, PhotoId, std::path::PathBuf) {
    let path = dir.join("SMALL.jpg");
    if !path.exists() {
        let mut demo = Session::with_demo();
        let id = demo.visible_cloned()[0];
        let o = ExportOptions::from_json(&json!({"format": "jpeg", "quality": 95, "longEdge": 1800}));
        std::fs::write(&path, export(&mut demo, id, &o)).unwrap();
    }
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    let id = PhotoId(r["imported"][0].as_u64().unwrap());
    (s, id, path)
}

#[test]
fn a_small_export_of_a_demo_photo_does_not_depend_on_what_was_looked_at() {
    same_whatever_is_loaded(
        || {
            let mut s = Session::with_demo();
            let id = s.visible_cloned()[0];
            (s, id)
        },
        &[],
    );
}

#[test]
fn a_small_export_of_a_jpeg_does_not_depend_on_what_was_looked_at() {
    let dir = scratch("jpeg");
    // (the full-size picture is only loaded here: a demo photo's takes far longer to make)
    same_whatever_is_loaded(
        || {
            let (s, id, _) = with_jpeg(&dir);
            (s, id)
        },
        &[("the full-size picture", &[load_full])],
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_small_export_uses_the_picture_in_memory_when_the_original_is_missing() {
    let dir = scratch("gone");
    let (mut s, id, path) = with_jpeg(&dir);
    load_preview(&mut s, id);
    std::fs::remove_file(&path).unwrap();
    assert!(!export(&mut s, id, &small()).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_small_export_uses_the_picture_in_memory_when_reading_the_original_fails() {
    let dir = scratch("damaged");
    let (mut s, id, path) = with_jpeg(&dir);
    load_preview(&mut s, id);
    // still there, so not known to be missing, but no longer a picture
    std::fs::write(&path, b"not a picture").unwrap();
    assert!(!export(&mut s, id, &small()).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}
