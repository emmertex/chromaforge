//! Raw + JPEG companions (issue #1692): a JPEG with a raw's name beside it imports as the raw's
//! companion — one photo, one face scan, one set of metadata — instead of a photo of its own. It
//! travels with the raw through Copy / Move and Rename, and a raw the library already has is
//! pointed at the JPEG beside it.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::Session;

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("lc-import-companions-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A tiny real DNG (`<dir>/<stem>.DNG`) and its JPEG twin (`<dir>/<stem>.JPG`); `seed` makes
/// every pair's bytes distinct (a second pair is never a content duplicate of the first).
fn write_pair(dir: &Path, stem: &str, seed: u8) -> (PathBuf, PathBuf) {
    let dng = crate::tests_xmp::synthetic_dng_with(None, lcc_meta::Metadata { title: Some(format!("pair {seed}")), ..Default::default() });
    let pixels = [100u8.saturating_add(seed); 12];
    let jpeg = lcc_codecs::encode_jpeg(
        &lcc_codecs::EncodeImage::new(2, 2, 3, lcc_codecs::Samples::U8(&pixels)),
        90,
        Default::default(),
        &Default::default(),
    )
    .unwrap();
    let (raw, jpg) = (dir.join(format!("{stem}.DNG")), dir.join(format!("{stem}.JPG")));
    std::fs::write(&raw, dng).unwrap();
    std::fs::write(&jpg, jpeg).unwrap();
    (raw, jpg)
}

/// The JPEG beside its raw is not a photo of its own: one photo, the companion on the record,
/// the report says so, and the scan shows the pair as one.
#[test]
fn a_jpeg_beside_its_raw_imports_as_the_raws_companion() {
    let src = temp_dir("add");
    let (raw, jpg) = write_pair(&src, "IMG_0001", 1);
    let src_str = src.to_string_lossy().to_string();

    // the scan marks the JPEG with the raw beside it, not as a photo of its own
    let mut s = Session::new().with_fs();
    let scan = s.execute("library.importPreview", &json!({"paths": [src_str]})).unwrap();
    let candidates = scan["candidates"].as_array().unwrap();
    let jpg_c = candidates.iter().find(|c| c["path"].as_str().unwrap().ends_with("IMG_0001.JPG")).unwrap();
    let raw_c = candidates.iter().find(|c| c["path"].as_str().unwrap().ends_with("IMG_0001.DNG")).unwrap();
    assert_eq!(jpg_c["companionOf"].as_str().unwrap().replace('\\', "/"), raw_c["path"].as_str().unwrap().replace('\\', "/"), "{scan}");

    let r = s.execute("library.import", &json!({"paths": [src_str]})).unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(1), "the raw only: {r}");
    let id = r["imported"][0].as_u64().unwrap();
    let companions = r["companions"].as_array().unwrap();
    assert_eq!(companions.len(), 1, "{r}");
    assert_eq!(companions[0]["path"].as_str().unwrap().replace('\\', "/"), jpg.to_string_lossy().replace('\\', "/"));
    assert_eq!(companions[0]["raw"], id, "{r}");
    let p = s.catalog.photo(lcc_catalog::PhotoId(id)).unwrap();
    assert_eq!(p.companion_jpeg.as_deref().map(|c| c.replace('\\', "/")), Some(jpg.to_string_lossy().replace('\\', "/")));
    assert!(!s.catalog.photos().any(|p| p.file_name.eq_ignore_ascii_case("IMG_0001.JPG")), "the JPEG is no photo");
    assert_eq!(raw.is_file() && jpg.is_file(), true, "added where they are, both files stay");

    // the pair stays one: importing the folder again adds nothing — the raw is a duplicate by
    // path, and the JPEG beside it is reported as that photo's companion again
    let r = s.execute("library.import", &json!({"paths": [src_str]})).unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(0), "{r}");
    assert_eq!(r["duplicates"].as_array().map(Vec::len), Some(1), "the raw is a duplicate by path: {r}");
    let companions = r["companions"].as_array().unwrap();
    assert_eq!(companions.len(), 1, "{r}");
    assert_eq!(companions[0]["raw"], id, "{r}");
    assert_eq!(s.catalog.photos().filter(|p| p.companion_jpeg.is_some()).count(), 1, "still one pair");
    let _ = std::fs::remove_dir_all(src);
}

