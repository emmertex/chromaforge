//! Metadata inside image files (issue #2258), at command level: a check reads the JPEG's own header, records what it
//! saw and reports which side moved since the two last agreed; a read copies what the file changed into the catalog as
//! one undo step; hostile files and parameters; the preferences; the background job. Procedural files in temp
//! directories only.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use lcc_catalog::embedded_state::{EMBEDDED_CATEGORIES, GPS, RATING, TITLE, people_of};
use lcc_catalog::{ColorLabel, CopyrightStatus, EmbeddedSnapshot, Flag, Op, PhotoId};
use serde_json::{Value, json};

use crate::Session;
use crate::embedded_sync::{EmbeddedPrefs, FileSide, catalog_ops, jpeg_head};
use crate::tests_xmp::{temp_dir, write_png};

/// A small procedural JPEG at `path` with `xmp` as its packet and `exif` as its Exif block; the bytes written.
fn jpeg(path: &Path, xmp: Option<&str>, exif: Option<&lcc_meta::Metadata>) -> Vec<u8> {
    jpeg_with(path, xmp, exif.map(|m| lcc_meta::write_exif(m).unwrap()).as_deref())
}

/// [`jpeg`] with the bytes of its Exif block.
fn jpeg_with(path: &Path, xmp: Option<&str>, exif: Option<&[u8]>) -> Vec<u8> {
    let img = lcc_raster::Rgba8::from_fn(32, 24, |x, y| [(x * 7) as u8, (y * 9) as u8, 90, 255]);
    let meta = lcc_codecs::EncodeMeta { xmp, exif, ..Default::default() };
    let bytes = lcc_codecs::encode_jpeg(&lcc_codecs::EncodeImage::rgba8(&img), 90, Default::default(), &meta).unwrap();
    std::fs::write(path, &bytes).unwrap();
    bytes
}

/// An XMP packet that states a rating and a title.
fn packet(rating: i8, title: &str) -> String {
    lcc_meta::write_xmp(&lcc_meta::Metadata { rating: Some(rating), title: Some(title.into()), ..Default::default() }, None)
}

fn only(s: &Session) -> PhotoId {
    s.catalog.photos().next().unwrap().id
}

/// A session without a library on disk, holding one JPEG (`photo.jpg`, with `xmp` and `exif`) imported from a folder
/// of its own and selected: the folder, the file, the session, the photo.
fn imported(tag: &str, xmp: Option<&str>, exif: Option<&lcc_meta::Metadata>) -> (lcc_testkit::TempDir, PathBuf, Session, PhotoId) {
    let src = temp_dir(&format!("emb-{tag}"));
    let file = src.join("photo.jpg");
    jpeg(&file, xmp, exif);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = only(&s);
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    (src, file, s, id)
}

/// As [`imported`], with two JPEGs (`a.jpg` titled "A", `b.jpg` titled "B"): the folder, the session, the photos.
fn pair(tag: &str) -> (lcc_testkit::TempDir, Session, PhotoId, PhotoId) {
    let src = temp_dir(&format!("emb-{tag}"));
    jpeg(&src.join("a.jpg"), Some(&packet(1, "A")), None);
    jpeg(&src.join("b.jpg"), Some(&packet(1, "B")), None);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = |name: &str| s.catalog.photos().find(|p| p.file_name == name).unwrap().id;
    let (a, b) = (id("a.jpg"), id("b.jpg"));
    s.execute("library.select", &json!({"ids": [a.0]})).unwrap();
    (src, s, a, b)
}

/// Checks the selected photos.
fn check(s: &mut Session) -> Value {
    s.execute("photo.checkEmbeddedMetadata", &json!({})).unwrap()
}

/// The state of the first photo a check lists.
fn state(r: &Value) -> &str {
    r["photos"][0]["state"].as_str().unwrap_or_default()
}

/// What the status command says of photo `id`: its state and whether a catalog change waits to be written.
fn status(s: &mut Session, id: PhotoId) -> (String, bool) {
    let r = s.execute("photo.embeddedMetadataStatus", &json!({"ids": [id.0]})).unwrap();
    (r["photos"][0]["state"].as_str().unwrap().to_string(), r["photos"][0]["pending"].as_bool().unwrap())
}

#[test]
fn an_imported_jpeg_checks_in_sync_and_gets_a_baseline() {
    let (_src, file, mut s, id) = imported("in-sync", Some(&packet(3, "Dunes")), None);
    let before = std::fs::read(&file).unwrap();
    assert_eq!((s.catalog.photo(id).unwrap().rating, s.catalog.photo(id).unwrap().meta.title.as_str()), (3, "Dunes"));
    assert!(s.catalog.photo(id).unwrap().embedded.is_none(), "an import records no baseline");
    assert_eq!(status(&mut s, id), ("unknown".to_string(), false), "never checked");
    let undo = s.undo.len();
    let r = check(&mut s);
    assert_eq!(
        (r["command"].as_str(), r["preview"].as_bool(), r["cancelled"].as_bool(), r["truncated"].as_bool()),
        (Some("photo.checkEmbeddedMetadata"), Some(false), Some(false), Some(false)),
        "{r}"
    );
    assert_eq!((r["total"].as_u64(), r["done"].as_u64()), (Some(1), Some(1)), "{r}");
    assert_eq!(r["ids"], json!([id.0]), "{r}");
    assert_eq!(
        r["counts"],
        json!({"inSync": 1, "catalogNewer": 0, "fileNewer": 0, "conflict": 0, "unknown": 0, "unsupported": 0, "missing": 0, "unreadable": 0}),
        "{r}"
    );
    assert_eq!((state(&r), &r["photos"][0]["changed"]), ("inSync", &json!([])), "{r}");
    let stamp = s.catalog.photo(id).unwrap().embedded.clone().unwrap();
    assert!(stamp.problem.is_none() && stamp.catalog.len() == EMBEDDED_CATEGORIES.len(), "{stamp:?}");
    assert!(stamp.catalog.iter().chain(&stamp.file).all(|print| *print != 0), "every category agreed: {stamp:?}");
    assert_eq!(status(&mut s, id), ("inSync".to_string(), false));
    assert_eq!(s.undo.len(), undo, "a check is no undo step");
    assert_eq!(std::fs::read(&file).unwrap(), before, "a check writes no file");
    assert!(s.activity.list().is_empty(), "the row ends with the job");
    // nothing moved since: the photo is not journaled again
    let held = s.catalog.photo(id).unwrap().clone();
    assert_eq!(state(&check(&mut s)), "inSync");
    assert!(Arc::ptr_eq(&held, s.catalog.photo(id).unwrap()), "an unchanged stamp is not recorded twice");
}

#[test]
fn exif_only_values_are_not_a_mismatch() {
    let exif = lcc_meta::Metadata { artist: Some("Ada Example".into()), ..Default::default() };
    let (_src, _file, mut s, id) = imported("exif-only", None, Some(&exif));
    assert_eq!(s.catalog.photo(id).unwrap().meta.creator, "Ada Example", "the import took the Exif artist");
    let r = check(&mut s);
    assert_eq!((state(&r), &r["photos"][0]["changed"]), ("inSync", &json!([])), "{r}");
}

#[test]
fn a_catalog_edit_reads_catalog_newer() {
    let (_src, _file, mut s, id) = imported("catalog-newer", Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    s.execute("photo.setMeta", &json!({"ids": [id.0], "title": "After"})).unwrap();
    // known from the baseline alone, before the file is looked at again
    assert_eq!(status(&mut s, id), ("catalogNewer".to_string(), true));
    let r = check(&mut s);
    assert_eq!((state(&r), &r["photos"][0]["changed"]), ("catalogNewer", &json!(["title"])), "{r}");
    assert_eq!(r["counts"]["catalogNewer"], 1, "{r}");
    let st = s.execute("photo.embeddedMetadataStatus", &json!({"ids": [id.0]})).unwrap();
    assert_eq!((st["counts"]["catalogNewer"].as_u64(), st["pending"].as_u64(), st["truncated"].as_bool()), (Some(1), Some(1), Some(false)), "{st}");
    // taking the edit back leaves nothing to write
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().meta.title, "Before");
    assert_eq!(status(&mut s, id), ("inSync".to_string(), false));
}

