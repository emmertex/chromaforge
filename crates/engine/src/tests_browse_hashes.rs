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

/// A DNG past the sparse read's minimum size: browsing reads it without the inside of its strip, so
/// its browse probe has no hashes (a smaller file, or one that isn't TIFF-based, is read whole).
fn raw(p: &Path, seed: u16) {
    let (w, h) = (1024usize, 1100usize);
    let b = crate::tests_xmp::synthetic_dng_of(w, h, "RGGB", noise(w * h, seed), None, Default::default());
    assert!(b.len() > 2 * 1024 * 1024);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, b).unwrap();
}

/// Raw values that don't compress (a DNG of one value is a few kilobytes).
pub(crate) fn noise(n: usize, seed: u16) -> Vec<u16> {
    let mut x = 0x9E37_79B9u32 ^ u32::from(seed);
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            256 + (x % 3800) as u16
        })
        .collect()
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
    let file = card.join("a.dng");
    raw(&file, 1);
    // read whole by the browse (not TIFF-based): it keeps the hashes that read gave
    let whole = card.join("w.png");
    png(&whole, 2);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    browse(&mut s, &card);
    let browsed = photo_at(&s, &file);
    assert!(browsed.local, "browsing leaves a Local record");
    assert_eq!((browsed.content_hash.as_deref(), browsed.sha1.as_deref()), (None, None), "a sparse read hashes nothing");
    let id = browsed.id;
    let w = photo_at(&s, &whole);
    assert_eq!((w.content_hash.clone(), w.sha1.clone()), hashes_of(&whole), "a whole read keeps its hashes");
    let r = s.execute("library.import", &json!({"paths": [card.to_string_lossy()], "mode": "add"})).unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(2), "{r}");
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
    raw(&first.join("a.dng"), 7);
    std::fs::create_dir_all(&card).unwrap();
    std::fs::copy(first.join("a.dng"), card.join("same.dng")).unwrap();
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [first.to_string_lossy()], "mode": "add"})).unwrap();
    browse(&mut s, &card);
    assert!(photo_at(&s, &card.join("same.dng")).content_hash.is_none());
    let r = s.execute("library.import", &json!({"paths": [card.to_string_lossy()], "mode": "add"})).unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(0), "{r}");
    let dups = r["duplicates"].as_array().cloned().unwrap_or_default();
    assert_eq!(dups.len(), 1, "{r}");
    assert_eq!(dups[0]["reason"], "content", "{r}");
    assert!(photo_at(&s, &card.join("same.dng")).local, "the browsed record stays only browsed");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn a_browsed_photo_copied_into_the_library_keeps_its_record_and_gets_the_hashes() {
    let base = temp_dir("copy");
    let (card, lib, out) = (base.join("card"), base.join("lib"), base.join("out"));
    let file = card.join("b.dng");
    raw(&file, 3);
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
    let copy = out.join("b.dng");
    let p = photo_at(&s, &copy);
    assert_eq!(p.id, id, "the browsed record follows the copy");
    assert_eq!((p.content_hash.clone(), p.sha1.clone()), hashes_of(&file));
    assert_eq!(std::fs::read(&copy).unwrap(), std::fs::read(&file).unwrap());
    let _ = std::fs::remove_dir_all(&base);
}

/// Add to My Photos promotes a browsed record without reading its file: one a sparse read left
/// without hashes is reported as an original to read, which the background reader then fills
/// (the review of #2536: until then an import of the same file elsewhere is not a duplicate).
#[test]
fn add_to_my_photos_reports_the_originals_left_to_read_and_reading_them_gives_the_hashes() {
    let base = temp_dir("add-to-library");
    let (card, lib) = (base.join("card"), base.join("lib"));
    let (file, whole) = (card.join("c.dng"), card.join("w.png"));
    raw(&file, 5);
    png(&whole, 6);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    browse(&mut s, &card);
    let ids = [photo_at(&s, &file).id.0, photo_at(&s, &whole).id.0];
    let r = s.execute("photo.addToLibrary", &json!({"ids": ids})).unwrap();
    assert_eq!(r["added"], 2, "{r}");
    assert_eq!(r["originalsToRead"], 1, "only the raw read sparsely has no hashes: {r}");
    assert!(!photo_at(&s, &file).local);
    assert!(photo_at(&s, &file).content_hash.is_none());
    let r = s.execute("library.readOriginals", &json!({})).unwrap();
    let p = photo_at(&s, &file);
    assert_eq!((p.content_hash.clone(), p.sha1.clone()), hashes_of(&file), "{r}");
    let _ = std::fs::remove_dir_all(&base);
}

/// The Import preview of a card browsed without hashes reads each raw whole, for its duplicate
/// check, and keeps that read for the import that follows (the review of #2536: it was dropped, so
/// the import read the file a second time).
#[test]
fn the_import_preview_keeps_its_read_of_a_browsed_raw_for_the_import() {
    let base = temp_dir("preview");
    let (card, lib) = (base.join("card"), base.join("lib"));
    let file = card.join("d.dng");
    raw(&file, 9);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    browse(&mut s, &card);
    assert!(photo_at(&s, &file).content_hash.is_none());
    s.execute("library.importPreview", &json!({"paths": [card.to_string_lossy()]})).unwrap();
    let kept = s.import_probes.get(&*file.to_string_lossy()).expect("the preview's read is kept");
    assert_eq!((kept.content_hash.clone(), kept.sha1.clone()), hashes_of(&file));
    let _ = std::fs::remove_dir_all(&base);
}

/// The review of #2536: a browsed photo without a hash is cached by path and size, and a card reuses both, so its key
/// also carries its capture time (else its file's date): another photo written to the same path finds no thumbnail
/// of the old one. A library photo's key is unchanged, and a hash is still the key when there is one.
#[test]
fn a_browsed_photo_without_a_hash_is_cached_apart_from_another_file_at_its_path() {
    let base = temp_dir("cache-key");
    let (card, lib) = (base.join("card"), base.join("lib"));
    let file = card.join("DSC_0001.dng");
    raw(&file, 11);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    browse(&mut s, &card);
    let p = photo_at(&s, &file).clone();
    assert!(p.content_hash.is_none());
    let key = crate::media::content_key(&p);
    assert!(p.captured.is_some() || p.captured_fallback.is_some(), "a browse dates the photo");
    let mut other = p.clone();
    other.captured = Some("2031-05-06T07:08:09".into());
    assert_ne!(crate::media::content_key(&other), key, "another shot at the same path and size");
    let mut in_library = p.clone();
    in_library.local = false;
    assert_eq!(crate::media::content_key(&in_library), format!("file:{}:{}", file.to_string_lossy(), p.file_size), "a library photo's key as before");
    let mut hashed = p.clone();
    hashed.content_hash = Some("abc".into());
    assert_eq!(crate::media::content_key(&hashed), "abc");
    let _ = std::fs::remove_dir_all(&base);
}
