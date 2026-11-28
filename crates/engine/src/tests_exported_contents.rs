//! What a rendered export's file carries: the capture time the photo states (never the import's file-date guess).

use std::path::Path;

use lcc_catalog::PhotoId;
use serde_json::json;

use crate::Session;
use crate::export::{ExportOptions, export_photo};

fn jpeg_bytes(seed: u8) -> Vec<u8> {
    let img = lcc_raster::Rgba8::from_fn(48, 32, |x, y| [(x * 5) as u8 ^ seed, (y * 7) as u8, seed, 255]);
    crate::export::encode_image(&img, &ExportOptions::default()).unwrap()
}

fn import(s: &mut Session, path: &Path) -> PhotoId {
    let before: std::collections::HashSet<PhotoId> = s.catalog.photos().map(|p| p.id).collect();
    s.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    s.catalog.photos().map(|p| p.id).find(|id| !before.contains(id)).expect("imported")
}

/// A photo with no date of its own is given its file's date at import, as a stand-in the library sorts by. The export
/// used to write it as the capture time (Exif DateTimeOriginal and XMP); now only a capture time the photo states is.
#[test]
fn a_file_date_guess_is_never_exported_as_the_capture_time() {
    let dir = lcc_testkit::TempDir::new("lcc-export-file-date");
    let src = dir.join("scan.jpg");
    std::fs::write(&src, jpeg_bytes(60)).unwrap();
    let mut s = Session::new().with_fs();
    let id = import(&mut s, &src);
    let p = s.catalog.photo(id).unwrap();
    assert!(p.captured_fallback.is_some() && p.captured == p.captured_fallback, "fixture: the capture time is the file-date guess");
    let e = export_photo(&mut s, id, &ExportOptions::default(), 1).unwrap();
    assert_eq!(lcc_meta::extract(&e.bytes).capture_time, None, "the file-date guess was exported as the capture time");
    // a capture time the user sets is the photo's own, and is written
    s.execute("photo.setCaptureTime", &json!({"ids": [id.0], "time": "2001-02-03T04:05:06"})).unwrap();
    let e = export_photo(&mut s, id, &ExportOptions::default(), 1).unwrap();
    assert_eq!(lcc_meta::extract(&e.bytes).capture_time.map(|d| d.to_iso()).as_deref(), Some("2001-02-03T04:05:06"));
}