/// The option unchecked (or the library's setting off) keeps today's behaviour: two photos.
#[test]
fn companions_off_imports_the_jpeg_as_its_own_photo() {
    let src = temp_dir("off");
    let (_raw, _jpg) = write_pair(&src, "IMG_0002", 2);
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()], "companions": false})).unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(2), "{r}");
    assert_eq!(r["companions"], Value::Null, "{r}");
    let p = s.catalog.photo(lcc_catalog::PhotoId(r["imported"][0].as_u64().unwrap())).unwrap();
    assert_eq!(p.companion_jpeg, None);
    let _ = std::fs::remove_dir_all(src);
}

/// A JPEG alone (no raw beside it) imports as its own photo, companion mode or not.
#[test]
fn a_jpeg_without_a_raw_beside_it_is_its_own_photo() {
    let src = temp_dir("lone");
    let (_, _jpg) = write_pair(&src, "IMG_0003", 3);
    std::fs::remove_file(&src.join("IMG_0003.DNG")).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(1), "{r}");
    assert_eq!(r["companions"], Value::Null, "{r}");
    let p = s.catalog.photo(lcc_catalog::PhotoId(r["imported"][0].as_u64().unwrap())).unwrap();
    assert!(p.file_name.eq_ignore_ascii_case("IMG_0003.JPG"), "{}", p.file_name);
    let _ = std::fs::remove_dir_all(&src);
}

/// Copy: the pair travels together — the JPEG copied beside the raw copy under its name, the
/// record pointing there, and the sources left as they were.
#[test]
fn a_copy_takes_the_companion_along() {
    let src = temp_dir("copy");
    let (raw, jpg) = write_pair(&src, "IMG_0004", 4);
    let lib = src.join("Library");
    std::fs::create_dir_all(&lib).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let r = s
        .execute("library.import", &json!({"paths": [src.to_string_lossy()], "mode": "copy", "destination": src.join("Originals").to_string_lossy()}))
        .unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(1), "{r}");
    let id = r["imported"][0].as_u64().unwrap();
    let p = s.catalog.photo(lcc_catalog::PhotoId(id)).unwrap();
    let crate::catalog::Source::File { path } = &p.source else { panic!("a file photo") };
    let stored = PathBuf::from(path);
    assert!(stored.starts_with(src.join("Originals")), "the copy is under the destination: {path}");
    let companion = PathBuf::from(p.companion_jpeg.as_ref().expect("the companion travelled"));
    assert_eq!(
        crate::rename::split_ext(&companion.to_string_lossy()).0,
        crate::rename::split_ext(&stored.to_string_lossy()).0,
        "the same name as the raw copy: {companion:?}"
    );
    assert!(companion.is_file() && stored.is_file(), "both at the destination");
    assert!(raw.is_file() && jpg.is_file(), "the sources stay (a Copy)");
    // both copies verified: the JPEG twin's bytes are the original's
    assert_eq!(std::fs::read(&companion).unwrap(), std::fs::read(&jpg).unwrap());
    let _ = std::fs::remove_dir_all(src);
}

/// Move: the pair travels together and the sources go — the raw's and the companion's.
#[test]
fn a_move_takes_the_companion_along_and_both_sources_go() {
    let src = temp_dir("move");
    let (raw, jpg) = write_pair(&src, "IMG_0005", 5);
    let lib = src.join("Library");
    std::fs::create_dir_all(&lib).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    let r = s
        .execute("library.import", &json!({"paths": [src.to_string_lossy()], "mode": "move", "destination": src.join("Originals").to_string_lossy()}))
        .unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(1), "{r}");
    let id = r["imported"][0].as_u64().unwrap();
    let p = s.catalog.photo(lcc_catalog::PhotoId(id)).unwrap();
    let companion = p.companion_jpeg.as_ref().expect("the companion travelled").replace('\\', "/");
    assert!(!raw.exists() && !jpg.exists(), "both sources removed");
    assert!(Path::new(&companion).is_file(), "the companion at the destination: {companion}");
    let moved = r["moved"].as_array().unwrap();
    assert!(moved.iter().any(|m| m["to"].as_str().unwrap().replace('\\', "/") == companion), "{r}");
    let _ = std::fs::remove_dir_all(src);
}