#[test]
fn an_external_edit_reads_file_newer() {
    let (_src, file, mut s, id) = imported("file-newer", Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    jpeg(&file, Some(&packet(2, "Changed elsewhere")), None);
    assert_eq!(status(&mut s, id), ("inSync".to_string(), false), "the file is not read until it is checked");
    let r = check(&mut s);
    assert_eq!((state(&r), &r["photos"][0]["changed"]), ("fileNewer", &json!(["title"])), "{r}");
    assert_eq!(s.catalog.photo(id).unwrap().meta.title, "Before", "a check changes no metadata");
    assert_eq!(status(&mut s, id), ("fileNewer".to_string(), false), "nothing of the catalog's waits to be written");
    // the other app takes its change back: the two agree again
    jpeg(&file, Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
}

#[test]
fn both_read_conflict() {
    // the same category changed on both sides
    let (_src, file, mut s, id) = imported("conflict", Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    s.execute("photo.setMeta", &json!({"ids": [id.0], "title": "Here"})).unwrap();
    jpeg(&file, Some(&packet(2, "There")), None);
    let r = check(&mut s);
    assert_eq!((state(&r), &r["photos"][0]["changed"]), ("conflict", &json!(["title"])), "{r}");
    assert_eq!(status(&mut s, id), ("conflict".to_string(), false), "a conflict is never queued for writing");
    // one category changed here and another one there: neither side can simply win
    let (_src, file, mut s, id) = imported("conflict-two", Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    s.execute("photo.rate", &json!({"ids": [id.0], "rating": 5})).unwrap();
    jpeg(&file, Some(&packet(2, "There")), None);
    let r = check(&mut s);
    assert_eq!((state(&r), &r["photos"][0]["changed"]), ("conflict", &json!(["rating", "title"])), "{r}");
    assert_eq!(r["counts"]["conflict"], 1, "{r}");
}

#[test]
fn differing_without_a_baseline_is_unknown() {
    let (_src, _file, mut s, id) = imported("unknown", Some(&packet(2, "Before")), None);
    s.execute("photo.setMeta", &json!({"ids": [id.0], "title": "Edited before any check"})).unwrap();
    let r = check(&mut s);
    assert_eq!((state(&r), &r["photos"][0]["changed"]), ("unknown", &json!(["title"])), "{r}");
    assert_eq!(status(&mut s, id), ("unknown".to_string(), false), "which side is newer is not guessed");
    // the categories that agree have their baseline, the one that differs has none
    let stamp = s.catalog.photo(id).unwrap().embedded.clone().unwrap();
    assert_ne!(stamp.catalog.get(RATING).copied().unwrap_or(0), 0, "{stamp:?}");
    assert_eq!(stamp.catalog.get(TITLE).copied().unwrap_or(0), 0, "{stamp:?}");
    // once the two are seen to agree, the baseline is there
    s.execute("photo.setMeta", &json!({"ids": [id.0], "title": "Before"})).unwrap();
    assert_eq!(state(&check(&mut s)), "inSync");
    s.execute("photo.setMeta", &json!({"ids": [id.0], "title": "Edited after"})).unwrap();
    assert_eq!(state(&check(&mut s)), "catalogNewer");
}

/// Renaming a colour label changes what the catalog says, not what the file says.
#[test]
fn renaming_a_label_reads_catalog_newer() {
    let xmp = lcc_meta::write_xmp(&lcc_meta::Metadata { label: Some("To Do".into()), ..Default::default() }, None);
    let (_src, _file, mut s, id) = imported("label-rename", Some(&xmp), None);
    let name = |s: &mut Session, to: &str| {
        s.commit("Label Names", Op::SetLabelName { label: ColorLabel::Red, name: Some(to.to_string()) }).unwrap();
    };
    name(&mut s, "To Do");
    s.commit("Label", Op::SetLabel { id, label: Some(ColorLabel::Red) }).unwrap();
    assert_eq!(state(&check(&mut s)), "inSync");
    name(&mut s, "Later");
    let r = check(&mut s);
    assert_eq!((state(&r), &r["photos"][0]["changed"]), ("catalogNewer", &json!(["label"])), "{r}");
}

#[test]
fn a_sidecar_beside_the_file_is_ignored() {
    let (src, _file, mut s, id) = imported("sidecar", Some(&packet(2, "Embedded")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    let sidecar = src.join("photo.xmp");
    let other = packet(5, "Sidecar");
    std::fs::write(&sidecar, &other).unwrap();
    let r = check(&mut s);
    assert_eq!((state(&r), &r["photos"][0]["changed"]), ("inSync", &json!([])), "{r}");
    assert_eq!(std::fs::read_to_string(&sidecar).unwrap(), other, "the sidecar is left as it was");
    let p = s.catalog.photo(id).unwrap();
    assert_eq!((p.rating, p.meta.title.as_str()), (2, "Embedded"));
}

#[test]
fn png_virtual_copy_and_missing_file_are_explicit_states() {
    let (src, file, mut s, id) = imported("states", Some(&packet(1, "Kept")), None);
    let png = src.join("plain.png");
    write_png(&png, 4);
    s.execute("library.import", &json!({"paths": [png.to_string_lossy()]})).unwrap();
    let png_id = s.catalog.photos().find(|p| p.file_name == "plain.png").unwrap().id;
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    let copy = s.execute("photo.virtualCopy", &json!({"ids": [id.0]})).unwrap()["ids"][0].as_u64().unwrap();
    // (making a copy selects it)
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    // (a photo that is not there is passed over)
    let r = s.execute("photo.checkEmbeddedMetadata", &json!({"ids": [png_id.0, copy, id.0, 999_999]})).unwrap();
    assert_eq!((r["total"].as_u64(), r["done"].as_u64()), (Some(3), Some(3)), "{r}");
    assert_eq!(r["ids"], json!([png_id.0, copy, id.0]), "{r}");
    assert_eq!((r["counts"]["unsupported"].as_u64(), r["counts"]["inSync"].as_u64()), (Some(2), Some(1)), "{r}");
    let row = |of: u64| r["photos"].as_array().unwrap().iter().find(|row| row["id"] == of).unwrap().clone();
    assert_eq!((row(png_id.0)["state"].as_str(), row(png_id.0)["why"].as_str()), (Some("unsupported"), Some("format")), "{r}");
    assert_eq!((row(copy)["state"].as_str(), row(copy)["why"].as_str()), (Some("unsupported"), Some("virtualCopy")), "{r}");
    assert_eq!(row(id.0)["state"], "inSync", "{r}");
    assert!(s.catalog.photo(png_id).unwrap().embedded.is_none(), "an unsupported photo gets no stamp");
    assert_eq!(status(&mut s, png_id).0, "unsupported");

    // the file is gone: said so, and the baseline waits for it
    std::fs::remove_file(&file).unwrap();
    let r = check(&mut s);
    assert_eq!((state(&r), r["counts"]["missing"].as_u64()), ("missing", Some(1)), "{r}");
    assert!(r["photos"][0]["why"].as_str().is_some_and(|why| why.contains("missing")), "{r}");
    let st = s.execute("photo.embeddedMetadataStatus", &json!({"ids": [id.0]})).unwrap();
    assert_eq!((st["photos"][0]["state"].as_str(), st["photos"][0]["problem"].as_str()), (Some("missing"), Some("missing")), "{st}");
    // a virtual copy made now has no file of its own to have a problem with
    let late = s.execute("photo.virtualCopy", &json!({"ids": [id.0]})).unwrap()["ids"][0].as_u64().unwrap();
    assert!(s.catalog.photo(PhotoId(late)).unwrap().embedded.is_none(), "a copy takes no baseline along");
    let st = s.execute("photo.embeddedMetadataStatus", &json!({"ids": [late, id.0]})).unwrap();
    assert_eq!(
        (st["photos"][0]["state"].as_str(), st["photos"][0].get("problem"), st["photos"][0]["pending"].as_bool()),
        (Some("unsupported"), None, Some(false)),
        "{st}"
    );
    assert_eq!(st["photos"][1]["problem"], "missing", "{st}");
    assert_eq!((st["counts"]["unsupported"].as_u64(), st["counts"]["missing"].as_u64()), (Some(1), Some(1)), "{st}");
    let r = s.execute("library.filterEmbeddedMetadata", &json!({"state": "problem"})).unwrap();
    assert_eq!((r["photos"].as_u64(), s.visible_cloned()), (Some(1), vec![id]), "the master alone");
    let r = s.execute("library.filterEmbeddedMetadata", &json!({"state": "missing"})).unwrap();
    assert_eq!((r["photos"].as_u64(), s.visible_cloned()), (Some(1), vec![id]), "the master alone");
    // (making a copy selects it)
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    jpeg(&file, Some(&packet(1, "Kept")), None);
    assert_eq!(state(&check(&mut s)), "inSync", "back as it was");
    assert!(s.catalog.photo(id).unwrap().embedded.as_ref().is_some_and(|stamp| stamp.problem.is_none()));

    // photos without a file: each is unsupported, no file is read and nothing is left to pump
    let mut demo = Session::with_demo();
    let r = demo.execute("photo.checkEmbeddedMetadata", &json!({"scope": "view", "background": true})).unwrap();
    let rows = r["photos"].as_array().unwrap();
    assert!(r["total"].as_u64().is_some_and(|n| n > 0) && r["counts"]["unsupported"] == r["total"], "{r}");
    assert!(rows.iter().all(|row| row["state"] == "unsupported") && rows.iter().any(|row| row["why"] == "notAFile"), "{r}");
    assert!(!demo.embedded_wants_pump() && demo.activity.list().is_empty());
}

#[test]
fn garbage_and_truncated_headers_do_not_panic() {
    let head = |bytes: &[u8]| jpeg_head(&mut std::io::Cursor::new(bytes), 1 << 20, 64);
    assert_eq!(head(&[]), None);
    assert_eq!(head(&[0xff, 0xd8]), None, "no segment and no scan");
    assert_eq!(head(&[0xff, 0xd8, 0xff, 0xe1, 0xff, 0xff]), None, "a segment longer than the file");
    assert_eq!(head(&[0xff, 0xd8, 0xff, 0xe1, 0x00, 0x01]), None, "a length shorter than itself");
    assert_eq!(head(&[0xff, 0xd8, 0x12, 0x34, 0x56, 0x78]), None, "no marker where one must be");
    assert_eq!(head(&[0xff; 65536]), None, "not a JPEG");
    let mut fill = vec![0xffu8, 0xd8];
    fill.extend([0xffu8; 65536]);
    assert_eq!(head(&fill), None, "fill bytes to the end");
    let mut many = vec![0xffu8, 0xd8];
    many.extend([0xffu8, 0x01].repeat(100));
    many.extend([0xffu8, 0xda]);
    assert_eq!(head(&many), None, "more markers than are walked");
    assert_eq!(head(&[0xff, 0xd8, 0xff, 0xda]), Some(vec![0xff, 0xd8]), "a scan right after the start");

    // a real file: the head is the file up to its first scan, and reads like the file
    let dir = temp_dir("emb-head");
    let bytes = jpeg(&dir.join("a.jpg"), Some(&packet(4, "Head")), None);
    let whole = jpeg_head(&mut std::io::Cursor::new(&bytes), 16 << 20, 4096).unwrap();
    assert!(bytes.starts_with(&whole) && bytes[whole.len()..].starts_with(&[0xff, 0xda]), "{} of {} bytes", whole.len(), bytes.len());
    assert_eq!((lcc_meta::extract(&whole).title.as_deref(), lcc_meta::extract(&whole).rating), (Some("Head"), Some(4)));
    assert_eq!(jpeg_head(&mut std::io::Cursor::new(&bytes), 64, 4096), None, "a header past the span");

    // a file that stopped being a JPEG, or was cut short, is unreadable: the baseline is kept for when it is back
    let (_src, file, mut s, id) = imported("garbage", Some(&packet(1, "Kept")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    for broken in [vec![0x5au8; 4096], bytes[..40].to_vec(), Vec::new()] {
        std::fs::write(&file, &broken).unwrap();
        let r = check(&mut s);
        assert_eq!((state(&r), r["counts"]["unreadable"].as_u64()), ("unreadable", Some(1)), "{} bytes: {r}", broken.len());
        let stamp = s.catalog.photo(id).unwrap().embedded.clone().unwrap();
        assert_eq!(stamp.problem, Some(lcc_catalog::EmbeddedProblem::Unreadable));
        assert!(stamp.catalog.iter().all(|print| *print != 0), "{stamp:?}");
        assert_eq!(status(&mut s, id).0, "unreadable");
    }
    // an XMP packet nested deeper than is read says nothing that can be trusted
    jpeg(&file, Some(&"<a>".repeat(200)), None);
    let r = check(&mut s);
    assert_eq!(state(&r), "unreadable", "{r}");
    assert!(r["photos"][0]["why"].as_str().is_some_and(|why| why.contains("XMP")), "{r}");
}

#[test]
fn extended_xmp_is_unsupported() {
    const EXTENDED: &str = "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"><rdf:Description rdf:about=\"\" xmlns:xmpNote=\"http://ns.adobe.com/xmp/note/\" xmpNote:HasExtendedXMP=\"0123456789ABCDEF0123456789ABCDEF\"/></rdf:RDF></x:xmpmeta>";
    let (_src, _file, mut s, id) = imported("extended", Some(EXTENDED), None);
    let r = check(&mut s);
    assert_eq!((state(&r), r["counts"]["unsupported"].as_u64()), ("unsupported", Some(1)), "{r}");
    assert!(r["photos"][0]["why"].as_str().is_some_and(|why| why.contains("extended")), "{r}");
    let st = s.execute("photo.embeddedMetadataStatus", &json!({"ids": [id.0]})).unwrap();
    assert_eq!((st["photos"][0]["state"].as_str(), st["photos"][0]["problem"].as_str()), (Some("unsupported"), Some("extendedXmp")), "{st}");
}

#[test]
fn the_filter_command_shows_the_photos_in_a_state_and_refuses_an_unknown_word() {
    let (_src, mut s, a, b) = pair("filter");
    let r = s.execute("photo.checkEmbeddedMetadata", &json!({"scope": "all"})).unwrap();
    assert_eq!((r["total"].as_u64(), r["counts"]["inSync"].as_u64()), (Some(2), Some(2)), "{r}");
    s.execute("photo.setMeta", &json!({"ids": [a.0], "title": "A, edited"})).unwrap();
    let shown = |s: &mut Session, state: &str| {
        let r = s.execute("library.filterEmbeddedMetadata", &json!({"state": state})).unwrap();
        (r["photos"].as_u64(), s.visible_cloned())
    };
    assert_eq!(shown(&mut s, "catalogNewer"), (Some(1), vec![a]));
    assert_eq!(shown(&mut s, "pending"), (Some(1), vec![a]));
    assert_eq!(shown(&mut s, "mismatch"), (Some(1), vec![a]));
    assert_eq!(shown(&mut s, "inSync"), (Some(1), vec![b]));
    assert_eq!(shown(&mut s, "conflict"), (Some(0), Vec::new()), "no photo in the state shows none, not all");
    assert_eq!(shown(&mut s, "problem"), (Some(0), Vec::new()));
    for refused in [json!({}), json!({"state": "sideways"}), json!({"state": 3}), json!({"state": "inSync", "extra": true})] {
        assert!(s.execute("library.filterEmbeddedMetadata", &refused).is_err(), "{refused}");
    }
    assert!(s.visible_cloned().is_empty(), "a refused call leaves the view as it was");
}

#[test]
fn each_category_has_its_own_bit_in_catalog_order() {
    let all_off: serde_json::Map<String, Value> = EMBEDDED_CATEGORIES.iter().map(|name| (name.to_string(), json!(false))).collect();
    let none: EmbeddedPrefs = serde_json::from_value(Value::Object(all_off.clone())).unwrap();
    assert_eq!(none.mask(), 0);
    for (c, name) in EMBEDDED_CATEGORIES.iter().enumerate() {
        let mut one = all_off.clone();
        one.insert(name.to_string(), json!(true));
        let prefs: EmbeddedPrefs = serde_json::from_value(Value::Object(one)).unwrap();
        assert_eq!(prefs.mask(), 1u16 << c, "{name}");
    }
    // the pick flag and the position stay out until they are asked for
    let defaults = EmbeddedPrefs::default();
    let off = (1u16 << lcc_catalog::embedded_state::PICK) | (1u16 << lcc_catalog::embedded_state::GPS);
    assert_eq!(defaults.mask(), lcc_catalog::embedded_state::EMBEDDED_ALL & !off);
    assert!(!defaults.write_on_close);
}

#[test]
fn preferences_persist_and_mask_the_state() {
    let src = temp_dir("emb-prefs-src");
    let lib = temp_dir("emb-prefs-lib");
    let file = src.join("photo.jpg");
    jpeg(&file, Some(&packet(1, "Before")), None);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = only(&s);
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    let defaults = s.execute("library.embeddedMetadataPreferences", &json!({})).unwrap();
    assert_eq!(
        defaults,
        json!({"writeOnClose": false, "rating": true, "label": true, "pick": false, "title": true, "caption": true, "keywords": true, "people": true, "creator": true, "copyright": true, "gps": false})
    );
    assert_eq!(state(&check(&mut s)), "inSync");
    s.execute("photo.setMeta", &json!({"ids": [id.0], "title": "After"})).unwrap();
    assert_eq!(status(&mut s, id), ("catalogNewer".to_string(), true));
    let r = s.execute("library.embeddedMetadataPreferences", &json!({"title": false, "gps": true})).unwrap();
    assert_eq!((r["title"].as_bool(), r["gps"].as_bool(), r["rating"].as_bool()), (Some(false), Some(true), Some(true)), "{r}");
    assert_eq!(status(&mut s, id), ("inSync".to_string(), false), "a category that is off is not compared");
    let r = check(&mut s);
    assert_eq!((state(&r), &r["photos"][0]["changed"]), ("inSync", &json!([])), "{r}");
    // a call that can't be read whole changes nothing
    for refused in [json!({"title": "yes"}), json!({"titel": true}), json!({"rating": false, "gps": 1})] {
        assert!(s.execute("library.embeddedMetadataPreferences", &refused).is_err(), "{refused}");
    }
    assert!(s.embedded.rating && !s.embedded.title && s.embedded.gps);
    s.close_library().unwrap();
    drop(s);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert_eq!((s.embedded.title, s.embedded.gps, s.embedded.rating), (false, true, true), "kept with the library");
    assert_eq!(status(&mut s, id), ("inSync".to_string(), false));
    s.execute("library.embeddedMetadataPreferences", &json!({"title": true})).unwrap();
    assert_eq!(status(&mut s, id), ("catalogNewer".to_string(), true));
}

#[test]
fn a_background_check_is_pumped_to_its_result() {
    let (_src, _file, mut s, id) = imported("pump", Some(&packet(1, "Pumped")), None);
    assert_eq!(s.execute("photo.embeddedMetadataPump", &json!({})).unwrap(), json!({"running": false}));
    let r = s.execute("photo.checkEmbeddedMetadata", &json!({"ids": [id.0], "background": true})).unwrap();
    assert_eq!(r, json!({"started": true, "total": 1}));
    assert!(s.embedded_wants_pump() && s.embedded_job_running());
    assert!(s.catalog.photo(id).unwrap().embedded.is_none(), "planning reads no file");
    let rows = s.activity.list();
    assert_eq!((rows.len(), rows[0].kind, rows[0].total, rows[0].cancellable), (1, "embeddedCheck", 1, true), "{rows:?}");
    assert!(s.execute("photo.checkEmbeddedMetadata", &json!({"ids": [id.0]})).is_err(), "one job at a time");
    let r = s.execute("photo.embeddedMetadataPump", &json!({"budgetMs": 0})).unwrap();
    assert_eq!(
        (r["running"].as_bool(), r["result"]["counts"]["inSync"].as_u64(), r["result"]["done"].as_u64(), r["result"]["cancelled"].as_bool()),
        (Some(false), Some(1), Some(1), Some(false)),
        "{r}"
    );
    assert!(!s.embedded_wants_pump() && !s.embedded_job_running() && s.activity.list().is_empty(), "the row ends with the job");
    assert!(s.catalog.photo(id).unwrap().embedded.is_some());
    assert_eq!(s.execute("photo.embeddedMetadataPump", &json!({})).unwrap(), json!({"running": false}));
}

#[test]
fn a_stopped_background_check_reads_no_more_files() {
    let stamped = |s: &Session| s.catalog.photos().filter(|p| p.embedded.is_some()).count();
    // stopped between two pumps: the next pump ends it
    let (_src, mut s, _a, _b) = pair("stop-pump");
    let r = s.execute("photo.checkEmbeddedMetadata", &json!({"scope": "all", "background": true})).unwrap();
    assert_eq!(r, json!({"started": true, "total": 2}));
    let r = s.execute("photo.embeddedMetadataPump", &json!({"budgetMs": 0})).unwrap();
    assert_eq!(r, json!({"running": true, "done": 1, "total": 2}), "at least one photo a pump");
    s.execute("activity.cancel", &json!({"all": true})).unwrap();
    let r = s.execute("photo.embeddedMetadataPump", &json!({})).unwrap();
    assert_eq!(
        (r["running"].as_bool(), r["result"]["cancelled"].as_bool(), r["result"]["done"].as_u64(), r["result"]["total"].as_u64()),
        (Some(false), Some(true), Some(1), Some(2)),
        "{r}"
    );
    assert_eq!(stamped(&s), 1, "what was read before the stop is kept, no other file is read");
    assert!(!s.embedded_wants_pump() && s.activity.list().is_empty());

    // stopped and never pumped again: the next check ends it and runs
    let (_src, mut s, _a, _b) = pair("stop-check");
    s.execute("photo.checkEmbeddedMetadata", &json!({"scope": "all", "background": true})).unwrap();
    s.execute("activity.cancel", &json!({"all": true})).unwrap();
    let r = s.execute("photo.checkEmbeddedMetadata", &json!({"scope": "all"})).unwrap();
    assert_eq!((r["done"].as_u64(), r["counts"]["inSync"].as_u64(), r["cancelled"].as_bool()), (Some(2), Some(2), Some(false)), "{r}");
    assert!(!s.embedded_wants_pump() && s.activity.list().is_empty());
}

#[test]
fn hostile_parameters_are_refused_and_scopes_name_their_photos() {
    let (src, mut s, a, b) = pair("params");
    for refused in [
        json!({"ids": "all"}),
        json!({"ids": [a.0, "2"]}),
        json!({"id": -1}),
        json!({"scope": "everything"}),
        json!({"scope": 3}),
        json!({"album": "first"}),
        json!({"folder": ""}),
        json!({"folder": 7}),
        json!({"background": "yes"}),
        json!({"bogus": true}),
    ] {
        assert!(s.execute("photo.checkEmbeddedMetadata", &refused).is_err(), "{refused}");
    }
    assert!(!s.embedded_wants_pump() && s.activity.list().is_empty(), "a refused call leaves no job and no row");
    assert!(s.catalog.photos().all(|p| p.embedded.is_none()), "and reads no file");
    assert!(s.execute("photo.embeddedMetadataStatus", &json!({"folder": src.to_string_lossy()})).is_err(), "status takes ids or a scope");

    let total = |s: &mut Session, p: Value| s.execute("photo.checkEmbeddedMetadata", &p).unwrap()["total"].as_u64();
    assert_eq!(total(&mut s, json!({})), Some(1), "the selection");
    assert_eq!(total(&mut s, json!({"id": b.0})), Some(1));
    assert_eq!(total(&mut s, json!({"ids": [b.0, b.0, a.0, b.0]})), Some(2), "a photo named twice is read once");
    assert_eq!(total(&mut s, json!({"scope": "all"})), Some(2));
    assert_eq!(total(&mut s, json!({"folder": src.to_string_lossy()})), Some(2));
    assert_eq!(total(&mut s, json!({"album": 424_242})), Some(0), "an album that is not there holds no photo");
    assert_eq!(total(&mut s, json!({"ids": []})), Some(0));
    // more photos than a result lists one by one: the counts still cover them all
    let mut demo = Session::with_demo();
    let n = demo.catalog.photos().count();
    let r = demo.execute("photo.embeddedMetadataStatus", &json!({"scope": "all"})).unwrap();
    assert_eq!(r["counts"]["unsupported"].as_u64(), Some(n as u64), "{r}");
    assert_eq!(r["truncated"].as_bool(), Some(n > crate::embedded_sync::MAX_ROWS), "{r}");
    assert_eq!(r["photos"].as_array().map(Vec::len), Some(n.min(crate::embedded_sync::MAX_ROWS)));
}

#[test]
fn the_baseline_survives_reopen() {
    let src = temp_dir("emb-reopen-src");
    let lib = temp_dir("emb-reopen-lib");
    let file = src.join("photo.jpg");
    jpeg(&file, Some(&packet(3, "Kept")), None);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = only(&s);
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(state(&check(&mut s)), "inSync");
    let stamp = s.catalog.photo(id).unwrap().embedded.clone();
    assert!(stamp.is_some());
    s.close_library().unwrap();
    drop(s);

    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().embedded, stamp, "the baseline is in the catalog");
    assert_eq!(status(&mut s, id), ("inSync".to_string(), false));
    // which side moved is known after a restart, with no file read
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("photo.setMeta", &json!({"ids": [id.0], "title": "Edited after the restart"})).unwrap();
    assert_eq!(status(&mut s, id), ("catalogNewer".to_string(), true));
    jpeg(&file, Some(&packet(4, "Kept")), None);
    let r = check(&mut s);
    assert_eq!((state(&r), &r["photos"][0]["changed"]), ("conflict", &json!(["rating", "title"])), "{r}");
}

/// Runs the read command with `p`.
fn read(s: &mut Session, p: Value) -> Value {
    s.execute("photo.readMetadataFromImageFiles", &p).unwrap()
}

/// Reads the files of the selected photos into the catalog.
fn read_selected(s: &mut Session) -> Value {
    read(s, json!({"confirm": true}))
}

/// The title photo `id` has in the catalog.
fn title(s: &Session, id: PhotoId) -> String {
    s.catalog.photo(id).unwrap().meta.title.clone()
}

#[test]
fn a_preview_changes_no_metadata_and_no_file() {
    let (_src, file, mut s, id) = imported("read-preview", Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    let bytes = jpeg(&file, Some(&packet(2, "There")), None);
    let undo = s.undo.len();
    let r = read(&mut s, json!({}));
    assert_eq!((r["command"].as_str(), r["preview"].as_bool()), (Some("photo.readMetadataFromImageFiles"), Some(true)), "{r}");
    assert_eq!(r["plan"], json!({"read": 1, "left": 0, "differing": 1}), "{r}");
    assert_eq!(r["photos"], json!([{"id": id.0, "state": "fileNewer", "action": "read", "changed": ["title"], "left": []}]), "{r}");
    assert!(r.get("read").is_none() && r.get("held").is_none() && r.get("failed").is_none(), "nothing was done to count: {r}");
    assert_eq!((title(&s, id).as_str(), s.undo.len()), ("Before", undo));
    assert_eq!(status(&mut s, id), ("fileNewer".to_string(), false), "what the file says is recorded, as by a check");
    assert_eq!(std::fs::read(&file).unwrap(), bytes);
    assert!(s.activity.list().is_empty());
    // asking to overwrite is no confirmation either
    let r = read(&mut s, json!({"overwrite": true}));
    assert_eq!((r["preview"].as_bool(), title(&s, id).as_str()), (Some(true), "Before"), "{r}");
}

#[test]
fn a_file_change_is_read_in_one_undo_step() {
    let (src, mut s, a, b) = pair("read-undo");
    s.execute("photo.checkEmbeddedMetadata", &json!({"scope": "all"})).unwrap();
    jpeg(&src.join("a.jpg"), Some(&packet(4, "A there")), None);
    jpeg(&src.join("b.jpg"), Some(&packet(1, "B there")), None);
    let undo = s.undo.len();
    let r = read(&mut s, json!({"scope": "all", "confirm": true}));
    assert_eq!(
        (r["preview"].as_bool(), r["read"].as_u64(), r["held"].as_u64(), r["failed"].as_u64()),
        (Some(false), Some(2), Some(0), Some(0)),
        "{r}"
    );
    assert_eq!((title(&s, a).as_str(), title(&s, b).as_str(), s.catalog.photo(a).unwrap().rating), ("A there", "B there", 4));
    assert_eq!(s.undo.len(), undo + 1, "one step for both photos");
    assert_eq!((status(&mut s, a), status(&mut s, b)), (("inSync".to_string(), false), ("inSync".to_string(), false)));
    // Undo takes the baseline back with the values: the file is newer again, and nothing waits to be written
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!((title(&s, a).as_str(), title(&s, b).as_str(), s.catalog.photo(a).unwrap().rating), ("A", "B", 1));
    assert_eq!((status(&mut s, a), status(&mut s, b)), (("fileNewer".to_string(), false), ("fileNewer".to_string(), false)));
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!((title(&s, a).as_str(), status(&mut s, a)), ("A there", ("inSync".to_string(), false)));
    // nothing left to read: no empty undo step
    let undo = s.undo.len();
    let r = read(&mut s, json!({"scope": "all", "confirm": true}));
    assert_eq!((r["read"].as_u64(), s.undo.len()), (Some(0), undo), "{r}");
}

#[test]
fn every_category_is_read_and_cleared() {
    let (_src, file, mut s, id) = imported("read-all", None, None);
    s.execute("library.embeddedMetadataPreferences", &json!({"pick": true, "gps": true})).unwrap();
    let r = check(&mut s);
    assert_eq!(state(&r), "inSync", "{r}");
    let meta = lcc_meta::Metadata {
        rating: Some(4),
        label: Some("Blue".into()),
        title: Some("Title".into()),
        caption: Some("Caption".into()),
        artist: Some("Ada Example".into()),
        copyright: Some("(c) Ada".into()),
        copyright_marked: Some(true),
        keywords: vec!["Animals".into(), "Dog".into(), "Beach".into()],
        hierarchical_keywords: vec!["Animals|Dog".into()],
        gps: Some(lcc_meta::Gps { latitude: 51.5, longitude: -0.125, altitude: None }),
        ..Default::default()
    };
    jpeg(&file, Some(&lcc_meta::write_xmp_lc(&meta, &[("flag", "pick")])), None);
    let r = read_selected(&mut s);
    assert_eq!(r["photos"][0]["changed"], json!(["rating", "label", "pick", "title", "caption", "keywords", "creator", "copyright", "gps"]), "{r}");
    let p = s.catalog.photo(id).unwrap().clone();
    assert_eq!((p.rating, p.flag, p.label), (4, Flag::Pick, Some(ColorLabel::Blue)));
    assert_eq!((p.meta.title.as_str(), p.meta.caption.as_str(), p.meta.creator.as_str()), ("Title", "Caption", "Ada Example"));
    assert_eq!((p.meta.copyright.as_str(), p.meta.copyright_status), ("(c) Ada", CopyrightStatus::Copyrighted));
    assert!(
        p.meta.keywords.len() == 2 && ["Animals|Dog", "Beach"].iter().all(|k| p.meta.keywords.iter().any(|have| have == k)),
        "{:?}",
        p.meta.keywords
    );
    assert!(p.meta.gps.is_some_and(|(lat, lon)| (lat - 51.5).abs() < 1e-6 && (lon + 0.125).abs() < 1e-6), "{:?}", p.meta.gps);
    assert_eq!(status(&mut s, id), ("inSync".to_string(), false));
    // and everything the file drops goes
    jpeg(&file, None, None);
    let r = read_selected(&mut s);
    assert_eq!(r["read"].as_u64(), Some(1), "{r}");
    let p = s.catalog.photo(id).unwrap().clone();
    assert_eq!((p.rating, p.flag, p.label, p.meta.gps), (0, Flag::None, None, None));
    assert!([&p.meta.title, &p.meta.caption, &p.meta.creator, &p.meta.copyright].iter().all(|t| t.is_empty()) && p.meta.keywords.is_empty());
    assert_eq!(p.meta.copyright_status, CopyrightStatus::Unknown);
    assert_eq!(state(&check(&mut s)), "inSync");
}

#[test]
fn a_cleared_title_in_the_file_clears_the_catalog_only_with_a_baseline() {
    let untitled = lcc_meta::write_xmp(&lcc_meta::Metadata { rating: Some(2), ..Default::default() }, None);
    let (_src, file, mut s, id) = imported("read-cleared", Some(&packet(2, "Before")), None);
    jpeg(&file, Some(&untitled), None);
    let r = read_selected(&mut s);
    assert_eq!((state(&r), &r["photos"][0]["left"], r["read"].as_u64()), ("unknown", &json!(["title"]), Some(0)), "{r}");
    assert_eq!(title(&s, id), "Before", "it may never have been in the file");
    jpeg(&file, Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    jpeg(&file, Some(&untitled), None);
    let r = read_selected(&mut s);
    assert_eq!((state(&r), &r["photos"][0]["changed"], r["read"].as_u64()), ("fileNewer", &json!(["title"]), Some(1)), "{r}");
    assert_eq!(title(&s, id), "");

    // without a baseline, what the catalog leaves empty is filled in
    let (_src, file, mut s, id) = imported("read-additive", Some(&untitled), None);
    jpeg(&file, Some(&packet(2, "Added")), None);
    let r = read_selected(&mut s);
    assert_eq!((state(&r), &r["photos"][0]["changed"]), ("unknown", &json!(["title"])), "{r}");
    assert_eq!((title(&s, id).as_str(), status(&mut s, id).0.as_str()), ("Added", "inSync"));
}

#[test]
fn exif_derived_values_are_never_cleared_by_a_read() {
    let exif = lcc_meta::Metadata { artist: Some("Ada Example".into()), ..Default::default() };
    let (_src, file, mut s, id) = imported("read-exif", None, Some(&exif));
    assert_eq!(state(&check(&mut s)), "inSync");
    // another app adds a packet that says nothing of the creator
    jpeg(&file, Some(&packet(3, "New")), Some(&exif));
    let r = read_selected(&mut s);
    assert_eq!(r["photos"][0]["changed"], json!(["rating", "title"]), "{r}");
    let r = read(&mut s, json!({"confirm": true, "overwrite": true}));
    assert_eq!(r["plan"]["differing"], 0, "{r}");
    let p = s.catalog.photo(id).unwrap();
    assert_eq!((p.rating, p.meta.title.as_str(), p.meta.creator.as_str()), (3, "New", "Ada Example"));
}

#[test]
fn catalog_newer_and_conflict_need_overwrite() {
    let (_src, file, mut s, id) = imported("read-overwrite", Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    s.execute("photo.setMeta", &json!({"ids": [id.0], "title": "Here"})).unwrap();
    let undo = s.undo.len();
    let r = read_selected(&mut s);
    assert_eq!(r["photos"], json!([{"id": id.0, "state": "catalogNewer", "action": "none", "changed": [], "left": ["title"]}]), "{r}");
    assert_eq!((&r["plan"], r["read"].as_u64()), (&json!({"read": 0, "left": 1, "differing": 1}), Some(0)), "{r}");
    jpeg(&file, Some(&packet(2, "There")), None);
    let r = read_selected(&mut s);
    assert_eq!((state(&r), &r["photos"][0]["left"]), ("conflict", &json!(["title"])), "{r}");
    assert_eq!((title(&s, id).as_str(), s.undo.len()), ("Here", undo));
    let r = read(&mut s, json!({"confirm": true, "overwrite": true}));
    assert_eq!((r["read"].as_u64(), title(&s, id).as_str()), (Some(1), "There"), "{r}");
    assert_eq!(status(&mut s, id), ("inSync".to_string(), false));
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!((title(&s, id).as_str(), status(&mut s, id)), ("Here", ("conflict".to_string(), false)));
}

#[test]
fn an_unknown_label_name_is_held_and_the_label_kept() {
    let labelled = |name: &str, title: &str| {
        let m = lcc_meta::Metadata { label: Some(name.into()), title: Some(title.into()), ..Default::default() };
        lcc_meta::write_xmp(&m, None)
    };
    let (_src, file, mut s, id) = imported("read-label", Some(&labelled("Red", "Before")), None);
    assert_eq!(s.catalog.photo(id).unwrap().label, Some(ColorLabel::Red));
    assert_eq!(state(&check(&mut s)), "inSync");
    jpeg(&file, Some(&labelled("Approved", "After")), None);
    let r = read_selected(&mut s);
    let row = &r["photos"][0];
    assert_eq!(
        (&row["changed"], &row["held"], r["held"].as_u64(), r["read"].as_u64()),
        (&json!(["title"]), &json!(["label"]), Some(1), Some(1)),
        "{r}"
    );
    assert_eq!((s.catalog.photo(id).unwrap().label, title(&s, id).as_str()), (Some(ColorLabel::Red), "After"));
    // held alone: nothing to do, and no undo step
    let undo = s.undo.len();
    let r = read_selected(&mut s);
    assert_eq!((r["photos"][0]["action"].as_str(), r["read"].as_u64(), s.undo.len()), (Some("none"), Some(0), undo), "{r}");
    // once the set has a label of that name, it is read
    s.commit("Label Names", Op::SetLabelName { label: ColorLabel::Green, name: Some("Approved".into()) }).unwrap();
    read_selected(&mut s);
    assert_eq!(s.catalog.photo(id).unwrap().label, Some(ColorLabel::Green));
    assert_eq!(status(&mut s, id), ("inSync".to_string(), false));
}

/// Another app's reject replaces the stars in the file: it does not say that the photo has none.
#[test]
fn another_apps_reject_takes_the_stars_only_along_with_the_flag() {
    let (_src, file, mut s, id) = imported("read-reject", Some(&packet(4, "Kept")), None);
    let marks = |s: &Session| (s.catalog.photo(id).unwrap().rating, s.catalog.photo(id).unwrap().flag);
    assert_eq!(state(&check(&mut s)), "inSync");
    let undo = s.undo.len();
    jpeg(&file, Some(&packet(-1, "Kept")), None);
    for p in [json!({"confirm": true}), json!({"confirm": true, "overwrite": true})] {
        let r = read(&mut s, p);
        let row = &r["photos"][0];
        assert_eq!((&row["changed"], &row["held"], r["read"].as_u64()), (&json!([]), &json!(["rating"]), Some(0)), "{r}");
        assert_eq!((marks(&s), s.undo.len()), ((4, Flag::None), undo));
        assert_eq!(status(&mut s, id), ("fileNewer".to_string(), false), "the difference stays in view");
    }
    // a reject that says how many stars there were (`lc:rating`) is no reason to hold them
    let stated = lcc_meta::Metadata { rating: Some(-1), title: Some("Kept".into()), ..Default::default() };
    jpeg(&file, Some(&lcc_meta::write_xmp_lc(&stated, &[("flag", "reject"), ("rating", "2")])), None);
    let r = read_selected(&mut s);
    assert_eq!((&r["photos"][0]["changed"], marks(&s)), (&json!(["rating"]), (2, Flag::None)), "{r}");

    // the flag is compared, but the catalog's own is left: the stars stay with it
    s.execute("library.embeddedMetadataPreferences", &json!({"pick": true})).unwrap();
    s.commit("Flag", Op::SetFlag { id, flag: Flag::Pick }).unwrap();
    jpeg(&file, Some(&packet(-1, "Kept")), None);
    let r = read_selected(&mut s);
    let row = &r["photos"][0];
    assert_eq!((&row["left"], &row["held"], marks(&s)), (&json!(["pick"]), &json!(["rating"]), (2, Flag::Pick)), "{r}");
    // the reject is read: the photo is as an import would have it, and Undo brings back both
    s.execute("edit.undo", &json!({})).unwrap();
    let r = read_selected(&mut s);
    assert_eq!((&r["photos"][0]["changed"], marks(&s)), (&json!(["rating", "pick"]), (0, Flag::Reject)), "{r}");
    assert_eq!(status(&mut s, id), ("inSync".to_string(), false));
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(marks(&s), (2, Flag::None));
}

/// A colour's own name stands for its label also where the set calls that label something else: once read, the two
/// spellings are no difference.
#[test]
fn a_label_read_under_its_colours_name_is_in_sync() {
    let (_src, file, mut s, id) = imported("read-colour", None, None);
    s.commit("Label Names", Op::SetLabelName { label: ColorLabel::Red, name: Some("To Do".into()) }).unwrap();
    let red = lcc_meta::write_xmp(&lcc_meta::Metadata { label: Some("Red".into()), ..Default::default() }, None);
    jpeg(&file, Some(&red), None);
    let r = read_selected(&mut s);
    assert_eq!((r["read"].as_u64(), s.catalog.photo(id).unwrap().label), (Some(1), Some(ColorLabel::Red)), "{r}");
    assert_eq!(status(&mut s, id), ("inSync".to_string(), false));
    let r = check(&mut s);
    assert_eq!((state(&r), &r["photos"][0]["changed"]), ("inSync", &json!([])), "{r}");
}

#[test]
fn a_disagreeing_sidecar_is_bypassed() {
    let (src, file, mut s, id) = imported("read-sidecar", Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    let sidecar = src.join("photo.xmp");
    let other = packet(5, "Sidecar");
    std::fs::write(&sidecar, &other).unwrap();
    jpeg(&file, Some(&packet(3, "There")), None);
    read_selected(&mut s);
    assert_eq!((s.catalog.photo(id).unwrap().rating, title(&s, id).as_str()), (3, "There"));
    assert_eq!(std::fs::read_to_string(&sidecar).unwrap(), other, "the sidecar is left as it was");
}

#[test]
fn the_file_is_byte_identical_after_a_read() {
    let (src, file, mut s, id) = imported("read-bytes", Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    let bytes = jpeg(&file, Some(&packet(2, "There")), None);
    read_selected(&mut s);
    assert_eq!(title(&s, id), "There");
    assert_eq!(std::fs::read(&file).unwrap(), bytes);
    // a read is an edit of the catalog: the sidecar follows it where sidecars are written automatically
    assert!(std::fs::read_to_string(src.join("photo.xmp")).unwrap().contains("There"));
}

/// `packet(1, "Faces")` with a face region per name, side by side.
fn faces(names: &[&str]) -> String {
    let regions: Vec<lcc_meta::Region> = names
        .iter()
        .enumerate()
        .map(|(n, name)| lcc_meta::Region {
            rect: lcc_meta::Rect { x0: 0.05 + 0.2 * n as f64, y0: 0.1, x1: 0.2 + 0.2 * n as f64, y1: 0.4 },
            kind: lcc_meta::RegionKind::Face,
            name: Some(name.to_string()),
            description: None,
        })
        .collect();
    with_element(&lcc_meta::regions_element(&regions, Some((32, 24))).unwrap())
}

/// `packet(1, "Faces")` with `element` among its properties.
fn with_element(element: &str) -> String {
    let mut xmp = packet(1, "Faces");
    let at = xmp.rfind("  </rdf:Description>").unwrap();
    xmp.insert_str(at, element);
    xmp
}

#[test]
fn named_faces_are_read_and_own_unnamed_detections_kept() {
    let (_src, file, mut s, id) = imported("read-faces", Some(&faces(&["Ada"])), None);
    let people = |s: &Session| people_of(&s.catalog.photo(id).unwrap().meta.regions);
    assert_eq!(people(&s), ["face\u{1f}Ada"], "the import took the name");
    // a face Detect Faces found, and one the user ignored, elsewhere in the photo
    let own = |x: f64, kind, description: Option<String>| lcc_meta::Region {
        rect: lcc_meta::Rect { x0: x, y0: 0.6, x1: x + 0.1, y1: 0.8 },
        kind,
        name: None,
        description,
    };
    let mut meta = s.catalog.photo(id).unwrap().meta.clone();
    meta.regions.push(own(0.6, lcc_meta::RegionKind::Face, Some(format!("{}a test", crate::cmd::face_detect::MARK))));
    meta.regions.push(own(0.8, lcc_meta::RegionKind::IgnoredFace, None));
    s.commit("Faces", Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    assert_eq!(state(&check(&mut s)), "inSync", "faces without a name are no difference");
    let own_kept = |s: &Session| {
        let regions = &s.catalog.photo(id).unwrap().meta.regions;
        regions.iter().any(crate::cmd::face_detect::is_detected) && regions.iter().any(|r| r.kind == lcc_meta::RegionKind::IgnoredFace)
    };

    jpeg(&file, Some(&faces(&["Bea", "Cara"])), None);
    let r = read_selected(&mut s);
    assert_eq!(r["photos"][0]["changed"], json!(["people"]), "{r}");
    assert_eq!(people(&s), ["face\u{1f}Bea", "face\u{1f}Cara"]);
    assert!(own_kept(&s) && status(&mut s, id).0 == "inSync");

    // a list of which nothing can be read does not say that nobody is there
    let broken = "   <mwg-rs:Regions rdf:parseType=\"Resource\"><mwg-rs:RegionList><rdf:Bag><rdf:li rdf:parseType=\"Resource\"><mwg-rs:Name>Dee</mwg-rs:Name></rdf:li></rdf:Bag></mwg-rs:RegionList></mwg-rs:Regions>\n";
    jpeg(&file, Some(&with_element(broken)), None);
    let r = read_selected(&mut s);
    assert_eq!((&r["photos"][0]["held"], r["read"].as_u64()), (&json!(["people"]), Some(0)), "{r}");
    assert_eq!(people(&s), ["face\u{1f}Bea", "face\u{1f}Cara"]);

    // no list at all, after there was one: the names go, the app's own finds stay
    jpeg(&file, Some(&packet(1, "Faces")), None);
    let r = read_selected(&mut s);
    assert_eq!(r["read"].as_u64(), Some(1), "{r}");
    assert!(people(&s).is_empty() && own_kept(&s));
    assert_eq!(status(&mut s, id), ("inSync".to_string(), false));
}

/// The catalog refuses a whole batch for one number that can't be saved: such a position never gets into one.
#[test]
fn a_position_off_the_globe_is_held() {
    let (_src, file, s, id) = imported("read-gps", None, None);
    let mut p = (**s.catalog.photo(id).unwrap()).clone();
    p.meta.gps = Some((10.0, 20.0));
    let path = file.to_string_lossy().into_owned();
    let gps = 1u16 << GPS;
    let from = |position: Option<(f64, f64)>, unreadable: bool| {
        let file = FileSide {
            snapshot: EmbeddedSnapshot::default(),
            meta: lcc_meta::Metadata {
                gps: position.map(|(latitude, longitude)| lcc_meta::Gps { latitude, longitude, altitude: None }),
                ..Default::default()
            },
            sidecar: Default::default(),
            regions_unreadable: false,
            position_unreadable: unreadable,
            stars_unstated: false,
        };
        catalog_ops(&p, &file, gps, gps, &s.catalog, &path)
    };
    for bad in [(f64::NAN, 1.0), (1.0, f64::INFINITY), (90.5, 1.0), (1.0, -181.0)] {
        let (ops, q, held) = from(Some(bad), false);
        assert!(ops.is_empty() && held == gps && q.meta.gps == p.meta.gps, "{bad:?}: {ops:?}");
    }
    let (ops, q, held) = from(Some((-90.0, 180.0)), false);
    assert_eq!((ops.len(), q.meta.gps, held), (1, Some((-90.0, 180.0)), 0));
    let (ops, q, held) = from(None, true);
    assert!(ops.is_empty() && held == gps && q.meta.gps == p.meta.gps, "{ops:?}");
    let (ops, q, held) = from(None, false);
    assert_eq!((ops.len(), q.meta.gps, held), (1, None, 0));
}

/// Coordinates that give no position do not say that the photo has none; a file without any does.
#[test]
fn coordinates_that_give_no_position_are_held_and_dropped_ones_cleared() {
    let placed = |latitude: &str, longitude: &str| {
        with_element(&format!("   <exif:GPSLatitude>{latitude}</exif:GPSLatitude>\n   <exif:GPSLongitude>{longitude}</exif:GPSLongitude>\n"))
    };
    let (_src, file, mut s, id) = imported("read-place", Some(&placed("51,30.0N", "0,7.5W")), None);
    s.execute("library.embeddedMetadataPreferences", &json!({"gps": true})).unwrap();
    let position = |s: &Session| s.catalog.photo(id).unwrap().meta.gps;
    let home = position(&s);
    assert!(home.is_some(), "the import took the position");
    assert_eq!(state(&check(&mut s)), "inSync");
    let undo = s.undo.len();
    let held = |s: &mut Session, what: &str| {
        for p in [json!({"confirm": true}), json!({"confirm": true, "overwrite": true})] {
            let r = read(s, p);
            let row = &r["photos"][0];
            assert_eq!((&row["changed"], &row["held"], r["read"].as_u64()), (&json!([]), &json!(["gps"]), Some(0)), "{what}: {r}");
            assert_eq!((position(s), s.undo.len()), (home, undo), "{what}");
            assert_eq!(status(s, id), ("fileNewer".to_string(), false), "{what}: the difference stays in view");
        }
    };
    for (latitude, longitude) in [("95,0.0N", "0,7.5W"), ("51,30.0N", "181,0.0W"), ("51,30.0", "0,7.5W"), ("nowhere", "0,7.5W"), ("51,30.0N", "")] {
        jpeg(&file, Some(&placed(latitude, longitude)), None);
        held(&mut s, &format!("{latitude} {longitude}"));
    }
    // the same in Exif: its latitude names no hemisphere (the entry of GPSLatitudeRef: tag 1, two ASCII bytes)
    let there = lcc_meta::Metadata { gps: Some(lcc_meta::Gps { latitude: 45.0, longitude: 7.0, altitude: None }), ..Default::default() };
    let mut exif = lcc_meta::write_exif(&there).unwrap();
    let at = exif.windows(8).position(|w| w == [1, 0, 2, 0, 2, 0, 0, 0]).unwrap();
    exif[at + 8] = b'?';
    assert!(lcc_meta::read_exif(&exif).gps.is_none() && lcc_meta::exif_has_gps_coordinates(&exif), "the fixture");
    jpeg_with(&file, Some(&packet(1, "Faces")), Some(&exif));
    held(&mut s, "Exif without a hemisphere");

    // blank coordinates are none, and so are none at all
    jpeg(&file, Some(&placed("", " ")), None);
    let r = read_selected(&mut s);
    assert_eq!((&r["photos"][0]["changed"], position(&s)), (&json!(["gps"]), None), "{r}");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(position(&s), home);
    jpeg(&file, Some(&packet(1, "Faces")), None);
    let r = read_selected(&mut s);
    assert_eq!((&r["photos"][0]["changed"], r["photos"][0].get("held"), position(&s)), (&json!(["gps"]), None, None), "{r}");
    assert_eq!(status(&mut s, id), ("inSync".to_string(), false));
}

#[test]
fn a_background_read_leaves_a_photo_edited_meanwhile() {
    let (src, mut s, a, b) = pair("read-pump");
    s.execute("photo.checkEmbeddedMetadata", &json!({"scope": "all"})).unwrap();
    jpeg(&src.join("a.jpg"), Some(&packet(1, "A there")), None);
    jpeg(&src.join("b.jpg"), Some(&packet(1, "B there")), None);
    let r = read(&mut s, json!({"ids": [a.0, b.0], "confirm": true, "background": true}));
    assert_eq!(r, json!({"started": true, "total": 2}));
    assert_eq!(s.activity.list()[0].kind, "embeddedRead");
    let r = s.execute("photo.embeddedMetadataPump", &json!({"budgetMs": 0})).unwrap();
    assert_eq!(r, json!({"running": true, "done": 1, "total": 2}));
    assert_eq!(title(&s, a), "A", "nothing is changed before the job ends");
    s.execute("photo.setMeta", &json!({"ids": [a.0], "title": "Mine"})).unwrap();
    let r = s.execute("photo.embeddedMetadataPump", &json!({"budgetMs": 0})).unwrap();
    let result = &r["result"];
    assert_eq!((r["running"].as_bool(), result["read"].as_u64(), result["failed"].as_u64()), (Some(false), Some(1), Some(1)), "{r}");
    assert_eq!((title(&s, a).as_str(), title(&s, b).as_str()), ("Mine", "B there"), "an edit made meanwhile is not read over");
    let row = result["photos"].as_array().unwrap().iter().find(|row| row["id"] == a.0).unwrap();
    assert!(row["error"].as_str().is_some_and(|why| why.contains("changed")), "{r}");
    assert!(!s.embedded_wants_pump() && s.activity.list().is_empty());
}

/// The pump of a read edits the catalog, which holds still while a backup of it is made.
#[test]
fn a_background_read_waits_for_a_backup() {
    let src = temp_dir("emb-backup-src");
    let lib = temp_dir("emb-backup-lib");
    let backups = temp_dir("emb-backup-made");
    let file = src.join("photo.jpg");
    jpeg(&file, Some(&packet(1, "Before")), None);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = only(&s);
    s.execute("photo.checkEmbeddedMetadata", &json!({"ids": [id.0]})).unwrap();
    jpeg(&file, Some(&packet(1, "There")), None);
    read(&mut s, json!({"ids": [id.0], "confirm": true, "background": true}));
    s.hold_backup_start(true);
    s.start_backup(Some(&backups), lcc_catalog::manifest::Reason::Manual).unwrap();
    let e = s.execute("photo.embeddedMetadataPump", &json!({})).unwrap_err().to_string();
    assert!(e.contains("backup of the catalog is being made"), "{e}");
    assert!(title(&s, id) == "Before" && s.embedded_wants_pump(), "the job waits");
    s.hold_backup_start(false);
    s.cancel_backup();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while s.poll_backup().is_none() {
        assert!(std::time::Instant::now() < until, "the backup did not end");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let r = s.execute("photo.embeddedMetadataPump", &json!({})).unwrap();
    assert_eq!((r["result"]["read"].as_u64(), title(&s, id).as_str()), (Some(1), "There"), "{r}");
    s.close_library().unwrap();
}

#[test]
fn a_stopped_read_keeps_what_it_had_read() {
    let (src, mut s, a, b) = pair("read-stop");
    s.execute("photo.checkEmbeddedMetadata", &json!({"scope": "all"})).unwrap();
    jpeg(&src.join("a.jpg"), Some(&packet(1, "A there")), None);
    jpeg(&src.join("b.jpg"), Some(&packet(1, "B there")), None);
    read(&mut s, json!({"ids": [a.0, b.0], "confirm": true, "background": true}));
    s.execute("photo.embeddedMetadataPump", &json!({"budgetMs": 0})).unwrap();
    s.execute("activity.cancel", &json!({"all": true})).unwrap();
    let r = s.execute("photo.embeddedMetadataPump", &json!({})).unwrap();
    assert_eq!((r["result"]["cancelled"].as_bool(), r["result"]["read"].as_u64()), (Some(true), Some(1)), "{r}");
    assert_eq!((title(&s, a).as_str(), title(&s, b).as_str()), ("A there", "B"));
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(title(&s, a), "A");
}

#[test]
fn a_read_refuses_hostile_parameters_and_counts_what_it_could_not_read() {
    let (_src, file, mut s, id) = imported("read-hostile", Some(&packet(2, "Kept")), None);
    for refused in [
        json!({"confirm": "yes"}),
        json!({"confirm": true, "overwrite": 1}),
        json!({"confirm": true, "force": true}),
        json!({"scope": 3, "confirm": true}),
    ] {
        assert!(s.execute("photo.readMetadataFromImageFiles", &refused).is_err(), "{refused}");
    }
    assert!(s.execute("photo.checkEmbeddedMetadata", &json!({"confirm": true})).is_err(), "a check has nothing to confirm");
    assert!(s.catalog.photo(id).unwrap().embedded.is_none() && s.activity.list().is_empty(), "a refused call does nothing");
    let undo = s.undo.len();
    std::fs::write(&file, [0x5au8; 512]).unwrap();
    let r = read(&mut s, json!({"confirm": true, "overwrite": true}));
    assert_eq!((state(&r), r["read"].as_u64(), r["failed"].as_u64()), ("unreadable", Some(0), Some(1)), "{r}");
    std::fs::remove_file(&file).unwrap();
    let r = read(&mut s, json!({"confirm": true, "overwrite": true}));
    assert_eq!((state(&r), r["read"].as_u64(), r["failed"].as_u64()), ("missing", Some(0), Some(1)), "{r}");
    assert_eq!((title(&s, id).as_str(), s.undo.len()), ("Kept", undo), "a file that can't be read is not an empty one");
}
