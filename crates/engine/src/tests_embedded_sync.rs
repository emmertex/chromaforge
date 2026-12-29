//! Metadata inside image files (issue #2258), at command level: a check reads the JPEG's own header, records what it
//! saw and reports which side moved since the two last agreed; hostile files and parameters; the preferences; the
//! background job. Procedural files in temp directories only.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use lcc_catalog::embedded_state::{EMBEDDED_CATEGORIES, RATING, TITLE};
use lcc_catalog::{ColorLabel, Op, PhotoId};
use serde_json::{Value, json};

use crate::Session;
use crate::embedded_sync::{EmbeddedPrefs, jpeg_head};
use crate::tests_xmp::{temp_dir, write_png};

/// A small procedural JPEG at `path` with `xmp` as its packet and `exif` as its Exif block; the bytes written.
fn jpeg(path: &Path, xmp: Option<&str>, exif: Option<&lcc_meta::Metadata>) -> Vec<u8> {
    let img = lcc_raster::Rgba8::from_fn(32, 24, |x, y| [(x * 7) as u8, (y * 9) as u8, 90, 255]);
    let exif_bytes = exif.map(|m| lcc_meta::write_exif(m).unwrap());
    let meta = lcc_codecs::EncodeMeta { xmp, exif: exif_bytes.as_deref(), ..Default::default() };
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