/// A raw the library already has is pointed at the JPEG beside it when the JPEG arrives later
/// (a card imported raws first, the JPEGs came with the folder).
#[test]
fn a_late_jpeg_attaches_to_the_librarys_raw() {
    let src = temp_dir("late");
    // the raw alone first (no JPEG beside it yet)
    let dng = crate::tests_xmp::synthetic_dng_with(None, lcc_meta::Metadata::default());
    let raw = src.join("IMG_0006.DNG");
    std::fs::write(&raw, dng).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [raw.to_string_lossy()]})).unwrap();
    let id = r["imported"][0].as_u64().unwrap();
    assert_eq!(s.catalog.photo(lcc_catalog::PhotoId(id)).unwrap().companion_jpeg, None);
    // the JPEG arrives: the import skips it as the raw's companion and points the raw at it
    let jpg = src.join("IMG_0006.JPG");
    let pixels = [106u8; 12];
    let jpeg = lcc_codecs::encode_jpeg(
        &lcc_codecs::EncodeImage::new(2, 2, 3, lcc_codecs::Samples::U8(&pixels)),
        90,
        Default::default(),
        &Default::default(),
    )
    .unwrap();
    std::fs::write(&jpg, jpeg).unwrap();
    let r = s.execute("library.import", &json!({"paths": [jpg.to_string_lossy()]})).unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(0), "{r}");
    let companions = r["companions"].as_array().unwrap();
    assert_eq!(companions.len(), 1, "{r}");
    assert_eq!(companions[0]["raw"], id, "{r}");
    let p = s.catalog.photo(lcc_catalog::PhotoId(id)).unwrap();
    assert_eq!(p.companion_jpeg.as_deref().map(|c| c.replace('\\', "/")), Some(jpg.to_string_lossy().replace('\\', "/")));
    let _ = std::fs::remove_dir_all(src);
}

/// Rename: the companion keeps the pair together — the file takes the raw's new name, the record
/// follows it, and undo puts both back.
#[test]
fn a_rename_takes_the_companion_along_and_undo_puts_both_back() {
    let src = temp_dir("rename");
    let (raw, jpg) = write_pair(&src, "IMG_0007", 7);
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = r["imported"][0].as_u64().unwrap();
    s.execute("photo.rename", &json!({"ids": [id], "template": "Trip-{seq:3}"})).unwrap();
    let p = s.catalog.photo(lcc_catalog::PhotoId(id)).unwrap();
    let companion = p.companion_jpeg.as_ref().expect("the companion followed").clone();
    assert!(Path::new(&companion).is_file(), "renamed beside the raw: {companion}");
    assert!(crate::rename::split_ext(&companion).1.eq_ignore_ascii_case("JPG"), "{companion}");
    // the same name as the raw: Trip-001.JPG beside Trip-001.DNG (split_ext on a full path
    // keeps the folders, so the names are compared through their file names)
    let companion_name = Path::new(&companion).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    assert_eq!(crate::rename::split_ext(&companion_name).0, crate::rename::split_ext(&p.file_name).0, "the same name as the raw");
    assert!(!jpg.exists(), "the old name is gone");
    s.undo_step().unwrap();
    let p = s.catalog.photo(lcc_catalog::PhotoId(id)).unwrap();
    assert!(p.file_name.eq_ignore_ascii_case("IMG_0007.DNG"), "{}", p.file_name);
    let companion = p.companion_jpeg.as_ref().expect("the companion back on the record").clone();
    assert!(Path::new(&companion).is_file() && jpg.exists(), "both files back");
    assert!(raw.is_file(), "the raw back too");
    let _ = std::fs::remove_dir_all(src);
}

