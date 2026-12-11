//! Issue #2016: a copy of a photo's file on another disk, imported where it is, is a photo of its
//! own. A photo in Recently Deleted whose file is still where it was is not brought back in its
//! place (the user found the other disk's file in the library instead of the one they picked);
//! one whose file is gone still follows the imported copy.

use std::path::{Path, PathBuf};

use serde_json::json;

use crate::Session;

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lc-import-trash-copy-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn png(p: &Path, seed: u8) {
    let img = lcc_raster::Rgba8::from_fn(16, 12, |x, y| [(x * 9) as u8, (y * 11) as u8, seed, 255]);
    let b =
        crate::export::encode_image(&img, &crate::export::ExportOptions { format: crate::export::ExportFormat::Png, ..Default::default() }).unwrap();
    std::fs::write(p, b).unwrap();
}

fn path_of(s: &Session, id: lcc_catalog::PhotoId) -> String {
    match &s.catalog.photo(id).unwrap().source {
        lcc_catalog::Source::File { path } => path.clone(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_copy_on_another_disk_is_imported_as_itself_not_as_the_trashed_original() {
    let d = temp_dir("d");
    let e = temp_dir("e");
    let original = d.join("photo-copy.png");
    png(&original, 7);
    let copy = e.join("photo.png");
    std::fs::copy(&original, &copy).unwrap();
    let (original, copy) = (original.to_string_lossy().to_string(), copy.to_string_lossy().to_string());

    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [original]})).unwrap();
    let old = lcc_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
    s.execute("photo.delete", &json!({"ids": [old.0]})).unwrap();
    assert!(s.catalog.photo(old).unwrap().deleted);

    // the review offers the copy as a new file, not as the trashed photo
    let preview = s.execute("library.importPreview", &json!({"paths": [copy]})).unwrap();
    assert!(preview["candidates"][0]["duplicate"].is_null(), "{preview}");

    // importing it (Restore, the default) adds it where it is; the trashed photo stays in the
    // trash, at its own file
    let r = s.execute("library.import", &json!({"paths": [copy]})).unwrap();
    assert!(r["restored"].as_array().is_none_or(Vec::is_empty), "{r}");
    let added: Vec<_> = s.catalog.photos().filter(|p| !p.deleted && path_of(&s, p.id) == copy).map(|p| p.id).collect();
    assert_eq!(added.len(), 1, "one photo of the picked file: {r}");
    assert!(s.catalog.photo(old).unwrap().deleted);
    assert_eq!(path_of(&s, old), original);
    // each keeps a key of its own for the same content
    let key = |id| s.catalog.photo(id).unwrap().content_hash.clone();
    assert_ne!(key(old), key(added[0]));

    // the user's repeat: removed and imported again, the picked file's own photo comes back
    s.execute("photo.delete", &json!({"ids": [added[0].0]})).unwrap();
    let r = s.execute("library.import", &json!({"paths": [copy]})).unwrap();
    assert_eq!(r["restored"].as_array().map(Vec::len), Some(1), "{r}");
    assert_eq!(r["restored"][0].as_u64(), Some(added[0].0), "{r}");
    assert_eq!(path_of(&s, added[0]), copy);
    assert!(s.catalog.photo(old).unwrap().deleted, "the other disk's photo stays in the trash");
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&e);
}

#[test]
fn a_trashed_photo_whose_file_is_gone_still_follows_its_moved_copy() {
    let d = temp_dir("gone-d");
    let e = temp_dir("gone-e");
    let original = d.join("a.png");
    png(&original, 9);
    let moved = e.join("a.png");
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [original.to_string_lossy()]})).unwrap();
    let old = lcc_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
    s.execute("photo.delete", &json!({"ids": [old.0]})).unwrap();
    std::fs::rename(&original, &moved).unwrap();

    let moved = moved.to_string_lossy().to_string();
    let r = s.execute("library.import", &json!({"paths": [moved]})).unwrap();
    assert_eq!(r["restored"][0].as_u64(), Some(old.0), "{r}");
    assert!(!s.catalog.photo(old).unwrap().deleted);
    assert_eq!(path_of(&s, old), moved);
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&e);
}
