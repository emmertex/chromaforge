//! Issue #2522: browsing a folder in the Import tab hashes nothing (its probe may read a raw
//! without the inside of its image data), and the import that takes a browsed file reads it again:
//! the duplicate check, Copy's verification and the library record keep the file's hashes.

use std::path::{Path, PathBuf};

use serde_json::json;

use crate::Session;

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lc-browse-hashes-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn png(p: &Path, seed: u8) {
    let img = lcc_raster::Rgba8::from_fn(16, 12, |x, y| [(x * 9) as u8, (y * 11) as u8, seed, 255]);
    let b =
        crate::export::encode_image(&img, &crate::export::ExportOptions { format: crate::export::ExportFormat::Png, ..Default::default() }).unwrap();
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, b).unwrap();
}

fn browse(s: &mut Session, dir: &Path) {
    s.execute("library.import", &json!({"paths": [dir.to_string_lossy()], "mode": "add", "local": true})).unwrap();
}

fn photo_at<'a>(s: &'a Session, path: &Path) -> &'a lcc_catalog::Photo {
    let want = path.to_string_lossy();
    s.catalog
        .photos()
        .find(|p| matches!(&p.source, lcc_catalog::Source::File { path } if *path == want))
        .map(|p| &**p)
        .unwrap_or_else(|| panic!("no photo at {want}"))
}

/// What the full probe gives a file: the hashes an import records.
fn hashes_of(path: &Path) -> (Option<String>, Option<String>) {
    let info = crate::files::probe_bytes(&path.to_string_lossy(), &std::fs::read(path).unwrap()).unwrap();
    (info.content_hash, info.sha1)
}

#[test]
fn a_browsed_photo_has_no_hashes_and_takes_the_files_when_added_where_it_is() {
    let base = temp_dir("add");
    let (card, lib) = (base.join("card"), base.join("lib"));
    let file = card.join("a.png");
    png(&file, 1);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    browse(&mut s, &card);
    let browsed = photo_at(&s, &file);
    assert!(browsed.local, "browsing leaves a Local record");
    assert_eq!((browsed.content_hash.as_deref(), browsed.sha1.as_deref()), (None, None), "a browse hashes nothing");
    let id = browsed.id;
    let r = s.execute("library.import", &json!({"paths": [card.to_string_lossy()], "mode": "add"})).unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(1), "{r}");
    let p = photo_at(&s, &file);
    assert_eq!(p.id, id, "the browsed record joins the library (its culling and edits with it)");
    assert!(!p.local);
    let (hash, sha1) = hashes_of(&file);
    assert!(hash.is_some() && sha1.is_some());
    assert_eq!((p.content_hash.clone(), p.sha1.clone()), (hash, sha1), "the import's read gave the record the file's hashes");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn a_browsed_copy_of_a_library_photo_added_where_it_is_is_still_a_duplicate() {
    let base = temp_dir("dup");
    let (lib, first, card) = (base.join("lib"), base.join("first"), base.join("card"));
    png(&first.join("a.png"), 7);
    std::fs::create_dir_all(&card).unwrap();
    std::fs::copy(first.join("a.png"), card.join("same.png")).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [first.to_string_lossy()], "mode": "add"})).unwrap();
    browse(&mut s, &card);
    assert!(photo_at(&s, &card.join("same.png")).content_hash.is_none());
    let r = s.execute("library.import", &json!({"paths": [card.to_string_lossy()], "mode": "add"})).unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(0), "{r}");
    let dups = r["duplicates"].as_array().cloned().unwrap_or_default();
    assert_eq!(dups.len(), 1, "{r}");
    assert_eq!(dups[0]["reason"], "content", "{r}");
    assert!(photo_at(&s, &card.join("same.png")).local, "the browsed record stays only browsed");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn a_browsed_photo_copied_into_the_library_keeps_its_record_and_gets_the_hashes() {
    let base = temp_dir("copy");
    let (card, lib, out) = (base.join("card"), base.join("lib"), base.join("out"));
    let file = card.join("b.png");
    png(&file, 3);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    browse(&mut s, &card);
    let id = photo_at(&s, &file).id;
    let r = s
        .execute(
            "library.import",
            &json!({"paths": [card.to_string_lossy()], "mode": "copy", "destination": out.to_string_lossy(), "organize": "flat"}),
        )
        .unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(1), "{r}");
    let copy = out.join("b.png");
    let p = photo_at(&s, &copy);
    assert_eq!(p.id, id, "the browsed record follows the copy");
    assert_eq!((p.content_hash.clone(), p.sha1.clone()), hashes_of(&file));
    assert_eq!(std::fs::read(&copy).unwrap(), std::fs::read(&file).unwrap());
    let _ = std::fs::remove_dir_all(&base);
}