/// One photo per pair is what the whole library sees: no second record for the companion — no
/// second thumbnail, and the face scan (which walks the catalog's photos) runs on the raw only.
#[test]
fn the_pair_is_one_photo_everywhere() {
    let src = temp_dir("one");
    let (_, jpg) = write_pair(&src, "IMG_0008", 8);
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(1), "{r}");
    let library: Vec<_> = s.catalog.photos().filter(|p| p.in_library()).collect();
    assert_eq!(library.len(), 1, "the raw only, never the JPEG");
    assert!(!library.iter().any(|p| p.file_name.eq_ignore_ascii_case("IMG_0008.JPG")), "no record carries the JPEG's name");
    assert!(jpg.is_file(), "the file stays beside its raw");
    let _ = std::fs::remove_dir_all(&src);
}

/// Two raws sharing one name in a folder: the first keeps the JPEG, the second goes without.
#[test]
fn two_raws_of_one_name_leave_one_companion() {
    let src = temp_dir("tworaws");
    let (_raw, _jpg) = write_pair(&src, "IMG_0009", 9);
    // a second raw with the same name, different content (and a name the probe reads as a raw too)
    let dng2 = crate::tests_xmp::synthetic_dng_with(None, lcc_meta::Metadata { title: Some("second".into()), ..Default::default() });
    let raw2 = src.join("IMG_0009.NEF");
    std::fs::write(&raw2, dng2).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(2), "{r}");
    let with = s.catalog.photos().filter(|p| p.companion_jpeg.is_some()).count();
    assert_eq!(with, 1, "one raw keeps the JPEG: {r}");
    let _ = std::fs::remove_dir_all(&src);
}

/// The library's setting drives the import (`catalog.settings rawJpegCompanions`): off, the pair
/// comes in as two photos; on, as one.
#[test]
fn the_library_setting_decides() {
    let src = temp_dir("setting");
    let (_raw, _jpg) = write_pair(&src, "IMG_0010", 10);
    let lib = src.join("Library");
    std::fs::create_dir_all(&lib).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert!(s.catalog_settings().raw_jpeg_companions, "on by default");
    let mut settings = s.catalog_settings();
    settings.raw_jpeg_companions = false;
    s.set_catalog_settings(&settings).unwrap();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(2), "the setting off: two photos: {r}");
    // and back on: a later pair is one
    let mut settings = s.catalog_settings();
    settings.raw_jpeg_companions = true;
    s.set_catalog_settings(&settings).unwrap();
    let src2 = temp_dir("setting2");
    write_pair(&src2, "IMG_0011", 11);
    let r = s.execute("library.import", &json!({"paths": [src2.to_string_lossy()]})).unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(1), "{r}");
    let _ = std::fs::remove_dir_all(src);
    let _ = std::fs::remove_dir_all(src2);
}

/// A JPEG the library already has as a photo stays its own photo: not a companion of the raw
/// beside it (a record already points at it), and the import says duplicate.
#[test]
fn a_jpeg_already_in_the_library_is_not_a_companion() {
    let src = temp_dir("already");
    let (_raw, jpg) = write_pair(&src, "IMG_0012", 12);
    // the JPEG imported on its own first (companions off, say)
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [jpg.to_string_lossy()], "companions": false})).unwrap();
    let jid = r["imported"][0].as_u64().unwrap();
    // then the folder with companions on: the raw imports; the JPEG beside it is a duplicate by
    // path (its record stands), never a companion
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(1), "{r}");
    let rid = r["imported"][0].as_u64().unwrap();
    assert_eq!(r["companions"], Value::Null, "the JPEG stays its own photo: {r}");
    assert_eq!(r["duplicates"].as_array().map(Vec::len), Some(1), "{r}");
    let p = s.catalog.photo(lcc_catalog::PhotoId(rid)).unwrap();
    assert_eq!(p.companion_jpeg, None, "the raw is not pointed at a photo of the library");
    assert!(s.catalog.photo(lcc_catalog::PhotoId(jid)).is_some(), "the JPEG's record stands");
    let _ = std::fs::remove_dir_all(src);
}
