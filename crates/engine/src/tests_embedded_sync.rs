//! Metadata inside image files (issue #2258), at command level: a check reads the JPEG's own header, records what it
//! saw and reports which side moved since the two last agreed; a read copies what the file changed into the catalog as
//! one undo step; a write puts what the catalog changed into the JPEG and leaves every other byte; newer wins; what waits
//! to be written, and writing it; hostile files and parameters; the preferences; the background job. Procedural files
//! in temp directories only.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lcc_catalog::embedded_state::{EMBEDDED_CATEGORIES, GPS, RATING, TITLE, people_of};
use lcc_catalog::{ColorLabel, CopyrightStatus, EmbeddedSnapshot, Flag, Op, PhotoId, Source};
use serde_json::{Value, json};

use crate::Session;
use crate::embedded_sync::{EmbeddedPrefs, FileSide, Stage, catalog_ops, jpeg_head};
use crate::tests_xmp::{temp_dir, write_png};

/// A small procedural JPEG at `path` with `xmp` as its packet and `exif` as its Exif block; the bytes written.
fn jpeg(path: &Path, xmp: Option<&str>, exif: Option<&lcc_meta::Metadata>) -> Vec<u8> {
    jpeg_with(path, xmp, exif.map(|m| lcc_meta::write_exif(m).unwrap()).as_deref())
}

/// [`jpeg`] with the bytes of its Exif block.
fn jpeg_with(path: &Path, xmp: Option<&str>, exif: Option<&[u8]>) -> Vec<u8> {
    jpeg_sized(path, (32, 24), xmp, exif)
}

/// [`jpeg_with`] of an image of `size`.
fn jpeg_sized(path: &Path, size: (u16, u16), xmp: Option<&str>, exif: Option<&[u8]>) -> Vec<u8> {
    let img = lcc_raster::Rgba8::from_fn(size.0.into(), size.1.into(), |x, y| [(x * 7) as u8, (y * 9) as u8, 90, 255]);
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

/// The most a test waits for another thread.
const T: Duration = Duration::from_secs(60);

/// Pumps the background job, each time for as little as possible, until `done` of its photos are done or it has ended.
/// The last answer.
fn pump_to(s: &mut Session, done: u64) -> Value {
    let began = Instant::now();
    loop {
        let r = s.execute("photo.embeddedMetadataPump", &json!({"budgetMs": 0})).unwrap();
        if r["running"] == false || r["done"].as_u64().is_some_and(|n| n >= done) {
            return r;
        }
        assert!(began.elapsed() < T, "{r}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Pumps the background job to its end: the last answer, which has its result.
fn pump_out(s: &mut Session) -> Value {
    pump_to(s, u64::MAX)
}

/// Waits until `done` holds.
fn until(what: &str, done: impl Fn() -> bool) {
    let began = Instant::now();
    while !done() {
        assert!(began.elapsed() < T, "{what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Pumps the background job until the work on one of its files hangs at `stage`, as on a drive that stopped answering.
fn hang(s: &mut Session, stage: Stage) {
    s.hold_embedded_work(Some(stage));
    let r = s.execute("photo.embeddedMetadataPump", &json!({"budgetMs": 0})).unwrap();
    assert_eq!(r["running"], true, "{r}");
    until("a file is worked on", || s.embedded_work_held() == 1);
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
fn a_label_named_in_lightrooms_german_is_imported_and_stays_in_the_file() {
    let xmp = lcc_meta::write_xmp(&lcc_meta::Metadata { rating: Some(2), label: Some("Lila".into()), ..Default::default() }, None);
    let (_src, file, mut s, id) = imported("german-label", Some(&xmp), None);
    assert_eq!(s.catalog.photo(id).unwrap().label, Some(ColorLabel::Purple), "an import reads the name");
    // the file and the catalog agree, so a check finds nothing to do
    let r = check(&mut s);
    assert_eq!(state(&r), "inSync", "{r}");
    // writing another change leaves the name as Lightroom wrote it
    s.commit("Rating", Op::SetRating { id, rating: 4 }).unwrap();
    write_selected(&mut s);
    let after = String::from_utf8_lossy(&std::fs::read(&file).unwrap()).into_owned();
    assert!(after.contains("Lila") && !after.contains("Purple"), "{after}");
    assert_eq!(state(&check(&mut s)), "inSync");
    // and so does a write that states every category again
    write(&mut s, json!({"confirm": true, "overwrite": true}));
    let after = String::from_utf8_lossy(&std::fs::read(&file).unwrap()).into_owned();
    assert!(after.contains("Lila") && !after.contains("Purple"), "{after}");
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
    let r = pump_out(&mut s);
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
    let r = pump_to(&mut s, 1);
    assert_eq!(r, json!({"running": true, "done": 1, "total": 2}), "one photo at a time");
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

/// A result lists 500 photos one by one and says when there were more. The counts, and the ids a confirm sends back,
/// cover them all.
#[test]
fn a_result_lists_500_photos_and_says_when_there_are_more() {
    let (src, _file, mut s, id) = imported("rows", Some(&packet(1, "One")), None);
    let first = s.catalog.photo(id).unwrap().clone();
    let mut have = 1u64;
    for (total, truncated) in [(500u64, false), (501, true)] {
        // (photos whose files are not there)
        while have < total {
            let mut p = (*first).clone();
            p.id = PhotoId(id.0 + have);
            p.source = Source::File { path: src.join(format!("{have}.jpg")).to_string_lossy().into_owned() };
            s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
            have += 1;
        }
        let all = json!({"scope": "all"});
        let checked = s.execute("photo.checkEmbeddedMetadata", &all).unwrap();
        let status = s.execute("photo.embeddedMetadataStatus", &all).unwrap();
        for r in [&checked, &status] {
            assert_eq!((r["photos"].as_array().map(Vec::len), r["truncated"].as_bool()), (Some(500), Some(truncated)), "{total}");
            let counted: u64 = r["counts"].as_object().unwrap().values().filter_map(Value::as_u64).sum();
            assert_eq!(counted, total);
        }
        assert_eq!((checked["total"].as_u64(), checked["done"].as_u64()), (Some(total), Some(total)));
        assert_eq!(checked["ids"].as_array().map(Vec::len), usize::try_from(total).ok());
    }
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

/// The two spellings count as one only while nothing says which the file had: once both sides were compared, another
/// program changing one to the other is a change of the file, and reading it keeps the label.
#[test]
fn a_file_respelled_with_the_colours_name_after_a_check_reads_file_newer() {
    let (_src, file, mut s, id) = imported("read-colour-respelled", Some(&labelled("Urgent")), None);
    red_is_urgent(&mut s);
    s.commit("Label", Op::SetLabel { id, label: Some(ColorLabel::Red) }).unwrap();
    assert_eq!(state(&check(&mut s)), "inSync");
    jpeg(&file, Some(&labelled("Red")), None);
    assert_eq!(state(&check(&mut s)), "fileNewer");
    read_selected(&mut s);
    assert_eq!((s.catalog.photo(id).unwrap().label, status(&mut s, id).0.as_str()), (Some(ColorLabel::Red), "inSync"));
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
            regions_partial: false,
            regions_extra: false,
            header_short: false,
        };
        catalog_ops(&p, &file, gps, gps, &s.catalog.label_names(), &path, false)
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
    let r = pump_to(&mut s, 1);
    assert_eq!(r, json!({"running": true, "done": 1, "total": 2}));
    assert_eq!(title(&s, a), "A", "nothing is changed before the job ends");
    s.execute("photo.setMeta", &json!({"ids": [a.0], "title": "Mine"})).unwrap();
    let r = pump_out(&mut s);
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
    let r = pump_out(&mut s);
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
    pump_to(&mut s, 1);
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

/// Runs the write command with `p`.
fn write(s: &mut Session, p: Value) -> Value {
    s.execute("photo.writeMetadataToImageFiles", &p).unwrap()
}

/// Writes the catalog's metadata into the files of the selected photos.
fn write_selected(s: &mut Session) -> Value {
    write(s, json!({"confirm": true}))
}

/// Runs the newer-wins command with `p`.
fn sync(s: &mut Session, p: Value) -> Value {
    s.execute("photo.syncMetadataWithImageFiles", &p).unwrap()
}

/// Edits photo `id`'s metadata in the catalog, as one undo step.
fn edit(s: &mut Session, id: PhotoId, change: impl FnOnce(&mut lcc_catalog::Meta)) {
    let mut meta = s.catalog.photo(id).unwrap().meta.clone();
    change(&mut meta);
    s.commit("Edit", Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
}

/// What the file at `path` says, as an import reads it.
fn stated(path: &Path) -> lcc_meta::Metadata {
    lcc_meta::extract(&std::fs::read(path).unwrap())
}

/// The XMP packet of the file at `path`.
fn packet_of(path: &Path) -> String {
    lcc_meta::embedded(&std::fs::read(path).unwrap()).xmp.unwrap_or_default()
}

/// The names in the folder `dir`, sorted (a temporary file left behind would show).
fn listing(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

/// The problem the status command reports for photo `id`.
fn problem(s: &mut Session, id: PhotoId) -> Option<String> {
    let r = s.execute("photo.embeddedMetadataStatus", &json!({"ids": [id.0]})).unwrap();
    r["photos"][0]["problem"].as_str().map(str::to_string)
}

/// `bytes` with one more marker segment right after the start-of-image marker.
fn with_segment(bytes: &[u8], marker: u8, data: &[u8]) -> Vec<u8> {
    let len = u16::try_from(data.len() + 2).unwrap().to_be_bytes();
    [&bytes[..2], &[0xff, marker], &len, data, &bytes[2..]].concat()
}

#[test]
fn every_category_round_trips_into_the_file_and_back() {
    let (_src, file, mut s, id) = imported("write-all", None, None);
    s.execute("library.embeddedMetadataPreferences", &json!({"pick": true, "gps": true})).unwrap();
    assert_eq!(state(&check(&mut s)), "inSync");
    s.commit("Marks", Op::SetRating { id, rating: 4 }).unwrap();
    s.commit("Marks", Op::SetFlag { id, flag: Flag::Pick }).unwrap();
    s.commit("Marks", Op::SetLabel { id, label: Some(ColorLabel::Blue) }).unwrap();
    edit(&mut s, id, |m| {
        m.title = "Dünen & <Meer>".into();
        m.caption = "First line\nsecond line".into();
        m.creator = "Ada Example".into();
        m.copyright = "(c) Ada".into();
        m.copyright_status = CopyrightStatus::Copyrighted;
        m.keywords = vec!["Animals|Dog".into(), "Beach".into()];
        m.gps = Some((51.5, -0.125));
        m.regions.push(lcc_meta::Region {
            rect: lcc_meta::Rect { x0: 0.1, y0: 0.1, x1: 0.4, y1: 0.5 },
            kind: lcc_meta::RegionKind::Face,
            name: Some("Ada".into()),
            description: None,
        });
    });
    assert_eq!(status(&mut s, id), ("catalogNewer".to_string(), true));
    let undo = s.undo.len();
    let r = write_selected(&mut s);
    assert_eq!((r["photos"][0]["action"].as_str(), &r["photos"][0]["changed"]), (Some("write"), &json!(EMBEDDED_CATEGORIES)), "{r}");
    assert_eq!(
        (r["written"].as_u64(), r["unchanged"].as_u64(), r["held"].as_u64(), r["failed"].as_u64()),
        (Some(1), Some(0), Some(0), Some(0)),
        "{r}"
    );
    assert_eq!(status(&mut s, id), ("inSync".to_string(), false));
    assert_eq!(state(&check(&mut s)), "inSync", "read again, the file says the same");
    assert_eq!(s.undo.len(), undo, "a written file is no undo step");
    assert!(s.activity.list().is_empty());

    // a library that has never seen the photo gets every value from the file
    let mut other = Session::new().with_fs();
    other.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    other.execute("library.embeddedMetadataPreferences", &json!({"pick": true, "gps": true})).unwrap();
    let there = only(&other);
    read(&mut other, json!({"ids": [there.0], "confirm": true, "overwrite": true}));
    let (here, there) = (s.catalog.photo(id).unwrap(), other.catalog.photo(there).unwrap());
    let (ours, theirs) = (s.catalog.embedded_snapshot(here), other.catalog.embedded_snapshot(there));
    for (c, name) in EMBEDDED_CATEGORIES.iter().enumerate() {
        assert!(!ours.is_empty(c) && ours.same(&theirs, c), "{name}: {ours:?} and {theirs:?}");
    }
}

/// An altitude says nothing without its place: it goes with the position.
#[test]
fn clearing_a_position_takes_its_altitude_along() {
    let there = lcc_meta::Gps { latitude: 51.5, longitude: -0.125, altitude: Some(35.0) };
    let xmp = lcc_meta::write_xmp(&lcc_meta::Metadata { gps: Some(there), ..Default::default() }, None);
    let (_src, file, mut s, id) = imported("write-altitude", Some(&xmp), None);
    s.execute("library.embeddedMetadataPreferences", &json!({"gps": true})).unwrap();
    assert_eq!(state(&check(&mut s)), "inSync");
    assert!(packet_of(&file).contains("exif:GPSAltitudeRef"), "the fixture");
    edit(&mut s, id, |m| m.gps = None);
    assert_eq!(write_selected(&mut s)["written"].as_u64(), Some(1));
    assert!(!packet_of(&file).contains("exif:GPS"), "{}", packet_of(&file));
}

#[test]
fn deleting_a_value_in_the_catalog_removes_it_from_the_file() {
    let (_src, file, mut s, id) = imported("write-delete", Some(&packet(3, "Dunes")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    edit(&mut s, id, |m| m.title.clear());
    let r = write_selected(&mut s);
    assert_eq!((r["written"].as_u64(), &r["photos"][0]["changed"]), (Some(1), &json!(["title"])), "{r}");
    assert_eq!((stated(&file).title, stated(&file).rating), (None, Some(3)));
    assert_eq!(status(&mut s, id), ("inSync".to_string(), false));
}

/// The marker segments of a JPEG before its scan, and everything from the scan on.
fn parts(bytes: &[u8]) -> (Vec<(u8, Vec<u8>)>, Vec<u8>) {
    let (mut segments, mut at) = (Vec::new(), 2);
    while bytes[at + 1] != 0xda {
        let len = usize::from(u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]));
        segments.push((bytes[at + 1], bytes[at + 4..at + 2 + len].to_vec()));
        at += 2 + len;
    }
    (segments, bytes[at..].to_vec())
}

#[test]
fn foreign_bytes_survive() {
    let foreign = "<crs:Exposure2012 xmlns:crs=\"http://ns.adobe.com/camera-raw-settings/1.0/\">+0.50</crs:Exposure2012>";
    let exif = lcc_meta::Metadata { artist: Some("Ada Example".into()), make: Some("Maker".into()), ..Default::default() };
    let (_src, file, mut s, id) = imported("write-foreign", Some(&with_element(&format!("   {foreign}\n"))), Some(&exif));
    assert_eq!(state(&check(&mut s)), "inSync");
    let before = std::fs::read(&file).unwrap();
    edit(&mut s, id, |m| m.title = "New".into());
    assert_eq!(write_selected(&mut s)["written"].as_u64(), Some(1));
    let after = std::fs::read(&file).unwrap();
    assert_ne!(after, before);
    assert_eq!((stated(&file).title.as_deref(), stated(&file).rating), (Some("New"), Some(1)));
    assert!(packet_of(&file).contains(foreign), "{}", packet_of(&file));
    let xmp = |segment: &(u8, Vec<u8>)| segment.0 == 0xe1 && segment.1.starts_with(b"http://ns.adobe.com/xap/1.0/\0");
    let ((old, old_scan), (new, new_scan)) = (parts(&before), parts(&after));
    assert_eq!((old.len(), old.iter().position(xmp)), (new.len(), new.iter().position(xmp)), "the packet stays where it was");
    assert!(old.iter().any(|s| s.0 == 0xe1 && s.1.starts_with(b"Exif\0\0")), "the fixture has an Exif block");
    for (o, n) in old.iter().zip(&new).filter(|(o, _)| !xmp(o)) {
        assert_eq!(o, n);
    }
    assert_eq!(old_scan, new_scan);
    let pixels = |bytes: &[u8]| lcc_codecs::decode(bytes, Default::default()).unwrap().image.data;
    assert_eq!(pixels(&before), pixels(&after));
}

#[test]
fn a_second_write_changes_no_byte() {
    let (_src, file, mut s, id) = imported("write-twice", Some(&packet(3, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    edit(&mut s, id, |m| m.title = "After".into());
    assert_eq!(write_selected(&mut s)["written"].as_u64(), Some(1));
    let bytes = std::fs::read(&file).unwrap();
    for p in [json!({"confirm": true}), json!({"confirm": true, "overwrite": true})] {
        let r = write(&mut s, p);
        assert_eq!((r["written"].as_u64(), r["unchanged"].as_u64(), r["failed"].as_u64()), (Some(0), Some(1), Some(0)), "{r}");
        assert_eq!(std::fs::read(&file).unwrap(), bytes);
    }
}

#[test]
fn a_disabled_category_is_not_written() {
    let (_src, file, mut s, id) = imported("write-disabled", Some(&packet(3, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    s.execute("library.embeddedMetadataPreferences", &json!({"title": false})).unwrap();
    s.commit("Marks", Op::SetRating { id, rating: 5 }).unwrap();
    edit(&mut s, id, |m| m.title = "Not for the file".into());
    let r = write(&mut s, json!({"confirm": true, "overwrite": true}));
    assert_eq!(r["photos"][0]["changed"], json!(["rating"]), "{r}");
    assert_eq!((stated(&file).rating, stated(&file).title.as_deref()), (Some(5), Some("Before")));
}

#[test]
fn develop_settings_never_enter_the_file() {
    let (_src, file, mut s, id) = imported("write-develop", None, None);
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.8})).unwrap();
    s.commit("Marks", Op::SetRating { id, rating: 4 }).unwrap();
    let r = write(&mut s, json!({"confirm": true, "overwrite": true}));
    assert_eq!((r["written"].as_u64(), stated(&file).rating), (Some(1), Some(4)), "{r}");
    let xmp = packet_of(&file);
    assert!(!xmp.contains("lc:settings") && !xmp.contains("CreatorTool"), "{xmp}");
}

#[test]
fn no_confirm_writes_nothing() {
    let (src, file, mut s, id) = imported("write-preview", Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    edit(&mut s, id, |m| m.title = "After".into());
    let bytes = std::fs::read(&file).unwrap();
    for p in [json!({}), json!({"overwrite": true})] {
        let r = write(&mut s, p);
        assert_eq!((r["command"].as_str(), r["preview"].as_bool()), (Some("photo.writeMetadataToImageFiles"), Some(true)), "{r}");
        assert_eq!(r["plan"], json!({"write": 1, "left": 0, "differing": 1}), "{r}");
        assert_eq!(r["photos"], json!([{"id": id.0, "state": "catalogNewer", "action": "write", "changed": ["title"], "left": []}]), "{r}");
        assert!(["written", "unchanged", "held", "failed"].iter().all(|k| r.get(*k).is_none()), "nothing was done to count: {r}");
    }
    let r = sync(&mut s, json!({}));
    assert_eq!((r["preview"].as_bool(), &r["plan"]), (Some(true), &json!({"write": 1, "read": 0, "left": 0, "differing": 1})), "{r}");
    assert_eq!(std::fs::read(&file).unwrap(), bytes);
    assert_eq!((listing(&src), status(&mut s, id)), (vec!["photo.jpg".to_string()], ("catalogNewer".to_string(), true)));
}

#[test]
fn file_newer_conflict_and_unknown_need_overwrite() {
    for (tag, checked, here, there) in
        [("write-file-newer", true, false, true), ("write-conflict", true, true, true), ("write-unknown", false, true, false)]
    {
        let (_src, file, mut s, id) = imported(tag, Some(&packet(2, "Before")), None);
        if checked {
            assert_eq!(state(&check(&mut s)), "inSync");
        }
        if here {
            edit(&mut s, id, |m| m.title = "Here".into());
        }
        if there {
            jpeg(&file, Some(&packet(2, "There")), None);
        }
        let bytes = std::fs::read(&file).unwrap();
        let r = write_selected(&mut s);
        assert_eq!((&r["photos"][0]["left"], r["written"].as_u64()), (&json!(["title"]), Some(0)), "{tag}: {r}");
        assert_eq!(std::fs::read(&file).unwrap(), bytes, "{tag}");
        let r = write(&mut s, json!({"confirm": true, "overwrite": true}));
        assert_eq!(r["written"].as_u64(), Some(1), "{tag}: {r}");
        assert_eq!(stated(&file).title.as_deref(), Some(if here { "Here" } else { "Before" }), "{tag}");
        assert_eq!(status(&mut s, id), ("inSync".to_string(), false), "{tag}");
    }
}

#[test]
fn an_additive_write_needs_no_baseline() {
    let untitled = lcc_meta::write_xmp(&lcc_meta::Metadata { rating: Some(2), ..Default::default() }, None);
    let (_src, file, mut s, id) = imported("write-additive", Some(&untitled), None);
    edit(&mut s, id, |m| m.title = "Added".into());
    s.commit("Marks", Op::SetRating { id, rating: 5 }).unwrap();
    let r = write_selected(&mut s);
    let row = &r["photos"][0];
    assert_eq!((state(&r), &row["changed"], &row["left"]), ("unknown", &json!(["title"]), &json!(["rating"])), "{r}");
    assert_eq!((stated(&file).title.as_deref(), stated(&file).rating), (Some("Added"), Some(2)), "its rating is not replaced");
}

/// A value the snapshot can't show is still in the file: it is not an empty one that may be filled in.
#[test]
fn a_value_the_app_cannot_read_is_replaced_only_when_told_to() {
    let label = lcc_meta::write_xmp(&lcc_meta::Metadata { label: Some("Approved".into()), ..Default::default() }, None);
    let place = with_element("   <exif:GPSLatitude>95,0.0N</exif:GPSLatitude>\n   <exif:GPSLongitude>0,7.5W</exif:GPSLongitude>\n");
    let people = with_element(
        "   <mwg-rs:Regions rdf:parseType=\"Resource\"><mwg-rs:RegionList><rdf:Bag><rdf:li rdf:parseType=\"Resource\"><mwg-rs:Name>Dee</mwg-rs:Name></rdf:li></rdf:Bag></mwg-rs:RegionList></mwg-rs:Regions>\n",
    );
    for (category, xmp) in [("label", label), ("gps", place), ("people", people)] {
        for checked in [false, true] {
            let (_src, file, mut s, id) = imported(&format!("write-unread-{category}-{checked}"), Some(&xmp), None);
            s.execute("library.embeddedMetadataPreferences", &json!({"gps": true})).unwrap();
            if checked {
                assert_eq!(state(&check(&mut s)), "inSync", "{category}");
            }
            s.commit("Label", Op::SetLabel { id, label: (category == "label").then_some(ColorLabel::Red) }).unwrap();
            edit(&mut s, id, |m| match category {
                "gps" => m.gps = Some((10.0, 20.0)),
                "people" => m.regions.push(lcc_meta::Region {
                    rect: lcc_meta::Rect { x0: 0.1, y0: 0.1, x1: 0.4, y1: 0.5 },
                    kind: lcc_meta::RegionKind::Face,
                    name: Some("Ada".into()),
                    description: None,
                }),
                _ => {}
            });
            let bytes = std::fs::read(&file).unwrap();
            let r = write_selected(&mut s);
            assert_eq!(r["written"].as_u64(), Some(0), "{r}");
            // the catalog's own change is held, a difference nobody can date is left; neither waits to be tried again
            let (key, reason) = if checked { ("held", Some("held")) } else { ("left", None) };
            assert_eq!((&r["photos"][0][key], r["held"].as_u64()), (&json!([category]), Some(u64::from(checked))), "{r}");
            assert_eq!((status(&mut s, id).1, problem(&mut s, id).as_deref()), (false, reason), "{category}");
            let r = sync(&mut s, json!({"confirm": true, "conflicts": "catalog"}));
            assert_eq!(r["written"].as_u64(), Some(0), "{r}");
            assert_eq!(std::fs::read(&file).unwrap(), bytes, "{category}");
            let r = write(&mut s, json!({"confirm": true, "overwrite": true}));
            assert_eq!((r["written"].as_u64(), &r["photos"][0]["changed"]), (Some(1), &json!([category])), "{r}");
            assert_eq!(status(&mut s, id).0, "inSync", "{category}");
        }
    }
}

/// Another app puts a value the app can't read where both sides agreed, and the catalog wins the conflict: what it can
/// replace is written, that value stays and is reported, whether the catalog changed the category too or not.
#[test]
fn a_conflict_given_to_the_catalog_keeps_a_value_the_app_cannot_read() {
    let label = |name: &str| with_element(&format!("   <xmp:Label>{name}</xmp:Label>\n"));
    let place =
        |lat: &str| with_element(&format!("   <exif:GPSLatitude>{lat}</exif:GPSLatitude>\n   <exif:GPSLongitude>0,7.5W</exif:GPSLongitude>\n"));
    for (category, agreed, unreadable, text) in
        [("label", label("Red"), label("Approved"), "Approved"), ("gps", place("51,30.0N"), place("95,0.0N"), "95,0.0N")]
    {
        for both in [false, true] {
            let (_src, file, mut s, id) = imported(&format!("sync-unread-{category}-{both}"), Some(&agreed), None);
            s.execute("library.embeddedMetadataPreferences", &json!({"gps": true})).unwrap();
            assert_eq!(state(&check(&mut s)), "inSync", "{category}");
            let p = s.catalog.photo(id).unwrap();
            assert!(if category == "label" { p.label == Some(ColorLabel::Red) } else { p.meta.gps.is_some() }, "{category}: read on import");
            jpeg(&file, Some(&unreadable), None);
            if both && category == "label" {
                s.commit("Label", Op::SetLabel { id, label: Some(ColorLabel::Blue) }).unwrap();
            }
            edit(&mut s, id, |m| {
                m.title = "Here".into();
                if both && category == "gps" {
                    m.gps = Some((10.0, 20.0));
                }
            });
            let (label, gps) = (s.catalog.photo(id).unwrap().label, s.catalog.photo(id).unwrap().meta.gps);
            for confirm in [false, true] {
                let r = sync(&mut s, json!({"confirm": confirm, "conflicts": "catalog"}));
                let row = &r["photos"][0];
                assert_eq!((state(&r), &row["changed"], &row["held"]), ("conflict", &json!(["title"]), &json!([category])), "{both}: {r}");
            }
            assert_eq!(stated(&file).title.as_deref(), Some("Here"), "{category}, {both}");
            assert!(packet_of(&file).contains(text), "{category}, {both}: {}", packet_of(&file));
            let p = s.catalog.photo(id).unwrap();
            assert_eq!((p.label, p.meta.gps), (label, gps), "{category}, {both}: the catalog keeps its own");
            // only this replaces it
            let r = write(&mut s, json!({"confirm": true, "overwrite": true}));
            assert_eq!((r["written"].as_u64(), &r["photos"][0]["changed"]), (Some(1), &json!([category])), "{both}: {r}");
            assert!(!packet_of(&file).contains(text), "{category}, {both}");
        }
    }
}

/// Exif and IPTC are not rewritten, so a value they state can't be cleared through the packet.
#[test]
fn clearing_a_value_exif_still_states_is_held_and_not_retried() {
    let exif = lcc_meta::Metadata { artist: Some("Ada Example".into()), ..Default::default() };
    let (_src, file, mut s, id) = imported("write-held", None, Some(&exif));
    assert_eq!(state(&check(&mut s)), "inSync");
    let bytes = std::fs::read(&file).unwrap();
    edit(&mut s, id, |m| m.creator.clear());
    // the preview knows it too
    let r = write(&mut s, json!({}));
    assert_eq!((&r["photos"][0]["held"], r["plan"]["write"].as_u64()), (&json!(["creator"]), Some(0)), "{r}");
    assert_eq!(status(&mut s, id), ("catalogNewer".to_string(), true), "a preview refuses nothing for good");
    let r = write_selected(&mut s);
    assert_eq!((&r["photos"][0]["held"], r["written"].as_u64(), r["held"].as_u64()), (&json!(["creator"]), Some(0), Some(1)), "{r}");
    assert_eq!(std::fs::read(&file).unwrap(), bytes, "not even an empty packet is added");
    assert_eq!((status(&mut s, id), problem(&mut s, id).as_deref()), (("catalogNewer".to_string(), false), Some("held")));
    // the next edit is written, without the value that can't be
    edit(&mut s, id, |m| m.title = "New".into());
    assert!(status(&mut s, id).1, "another edit waits to be written");
    let r = write_selected(&mut s);
    assert_eq!((&r["photos"][0]["changed"], &r["photos"][0]["held"]), (&json!(["title"]), &json!(["creator"])), "{r}");
    assert_eq!((stated(&file).title.as_deref(), stated(&file).artist.as_deref()), (Some("New"), Some("Ada Example")));
    assert!(!status(&mut s, id).1);
}

#[test]
fn another_apps_reject_is_not_turned_into_stars() {
    let (_src, file, mut s, id) = imported("write-reject", Some(&packet(4, "Kept")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    let bytes = jpeg(&file, Some(&packet(-1, "Kept")), None);
    let r = write(&mut s, json!({"confirm": true, "overwrite": true}));
    assert_eq!((&r["photos"][0]["held"], r["written"].as_u64()), (&json!(["rating"]), Some(0)), "{r}");
    assert_eq!(std::fs::read(&file).unwrap(), bytes);
    // stars given to a photo that came rejected: the flag is not compared, so they are held, not dropped without a word
    let (_src, rejected, mut t, other) = imported("write-reject-stars", Some(&packet(-1, "Kept")), None);
    assert_eq!(state(&check(&mut t)), "inSync");
    t.commit("Marks", Op::SetRating { id: other, rating: 3 }).unwrap();
    assert!(status(&mut t, other).1);
    let bytes = std::fs::read(&rejected).unwrap();
    let r = write(&mut t, json!({}));
    assert_eq!((&r["photos"][0]["held"], r["plan"]["write"].as_u64()), (&json!(["rating"]), Some(0)), "{r}");
    assert!(status(&mut t, other).1, "a preview refuses nothing for good");
    let r = write_selected(&mut t);
    let row = &r["photos"][0];
    assert_eq!((&row["held"], &row["left"], r["held"].as_u64(), r["written"].as_u64()), (&json!(["rating"]), &json!([]), Some(1), Some(0)), "{r}");
    assert_eq!((status(&mut t, other), problem(&mut t, other).as_deref()), (("catalogNewer".to_string(), false), Some("held")));
    assert_eq!(std::fs::read(&rejected).unwrap(), bytes);
    // along with something that can be written, too
    edit(&mut t, other, |m| m.title = "New".into());
    assert!(status(&mut t, other).1);
    let r = sync(&mut t, json!({"confirm": true}));
    let row = &r["photos"][0];
    assert_eq!((&row["changed"], &row["held"], r["written"].as_u64()), (&json!(["title"]), &json!(["rating"]), Some(1)), "{r}");
    assert_eq!((stated(&rejected).title.as_deref(), stated(&rejected).rating), (Some("New"), Some(-1)));
    assert!(!status(&mut t, other).1);

    // with the flag compared as well, the call takes back the reject and states the stars
    s.execute("library.embeddedMetadataPreferences", &json!({"pick": true})).unwrap();
    let r = write(&mut s, json!({"confirm": true, "overwrite": true}));
    assert_eq!((&r["photos"][0]["changed"], stated(&file).rating), (&json!(["rating", "pick"]), Some(4)), "{r}");
    assert_eq!(status(&mut s, id), ("inSync".to_string(), false));

    // a reject the catalog had taken over and then took back is its own change to write
    let (_src, file, mut s, id) = imported("write-unreject", Some(&packet(-1, "Kept")), None);
    s.execute("library.embeddedMetadataPreferences", &json!({"pick": true})).unwrap();
    assert_eq!((s.catalog.photo(id).unwrap().flag, state(&check(&mut s))), (Flag::Reject, "inSync"));
    s.commit("Flag", Op::SetFlag { id, flag: Flag::None }).unwrap();
    s.commit("Marks", Op::SetRating { id, rating: 3 }).unwrap();
    let r = write_selected(&mut s);
    assert_eq!((&r["photos"][0]["changed"], stated(&file).rating), (&json!(["rating", "pick"]), Some(3)), "{r}");
    assert_eq!(status(&mut s, id), ("inSync".to_string(), false));
}

/// Another app rejects a photo that is given stars here: the catalog as the winner takes the reject back with them.
#[test]
fn a_conflict_given_to_the_catalog_writes_the_stars_over_another_apps_reject() {
    for flag in [Flag::None, Flag::Pick] {
        let (_src, file, mut s, id) = imported(&format!("sync-reject-{flag:?}"), Some(&packet(0, "Kept")), None);
        s.execute("library.embeddedMetadataPreferences", &json!({"pick": true})).unwrap();
        assert_eq!(state(&check(&mut s)), "inSync", "{flag:?}");
        let bytes = jpeg(&file, Some(&packet(-1, "Kept")), None);
        s.commit("Marks", Op::SetRating { id, rating: 3 }).unwrap();
        s.commit("Flag", Op::SetFlag { id, flag }).unwrap();
        // a plain write leaves the file's reject, so the stars can't go in
        let r = write_selected(&mut s);
        let row = &r["photos"][0];
        assert_eq!((state(&r), &row["held"], &row["left"]), ("conflict", &json!(["rating"]), &json!(["pick"])), "{flag:?}: {r}");
        assert_eq!((r["written"].as_u64(), std::fs::read(&file).unwrap()), (Some(0), bytes), "{flag:?}");
        let r = sync(&mut s, json!({"conflicts": "catalog"}));
        assert_eq!((&r["photos"][0]["changed"], r["plan"]["write"].as_u64()), (&json!(["rating", "pick"]), Some(1)), "{flag:?}: {r}");
        let r = sync(&mut s, json!({"confirm": true, "conflicts": "catalog"}));
        assert_eq!((&r["photos"][0]["changed"], r["written"].as_u64(), r["held"].as_u64()), (&json!(["rating", "pick"]), Some(1), Some(0)), "{r}");
        assert_eq!(stated(&file).rating, Some(3), "{flag:?}");
        assert_eq!((s.catalog.photo(id).unwrap().rating, s.catalog.photo(id).unwrap().flag), (3, flag));
        // (read back with the flag compared too)
        assert_eq!((state(&check(&mut s)), problem(&mut s, id)), ("inSync", None), "{flag:?}");
        assert_eq!(status(&mut s, id), ("inSync".to_string(), false), "{flag:?}");
    }
}

/// Boxes without a name are no difference, but replacing the list would lose the ones only the file has.
#[test]
fn regions_the_catalog_has_not_read_are_not_dropped() {
    let (_src, file, mut s, id) = imported("write-regions", Some(&faces(&["Ada"])), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    let bytes = jpeg(&file, Some(&faces(&["Ada", " "])), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    edit(&mut s, id, |m| m.regions.iter_mut().for_each(|r| r.name = Some("Bea".into())));
    let r = write_selected(&mut s);
    assert_eq!((&r["photos"][0]["held"], r["written"].as_u64()), (&json!(["people"]), Some(0)), "{r}");
    assert_eq!(std::fs::read(&file).unwrap(), bytes);
    let r = write(&mut s, json!({"confirm": true, "overwrite": true}));
    assert_eq!((r["written"].as_u64(), people_of(&stated(&file).regions)), (Some(1), vec!["face\u{1f}Bea".to_string()]), "{r}");
}

/// A named entry the reader can't place (here one without an area) is in no count of boxes, and is all the same gone
/// once the list is replaced.
#[test]
fn a_named_region_the_app_cannot_place_is_not_dropped() {
    let listed = faces(&["Ada"]);
    let at = listed.rfind("</rdf:Bag>").unwrap();
    let packet = format!("{}<rdf:li rdf:parseType=\"Resource\"><mwg-rs:Name>Bobby</mwg-rs:Name></rdf:li>{}", &listed[..at], &listed[at..]);
    let (_src, file, mut s, id) = imported("write-unplaced", Some(&packet), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    assert_eq!(people_of(&s.catalog.photo(id).unwrap().meta.regions), ["face\u{1f}Ada"], "the fixture: only Ada is placed");
    let bytes = std::fs::read(&file).unwrap();
    edit(&mut s, id, |m| m.regions.iter_mut().for_each(|r| r.name = Some("Bea".into())));
    let r = write_selected(&mut s);
    assert_eq!((&r["photos"][0]["held"], r["written"].as_u64()), (&json!(["people"]), Some(0)), "{r}");
    assert_eq!(std::fs::read(&file).unwrap(), bytes);
    assert!(packet_of(&file).contains("Bobby"));
}

/// Writes the selected photo's title over the file and expects a refusal for `reason` that leaves the file and its
/// folder as they are, and that is not tried again by itself.
fn refused(s: &mut Session, id: PhotoId, file: &Path, reason: &str) {
    let (bytes, names) = (std::fs::read(file).unwrap(), listing(file.parent().unwrap()));
    let r = write(s, json!({"confirm": true, "overwrite": true}));
    assert_eq!((r["written"].as_u64(), r["failed"].as_u64()), (Some(0), Some(1)), "{reason}: {r}");
    assert!(r["photos"][0]["why"].as_str().is_some_and(|why| !why.is_empty()), "{reason}: {r}");
    assert_eq!(std::fs::read(file).unwrap(), bytes, "{reason}");
    assert_eq!(listing(file.parent().unwrap()), names, "{reason}");
    assert_eq!(problem(s, id).as_deref(), Some(reason));
    assert!(!status(s, id).1, "{reason}: nothing to try again until something changes");
}

/// A file with another name on disk: replaced under one, it would no longer be the file the other names.
#[test]
fn hard_links_are_refused() {
    let (src, file, mut s, id) = imported("write-hard-link", Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    edit(&mut s, id, |m| m.title = "After".into());
    let other = src.join("other.jpg");
    if let Err(e) = std::fs::hard_link(&file, &other) {
        lcc_testkit::skip!(System, "no hard links on this volume: {e}");
        return;
    }
    let r = write(&mut s, json!({}));
    assert_eq!((r["photos"][0]["problem"].as_str(), status(&mut s, id).1), (Some("linked"), true), "{r}");
    refused(&mut s, id, &file, "linked");
    assert!(lcc_catalog::safe_file::same_file(&file, &other), "still one file");
    std::fs::remove_file(&other).unwrap();
    // another edit: what the hard link was refused for no longer counts
    edit(&mut s, id, |m| m.title = "Later".into());
    assert!(status(&mut s, id).1);
    // one made while the new file was being prepared
    let r = {
        let link = other.clone();
        let _other = Meanwhile::new(move |path| std::fs::hard_link(path, &link).unwrap());
        write_selected(&mut s)
    };
    assert_eq!((r["written"].as_u64(), r["failed"].as_u64()), (Some(0), Some(1)), "{r}");
    assert!(lcc_catalog::safe_file::same_file(&file, &other) && status(&mut s, id).1, "still one file, and still to be written");
    // a file of its own again: written
    std::fs::remove_file(&other).unwrap();
    assert_eq!(write_selected(&mut s)["written"].as_u64(), Some(1));
    assert_eq!((stated(&file).title.as_deref(), problem(&mut s, id)), (Some("Later"), None));
}

#[cfg(unix)]
#[test]
fn symlinks_are_refused() {
    let (src, file, mut s, id) = imported("write-links", Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    edit(&mut s, id, |m| m.title = "Later".into());
    let other = src.join("other.jpg");
    std::fs::rename(&file, &other).unwrap();
    std::os::unix::fs::symlink(&other, &file).unwrap();
    let bytes = std::fs::read(&other).unwrap();
    let r = write(&mut s, json!({}));
    assert_eq!((r["photos"][0]["problem"].as_str(), status(&mut s, id).1), (Some("linked"), true), "{r}");
    refused(&mut s, id, &file, "linked");
    // to a check it is a file that can't be read, and that puts nothing back in the queue
    assert_eq!((state(&check(&mut s)), status(&mut s, id)), ("unreadable", ("unreadable".to_string(), false)));
    assert!(std::fs::symlink_metadata(&file).unwrap().file_type().is_symlink() && std::fs::read(&other).unwrap() == bytes);
    // a file of its own again: written
    std::fs::remove_file(&file).unwrap();
    std::fs::rename(&other, &file).unwrap();
    assert_eq!(write_selected(&mut s)["written"].as_u64(), Some(1));
    assert_eq!((stated(&file).title.as_deref(), problem(&mut s, id)), (Some("Later"), None));
}

/// A file that is no JPEG any more will not be one the next time either.
#[test]
fn a_file_without_a_jpeg_header_is_refused_and_untouched() {
    let (_src, file, mut s, id) = imported("write-garbage", Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    edit(&mut s, id, |m| m.title = "After".into());
    for bytes in [Vec::new(), vec![0x5au8; 512]] {
        std::fs::write(&file, &bytes).unwrap();
        refused(&mut s, id, &file, "unreadable");
    }
    // one that is gone may come back
    edit(&mut s, id, |m| m.title = "Later".into());
    std::fs::remove_file(&file).unwrap();
    let r = write_selected(&mut s);
    assert_eq!((state(&r), r["photos"][0]["problem"].as_str(), status(&mut s, id).1), ("missing", Some("missing"), true), "{r}");
}

#[test]
fn read_only_files_are_refused() {
    let (_src, file, mut s, id) = imported("write-readonly", Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    edit(&mut s, id, |m| m.title = "After".into());
    let original = std::fs::metadata(&file).unwrap().permissions();
    let mut read_only = original.clone();
    read_only.set_readonly(true);
    std::fs::set_permissions(&file, read_only).unwrap();
    // (for that reason, which holds for a user the system would let write the file all the same)
    let r = write(&mut s, json!({}));
    assert_eq!(r["photos"][0]["why"], json!(crate::embedded_sync::reasons::READ_ONLY), "{r}");
    refused(&mut s, id, &file, "readOnly");
    assert!(std::fs::metadata(&file).unwrap().permissions().readonly());
    std::fs::set_permissions(&file, original).unwrap();
    assert_eq!(write_selected(&mut s)["written"].as_u64(), Some(1));
    assert!(!std::fs::metadata(&file).unwrap().permissions().readonly());
}

/// A file that others may write and the user may not is not read-only by its mode, and its folder lets it be replaced.
#[cfg(unix)]
#[test]
fn files_the_user_may_not_write_are_refused() {
    use std::os::unix::fs::PermissionsExt;
    let (_src, file, mut s, id) = imported("write-not-mine", Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    edit(&mut s, id, |m| m.title = "After".into());
    let original = std::fs::metadata(&file).unwrap().permissions();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o464)).unwrap();
    assert!(!std::fs::metadata(&file).unwrap().permissions().readonly());
    if std::fs::OpenOptions::new().write(true).open(&file).is_ok() {
        lcc_testkit::skip!(System, "permissions don't bind this user (root)");
        return;
    }
    let changed = std::fs::metadata(&file).unwrap().modified().unwrap();
    let r = write(&mut s, json!({}));
    assert_eq!((r["photos"][0]["problem"].as_str(), status(&mut s, id).1), (Some("readOnly"), true), "{r}");
    refused(&mut s, id, &file, "readOnly");
    // looking whether it can be written changes nothing of it, where it can be as well
    std::fs::set_permissions(&file, original).unwrap();
    let bytes = std::fs::read(&file).unwrap();
    let r = write(&mut s, json!({}));
    assert_eq!((r["plan"]["write"].as_u64(), std::fs::read(&file).unwrap()), (Some(1), bytes), "{r}");
    assert_eq!(std::fs::metadata(&file).unwrap().modified().unwrap(), changed);
    assert_eq!(write_selected(&mut s)["written"].as_u64(), Some(1));
}

/// A new file would be the user's own: another user's file would no longer be theirs.
#[test]
fn a_file_that_would_change_its_owner_is_refused() {
    let (_src, file, mut s, id) = imported("write-owner", Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    edit(&mut s, id, |m| m.title = "After".into());
    {
        let _foreign = lcc_catalog::safe_file::foreign_owner();
        refused(&mut s, id, &file, "readOnly");
    }
    assert_eq!(write_selected(&mut s)["written"].as_u64(), Some(1));
}

/// Only a replace finds out that a file would change its owner: a preview asks the same before it says the file is
/// written, and neither it nor a check lifts such a refusal while it holds.
#[test]
fn a_preview_and_a_check_say_that_a_file_would_change_its_owner() {
    let (_src, file, mut s, id) = imported("owner-looked-at", Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    edit(&mut s, id, |m| m.title = "After".into());
    let dir = file.parent().unwrap().to_path_buf();
    let foreign = lcc_catalog::safe_file::foreign_owner();
    let r = write(&mut s, json!({}));
    let row = &r["photos"][0];
    let why = Some(crate::embedded_sync::reasons::OTHER_OWNER);
    assert_eq!((r["plan"]["write"].as_u64(), row["problem"].as_str(), row["why"].as_str()), (Some(0), Some("readOnly"), why), "{r}");
    refused(&mut s, id, &file, "readOnly");
    still_refused(&mut s, id, "readOnly");
    write(&mut s, json!({}));
    assert_eq!((problem(&mut s, id).as_deref(), status(&mut s, id).1), (Some("readOnly"), false));
    assert_eq!(listing(&dir), ["photo.jpg"]);
    drop(foreign);
    check(&mut s);
    assert_eq!((problem(&mut s, id), status(&mut s, id).1), (None, true));
}

#[test]
fn multi_picture_trailing_data_and_extended_xmp_are_refused_and_untouched() {
    const EXTENDED: &str = "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"><rdf:Description rdf:about=\"\" xmlns:xmpNote=\"http://ns.adobe.com/xmp/note/\" xmpNote:HasExtendedXMP=\"0123456789ABCDEF0123456789ABCDEF\"/></rdf:RDF></x:xmpmeta>";
    let (_src, file, mut s, id) = imported("write-refused", Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    let plain = std::fs::read(&file).unwrap();
    edit(&mut s, id, |m| m.title = "After".into());
    for (reason, bytes) in [
        ("multiPicture", with_segment(&plain, 0xe2, b"MPF\0II*\0")),
        ("signedContent", with_segment(&plain, 0xeb, b"JP\0\0")),
        ("trailingData", [plain.as_slice(), b"a second picture".as_slice()].concat()),
        ("extendedXmp", jpeg(&file, Some(EXTENDED), None)),
        ("unreadable", plain[..plain.len() - 2].to_vec()),
    ] {
        std::fs::write(&file, &bytes).unwrap();
        refused(&mut s, id, &file, reason);
    }
    std::fs::write(&file, &plain).unwrap();
    assert_eq!(write_selected(&mut s)["written"].as_u64(), Some(1));
    assert_eq!(status(&mut s, id), ("inSync".to_string(), false));
}

#[test]
fn a_packet_too_large_is_an_error_not_a_partial_write() {
    let (_src, file, mut s, id) = imported("write-large", Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    edit(&mut s, id, |m| {
        m.title = "After".into();
        m.caption = "x".repeat(70_000);
    });
    let r = write(&mut s, json!({}));
    assert_eq!((r["plan"]["write"].as_u64(), r["photos"][0]["problem"].as_str()), (Some(0), Some("tooLarge")), "{r}");
    refused(&mut s, id, &file, "tooLarge");
    assert_eq!(stated(&file).title.as_deref(), Some("Before"), "nor is the part that would fit");
}

/// Something done to the file right before it is replaced, until this is dropped.
struct Meanwhile;

impl Meanwhile {
    fn new(act: impl Fn(&Path) + 'static) -> Meanwhile {
        crate::embedded_sync::BEFORE_REPLACE.with(|h| *h.borrow_mut() = Some(Box::new(act)));
        Meanwhile
    }

    /// The same, right before the file is read to be written.
    fn before_reading(act: impl Fn(&Path) + 'static) -> Meanwhile {
        crate::embedded_sync::BEFORE_REREAD.with(|h| *h.borrow_mut() = Some(Box::new(act)));
        Meanwhile
    }
}

impl Drop for Meanwhile {
    fn drop(&mut self) {
        crate::embedded_sync::BEFORE_REPLACE.with(|h| *h.borrow_mut() = None);
        crate::embedded_sync::BEFORE_REREAD.with(|h| *h.borrow_mut() = None);
    }
}

#[test]
fn an_edit_by_another_program_between_read_and_replace_wins() {
    let (src, file, mut s, id) = imported("write-race", Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    edit(&mut s, id, |m| m.title = "Here".into());
    let r = {
        let _other = Meanwhile::new(|path| {
            jpeg(path, Some(&packet(2, "There")), None);
        });
        write_selected(&mut s)
    };
    assert_eq!((r["written"].as_u64(), r["failed"].as_u64()), (Some(0), Some(1)), "{r}");
    assert_eq!((stated(&file).title.as_deref(), listing(&src)), (Some("There"), vec!["photo.jpg".to_string()]));
    assert_eq!((status(&mut s, id), problem(&mut s, id)), (("catalogNewer".to_string(), true), None), "it can be tried again");
    let r = write_selected(&mut s);
    assert_eq!((state(&r), r["written"].as_u64()), ("conflict", Some(0)), "{r}");
    // a file deleted meanwhile is not made anew
    jpeg(&file, Some(&packet(2, "Before")), None);
    let r = {
        let _other = Meanwhile::new(|path| std::fs::remove_file(path).unwrap());
        write_selected(&mut s)
    };
    assert_eq!((r["written"].as_u64(), r["failed"].as_u64(), listing(&src)), (Some(0), Some(1), Vec::new()), "{r}");
}

/// What is written goes over what was compared: a file that says something else by the time it is read is left.
#[test]
fn an_edit_by_another_program_before_the_file_is_read_for_writing_wins() {
    let (src, file, mut s, id) = imported("write-reread", Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    edit(&mut s, id, |m| m.title = "Here".into());
    let r = {
        let _other = Meanwhile::before_reading(|path| {
            jpeg(path, Some(&packet(2, "There")), None);
        });
        write_selected(&mut s)
    };
    assert_eq!((r["written"].as_u64(), r["failed"].as_u64()), (Some(0), Some(1)), "{r}");
    assert_eq!(r["photos"][0]["why"], json!(crate::embedded_sync::reasons::FILE_CHANGED), "{r}");
    assert_eq!((stated(&file).title.as_deref(), listing(&src)), (Some("There"), vec!["photo.jpg".to_string()]));
    assert_eq!((status(&mut s, id), problem(&mut s, id)), (("catalogNewer".to_string(), true), None), "it can be tried again");
}

#[test]
fn a_failed_write_leaves_the_original_and_no_temp_file() {
    let (src, file, mut s, id) = imported("write-full", Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    edit(&mut s, id, |m| m.title = "After".into());
    let bytes = std::fs::read(&file).unwrap();
    let r = {
        let _full = lcc_catalog::safe_file::fail_writes_after(64);
        write_selected(&mut s)
    };
    assert_eq!((r["written"].as_u64(), r["failed"].as_u64()), (Some(0), Some(1)), "{r}");
    let r = {
        let _spoil = lcc_catalog::safe_file::spoil_written_files();
        write_selected(&mut s)
    };
    assert_eq!((r["written"].as_u64(), r["failed"].as_u64()), (Some(0), Some(1)), "{r}");
    assert_eq!((std::fs::read(&file).unwrap(), listing(&src)), (bytes, vec!["photo.jpg".to_string()]));
    assert_eq!((status(&mut s, id), problem(&mut s, id)), (("catalogNewer".to_string(), true), None), "a full disk says nothing about the file");
    assert_eq!(write_selected(&mut s)["written"].as_u64(), Some(1), "with room again it is written");
}

#[test]
fn the_catalog_follows_the_rewritten_file() {
    let (_src, file, mut s, id) = imported("write-facts", Some(&packet(2, "Before")), None);
    let copy = PhotoId(s.execute("photo.virtualCopy", &json!({"ids": [id.0]})).unwrap()["ids"][0].as_u64().unwrap());
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(state(&check(&mut s)), "inSync");
    let sha1 = s.catalog.photo(id).unwrap().sha1.clone();
    edit(&mut s, id, |m| m.title = "After, and longer than it was".into());
    assert_eq!(write_selected(&mut s)["written"].as_u64(), Some(1));
    let bytes = std::fs::read(&file).unwrap();
    for who in [id, copy] {
        let p = s.catalog.photo(who).unwrap();
        assert_eq!((p.file_size, p.content_hash.clone()), (bytes.len() as u64, Some(lcc_preview::hash_bytes(&bytes).to_string())), "{who:?}");
        assert_eq!((p.width, p.height), (32, 24), "{who:?}");
    }
    assert_eq!(s.catalog.photo(id).unwrap().sha1, sha1);
    assert!(s.catalog.photo(copy).unwrap().embedded.is_none(), "a copy has no baseline of its own");
}

/// A duplicate imported on purpose has a key of its own, which it keeps when its file is written.
#[test]
fn a_written_duplicate_keeps_the_mark_of_its_own() {
    let src = temp_dir("emb-write-dup");
    let bytes = jpeg(&src.join("a.jpg"), Some(&packet(2, "Before")), None);
    std::fs::write(src.join("b.jpg"), bytes).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()], "importDuplicates": true})).unwrap();
    let marked: Vec<_> = s.catalog.photos().filter(|p| p.content_hash.as_deref().is_some_and(|h| h.contains(":dup"))).cloned().collect();
    assert_eq!(marked.len(), 1, "the fixture");
    let (id, name) = (marked[0].id, marked[0].file_name.clone());
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(state(&check(&mut s)), "inSync");
    edit(&mut s, id, |m| m.title = "After".into());
    assert_eq!(write_selected(&mut s)["written"].as_u64(), Some(1));
    let now = lcc_preview::hash_bytes(&std::fs::read(src.join(name)).unwrap()).to_string();
    assert_eq!(s.catalog.photo(id).unwrap().content_hash, Some(format!("{now}:dup{}", id.0)));
}

/// The pixels of a file that metadata was written into are the same: what was made from them stays the photo's, for its
/// virtual copy too, however often the file is written.
#[test]
fn a_write_keeps_what_was_made_from_the_pixels() {
    let (src, _file, mut s, id) = imported("write-pixels", Some(&packet(2, "Before")), None);
    let copy = PhotoId(s.execute("photo.virtualCopy", &json!({"ids": [id.0]})).unwrap()["ids"][0].as_u64().unwrap());
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(state(&check(&mut s)), "inSync");
    let made = |s: &Session, id: PhotoId| {
        let p = s.catalog.photo(id).unwrap();
        (crate::media::content_key(p), crate::smart::sharded_file_path(&src, p))
    };
    let (before, copy_before, original) = (made(&s, id), made(&s, copy), s.catalog.photo(id).unwrap().content_hash.clone().unwrap());
    s.faces.scanned.insert(id.0);
    for title in ["After", "After that"] {
        edit(&mut s, id, |m| m.title = title.into());
        assert_eq!(write_selected(&mut s)["written"].as_u64(), Some(1));
        let p = s.catalog.photo(id).unwrap();
        assert_ne!(p.content_hash.as_deref(), Some(original.as_str()), "the file is another one");
        assert_eq!(p.earlier_content_hash().as_deref(), Some(original.as_str()), "what it was at first is known");
        assert_eq!((made(&s, id), made(&s, copy)), (before.clone(), copy_before.clone()), "{title}");
        assert!(s.faces.scanned.contains(id.0), "its faces are not searched for again");
        // (what a restore of the library goes by)
        let facts: lcc_catalog::db::PhotoFacts = serde_json::from_value(serde_json::to_value(&**s.catalog.photo(id).unwrap()).unwrap()).unwrap();
        let of_facts = lcc_catalog::restore_caches::CacheOps::fingerprint(&crate::restore_caches::EngineCaches, &facts);
        assert_eq!(of_facts, lcc_ml::fingerprint(&before.0));
    }
    // a file that something else replaced is another picture
    let p = s.catalog.photo(id).unwrap().clone();
    let op = Op::SetContent {
        id,
        width: p.width,
        height: p.height,
        file_size: p.file_size,
        content_hash: Some("another".into()),
        preview_only: None,
        preview_checked: p.preview_checked.clone(),
    };
    s.commit("Reload", op).unwrap();
    assert_ne!(made(&s, id), before);
    assert!(!s.faces.scanned.contains(id.0));
}

/// A write into a file that another program replaced, unnoticed by the catalog, does not pass its pixels off as the ones
/// the catalog knows.
#[test]
fn a_write_into_a_replaced_file_keeps_nothing_of_the_old_pixels() {
    let (_src, file, mut s, id) = imported("write-replaced", Some(&packet(2, "Before")), None);
    let before = crate::media::content_key(s.catalog.photo(id).unwrap());
    jpeg(&file, Some(&packet(2, "There")), None);
    edit(&mut s, id, |m| m.title = "Here".into());
    assert_eq!(write(&mut s, json!({"confirm": true, "overwrite": true}))["written"].as_u64(), Some(1));
    let p = s.catalog.photo(id).unwrap();
    assert_eq!((p.earlier_content_hash(), &p.rewritten), (None, &None));
    assert_ne!(crate::media::content_key(p), before);
}

/// A photo whose original was never read is still to be read after a write, and has the original's key then.
#[test]
fn a_write_into_an_original_never_read_leaves_it_to_be_read() {
    let (_src, file, mut s, id) = imported("write-unread", Some(&packet(2, "Before")), None);
    let p = s.catalog.photo(id).unwrap().clone();
    let content = |hash: Option<String>| Op::SetContent {
        id,
        width: p.width,
        height: p.height,
        file_size: p.file_size,
        content_hash: hash,
        preview_only: None,
        preview_checked: p.preview_checked.clone(),
    };
    s.apply_system(content(None)).unwrap();
    assert_eq!(state(&check(&mut s)), "inSync");
    for title in ["After", "After that"] {
        edit(&mut s, id, |m| m.title = title.into());
        assert_eq!(write_selected(&mut s)["written"].as_u64(), Some(1));
        assert!(crate::cmd::read_originals::is_unread(s.catalog.photo(id).unwrap()));
    }
    s.apply_system(content(Some(lcc_preview::hash_bytes(&std::fs::read(&file).unwrap()).to_string()))).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().earlier_content_hash(), p.content_hash);
}

/// As [`imported`], after metadata was written into the photo's file: also a copy of the file as it was, in a folder of
/// its own (the card it came from).
fn written_and_card(tag: &str) -> (lcc_testkit::TempDir, lcc_testkit::TempDir, PathBuf, PathBuf, Session, PhotoId) {
    let (src, file, mut s, id) = imported(tag, Some(&packet(2, "Before")), None);
    let card = temp_dir(&format!("emb-{tag}-card"));
    let original = card.join("photo.jpg");
    std::fs::copy(&file, &original).unwrap();
    assert_eq!(state(&check(&mut s)), "inSync");
    edit(&mut s, id, |m| m.title = "After".into());
    assert_eq!(write_selected(&mut s)["written"].as_u64(), Some(1));
    assert_ne!(std::fs::read(&file).unwrap(), std::fs::read(&original).unwrap());
    (src, card, file, original, s, id)
}

/// The original on the card is still the photo after metadata was written into the library's file.
#[test]
fn an_import_knows_the_original_of_a_written_file() {
    let (src, _card, _file, original, mut s, id) = written_and_card("again");
    let paths = json!({"paths": [original.to_string_lossy()]});
    let r = s.execute("library.importPreview", &paths).unwrap();
    assert_eq!((r["candidates"][0]["duplicate"].as_str(), r["candidates"][0]["existing"].as_u64()), (Some("content"), Some(id.0)), "{r}");
    for how in [json!({}), json!({"mode": "copy", "destination": src.join("Copies").to_string_lossy()})] {
        let mut p = paths.clone();
        for (k, v) in how.as_object().unwrap() {
            p[k.as_str()] = v.clone();
        }
        let r = s.execute("library.import", &p).unwrap();
        assert_eq!((r["duplicates"][0]["existing"].as_u64(), s.catalog.len()), (Some(id.0), 1), "{r}");
    }
    // imported on purpose, it is a photo of its own, and shares no preview with the other
    let r = s.execute("library.import", &json!({"paths": [original.to_string_lossy()], "importDuplicates": true})).unwrap();
    let twin = PhotoId(r["imported"][0].as_u64().unwrap());
    let key = |id: PhotoId| crate::media::content_key(s.catalog.photo(id).unwrap());
    assert_ne!(key(twin), key(id));
    // and is the one another copy of the original is found as from now on: it has that very content
    let other = original.with_file_name("other.jpg");
    std::fs::copy(&original, &other).unwrap();
    let r = s.execute("library.importPreview", &json!({"paths": [other.to_string_lossy()]})).unwrap();
    assert_eq!(r["candidates"][0]["existing"].as_u64(), Some(twin.0), "{r}");
}

/// A photo in Recently Deleted whose written file is gone comes back with the original, and is recorded as that file.
#[test]
fn the_original_of_a_written_file_brings_a_deleted_photo_back() {
    for how in ["restore", "fresh"] {
        let (_src, _card, file, original, mut s, id) = written_and_card(&format!("trash-{how}"));
        std::fs::remove_file(&file).unwrap();
        s.execute("photo.delete", &json!({"ids": [id.0]})).unwrap();
        let r = s.execute("library.import", &json!({"paths": [original.to_string_lossy()], "onDeleted": how})).unwrap();
        assert_eq!(s.catalog.len(), 1, "{r}");
        let bytes = std::fs::read(&original).unwrap();
        let p = s.catalog.photos().next().unwrap();
        assert_eq!((p.file_size, p.content_hash.clone()), (bytes.len() as u64, Some(lcc_preview::hash_bytes(&bytes).to_string())));
        // (the record of a restored photo has for its file's title the original's, not the one of the file that is gone)
        let file_title = p.embedded.as_ref().map(|stamp| stamp.file.get(TITLE).copied());
        assert_eq!((p.deleted, file_title), (false, (how == "restore").then_some(title_print("Before"))), "{how}");
        if how == "restore" {
            assert_eq!((r["restored"][0].as_u64(), p.id, p.meta.title.as_str()), (Some(id.0), id, "After"), "{r}");
        } else {
            assert_eq!(p.meta.title, "Before", "{r}");
        }
    }
}

/// Synchronizing a folder leaves out the original of a written file whose photo is in Recently Deleted, as it leaves out
/// other copies of deleted photos, also where a photo of the catalog has the same content.
#[test]
fn a_synchronized_folder_leaves_out_the_original_of_a_deleted_photo() {
    let (_src, card, file, original, mut s, id) = written_and_card("trash-folder");
    let r = s.execute("library.import", &json!({"paths": [original.to_string_lossy()], "importDuplicates": true})).unwrap();
    assert_eq!((r["imported"].as_array().map(Vec::len), s.catalog.len()), (Some(1), 2), "{r}");
    s.execute("library.preferences", &json!({"import": {"importDuplicates": true}})).unwrap();
    let folder = json!({"path": card.to_string_lossy()});
    // while the photo is there, a further copy comes in
    std::fs::copy(&original, card.join("second.jpg")).unwrap();
    let r = s.execute("folder.synchronize", &folder).unwrap();
    assert_eq!((r["imported"].as_u64(), s.catalog.len()), (Some(1), 3), "{r}");
    std::fs::remove_file(&file).unwrap();
    s.execute("photo.delete", &json!({"ids": [id.0]})).unwrap();
    std::fs::copy(&original, card.join("third.jpg")).unwrap();
    let r = s.execute("folder.scanChanges", &folder).unwrap();
    assert_eq!(r["duplicates"].as_array().map(Vec::len), Some(1), "{r}");
    let existing = PhotoId(r["duplicates"][0]["existing"].as_u64().unwrap());
    assert!(!s.catalog.photo(existing).unwrap().deleted, "it is told as a copy of a photo that is there: {r}");
    let r = s.execute("folder.synchronize", &folder).unwrap();
    assert_eq!((r["imported"].as_u64(), s.catalog.len()), (Some(0), 3), "{r}");
    assert!(s.catalog.photo(id).unwrap().deleted);
}

#[test]
fn newer_wins_goes_by_the_baseline() {
    let (src, mut s, a, b) = pair("sync");
    // no baseline: neither side is touched
    edit(&mut s, a, |m| m.title = "A here".into());
    let r = sync(&mut s, json!({"ids": [a.0], "confirm": true}));
    assert_eq!((state(&r), r["written"].as_u64(), r["read"].as_u64(), r["unchanged"].as_u64()), ("unknown", Some(0), Some(0), Some(1)), "{r}");
    assert!(r["photos"][0]["why"].as_str().is_some_and(|why| why.contains("baseline")), "{r}");
    assert_eq!(stated(&src.join("a.jpg")).title.as_deref(), Some("A"));
    edit(&mut s, a, |m| m.title = "A".into());
    s.execute("photo.checkEmbeddedMetadata", &json!({"scope": "all"})).unwrap();
    // one changed here, the other in its file
    edit(&mut s, a, |m| m.title = "A here".into());
    jpeg(&src.join("b.jpg"), Some(&packet(1, "B there")), None);
    let undo = s.undo.len();
    let r = sync(&mut s, json!({"scope": "all", "confirm": true}));
    assert_eq!((r["written"].as_u64(), r["read"].as_u64(), r["failed"].as_u64()), (Some(1), Some(1), Some(0)), "{r}");
    assert_eq!((stated(&src.join("a.jpg")).title.as_deref(), title(&s, b).as_str()), (Some("A here"), "B there"));
    assert_eq!(s.undo.len(), undo + 1, "the read is one undo step");
    assert_eq!((status(&mut s, a).0.as_str(), status(&mut s, b).0.as_str()), ("inSync", "inSync"));
    let r = sync(&mut s, json!({"scope": "all", "confirm": true}));
    assert_eq!((r["written"].as_u64(), r["read"].as_u64(), r["unchanged"].as_u64()), (Some(0), Some(0), Some(2)), "{r}");
}

#[test]
fn conflicts_can_be_given_to_either_side() {
    for (word, wins) in [("skip", None), ("catalog", Some("Here")), ("file", Some("There"))] {
        let (_src, file, mut s, id) = imported(&format!("sync-{word}"), Some(&packet(2, "Before")), None);
        assert_eq!(state(&check(&mut s)), "inSync");
        edit(&mut s, id, |m| m.title = "Here".into());
        let bytes = jpeg(&file, Some(&packet(2, "There")), None);
        let r = sync(&mut s, json!({"confirm": true, "conflicts": word}));
        assert_eq!(state(&r), "conflict", "{r}");
        match wins {
            Some(title_now) => {
                assert_eq!((title(&s, id).as_str(), stated(&file).title.as_deref()), (title_now, Some(title_now)), "{word}: {r}");
                assert_eq!(status(&mut s, id), ("inSync".to_string(), false), "{word}");
            }
            None => {
                assert_eq!((title(&s, id).as_str(), std::fs::read(&file).unwrap()), ("Here", bytes), "{r}");
                assert_eq!((status(&mut s, id).0.as_str(), &r["photos"][0]["left"]), ("conflict", &json!(["title"])), "{r}");
            }
        }
    }
}

#[test]
fn stopping_the_row_keeps_what_was_written() {
    let (src, mut s, a, b) = pair("write-stop");
    s.execute("photo.checkEmbeddedMetadata", &json!({"scope": "all"})).unwrap();
    edit(&mut s, a, |m| m.title = "A here".into());
    edit(&mut s, b, |m| m.title = "B here".into());
    let r = write(&mut s, json!({"ids": [a.0, b.0], "confirm": true, "background": true}));
    assert_eq!(r, json!({"started": true, "total": 2}));
    assert_eq!(s.activity.list()[0].kind, "embeddedWrite");
    pump_to(&mut s, 1);
    assert!(s.activity.list()[0].cancellable, "it can be stopped again once a file is done");
    s.execute("activity.cancel", &json!({"all": true})).unwrap();
    let r = s.execute("photo.embeddedMetadataPump", &json!({})).unwrap();
    assert_eq!((r["result"]["cancelled"].as_bool(), r["result"]["written"].as_u64()), (Some(true), Some(1)), "{r}");
    assert_eq!((stated(&src.join("a.jpg")).title.as_deref(), stated(&src.join("b.jpg")).title.as_deref()), (Some("A here"), Some("B")));
    assert_eq!((status(&mut s, a), status(&mut s, b)), (("inSync".to_string(), false), ("catalogNewer".to_string(), true)));
}

#[test]
fn undo_after_a_write_makes_the_photo_pending_again() {
    let (_src, file, mut s, id) = imported("write-undo", Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    edit(&mut s, id, |m| m.title = "After".into());
    assert_eq!(write_selected(&mut s)["written"].as_u64(), Some(1));
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!((title(&s, id).as_str(), stated(&file).title.as_deref()), ("Before", Some("After")), "no undo rewrites a file");
    assert_eq!(status(&mut s, id), ("catalogNewer".to_string(), true));
    assert_eq!(write_selected(&mut s)["written"].as_u64(), Some(1));
    assert_eq!((stated(&file).title.as_deref(), status(&mut s, id)), (Some("Before"), ("inSync".to_string(), false)));
}

/// A read keeps the baseline from before it in its undo step. After a write that one says nothing of the file any more.
#[test]
fn undo_of_a_read_after_a_write_leaves_the_catalog_the_newer_side() {
    let (_src, file, mut s, id) = imported("write-undo-read", Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    jpeg(&file, Some(&packet(2, "There")), None);
    assert_eq!(read_selected(&mut s)["read"].as_u64(), Some(1));
    edit(&mut s, id, |m| m.title = "Here".into());
    assert_eq!(write_selected(&mut s)["written"].as_u64(), Some(1));
    for back in ["There", "Before"] {
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!((title(&s, id).as_str(), status(&mut s, id)), (back, ("catalogNewer".to_string(), true)));
    }
    let r = sync(&mut s, json!({"confirm": true}));
    assert_eq!((r["written"].as_u64(), r["read"].as_u64()), (Some(1), Some(0)), "{r}");
    assert_eq!((title(&s, id).as_str(), stated(&file).title.as_deref()), ("Before", Some("Before")), "what was undone does not come back");

    // the same for Redo: a read taken back, the file written over, the read done again
    let (_src, file, mut s, id) = imported("write-redo-read", Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    jpeg(&file, Some(&packet(2, "There")), None);
    assert_eq!(read_selected(&mut s)["read"].as_u64(), Some(1));
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(write(&mut s, json!({"confirm": true, "overwrite": true}))["written"].as_u64(), Some(1));
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!((title(&s, id).as_str(), stated(&file).title.as_deref()), ("There", Some("Before")));
    assert_eq!(status(&mut s, id), ("catalogNewer".to_string(), true));
}

#[test]
fn a_write_and_a_sync_refuse_hostile_parameters_and_other_photos() {
    let (_src, file, mut s, id) = imported("write-hostile", Some(&packet(2, "Before")), None);
    edit(&mut s, id, |m| m.title = "After".into());
    let bytes = std::fs::read(&file).unwrap();
    for (command, p) in [
        ("photo.writeMetadataToImageFiles", json!({"confirm": "yes"})),
        ("photo.writeMetadataToImageFiles", json!({"confirm": true, "overwrite": 1})),
        ("photo.writeMetadataToImageFiles", json!({"confirm": true, "conflicts": "catalog"})),
        ("photo.syncMetadataWithImageFiles", json!({"confirm": true, "conflicts": "both"})),
        ("photo.syncMetadataWithImageFiles", json!({"confirm": true, "conflicts": 3})),
        ("photo.syncMetadataWithImageFiles", json!({"confirm": true, "overwrite": true})),
    ] {
        assert!(s.execute(command, &p).is_err(), "{command} {p}");
    }
    assert!(s.catalog.photo(id).unwrap().embedded.is_none() && s.activity.list().is_empty(), "a refused call does nothing");
    // a virtual copy's values never go into its master's file
    let copy = s.execute("photo.virtualCopy", &json!({"ids": [id.0]})).unwrap()["ids"][0].as_u64().unwrap();
    let r = write(&mut s, json!({"ids": [copy], "confirm": true, "overwrite": true}));
    assert_eq!((state(&r), r["written"].as_u64()), ("unsupported", Some(0)), "{r}");
    assert_eq!(std::fs::read(&file).unwrap(), bytes);
    std::fs::remove_file(&file).unwrap();
    let r = write(&mut s, json!({"ids": [id.0], "confirm": true, "overwrite": true}));
    assert_eq!((state(&r), r["failed"].as_u64(), file.exists()), ("missing", Some(1), false), "{r}");
}

/// Pumps until nothing asks for it any more.
fn settle(s: &mut Session) {
    for _ in 0..1000 {
        if !s.embedded_wants_pump() {
            return;
        }
        s.execute("photo.embeddedMetadataPump", &json!({})).unwrap();
    }
    panic!("the pump never comes to rest");
}

/// Turns on writing pending metadata when quitting, and lets the pump do what it does then.
fn turn_on(s: &mut Session) {
    assert_eq!(s.execute("library.toggleWriteMetadataOnClose", &json!({})).unwrap()["writeOnClose"], true);
    settle(s);
}

/// Runs Write Pending Metadata Now with `p`.
fn flush(s: &mut Session, p: Value) -> Value {
    s.execute("library.writePendingMetadata", &p).unwrap()
}

/// How many photos the filter shows for `state`.
fn shown(s: &mut Session, state: &str) -> Option<u64> {
    s.execute("library.filterEmbeddedMetadata", &json!({"state": state})).unwrap()["photos"].as_u64()
}

/// What was edited before the option was on is a difference nobody can date: it is neither queued nor written over.
#[test]
fn edits_made_with_the_option_off_are_not_queued_for_unchecked_photos() {
    let (_src, file, mut s, id) = imported("lazy-before", Some(&packet(2, "Before")), None);
    let bytes = std::fs::read(&file).unwrap();
    edit(&mut s, id, |m| m.title = "Edited while off".into());
    assert_eq!(s.embedded_pending(), (0, 0));
    turn_on(&mut s);
    assert_eq!((s.embedded_pending(), status(&mut s, id)), ((0, 0), ("unknown".to_string(), false)));
    assert_eq!((shown(&mut s, "mismatch"), shown(&mut s, "unknown")), (Some(0), Some(1)), "its file was never looked at");
    let r = flush(&mut s, json!({"confirm": true, "background": true}));
    assert_eq!((r["total"].as_u64(), r["written"].as_u64(), s.embedded_job_running()), (Some(0), Some(0), false), "{r}");
    // the next edit waits, and the flush finds that the file never said what the catalog did
    edit(&mut s, id, |m| m.title = "Edited again".into());
    assert_eq!(s.embedded_pending(), (1, 1));
    let r = flush(&mut s, json!({}));
    assert_eq!((r["plan"]["write"].as_u64(), r["pending"].as_u64()), (Some(0), Some(1)), "a preview takes nothing off: {r}");
    let r = flush(&mut s, json!({"confirm": true}));
    let row = &r["photos"][0];
    assert_eq!((state(&r), &row["left"], row["problem"].as_str()), ("unknown", &json!(["title"]), Some("held")), "{r}");
    assert!(row["why"].as_str().is_some_and(|why| why.contains("baseline")), "{r}");
    assert_eq!((r["written"].as_u64(), r["pending"].as_u64(), std::fs::read(&file).unwrap()), (Some(0), Some(0), bytes), "{r}");
    assert_eq!((status(&mut s, id), problem(&mut s, id).as_deref()), (("unknown".to_string(), false), Some("held")));
    // what can be written goes in without it
    s.commit("Marks", Op::SetRating { id, rating: 5 }).unwrap();
    assert_eq!(s.embedded_pending(), (1, 1));
    let r = flush(&mut s, json!({"confirm": true}));
    let row = &r["photos"][0];
    assert_eq!((&row["changed"], &row["left"], row["problem"].as_str()), (&json!(["rating"]), &json!(["title"]), Some("held")), "{r}");
    assert_eq!((stated(&file).rating, stated(&file).title.as_deref(), s.embedded_pending()), (Some(5), Some("Before"), (0, 0)));
}

#[test]
fn turning_it_on_stamps_without_reading_files() {
    let (src, mut s, a, b) = pair("lazy-stamp");
    std::fs::remove_file(src.join("a.jpg")).unwrap();
    std::fs::remove_file(src.join("b.jpg")).unwrap();
    assert!(!s.embedded_wants_pump(), "nothing to do while it is off");
    let undo = s.undo.len();
    turn_on(&mut s);
    for id in [a, b] {
        let stamp = s.catalog.photo(id).unwrap().embedded.clone().unwrap();
        assert!(stamp.problem.is_none() && stamp.file.is_empty() && stamp.catalog.iter().all(|print| *print != 0), "{stamp:?}");
    }
    assert_eq!((s.undo.len(), s.embedded_pending(), s.activity.list().len()), (undo, (0, 0), 0));
    edit(&mut s, a, |m| m.title = "A here".into());
    assert_eq!(s.embedded_pending(), (1, 1));
    // a photo new to the catalog gets its own, and the ones that have one keep it
    let kept = s.catalog.photo(a).unwrap().embedded.clone();
    let late = src.join("c.jpg");
    jpeg(&late, Some(&packet(1, "C")), None);
    s.execute("library.import", &json!({"paths": [late.to_string_lossy()]})).unwrap();
    settle(&mut s);
    assert!(s.catalog.photos().count() == 3 && s.catalog.photos().all(|p| p.embedded.is_some()));
    assert_eq!(s.catalog.photo(a).unwrap().embedded, kept);
    assert_eq!(s.embedded_pending(), (1, 1));
    assert_eq!(s.execute("library.toggleWriteMetadataOnClose", &json!({})).unwrap()["writeOnClose"], false);
    edit(&mut s, b, |m| m.title = "B here".into());
    assert!(!s.embedded_wants_pump());
}

/// What an import made with the option on gives a photo beside what its file says waits like an edit; a photo that takes
/// everything from its file does not wait.
#[test]
fn what_an_import_adds_waits_while_the_option_is_on() {
    for add in ["nothing", "keywords", "preset", "sidecar"] {
        let src = temp_dir(&format!("emb-import-{add}"));
        let file = src.join("photo.jpg");
        jpeg(&file, Some(&packet(2, "In the file")), None);
        let mut s = Session::new().with_fs();
        turn_on(&mut s);
        let mut p = json!({"paths": [file.to_string_lossy()]});
        match add {
            "keywords" => p["keywords"] = json!(["Harbour"]),
            "preset" => {
                s.execute("metadata.savePreset", &json!({"name": "Rights", "fields": {"copyright": "2026 A. Nyone"}})).unwrap();
                p["metadataPreset"] = json!("Rights");
            }
            "sidecar" => std::fs::write(src.join("photo.xmp"), packet(4, "In the sidecar")).unwrap(),
            _ => {}
        }
        s.execute("library.import", &p).unwrap();
        let waits = usize::from(add != "nothing");
        assert_eq!(s.embedded_pending(), (waits, waits), "{add}: right after the import");
        settle(&mut s);
        assert_eq!(s.embedded_pending(), (waits, waits), "{add}");
        let r = flush(&mut s, json!({"confirm": true}));
        assert_eq!((r["written"].as_u64(), s.embedded_pending()), (Some(waits as u64), (0, 0)), "{add}: {r}");
        let now = stated(&file);
        let expected = if add == "sidecar" { (Some(4), Some("In the sidecar")) } else { (Some(2), Some("In the file")) };
        assert_eq!((now.rating, now.title.as_deref()), expected, "{add}");
        assert_eq!(now.keywords.iter().any(|k| k == "Harbour"), add == "keywords");
        assert_eq!(now.copyright.as_deref() == Some("2026 A. Nyone"), add == "preset");
    }
}

/// The same for a photo that was only browsed before the import, whenever the option was turned on.
#[test]
fn what_an_import_adds_to_a_browsed_photo_waits_too() {
    for on_before in [true, false] {
        let src = temp_dir(&format!("emb-import-browsed-{on_before}"));
        let file = src.join("photo.jpg");
        jpeg(&file, Some(&packet(2, "In the file")), None);
        let mut s = Session::new().with_fs();
        if on_before {
            turn_on(&mut s);
        }
        s.execute("library.browse", &json!({"path": src.to_string_lossy()})).unwrap();
        let id = only(&s);
        assert!(s.catalog.photo(id).unwrap().untouched_local(), "a baseline is no change of a browsed photo");
        if !on_before {
            turn_on(&mut s);
        }
        assert_eq!(s.embedded_pending(), (0, 0), "a browsed photo's file is not written");
        s.execute("library.import", &json!({"paths": [file.to_string_lossy()], "keywords": ["Harbour"]})).unwrap();
        assert_eq!((only(&s), s.catalog.photo(id).unwrap().local, s.embedded_pending()), (id, false, (1, 1)));
        let r = flush(&mut s, json!({"confirm": true}));
        assert_eq!((r["written"].as_u64(), stated(&file).keywords), (Some(1), vec!["Harbour".to_string()]), "{r}");
    }
}

/// A sidecar takes the place of the file's own packet, also one that can't be read. What only that packet says, by the app's
/// own properties, is then no value the catalog had and lost: it does not wait, and stays in the file.
#[test]
fn what_a_sidecar_hides_in_the_file_is_not_taken_for_cleared() {
    let own = |rating: i8, lc: &[(&str, &str)]| {
        lcc_meta::write_xmp_lc(&lcc_meta::Metadata { rating: Some(rating), title: Some("In the file".into()), ..Default::default() }, lc)
    };
    let pick = own(2, &[("flag", "pick")]);
    let reject = own(-1, &[("flag", "reject"), ("rating", "3")]);
    let titled = lcc_meta::write_xmp(&lcc_meta::Metadata { title: Some("In the sidecar".into()), ..Default::default() }, None);
    let unreadable: &[u8] = &[0xff, 0xfe, 0xfd];
    for (n, (xmp, sidecar, waits)) in
        [(&pick, titled.as_bytes(), 1usize), (&pick, unreadable, 0), (&reject, titled.as_bytes(), 1), (&reject, unreadable, 0)]
            .into_iter()
            .enumerate()
    {
        let src = temp_dir(&format!("emb-import-hidden-{n}"));
        let file = src.join("photo.jpg");
        let bytes = jpeg(&file, Some(xmp), None);
        std::fs::write(src.join("photo.xmp"), sidecar).unwrap();
        let mut s = Session::new().with_fs();
        s.execute("library.embeddedMetadataPreferences", &json!({"pick": true})).unwrap();
        turn_on(&mut s);
        s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
        settle(&mut s);
        assert_eq!(s.embedded_pending(), (waits, waits), "{n}");
        let marks = |s: &Session| {
            let target = crate::crs::Target::for_photo(s.catalog.photo(only(s)).unwrap());
            let own = crate::sidecar::parse_sidecar(&packet_of(&file), target).unwrap();
            (own.flag, own.rating)
        };
        let before = marks(&s);
        assert_eq!(before, if n < 2 { (Some(Flag::Pick), Some(2)) } else { (Some(Flag::Reject), Some(3)) }, "{n}");
        let r = flush(&mut s, json!({"confirm": true}));
        assert_eq!((r["written"].as_u64(), s.embedded_pending()), (Some(waits as u64), (0, 0)), "{n}: {r}");
        assert_eq!(marks(&s), before, "{n}: {r}");
        if waits == 0 {
            assert_eq!(std::fs::read(&file).unwrap(), bytes, "{n}");
        } else {
            assert_eq!(stated(&file).title.as_deref(), Some("In the sidecar"), "{n}: {r}");
        }
    }
}

/// A Lightroom catalog in `dir` that lists one JPEG (`test.jpg`, rated 2 in the file and 5 in the catalog): the folder the
/// JPEG is in, and the catalog.
fn catalog_of_a_jpeg(dir: &Path) -> (PathBuf, PathBuf) {
    use crate::lightroom_fixture::{self as fixture, Field};
    let originals = dir.join("originals");
    let photos = originals.join("Photos");
    std::fs::create_dir_all(&photos).unwrap();
    jpeg(&photos.join("test.jpg"), Some(&packet(2, "In the file")), None);
    let mut tables = fixture::one_photo(&originals, "s = { Exposure2012 = 0.5 }");
    tables[2].rows[0][3] = fixture::text("jpg");
    tables[2].rows[0][5] = fixture::text("test.jpg");
    tables[3].rows[0][2] = fixture::text("JPG");
    tables[3].rows[0][3] = Field::Integer(24);
    tables[3].rows[0][4] = Field::Integer(32);
    tables[3].rows[0][7] = Field::Integer(5);
    let source = dir.join("source.lrcat");
    fixture::write(&source, &tables);
    (photos, source)
}

/// Taking over another app's catalog is no edit of its files: a photo browsed before it, and one with the content of a photo
/// of the library, get a baseline of what that catalog says, whichever way it is imported.
#[test]
fn what_another_apps_catalog_says_does_not_wait() {
    for how in ["one-step", "later", "streamed", "twin"] {
        let dir = temp_dir(&format!("emb-catalog-{how}"));
        let (photos, source) = catalog_of_a_jpeg(&dir);
        let mut s = Session::new().with_fs();
        if how == "streamed" {
            s.open_library(dir.join("lib"), false).unwrap();
        }
        turn_on(&mut s);
        if how == "twin" {
            let twin = dir.join("twin.jpg");
            std::fs::copy(photos.join("test.jpg"), &twin).unwrap();
            s.execute("library.import", &json!({"paths": [twin.to_string_lossy()]})).unwrap();
        } else {
            s.execute("library.browse", &json!({"path": photos.to_string_lossy()})).unwrap();
        }
        settle(&mut s);
        let there = only(&s);
        assert!(s.catalog.photo(there).unwrap().embedded.is_some(), "{how}: it has a baseline before");
        let mut p = json!({"path": source.to_string_lossy()});
        if how == "later" {
            p["readOriginalsLater"] = json!(true);
        }
        let r = s.execute("library.importLightroom", &p).unwrap();
        assert_eq!(s.catalog.len(), if how == "twin" { 2 } else { 1 }, "{how}: {r}");
        let id = s.catalog.photos().find(|p| p.file_name == "test.jpg").unwrap().id;
        assert_eq!(id == there, how != "twin", "{how}");
        assert_eq!((s.catalog.photo(id).unwrap().rating, s.catalog.photo(id).unwrap().local), (5, false), "{how}: {r}");
        assert_eq!(s.embedded_pending(), (0, 0), "{how}: right after the import");
        settle(&mut s);
        assert_eq!(s.embedded_pending(), (0, 0), "{how}");
        // an edit from here on waits
        edit(&mut s, id, |m| m.title = "Edited".into());
        assert_eq!(s.embedded_pending(), (1, 1), "{how}");
    }
}

/// Another app's catalog that lists an untouched copy of a photo metadata was written into: the copy's record is of the copy,
/// not of the written file, and shares what was made from the picture, also once metadata is written into the copy.
#[test]
fn a_catalogs_copy_of_a_written_original_is_recorded_as_the_file_it_is() {
    let dir = temp_dir("emb-catalog-original");
    let (photos, source) = catalog_of_a_jpeg(&dir);
    let (copy, file) = (photos.join("test.jpg"), dir.join("photo.jpg"));
    std::fs::copy(&copy, &file).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = only(&s);
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(state(&check(&mut s)), "inSync");
    edit(&mut s, id, |m| m.title = "After, and longer than it was".into());
    assert_eq!(write_selected(&mut s)["written"].as_u64(), Some(1));
    let r = s.execute("library.importLightroom", &json!({"path": source.to_string_lossy()})).unwrap();
    assert_eq!(s.catalog.len(), 2, "{r}");
    let new = s.catalog.photos().find(|p| p.file_name == "test.jpg").unwrap().id;
    let facts = |s: &Session, id: PhotoId| {
        let p = s.catalog.photo(id).unwrap();
        (p.file_size, p.content_hash.clone())
    };
    let on_disk = |path: &Path| {
        let bytes = std::fs::read(path).unwrap();
        (bytes.len() as u64, Some(lcc_preview::hash_bytes(&bytes).to_string()))
    };
    assert_eq!((facts(&s, new), facts(&s, id)), (on_disk(&copy), on_disk(&file)));
    assert_ne!(facts(&s, new), facts(&s, id));
    assert_eq!(s.catalog.photo(new).unwrap().rewritten, None);
    let r = s.execute("library.findDuplicates", &json!({})).unwrap();
    assert_eq!(r["groups"].as_array().map(Vec::len), Some(0), "the files are not the same: {r}");
    let key = |s: &Session, id: PhotoId| crate::media::content_key(s.catalog.photo(id).unwrap());
    let before = key(&s, new);
    assert_eq!(before, key(&s, id), "the picture is");
    s.execute("library.select", &json!({"ids": [new.0]})).unwrap();
    let r = write(&mut s, json!({"confirm": true, "overwrite": true}));
    assert_eq!(r["written"].as_u64(), Some(1), "{r}");
    assert_eq!((facts(&s, new), key(&s, new)), (on_disk(&copy), before));
}

/// A library is gone through in parts, and what changes behind the walk meanwhile is not missed.
#[test]
fn a_large_library_is_stamped_in_parts() {
    let (src, _file, mut s, id) = imported("lazy-parts", Some(&packet(1, "One")), None);
    let first = s.catalog.photo(id).unwrap().clone();
    for n in 1..=1200u64 {
        let mut p = (*first).clone();
        p.id = PhotoId(id.0 + n);
        p.source = Source::File { path: src.join(format!("{n}.jpg")).to_string_lossy().into_owned() };
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let stamped = |s: &Session| s.catalog.photos().filter(|p| p.embedded.is_some()).count();
    s.execute("library.toggleWriteMetadataOnClose", &json!({})).unwrap();
    assert_eq!(s.execute("photo.embeddedMetadataPump", &json!({})).unwrap(), json!({"running": false, "stamping": true}));
    let some = stamped(&s);
    assert!(some > 0 && some < 1201, "{some}");
    s.catalog.apply(Op::SetEmbeddedStamp { id, stamp: None }).unwrap();
    settle(&mut s);
    assert_eq!(stamped(&s), 1201);
    assert_eq!(s.execute("photo.embeddedMetadataPump", &json!({})).unwrap(), json!({"running": false}));
}

/// Each call goes on where the last one ended, whether that was for the photos it looked at or for those it stamped.
#[test]
fn a_walk_in_parts_stamps_every_photo() {
    // (what one call looks at and stamps at most, and the photos that have a baseline after each call)
    for (limits, after) in [((2, 9), &[2, 3][..]), ((9, 1), &[1, 2, 3][..])] {
        let (src, _file, mut s, id) = imported("walk-parts", Some(&packet(1, "One")), None);
        let first = s.catalog.photo(id).unwrap().clone();
        for n in 1..=2u64 {
            let mut p = (*first).clone();
            p.id = PhotoId(id.0 + n);
            p.source = Source::File { path: src.join(format!("{n}.jpg")).to_string_lossy().into_owned() };
            s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        }
        let stamped = |s: &Session| s.catalog.photos().filter(|p| p.embedded.is_some()).count();
        s.execute("library.toggleWriteMetadataOnClose", &json!({})).unwrap();
        crate::embedded_sync::STAMP_LIMITS.with(|c| c.set(Some(limits)));
        for (call, want) in after.iter().enumerate() {
            let r = s.execute("photo.embeddedMetadataPump", &json!({})).unwrap();
            assert_eq!((stamped(&s), r["stamping"] == true), (*want, call + 1 < after.len()), "{limits:?}, call {call}: {r}");
        }
        crate::embedded_sync::STAMP_LIMITS.with(|c| c.set(None));
    }
}

/// A photo whose check found a difference, or no file, has no baseline for it: its later edits wait all the same.
#[test]
fn photos_checked_before_the_option_was_on_are_queued_too() {
    let untitled = lcc_meta::write_xmp(&lcc_meta::Metadata { rating: Some(2), ..Default::default() }, None);
    let (_src, file, mut s, id) = imported("lazy-checked", Some(&untitled), None);
    edit(&mut s, id, |m| m.title = "First".into());
    assert_eq!(state(&check(&mut s)), "unknown");
    turn_on(&mut s);
    assert_eq!((s.embedded_pending(), shown(&mut s, "mismatch")), ((0, 0), Some(1)));
    edit(&mut s, id, |m| m.title = "Second".into());
    assert_eq!(s.embedded_pending(), (1, 1));
    // the file says nothing of a title, so nothing is lost
    let r = flush(&mut s, json!({"confirm": true}));
    assert_eq!((r["written"].as_u64(), stated(&file).title.as_deref()), (Some(1), Some("Second")), "{r}");
    assert_eq!(status(&mut s, id), ("inSync".to_string(), false));

    let (_src, file, mut s, id) = imported("lazy-checked-gone", Some(&packet(2, "Before")), None);
    let bytes = std::fs::read(&file).unwrap();
    std::fs::remove_file(&file).unwrap();
    assert_eq!(state(&check(&mut s)), "missing");
    turn_on(&mut s);
    edit(&mut s, id, |m| m.title = "After".into());
    assert_eq!(s.embedded_pending(), (1, 0), "it waits for its file");
    std::fs::write(&file, bytes).unwrap();
    assert_eq!(s.embedded_pending(), (1, 1));
    let r = flush(&mut s, json!({"confirm": true}));
    assert_eq!((r["written"].as_u64(), stated(&file).title.as_deref()), (Some(1), Some("After")), "{r}");
}

#[test]
fn an_edit_is_queued_once_and_written() {
    let (_src, file, mut s, id) = imported("lazy-write", Some(&packet(2, "Before")), None);
    turn_on(&mut s);
    let bytes = std::fs::read(&file).unwrap();
    edit(&mut s, id, |m| m.title = "One".into());
    edit(&mut s, id, |m| m.title = "Two".into());
    s.commit("Marks", Op::SetRating { id, rating: 5 }).unwrap();
    assert_eq!((s.embedded_pending(), shown(&mut s, "pending")), ((1, 1), Some(1)));
    let r = flush(&mut s, json!({}));
    assert_eq!(
        (r["command"].as_str(), r["preview"].as_bool(), r["pending"].as_u64()),
        (Some("library.writePendingMetadata"), Some(true), Some(1)),
        "{r}"
    );
    assert_eq!((&r["plan"], std::fs::read(&file).unwrap()), (&json!({"write": 1, "left": 0, "differing": 1}), bytes), "{r}");
    let undo = s.undo.len();
    let r = flush(&mut s, json!({"confirm": true}));
    assert_eq!((&r["photos"][0]["changed"], r["written"].as_u64(), r["pending"].as_u64()), (&json!(["rating", "title"]), Some(1), Some(0)), "{r}");
    assert_eq!((stated(&file).title.as_deref(), stated(&file).rating), (Some("Two"), Some(5)));
    assert_eq!((s.embedded_pending(), status(&mut s, id), s.undo.len()), ((0, 0), ("inSync".to_string(), false), undo));
    let r = flush(&mut s, json!({"confirm": true}));
    assert_eq!((r["total"].as_u64(), r["written"].as_u64()), (Some(0), Some(0)), "nothing is left to write: {r}");
}

#[test]
fn undo_back_to_the_baseline_leaves_the_queue_and_redo_queues_again() {
    let (_src, _file, mut s, id) = imported("lazy-undo", Some(&packet(2, "Before")), None);
    turn_on(&mut s);
    edit(&mut s, id, |m| m.title = "After".into());
    assert_eq!(s.embedded_pending(), (1, 1));
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!((title(&s, id).as_str(), s.embedded_pending()), ("Before", (0, 0)));
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!((title(&s, id).as_str(), s.embedded_pending()), ("After", (1, 1)));
}

#[test]
fn a_bulk_keyword_rename_and_naming_a_face_queue_their_photos() {
    let (_src, mut s, a, b) = pair("lazy-bulk");
    for id in [a, b] {
        edit(&mut s, id, |m| m.keywords = vec!["sea".into()]);
    }
    turn_on(&mut s);
    s.execute("keyword.rename", &json!({"from": "sea", "to": "Ocean"})).unwrap();
    assert_eq!(s.embedded_pending(), (2, 2));
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.embedded_pending(), (0, 0));
    // a face the background scan found is nobody yet; its name is
    let mut meta = s.catalog.photo(a).unwrap().meta.clone();
    meta.regions = vec![lcc_meta::Region {
        rect: lcc_meta::Rect { x0: 0.1, y0: 0.1, x1: 0.4, y1: 0.5 },
        kind: lcc_meta::RegionKind::Face,
        name: None,
        description: Some(format!("{}a test", crate::cmd::face_detect::MARK)),
    }];
    s.apply_system(Op::SetMeta { id: a, meta: Box::new(meta) }).unwrap();
    assert_eq!(s.embedded_pending(), (0, 0), "background face detection queues nothing");
    s.execute("faces.setName", &json!({"id": a.0, "index": 0, "name": "Ada"})).unwrap();
    assert_eq!((status(&mut s, a).1, status(&mut s, b).1), (true, false));
}

#[test]
fn a_label_set_rename_queues_labelled_photos() {
    let (_src, mut s, a, b) = pair("lazy-label");
    s.commit("Label", Op::SetLabel { id: a, label: Some(ColorLabel::Red) }).unwrap();
    turn_on(&mut s);
    s.commit("Label Names", Op::SetLabelName { label: ColorLabel::Red, name: Some("Later".into()) }).unwrap();
    assert_eq!((status(&mut s, a).1, status(&mut s, b).1, s.embedded_pending()), (true, false, (1, 1)));
}

/// The label set no longer knows the name the file still states: it is the baseline's all the same, though the file was
/// never read before. A name that is not the baseline's is not written over.
#[test]
fn a_renamed_custom_label_is_written_into_a_file_never_read_before() {
    for (tag, in_file, written) in [("agrees", "To Do", true), ("differs", "Elsewhere", false)] {
        let xmp = lcc_meta::write_xmp(&lcc_meta::Metadata { label: Some(in_file.into()), ..Default::default() }, None);
        let (_src, file, mut s, id) = imported(&format!("lazy-label-{tag}"), Some(&xmp), None);
        let bytes = std::fs::read(&file).unwrap();
        s.commit("Label Names", Op::SetLabelName { label: ColorLabel::Red, name: Some("To Do".into()) }).unwrap();
        s.commit("Label", Op::SetLabel { id, label: Some(ColorLabel::Red) }).unwrap();
        turn_on(&mut s);
        assert!(s.catalog.photo(id).unwrap().embedded.as_ref().unwrap().file.is_empty(), "{tag}: its file was not read");
        s.commit("Label Names", Op::SetLabelName { label: ColorLabel::Red, name: Some("Later".into()) }).unwrap();
        assert_eq!(s.embedded_pending(), (1, 1), "{tag}");
        let r = flush(&mut s, json!({"confirm": true}));
        assert_eq!((r["written"].as_u64(), s.embedded_pending()), (Some(u64::from(written)), (0, 0)), "{tag}: {r}");
        if written {
            assert_eq!((state(&r), &r["photos"][0]["changed"]), ("catalogNewer", &json!(["label"])), "{r}");
            assert_eq!(stated(&file).label.as_deref(), Some("Later"));
            assert_eq!((status(&mut s, id), problem(&mut s, id)), (("inSync".to_string(), false), None));
        } else {
            assert_eq!((status(&mut s, id), problem(&mut s, id).as_deref()), (("unknown".to_string(), false), Some("held")));
            assert_eq!(std::fs::read(&file).unwrap(), bytes);
        }
    }
}

#[test]
fn a_conflict_is_never_flushed() {
    for (tag, title_here) in [("same", true), ("other", false)] {
        let (_src, file, mut s, id) = imported(&format!("lazy-conflict-{tag}"), Some(&packet(2, "Before")), None);
        turn_on(&mut s);
        assert_eq!(state(&check(&mut s)), "inSync", "{tag}");
        if title_here {
            edit(&mut s, id, |m| m.title = "Here".into());
        } else {
            s.commit("Marks", Op::SetRating { id, rating: 5 }).unwrap();
        }
        let bytes = jpeg(&file, Some(&packet(2, "There")), None);
        assert_eq!(s.embedded_pending(), (1, 1), "{tag}: the file is not read until it is flushed");
        let r = flush(&mut s, json!({"confirm": true}));
        assert_eq!((state(&r), r["photos"][0]["action"].as_str(), r["written"].as_u64()), ("conflict", Some("none"), Some(0)), "{tag}: {r}");
        assert!(r["photos"][0]["why"].as_str().is_some_and(|why| why.contains("both sides")), "{tag}: {r}");
        assert_eq!(std::fs::read(&file).unwrap(), bytes, "{tag}");
        assert_eq!((status(&mut s, id), s.embedded_pending()), (("conflict".to_string(), false), (0, 0)), "{tag}");
        assert_eq!(flush(&mut s, json!({"confirm": true}))["total"].as_u64(), Some(0), "{tag}");
    }
}

#[test]
fn a_refused_file_leaves_the_queue_until_the_next_edit() {
    let (_src, file, mut s, id) = imported("lazy-refused", Some(&packet(2, "Before")), None);
    turn_on(&mut s);
    let plain = std::fs::read(&file).unwrap();
    let several = with_segment(&plain, 0xe2, b"MPF\0II*\0");
    std::fs::write(&file, &several).unwrap();
    for new in ["After", "Later"] {
        edit(&mut s, id, |m| m.title = new.into());
        assert_eq!(s.embedded_pending(), (1, 1), "{new}");
        let r = flush(&mut s, json!({"confirm": true}));
        assert_eq!((r["written"].as_u64(), r["failed"].as_u64(), r["pending"].as_u64()), (Some(0), Some(1), Some(0)), "{new}: {r}");
        assert_eq!((problem(&mut s, id).as_deref(), shown(&mut s, "problem")), (Some("multiPicture"), Some(1)), "{new}");
        assert_eq!(flush(&mut s, json!({"confirm": true}))["total"].as_u64(), Some(0), "{new}: it is not tried again by itself");
        assert_eq!(std::fs::read(&file).unwrap(), several, "{new}");
    }
    std::fs::write(&file, &plain).unwrap();
    edit(&mut s, id, |m| m.title = "Last".into());
    assert_eq!(flush(&mut s, json!({"confirm": true}))["written"].as_u64(), Some(1));
    assert_eq!((stated(&file).title.as_deref(), problem(&mut s, id)), (Some("Last"), None));
}

#[test]
fn a_missing_file_stays_pending() {
    let (_src, file, mut s, id) = imported("lazy-missing", Some(&packet(2, "Before")), None);
    turn_on(&mut s);
    edit(&mut s, id, |m| m.title = "After".into());
    let bytes = std::fs::read(&file).unwrap();
    std::fs::remove_file(&file).unwrap();
    let r = flush(&mut s, json!({"confirm": true}));
    assert_eq!((state(&r), r["failed"].as_u64(), r["pending"].as_u64()), ("missing", Some(1), Some(1)), "{r}");
    assert_eq!((status(&mut s, id), s.embedded_pending()), (("missing".to_string(), true), (1, 0)), "it waits, and can't be written now");
    std::fs::write(&file, bytes).unwrap();
    assert_eq!(s.embedded_pending(), (1, 1));
    assert_eq!(flush(&mut s, json!({"confirm": true}))["written"].as_u64(), Some(1));
    assert_eq!((stated(&file).title.as_deref(), s.embedded_pending()), (Some("After"), (0, 0)));
}

#[test]
fn the_queue_survives_reopen() {
    let src = temp_dir("emb-lazy-reopen-src");
    let lib = temp_dir("emb-lazy-reopen-lib");
    let file = src.join("photo.jpg");
    let bytes = jpeg(&file, Some(&packet(3, "Kept")), None);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = only(&s);
    turn_on(&mut s);
    s.execute("photo.setMeta", &json!({"ids": [id.0], "title": "Waiting"})).unwrap();
    s.close_library().unwrap();
    drop(s);
    assert_eq!(std::fs::read(&file).unwrap(), bytes, "closing a library writes no image file");

    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert!(s.embedded.write_on_close, "kept with the library");
    assert_eq!(s.embedded_pending(), (1, 1));
    settle(&mut s);
    assert_eq!(s.embedded_pending(), (1, 1), "the baseline it has stays");
    assert_eq!(flush(&mut s, json!({"confirm": true}))["written"].as_u64(), Some(1));
    assert_eq!((stated(&file).title.as_deref(), s.embedded_pending()), (Some("Waiting"), (0, 0)));
    s.close_library().unwrap();
}

#[test]
fn the_sidecar_auto_write_is_unaffected() {
    let (src, file, mut s, id) = imported("lazy-sidecar", Some(&packet(2, "Before")), None);
    s.execute("library.xmpPreferences", &json!({"autoWrite": true})).unwrap();
    turn_on(&mut s);
    assert_eq!(listing(&src), ["photo.jpg"], "a baseline is no edit");
    let bytes = std::fs::read(&file).unwrap();
    s.execute("photo.rate", &json!({"ids": [id.0], "rating": 5})).unwrap();
    assert_eq!((listing(&src), std::fs::read(&file).unwrap()), (vec!["photo.jpg".to_string(), "photo.xmp".to_string()], bytes));
    let sidecar = std::fs::read(src.join("photo.xmp")).unwrap();
    assert_eq!(s.embedded_pending(), (1, 1), "the sidecar does not stand in for the file");
    assert_eq!(flush(&mut s, json!({"confirm": true}))["written"].as_u64(), Some(1));
    assert_eq!((stated(&file).rating, std::fs::read(src.join("photo.xmp")).unwrap()), (Some(5), sidecar));
}

#[test]
fn stopping_a_background_flush_keeps_the_rest_waiting() {
    let (_src, mut s, a, b) = pair("lazy-stop");
    turn_on(&mut s);
    edit(&mut s, a, |m| m.title = "A here".into());
    edit(&mut s, b, |m| m.title = "B here".into());
    let r = flush(&mut s, json!({"confirm": true, "background": true}));
    assert_eq!(r, json!({"started": true, "total": 2}));
    assert_eq!(s.activity.list()[0].kind, "embeddedWrite");
    let r = pump_to(&mut s, 1);
    assert_eq!(r, json!({"running": true, "done": 1, "total": 2}));
    s.embedded_stop();
    assert!(!s.embedded_job_running() && s.activity.list().is_empty());
    assert_eq!(s.embedded_pending(), (1, 1), "the file that was done is recorded");
    assert_ne!(status(&mut s, a).1, status(&mut s, b).1);
    settle(&mut s);
    assert_eq!(flush(&mut s, json!({"confirm": true}))["written"].as_u64(), Some(1));
}

#[test]
fn a_flush_refuses_parameters_it_has_no_use_for() {
    let (_src, file, mut s, id) = imported("lazy-hostile", Some(&packet(2, "Before")), None);
    turn_on(&mut s);
    edit(&mut s, id, |m| m.title = "After".into());
    let bytes = std::fs::read(&file).unwrap();
    for refused in [
        json!({"confirm": "yes"}),
        json!({"confirm": true, "overwrite": true}),
        json!({"confirm": true, "ids": [id.0]}),
        json!({"confirm": true, "scope": "all"}),
        json!({"confirm": true, "conflicts": "catalog"}),
        json!({"confirm": true, "background": 1}),
    ] {
        assert!(s.execute("library.writePendingMetadata", &refused).is_err(), "{refused}");
    }
    assert_eq!((s.embedded_pending(), std::fs::read(&file).unwrap()), ((1, 1), bytes));
    assert!(s.activity.list().is_empty());
}

/// A drive that never answers holds up neither the pump, nor stopping the job, nor the next one; what it says in the end
/// is of no use to anybody.
#[test]
fn a_file_that_hangs_holds_up_nothing_else() {
    let (_src, mut s, a, b) = pair("hang-read");
    s.execute("photo.checkEmbeddedMetadata", &json!({"scope": "all", "background": true})).unwrap();
    hang(&mut s, Stage::Read);
    for _ in 0..3 {
        let r = s.execute("photo.embeddedMetadataPump", &json!({"budgetMs": 5})).unwrap();
        assert_eq!(r, json!({"running": true, "done": 0, "total": 2}));
    }
    s.execute("activity.cancel", &json!({"all": true})).unwrap();
    let r = s.execute("photo.embeddedMetadataPump", &json!({"budgetMs": 0})).unwrap();
    assert_eq!((r["result"]["cancelled"].as_bool(), r["result"]["done"].as_u64()), (Some(true), Some(0)), "{r}");
    assert!(!s.embedded_wants_pump() && s.activity.list().is_empty());
    // another job starts beside the thread that hangs, and is dropped as easily
    s.execute("photo.checkEmbeddedMetadata", &json!({"scope": "all", "background": true})).unwrap();
    s.execute("photo.embeddedMetadataPump", &json!({"budgetMs": 0})).unwrap();
    until("both hang", || s.embedded_work_held() == 2);
    s.embedded_stop();
    assert!(!s.embedded_job_running() && s.activity.list().is_empty());
    s.hold_embedded_work(None);
    until("the threads go on", || s.embedded_work_held() == 0);
    assert_eq!(s.execute("photo.embeddedMetadataPump", &json!({})).unwrap(), json!({"running": false}));
    assert!([a, b].iter().all(|id| s.catalog.photo(*id).unwrap().embedded.is_none()), "nothing of it is recorded");
    let r = s.execute("photo.checkEmbeddedMetadata", &json!({"scope": "all"})).unwrap();
    assert_eq!(r["counts"]["inSync"].as_u64(), Some(2), "{r}");
}

/// A write that is given up while the new file is being made leaves the original as it is, also once the drive answers.
#[test]
fn a_write_that_was_given_up_does_not_come_later() {
    let (src, file, mut s, id) = imported("hang-write", Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    edit(&mut s, id, |m| m.title = "After".into());
    let bytes = std::fs::read(&file).unwrap();
    write(&mut s, json!({"confirm": true, "background": true}));
    hang(&mut s, Stage::Write);
    s.embedded_stop();
    assert!(!s.embedded_job_running() && s.activity.list().is_empty());
    s.hold_embedded_work(None);
    until("the new file is taken away", || listing(&src) == ["photo.jpg"]);
    assert_eq!(std::fs::read(&file).unwrap(), bytes);
    assert_eq!((status(&mut s, id), problem(&mut s, id)), (("catalogNewer".to_string(), true), None));
    assert_eq!(write_selected(&mut s)["written"].as_u64(), Some(1));
    assert_eq!(stated(&file).title.as_deref(), Some("After"));
}

/// A file that is being replaced when its library is closed: the next library, in which the same photo is the same file,
/// opens at once and hears nothing of it, and in the first one the next check finds both sides equal.
#[test]
fn an_answer_that_comes_late_is_not_taken_for_the_next_library() {
    let src = temp_dir("emb-late-src");
    let (lib, other) = (temp_dir("emb-late-lib"), temp_dir("emb-late-other"));
    let file = src.join("photo.jpg");
    jpeg(&file, Some(&packet(3, "Before")), None);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = only(&s);
    let ids = json!({"ids": [id.0]});
    s.execute("photo.checkEmbeddedMetadata", &ids).unwrap();
    edit(&mut s, id, |m| m.title = "After".into());
    write(&mut s, json!({"ids": [id.0], "confirm": true, "background": true}));
    hang(&mut s, Stage::Replace);
    s.close_library().unwrap();
    assert!(!s.embedded_job_running() && s.activity.list().iter().all(|row| row.kind != "embeddedWrite"));
    s.open_library(&other, false).unwrap();
    s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    assert_eq!(only(&s), id, "the same id in both");
    let before = s.catalog.photo(id).unwrap().clone();
    s.hold_embedded_work(None);
    // (the new file takes its place: there is no other beside it any more)
    until("the file is replaced", || listing(&src) == ["photo.jpg"]);
    assert_eq!(stated(&file).title.as_deref(), Some("After"));
    assert_eq!(s.execute("photo.embeddedMetadataPump", &json!({"budgetMs": 100})).unwrap(), json!({"running": false}));
    let now = s.catalog.photo(id).unwrap();
    assert!(now.embedded.is_none() && now.content_hash == before.content_hash && now.meta.title == "Before", "{now:?}");
    s.close_library().unwrap();

    s.open_library(&lib, false).unwrap();
    assert_eq!((title(&s, id).as_str(), status(&mut s, id)), ("After", ("catalogNewer".to_string(), true)));
    let r = s.execute("photo.checkEmbeddedMetadata", &ids).unwrap();
    assert_eq!((state(&r), r["pending"].as_u64()), ("inSync", Some(0)), "{r}");
    s.close_library().unwrap();
}

/// Work that was stopped can still be replacing a file: until it has, no other file is replaced, by a job or by a call that
/// waits for its files.
#[test]
fn no_two_files_are_replaced_at_once() {
    let (src, mut s, a, b) = pair("hang-gate");
    s.execute("photo.checkEmbeddedMetadata", &json!({"scope": "all"})).unwrap();
    edit(&mut s, a, |m| m.title = "A here".into());
    edit(&mut s, b, |m| m.title = "B here".into());
    write(&mut s, json!({"ids": [a.0], "confirm": true, "background": true}));
    hang(&mut s, Stage::Replace);
    s.embedded_stop();
    let e = s.execute("photo.writeMetadataToImageFiles", &json!({"ids": [b.0], "confirm": true})).unwrap_err().to_string();
    assert!(e.contains("still being written") && s.activity.list().is_empty(), "{e}");
    write(&mut s, json!({"ids": [b.0], "confirm": true, "background": true}));
    let began = Instant::now();
    while began.elapsed() < Duration::from_millis(200) {
        let r = s.execute("photo.embeddedMetadataPump", &json!({"budgetMs": 10})).unwrap();
        assert_eq!((r["running"].as_bool(), r["done"].as_u64()), (Some(true), Some(0)), "{r}");
        assert_eq!(s.embedded_work_held(), 1, "the second waits for its turn");
    }
    assert_eq!(stated(&src.join("b.jpg")).title.as_deref(), Some("B"));
    s.hold_embedded_work(None);
    let r = pump_out(&mut s);
    assert_eq!(r["result"]["written"].as_u64(), Some(1), "{r}");
    assert_eq!((stated(&src.join("a.jpg")).title.as_deref(), stated(&src.join("b.jpg")).title.as_deref()), (Some("A here"), Some("B here")));
    assert_eq!((status(&mut s, a).0.as_str(), status(&mut s, b).0.as_str()), ("inSync", "inSync"), "the first one's word is taken in when it comes");
    let r = s.execute("photo.checkEmbeddedMetadata", &json!({"scope": "all"})).unwrap();
    assert_eq!((r["counts"]["inSync"].as_u64(), r["pending"].as_u64()), (Some(2), Some(0)), "{r}");
}

/// A file that waited for its turn is compared again: the wait can be long, and another program can have edited it where
/// it is.
#[test]
fn a_file_edited_while_it_waits_for_its_turn_is_left_as_it_is() {
    let (src, mut s, a, b) = pair("hang-turn");
    s.execute("photo.checkEmbeddedMetadata", &json!({"scope": "all"})).unwrap();
    edit(&mut s, a, |m| m.title = "A here".into());
    edit(&mut s, b, |m| m.title = "B here".into());
    write(&mut s, json!({"ids": [a.0], "confirm": true, "background": true}));
    hang(&mut s, Stage::Replace);
    s.embedded_stop();
    write(&mut s, json!({"ids": [b.0], "confirm": true, "background": true}));
    s.execute("photo.embeddedMetadataPump", &json!({"budgetMs": 0})).unwrap();
    until("the second waits for its turn", || s.embedded_turns_queued() == 1);
    jpeg(&src.join("b.jpg"), Some(&packet(1, "There")), None);
    s.hold_embedded_work(None);
    let r = pump_out(&mut s);
    assert_eq!((r["result"]["written"].as_u64(), r["result"]["failed"].as_u64()), (Some(0), Some(1)), "{r}");
    assert_eq!(stated(&src.join("b.jpg")).title.as_deref(), Some("There"));
}

/// Stopping a job while a file is being replaced: what came of the file is recorded if the drive says so soon, and the job
/// ends without it if not.
#[test]
fn a_stopped_write_records_the_file_it_had_begun_to_replace() {
    for answers in [true, false] {
        let (src, mut s, a, b) = pair(&format!("hang-stop-{answers}"));
        s.execute("photo.checkEmbeddedMetadata", &json!({"scope": "all"})).unwrap();
        edit(&mut s, a, |m| m.title = "A here".into());
        edit(&mut s, b, |m| m.title = "B here".into());
        write(&mut s, json!({"ids": [a.0, b.0], "confirm": true, "background": true}));
        hang(&mut s, Stage::Replace);
        s.execute("activity.cancel", &json!({"all": true})).unwrap();
        // (the new file takes its place: there is no other beside it any more)
        let written = || listing(&src) == ["a.jpg", "b.jpg"];
        if answers {
            s.hold_embedded_work(None);
            until("the file is replaced", written);
        }
        let r = pump_out(&mut s);
        let n = u64::from(answers);
        assert_eq!((r["result"]["cancelled"].as_bool(), r["result"]["written"].as_u64()), (Some(true), Some(n)), "{r}");
        // (without an answer the job is over all the same, and the word on the file is still to be taken in)
        assert!(s.activity.list().is_empty());
        assert_eq!(s.embedded_wants_pump(), !answers);
        assert_eq!(status(&mut s, a), if answers { ("inSync".to_string(), false) } else { ("catalogNewer".to_string(), true) });
        s.hold_embedded_work(None);
        until("the file is replaced", written);
        let began = Instant::now();
        while s.embedded_wants_pump() {
            s.execute("photo.embeddedMetadataPump", &json!({"budgetMs": 10})).unwrap();
            assert!(began.elapsed() < T, "the word on the file was never taken in");
        }
        assert_eq!(status(&mut s, a), ("inSync".to_string(), false));
        let titles = ["a.jpg", "b.jpg"].map(|name| stated(&src.join(name)).title.unwrap());
        assert_eq!(titles, ["A here", "B"], "the next one is not begun");
    }
}

/// The catalog goes on while a file is written: the file is recorded as what it was given, so the edit made meanwhile is
/// the newer side, and no conflict.
#[test]
fn an_edit_made_while_its_file_is_written_waits_for_the_next_write() {
    let (_src, file, mut s, id) = imported("hang-edit", Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    edit(&mut s, id, |m| m.title = "After".into());
    write(&mut s, json!({"confirm": true, "background": true}));
    hang(&mut s, Stage::Replace);
    edit(&mut s, id, |m| m.title = "Later".into());
    s.hold_embedded_work(None);
    let r = pump_out(&mut s);
    assert_eq!((r["result"]["written"].as_u64(), r["result"]["pending"].as_u64()), (Some(1), Some(1)), "{r}");
    assert_eq!((stated(&file).title.as_deref(), title(&s, id).as_str()), (Some("After"), "Later"));
    assert_eq!(status(&mut s, id), ("catalogNewer".to_string(), true));
    let hash = lcc_preview::hash_bytes(&std::fs::read(&file).unwrap()).to_string();
    assert_eq!(s.catalog.photo(id).unwrap().content_hash.as_deref(), Some(hash.as_str()), "the catalog describes the file there is");
    assert_eq!(write_selected(&mut s)["written"].as_u64(), Some(1));
    assert_eq!(stated(&file).title.as_deref(), Some("Later"));
}

/// A photo changed while its file was read is compared as it is now; one that is not there any more is only counted.
#[test]
fn a_photo_changed_while_its_file_is_read_is_looked_at_again() {
    let (_src, _file, mut s, id) = imported("hang-again", Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    let start = json!({"ids": [id.0], "background": true});
    s.execute("photo.checkEmbeddedMetadata", &start).unwrap();
    hang(&mut s, Stage::Read);
    edit(&mut s, id, |m| m.title = "Here".into());
    s.hold_embedded_work(None);
    let r = pump_out(&mut s);
    assert_eq!(r["result"]["photos"], json!([{"id": id.0, "state": "catalogNewer", "changed": ["title"]}]), "{r}");

    s.execute("photo.checkEmbeddedMetadata", &start).unwrap();
    hang(&mut s, Stage::Read);
    let elsewhere = Source::File { path: "/somewhere/else.jpg".into() };
    s.commit("Relink", Op::Relink { id, file_name: "else.jpg".into(), source: elsewhere, format: None }).unwrap();
    let stamp = s.catalog.photo(id).unwrap().embedded.clone();
    s.hold_embedded_work(None);
    let r = pump_out(&mut s);
    assert!(r["result"]["photos"][0]["error"].as_str().is_some_and(|why| why.contains("moved or changed")), "{r}");
    assert_eq!(s.catalog.photo(id).unwrap().embedded, stamp, "what the old file says is not recorded for the new one");
}

/// A trash that moves files into `bin`.
fn trash_into(bin: &Path) -> crate::disk_delete::TrashFn {
    let bin = bin.to_path_buf();
    Arc::new(move |files: &[PathBuf]| {
        for file in files {
            std::fs::rename(file, bin.join(file.file_name().ok_or("no name")?)).map_err(|e| e.to_string())?;
        }
        Ok(())
    })
}

/// Renames the file of photo `id` to `moved.jpg`.
fn rename(s: &mut Session, id: PhotoId) -> crate::Result<Value> {
    s.execute("photo.rename", &json!({"ids": [id.0], "template": "moved"}))
}

/// A photo whose file is sent to the trash, or that leaves the catalog, right before its new file would take the old one's
/// place: nothing appears at the old name, and the file stays as it was. One that is renamed, or renamed back by an undo,
/// is written where it is then.
#[test]
fn a_file_the_app_moves_or_deletes_while_it_is_written_does_not_come_back() {
    type Act = fn(&mut Session, PhotoId);
    let nothing: Act = |_, _| {};
    let renamed: Act = |s, id| assert_eq!(rename(s, id).unwrap()["renamed"], 1);
    let undone: Act = |s, _| assert!(s.execute("edit.undo", &json!({})).is_ok());
    let deleted: Act = |s, id| assert_eq!(s.execute("photo.deleteFromDisk", &json!({"ids": [id.0], "confirm": true})).unwrap()["deleted"], 1);
    let removed: Act = |s, id| {
        let op = s.catalog.delete_photos_permanently_ops(&[id]);
        s.commit("Remove from Catalog", op).unwrap();
    };
    // (what happens before and during the write, the files there are then, and the one that is written)
    let cases: [(&str, Act, Act, &[&str], Option<&str>); 4] = [
        ("rename", nothing, renamed, &["b.jpg", "moved.jpg"], Some("moved.jpg")),
        ("undo", renamed, undone, &["a.jpg", "b.jpg"], Some("a.jpg")),
        ("delete", nothing, deleted, &["b.jpg"], None),
        ("remove", nothing, removed, &["a.jpg", "b.jpg"], None),
    ];
    for (what, before, meanwhile, left, written) in cases {
        let bin = temp_dir(&format!("emb-move-{what}-bin"));
        let (src, mut s, a, _) = pair(&format!("move-{what}"));
        s.trash = Some(trash_into(&bin));
        edit(&mut s, a, |m| m.title = "A here".into());
        before(&mut s, a);
        write(&mut s, json!({"ids": [a.0], "confirm": true, "overwrite": true, "background": true}));
        hang(&mut s, Stage::Write);
        meanwhile(&mut s, a);
        s.hold_embedded_work(None);
        let r = pump_out(&mut s);
        let n = u64::from(written.is_some());
        assert_eq!((r["result"]["written"].as_u64(), r["result"]["failed"].as_u64()), (Some(n), Some(1 - n)), "{what}: {r}");
        if written.is_none() {
            assert!(r["result"]["photos"][0]["error"].as_str().is_some_and(|why| why.contains("moved or changed")), "{what}: {r}");
        }
        assert_eq!(listing(&src), left, "{what}");
        for name in left {
            assert_eq!(stated(&src.join(name)).title.as_deref() == Some("A here"), written == Some(name), "{what}: {name}");
        }
    }
}

/// Another photo's file is renamed while one is written: the one in hand is looked at again, and written.
#[test]
fn a_write_goes_on_after_another_file_was_moved() {
    let (src, mut s, a, b) = pair("move-other");
    edit(&mut s, a, |m| m.title = "A here".into());
    write(&mut s, json!({"ids": [a.0], "confirm": true, "overwrite": true, "background": true}));
    hang(&mut s, Stage::Write);
    rename(&mut s, b).unwrap();
    s.hold_embedded_work(None);
    let r = pump_out(&mut s);
    assert_eq!((r["result"]["written"].as_u64(), r["result"]["failed"].as_u64()), (Some(1), Some(0)), "{r}");
    assert_eq!((listing(&src), stated(&src.join("a.jpg")).title.as_deref()), (vec!["a.jpg".to_string(), "moved.jpg".to_string()], Some("A here")));
}

/// A folder that is renamed, or renamed back by an undo, while a new file is being made for a photo in it: it stays where
/// it is until that file is gone, which would go along with it otherwise and be left there for good.
#[test]
fn a_folder_moves_only_without_the_new_file_of_a_write() {
    type Act = fn(&mut Session, &Path) -> crate::Result<Value>;
    let nothing: Act = |_, _| Ok(Value::Null);
    let renamed: Act = |s, trip| s.execute("folder.rename", &json!({"path": trip.to_string_lossy(), "name": "holiday"}));
    let undone: Act = |s, _| s.execute("edit.undo", &json!({}));
    let cases = [("rename", nothing, renamed, "trip", "holiday"), ("undo", renamed, undone, "holiday", "trip")];
    for (what, before, act, from, to) in cases {
        for stage in [Stage::Copy, Stage::Write] {
            let src = temp_dir(&format!("emb-folder-{what}-{stage:?}"));
            let (trip, from, to) = (src.join("trip"), src.join(from), src.join(to));
            std::fs::create_dir_all(&trip).unwrap();
            jpeg(&trip.join("a.jpg"), Some(&packet(1, "A")), None);
            let mut s = Session::new().with_fs();
            s.execute("library.import", &json!({"paths": [trip.to_string_lossy()]})).unwrap();
            let id = only(&s);
            edit(&mut s, id, |m| m.title = "A here".into());
            before(&mut s, &trip).unwrap();
            write(&mut s, json!({"ids": [id.0], "confirm": true, "overwrite": true, "background": true}));
            hang(&mut s, stage);
            assert_eq!(listing(&from).len(), 2, "{what}, {stage:?}: the new file is beside the old one");
            let e = act(&mut s, &trip).unwrap_err().to_string();
            assert!(e.contains("still being written"), "{what}, {stage:?}: {e}");
            assert!(from.is_dir() && !to.exists(), "{what}, {stage:?}");
            s.hold_embedded_work(None);
            let began = Instant::now();
            while let Err(e) = act(&mut s, &trip) {
                assert!(began.elapsed() < T, "{what}, {stage:?}: {e}");
            }
            assert!(!from.exists(), "{what}, {stage:?}");
            assert_eq!(listing(&to), ["a.jpg"], "{what}, {stage:?}");
            assert_eq!(stated(&to.join("a.jpg")).title.as_deref(), Some("A"), "{what}, {stage:?}");
            let r = pump_out(&mut s);
            // (and the photo is written where it is now)
            assert_eq!((r["result"]["written"].as_u64(), r["result"]["failed"].as_u64()), (Some(1), Some(0)), "{what}, {stage:?}: {r}");
            assert_eq!((listing(&to), stated(&to.join("a.jpg")).title), (vec!["a.jpg".to_string()], Some("A here".to_string())));
        }
    }
}

/// A write that is given up while the new file is being written goes no further than the piece in hand, and takes the file
/// away; whoever ends the app can wait for that, and does not wait for a drive that hangs.
#[test]
fn a_write_that_was_given_up_stops_part_way() {
    let (src, file, mut s, id) = imported("give-up-soon", Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    edit(&mut s, id, |m| m.title = "After".into());
    let bytes = std::fs::read(&file).unwrap();
    assert!(s.embedded_files_done(Duration::ZERO), "nothing is written");
    write(&mut s, json!({"confirm": true, "background": true}));
    hang(&mut s, Stage::Copy);
    assert!(!s.embedded_files_done(Duration::from_millis(20)) && !s.embedded_job_running());
    assert_eq!(listing(&src).len(), 2);
    // (work that went on to the end of the new file would be held there)
    s.hold_embedded_work(Some(Stage::Write));
    assert!(s.embedded_files_done(T));
    assert_eq!((listing(&src), s.embedded_work_held()), (vec!["photo.jpg".to_string()], 0));
    s.hold_embedded_work(None);
    assert_eq!(std::fs::read(&file).unwrap(), bytes);
    assert_eq!(status(&mut s, id), ("catalogNewer".to_string(), true));
}

/// A file that is already being replaced, by a job or by one that is gone, is not moved or deleted until that is done.
#[test]
fn a_file_being_replaced_is_moved_only_afterwards() {
    for dropped in [false, true] {
        let bin = temp_dir(&format!("emb-move-wait-{dropped}-bin"));
        let (src, mut s, a, _) = pair(&format!("move-wait-{dropped}"));
        s.trash = Some(trash_into(&bin));
        edit(&mut s, a, |m| m.title = "A here".into());
        write(&mut s, json!({"ids": [a.0], "confirm": true, "overwrite": true, "background": true}));
        hang(&mut s, Stage::Replace);
        if dropped {
            s.embedded_stop();
        }
        let refused = [rename(&mut s, a), s.execute("photo.deleteFromDisk", &json!({"ids": [a.0], "confirm": true}))];
        for r in refused {
            let e = r.unwrap_err().to_string();
            assert!(e.contains("still being written"), "{e}");
        }
        assert!(src.join("a.jpg").exists() && s.catalog.photo(a).is_some_and(|p| p.file_name == "a.jpg"));
        s.hold_embedded_work(None);
        if !dropped {
            assert_eq!(pump_out(&mut s)["result"]["written"].as_u64(), Some(1));
        }
        let began = Instant::now();
        while let Err(e) = rename(&mut s, a) {
            assert!(began.elapsed() < T, "{e}");
        }
        assert_eq!(listing(&src), ["b.jpg", "moved.jpg"]);
        assert_eq!(stated(&src.join("moved.jpg")).title.as_deref(), Some("A here"));
    }
}

/// While files go to the trash on a worker, as the app does it, no file is written: it could be one of them.
#[test]
fn no_file_is_written_while_files_go_to_the_trash() {
    use crate::activity::Cancel;
    use crate::disk_delete::{KIND, STILL_RUNNING, finish, prepare, trash_files};
    let bin = temp_dir("emb-trash-bin");
    let (src, mut s, a, b) = pair("trash");
    s.trash = Some(trash_into(&bin));
    edit(&mut s, a, |m| m.title = "A here".into());
    edit(&mut s, b, |m| m.title = "B here".into());
    write(&mut s, json!({"ids": [a.0, b.0], "confirm": true, "overwrite": true, "background": true}));
    hang(&mut s, Stage::Write);
    let job = prepare(&mut s, &json!({"ids": [a.0], "confirm": true})).unwrap();
    let going = s.activity.start(KIND, "Deleting from disk", Cancel::Yes);
    s.hold_embedded_work(None);
    until("the new file is taken away", || listing(&src) == ["a.jpg", "b.jpg"]);
    let waits = |s: &mut Session| {
        for _ in 0..5 {
            let r = s.execute("photo.embeddedMetadataPump", &json!({"budgetMs": 50})).unwrap();
            assert_eq!(r, json!({"running": true, "done": 0, "total": 2}));
        }
    };
    waits(&mut s);
    assert_eq!(stated(&src.join("a.jpg")).title.as_deref(), Some("A"));
    let out = trash_files(job, &going.handle());
    waits(&mut s);
    assert_eq!(listing(&src), ["b.jpg"]);
    s.execute_fn("photo.deleteFromDisk", |s| finish(s, out)).unwrap();
    drop(going);
    let r = pump_out(&mut s);
    assert_eq!((r["result"]["written"].as_u64(), r["result"]["failed"].as_u64()), (Some(1), Some(1)), "{r}");
    assert_eq!((listing(&src), stated(&src.join("b.jpg")).title.as_deref()), (vec!["b.jpg".to_string()], Some("B here")));

    // a call that waits for its files is refused, and one that reads them is not
    let going = s.activity.start(KIND, "Deleting from disk", Cancel::Yes);
    let e = s.execute("photo.writeMetadataToImageFiles", &json!({"ids": [b.0], "confirm": true})).unwrap_err().to_string();
    assert!(e.contains(STILL_RUNNING), "{e}");
    assert_eq!(s.execute("photo.checkEmbeddedMetadata", &json!({"ids": [b.0]})).unwrap()["counts"]["inSync"].as_u64(), Some(1));
    drop(going);
}

/// Another program moves the file after it was compared, and may put another in its place: neither is written over.
#[test]
fn a_file_moved_behind_the_apps_back_does_not_come_back() {
    for taken in [false, true] {
        let (src, file, mut s, id) = imported(&format!("move-outside-{taken}"), Some(&packet(2, "Before")), None);
        assert_eq!(state(&check(&mut s)), "inSync");
        edit(&mut s, id, |m| m.title = "After".into());
        write(&mut s, json!({"confirm": true, "background": true}));
        hang(&mut s, Stage::Write);
        std::fs::rename(&file, src.join("moved.jpg")).unwrap();
        if taken {
            jpeg(&file, Some(&packet(2, "There")), None);
        }
        s.hold_embedded_work(None);
        let r = pump_out(&mut s);
        assert_eq!((r["result"]["written"].as_u64(), r["result"]["failed"].as_u64()), (Some(0), Some(1)), "{r}");
        assert_eq!(stated(&src.join("moved.jpg")).title.as_deref(), Some("Before"));
        if taken {
            assert_eq!((listing(&src).len(), stated(&file).title.as_deref()), (2, Some("There")));
        } else {
            assert_eq!(listing(&src), ["moved.jpg"]);
        }
    }
}

/// The label names a file's work takes along mean what they do in the catalog.
#[test]
fn label_names_taken_along_mean_the_same() {
    let mut s = Session::new();
    s.commit("Name", Op::SetLabelName { label: ColorLabel::Red, name: Some("À revoir".into()) }).unwrap();
    let names = s.catalog.label_names();
    for label in [ColorLabel::Red, ColorLabel::Blue] {
        assert_eq!(names.name(label), s.catalog.label_name(label));
    }
    for name in ["À revoir", " à REVOIR ", "red", "Blue", "Lila", "Approved", ""] {
        assert_eq!(names.label(name), s.catalog.label_from_file(name), "{name}");
    }
    assert_eq!((names.name(ColorLabel::Red).as_str(), names.label("à revoir")), ("À revoir", Some(ColorLabel::Red)));
}

/// Each number of a result comes with the photos behind it, for a call that asks for them.
#[test]
fn a_result_names_the_photos_behind_its_numbers() {
    let (src, mut s, a, b) = pair("groups");
    let r = s.execute("photo.checkEmbeddedMetadata", &json!({"scope": "all"})).unwrap();
    assert!(r.get("groups").is_none(), "not asked for: {r}");
    edit(&mut s, a, |m| m.title = "A here".into());
    std::fs::remove_file(src.join("b.jpg")).unwrap();
    let r = s.execute("photo.checkEmbeddedMetadata", &json!({"scope": "all", "groups": true})).unwrap();
    let groups = &r["groups"];
    assert_eq!((&groups["catalogNewer"], &groups["missing"], &groups["pending"]), (&json!([a.0]), &json!([b.0]), &json!([a.0])), "{r}");
    for (state, n) in r["counts"].as_object().unwrap() {
        assert_eq!(groups[state].as_array().map(|ids| ids.len() as u64), n.as_u64(), "{state}: {r}");
    }
    let r = write(&mut s, json!({"ids": [a.0, b.0], "confirm": true, "groups": true}));
    assert_eq!((r["written"].as_u64(), r["failed"].as_u64(), r["pending"].as_u64()), (Some(1), Some(1), Some(0)), "{r}");
    assert_eq!((&r["groups"]["failed"], &r["groups"]["pending"]), (&json!([b.0]), &json!([])), "{r}");
}

/// Photos named by id are shown, all of them and no others, whatever source and filter are open.
#[test]
fn the_filter_command_shows_the_photos_a_call_names() {
    let (_src, mut s, a, b) = pair("show-named");
    let show = |s: &mut Session, p: Value| {
        let r = s.execute("library.filterEmbeddedMetadata", &p).unwrap();
        (r["photos"].as_u64(), s.visible_cloned())
    };
    // both were never checked, so both are `unknown`
    assert_eq!(shown(&mut s, "unknown"), Some(2));
    assert_eq!(show(&mut s, json!({"ids": [a.0, a.0, 424_242]})), (Some(1), vec![a]));
    assert_eq!(show(&mut s, json!({"ids": [a.0, b.0], "state": "inSync"})), (Some(0), Vec::new()));
    assert_eq!(show(&mut s, json!({"ids": []})), (Some(0), Vec::new()), "no photo shows none, not all");
    // a filter that hides the photo goes
    s.filter = lcc_catalog::Filter { rating: 5, ..Default::default() };
    assert!(s.visible_cloned().is_empty(), "both have one star");
    assert_eq!(show(&mut s, json!({"ids": [a.0]})), (Some(1), vec![a]));
    // a source that has the photo stays open, and one that has not is left
    let album = s.execute("album.create", &json!({"name": "B"})).unwrap()["id"].as_u64().unwrap();
    s.execute("album.addPhotos", &json!({"id": album, "ids": [b.0]})).unwrap();
    let source = json!({"kind": "album", "id": album});
    s.execute("library.source", &source).unwrap();
    let open = s.source;
    assert_eq!((show(&mut s, json!({"ids": [b.0]})), s.source), ((Some(1), vec![b]), open));
    assert_eq!(show(&mut s, json!({"ids": [a.0]})), (Some(1), vec![a]));
    assert_eq!(s.source, crate::LibrarySource::All);
    s.execute("library.sourceBack", &json!({})).unwrap();
    assert_eq!(s.source, open, "Go Back leads to the source that was left");
}

/// What is selected is among the photos shown: the next rating or delete reaches no photo that was not counted.
#[test]
fn showing_named_photos_leaves_no_other_selected() {
    let (_src, mut s, a, b) = pair("show-selected");
    s.execute("library.source", &json!({"kind": "all"})).unwrap();
    let all = s.visible_cloned();
    assert_eq!(all.len(), 2);
    // from an empty source to All Photos, whose first photo is not the one shown
    s.execute("library.source", &json!({"kind": "quickCollection"})).unwrap();
    assert_eq!((s.visible_cloned(), s.active()), (Vec::new(), None));
    s.execute("library.filterEmbeddedMetadata", &json!({"ids": [all[1].0]})).unwrap();
    assert_eq!((s.visible_cloned(), s.selected(), s.active()), (vec![all[1]], vec![all[1]], Some(all[1])));
    // of several selected photos the one that is shown stays, whichever was active
    for shown in [a, b] {
        s.filter = lcc_catalog::Filter::default();
        s.execute("library.select", &json!({"ids": [a.0, b.0]})).unwrap();
        s.execute("library.filterEmbeddedMetadata", &json!({"ids": [shown.0]})).unwrap();
        assert_eq!((s.visible_cloned(), s.selected(), s.active()), (vec![shown], vec![shown], Some(shown)));
    }
    s.execute("library.filterEmbeddedMetadata", &json!({"ids": []})).unwrap();
    assert!(s.visible_cloned().is_empty() && s.selected().is_empty() && s.active().is_none());
}

/// The catalog as a whole is what All Photos shows: a photo in Recently Deleted is not counted, as no Show could lead to it.
#[test]
fn a_deleted_photo_is_not_counted_with_the_whole_catalog() {
    let (_src, mut s, a, b) = pair("all-deleted");
    s.execute("photo.delete", &json!({"ids": [a.0]})).unwrap();
    let r = s.execute("photo.checkEmbeddedMetadata", &json!({"scope": "all"})).unwrap();
    assert_eq!((&r["ids"], r["counts"]["unsupported"].as_u64()), (&json!([b.0]), Some(0)), "{r}");
    let r = s.execute("photo.checkEmbeddedMetadata", &json!({"ids": [a.0]})).unwrap();
    assert_eq!(r["photos"][0]["why"], "deleted", "named by id it is: {r}");
}

/// Writing when quitting can't be turned on where no quit could do it. The rest of the feature stays on Android.
#[test]
fn the_quit_option_is_refused_where_no_quit_could_write() {
    use crate::embedded_sync::Host;
    const TOGGLE: &str = "library.toggleWriteMetadataOnClose";
    const PREFS: &str = "library.embeddedMetadataPreferences";
    assert_eq!(Session::new().host, Host::Desktop);
    for host in [Host::Web, Host::Android] {
        let mut s = Session::new().with_fs();
        s.host = host;
        assert!(s.execute(TOGGLE, &json!({})).is_err(), "{host:?}");
        assert!(s.execute(PREFS, &json!({"writeOnClose": true, "gps": true})).is_err(), "{host:?}");
        assert!(!s.embedded.write_on_close && !s.embedded.gps, "{host:?}: a refused call changes nothing");
        // a library that came with it on can have it turned off, and the categories can be chosen
        s.embedded.write_on_close = true;
        assert_eq!(s.execute(PREFS, &json!({"gps": true})).unwrap()["gps"], true, "{host:?}");
        assert_eq!(s.execute(PREFS, &json!({"writeOnClose": false})).unwrap()["writeOnClose"], false, "{host:?}");
        assert_eq!(s.execute("library.writePendingMetadata", &json!({})).is_ok(), host == Host::Android, "{host:?}");
    }
}

/// Android has no quit that could write, so it does not offer the option: edits to photos that were never checked wait
/// for Write Pending Metadata Now all the same. The web has no files, and notes nothing.
#[test]
fn edits_of_unchecked_photos_wait_where_no_quit_could_write() {
    use crate::embedded_sync::Host;
    let (src, file, mut s, id) = imported("android", Some(&packet(2, "Before")), None);
    s.host = Host::Web;
    assert!(!s.embedded_wants_pump());
    s.host = Host::Android;
    assert!(s.embedded_wants_pump() && !s.embedded.write_on_close);
    settle(&mut s);
    assert_eq!(s.embedded_pending(), (0, 0));
    edit(&mut s, id, |m| m.title = "After".into());
    assert_eq!(s.embedded_pending(), (1, 1));
    let r = flush(&mut s, json!({"confirm": true}));
    assert_eq!((r["written"].as_u64(), s.embedded_pending()), (Some(1), (0, 0)), "{r}");
    assert_eq!(stated(&file).title.as_deref(), Some("After"));
    // what an import adds waits at once
    let late = src.join("late.jpg");
    jpeg(&late, Some(&packet(1, "Late")), None);
    s.execute("library.import", &json!({"paths": [late.to_string_lossy()], "keywords": ["Harbour"]})).unwrap();
    assert_eq!(s.embedded_pending(), (1, 1));
}

/// A library on disk with `a.jpg` ("A") and `b.jpg` ("B") from a folder of their own, both checked and then edited in the
/// catalog: the folder, the library's folder, the session, the photos.
fn waiting_pair(tag: &str) -> (lcc_testkit::TempDir, lcc_testkit::TempDir, Session, PhotoId, PhotoId) {
    let (src, lib) = (temp_dir(&format!("emb-{tag}-src")), temp_dir(&format!("emb-{tag}-lib")));
    jpeg(&src.join("a.jpg"), Some(&packet(1, "A")), None);
    jpeg(&src.join("b.jpg"), Some(&packet(1, "B")), None);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = |name: &str| s.catalog.photos().find(|p| p.file_name == name).unwrap().id;
    let (a, b) = (id("a.jpg"), id("b.jpg"));
    s.execute("photo.checkEmbeddedMetadata", &json!({"scope": "all"})).unwrap();
    edit(&mut s, a, |m| m.title = "A here".into());
    edit(&mut s, b, |m| m.title = "B here".into());
    s.execute("library.select", &json!({"ids": [a.0]})).unwrap();
    (src, lib, s, a, b)
}

/// The content hash of the file at `path`.
fn content_hash(path: &Path) -> String {
    lcc_preview::hash_bytes(&std::fs::read(path).unwrap()).to_string()
}

/// The catalog describes the file at `path` as photo `id`'s, and the two sides agree.
fn recorded(s: &mut Session, id: PhotoId, path: &Path) -> bool {
    s.catalog.photo(id).unwrap().content_hash.as_deref() == Some(content_hash(path).as_str()) && status(s, id).0 == "inSync"
}

/// Each file's record is in the library's log before the next file is replaced: a command, or an app, that is cut off
/// keeps what it had done.
#[test]
fn a_written_files_record_is_saved_before_the_next_file_is_replaced() {
    for durable in [true, false] {
        let (src, lib, mut s, a, b) = waiting_pair(&format!("saved-each-{durable}"));
        s.wait_for_catalog_log = durable;
        let (first, log) = (src.join("a.jpg"), lib.join("catalog.log"));
        let seen = std::rc::Rc::new(std::cell::Cell::new(false));
        let r = {
            let seen = std::rc::Rc::clone(&seen);
            let _look = Meanwhile::new(move |path| {
                if path.file_name().is_some_and(|name| name == "b.jpg") {
                    seen.set(String::from_utf8_lossy(&std::fs::read(&log).unwrap()).contains(&content_hash(&first)));
                }
            });
            write(&mut s, json!({"ids": [a.0, b.0], "confirm": true}))
        };
        assert_eq!(r["written"].as_u64(), Some(2), "{r}");
        assert!(seen.get(), "durable {durable}: the first file's record was not in the log yet");
        s.close_library().unwrap();
    }
}

/// As in the app, where a command does not wait for the catalog log: the next file is replaced only once the record of
/// the one before is on disk, and not at all when that cannot be saved.
#[test]
fn the_next_file_waits_for_the_record_of_the_one_before() {
    for saves in [true, false] {
        let (src, lib, mut s, a, b) = waiting_pair(&format!("waits-{saves}"));
        s.wait_for_catalog_log = false;
        // (nothing of the setup is still on its way to the log: the faults below are for the records of the files)
        s.flush_catalog().unwrap();
        let titles = || ["a.jpg", "b.jpg"].map(|name| stated(&src.join(name)).title.unwrap());
        let full = (!saves).then(|| lcc_catalog::fail_log_writes_under(&lib));
        if !saves {
            // neither the log nor a snapshot takes the record
            for _ in 0..1000 {
                lcc_catalog::fault::arm_point("checkpoint.begin", 0, lcc_catalog::fault::Action::Full);
            }
        }
        let held = lcc_catalog::hold_log_writes_under(&lib);
        s.execute("photo.writeMetadataToImageFiles", &json!({"ids": [a.0, b.0], "confirm": true, "background": true})).unwrap();
        // pumped until the job is over, or has had long enough to go on to the second file
        for _ in 0..100 {
            if s.execute("photo.embeddedMetadataPump", &json!({"budgetMs": 20})).unwrap()["running"] == false {
                break;
            }
        }
        assert_eq!(titles(), ["A here", "B"], "saves {saves}: replaced before the first file's record was on disk");
        drop(held);
        let r = pump_out(&mut s)["result"].clone();
        if saves {
            assert_eq!(r["written"].as_u64(), Some(2), "{r}");
            assert_eq!(titles(), ["A here", "B here"]);
        } else {
            assert_eq!(r["written"].as_u64(), Some(1), "{r}");
            assert!(r["photos"][0]["why"].as_str().is_some_and(|why| why.starts_with(crate::embedded_sync::reasons::NOT_RECORDED)), "{r}");
            assert_eq!(r["photos"][1]["error"].as_str(), Some(crate::embedded_sync::reasons::CATALOG_UNSAVED), "{r}");
            assert_eq!(titles(), ["A here", "B"]);
        }
        lcc_catalog::fault::disarm_points();
        drop(full);
        s.close_library().unwrap();
        s.open_library(&lib, false).unwrap();
        assert!(recorded(&mut s, a, &src.join("a.jpg")), "saves {saves}");
        s.close_library().unwrap();
    }
}

/// A job started while a stopped one's file is still being replaced replaces nothing before the record of that file is
/// saved, and nothing when it cannot be.
#[test]
fn a_new_job_waits_for_the_record_of_a_stopped_ones_file() {
    let (src, lib, mut s, a, b) = waiting_pair("stopped-unsaved");
    s.flush_catalog().unwrap();
    let write = |s: &mut Session, id: PhotoId| {
        s.execute("photo.writeMetadataToImageFiles", &json!({"ids": [id.0], "confirm": true, "background": true})).unwrap();
    };
    write(&mut s, a);
    hang(&mut s, Stage::Replace);
    s.embedded_stop();
    write(&mut s, b);
    let full = lcc_catalog::fail_log_writes_under(&lib);
    for _ in 0..1000 {
        lcc_catalog::fault::arm_point("checkpoint.begin", 0, lcc_catalog::fault::Action::Full);
    }
    // (the second job has its turn before the drive answers)
    s.execute("photo.embeddedMetadataPump", &json!({"budgetMs": 0})).unwrap();
    s.hold_embedded_work(None);
    let began = Instant::now();
    let r = loop {
        // (the pump may say that the catalog is not saved: it is asked again, as the app does)
        if let Ok(r) = s.execute("photo.embeddedMetadataPump", &json!({"budgetMs": 20}))
            && r["running"] == false
        {
            break r;
        }
        assert!(began.elapsed() < T, "the job did not end");
    };
    let titles = || ["a.jpg", "b.jpg"].map(|name| stated(&src.join(name)).title.unwrap());
    assert_eq!(titles(), ["A here", "B"], "{r}");
    lcc_catalog::fault::disarm_points();
    drop(full);
    s.close_library().unwrap();
}

/// When the catalog cannot save the record of a file that was replaced, no other file is replaced.
#[test]
fn nothing_more_is_written_once_a_record_cannot_be_saved() {
    let (src, lib, mut s, a, b) = waiting_pair("unsaved");
    // (nothing of the setup is still on its way to the log: the faults below are for the records of the files)
    s.flush_catalog().unwrap();
    let e = {
        let _full = lcc_catalog::fail_log_writes_under(&lib);
        // (a snapshot would save what the log did not take)
        for _ in 0..1000 {
            lcc_catalog::fault::arm_point("checkpoint.begin", 0, lcc_catalog::fault::Action::Full);
        }
        s.execute("photo.writeMetadataToImageFiles", &json!({"ids": [a.0, b.0], "confirm": true})).unwrap_err()
    };
    lcc_catalog::fault::disarm_points();
    assert!(matches!(e, crate::EngineError::NotSaved(_) | crate::EngineError::DiskFull(_)), "{e}");
    let titles = || ["a.jpg", "b.jpg"].map(|name| stated(&src.join(name)).title.unwrap());
    assert_eq!(titles(), ["A here", "B"]);
    // with room again the record is saved, and the rest can be written
    assert_eq!(write(&mut s, json!({"ids": [a.0, b.0], "confirm": true}))["written"].as_u64(), Some(1));
    assert_eq!(titles(), ["A here", "B here"]);
    s.close_library().unwrap();
    s.open_library(&lib, false).unwrap();
    assert!(recorded(&mut s, a, &src.join("a.jpg")) && recorded(&mut s, b, &src.join("b.jpg")));
    s.close_library().unwrap();
}

/// While the catalog is known not to be saved, not even the first file is replaced.
#[test]
fn nothing_is_written_while_the_catalog_cannot_be_saved() {
    let (src, lib, mut s, a, b) = waiting_pair("unsaved-already");
    s.flush_catalog().unwrap();
    let titles = || ["a.jpg", "b.jpg"].map(|name| stated(&src.join(name)).title.unwrap());
    {
        let _full = lcc_catalog::fail_log_writes_under(&lib);
        for _ in 0..1000 {
            lcc_catalog::fault::arm_point("checkpoint.begin", 0, lcc_catalog::fault::Action::Full);
        }
        assert!(s.execute("photo.rate", &json!({"ids": [a.0], "rating": 5})).is_err());
        assert!(s.unsaved().is_some(), "the catalog is known not to be saved");
        let r = s.execute("photo.writeMetadataToImageFiles", &json!({"ids": [a.0, b.0], "confirm": true}));
        assert_eq!(titles(), ["A", "B"], "{r:?}");
    }
    lcc_catalog::fault::disarm_points();
    assert_eq!(write(&mut s, json!({"ids": [a.0, b.0], "confirm": true}))["written"].as_u64(), Some(2));
    assert_eq!(titles(), ["A here", "B here"]);
    s.close_library().unwrap();
}

/// A file that was replaced while nothing took in the word on it is recorded when the library closes, also when the job
/// was stopped first (Quit Without Writing).
#[test]
fn closing_the_library_records_a_file_that_was_replaced() {
    for stopped in [false, true] {
        let (src, lib, mut s, a, b) = waiting_pair(&format!("close-records-{stopped}"));
        write(&mut s, json!({"ids": [a.0, b.0], "confirm": true, "background": true}));
        hang(&mut s, Stage::Replace);
        if stopped {
            s.embedded_stop();
        }
        s.hold_embedded_work(None);
        until("the file is replaced", || stated(&src.join("a.jpg")).title.as_deref() == Some("A here"));
        s.close_library().unwrap();
        s.open_library(&lib, false).unwrap();
        assert!(recorded(&mut s, a, &src.join("a.jpg")), "stopped {stopped}");
        assert_eq!((stated(&src.join("b.jpg")).title.as_deref(), status(&mut s, b)), (Some("B"), ("catalogNewer".to_string(), true)));
        s.close_library().unwrap();
    }
}

/// A stopped job's file that the drive is slow with is recorded when the drive answers: by the pump, or as the app ends.
#[test]
fn a_stopped_jobs_file_is_recorded_when_the_drive_answers() {
    for ending in [false, true] {
        let (src, mut s, a, _) = pair(&format!("late-word-{ending}"));
        s.execute("photo.checkEmbeddedMetadata", &json!({"scope": "all"})).unwrap();
        edit(&mut s, a, |m| m.title = "A here".into());
        write(&mut s, json!({"ids": [a.0], "confirm": true, "background": true}));
        hang(&mut s, Stage::Replace);
        s.embedded_stop();
        assert!(!s.embedded_job_running() && s.embedded_wants_pump() && s.activity.list().is_empty());
        let r = s.execute("photo.embeddedMetadataPump", &json!({})).unwrap();
        assert_eq!(r, json!({"running": false, "waiting": true}));
        s.hold_embedded_work(None);
        if ending {
            assert!(s.embedded_files_done(T));
        } else {
            let began = Instant::now();
            while s.embedded_wants_pump() {
                s.execute("photo.embeddedMetadataPump", &json!({})).unwrap();
                assert!(began.elapsed() < T);
            }
        }
        assert!(recorded(&mut s, a, &src.join("a.jpg")), "ending {ending}");
    }
}

/// A file that was replaced is recorded before it is renamed, and the job says that it was written.
#[test]
fn a_file_renamed_right_after_it_was_replaced_keeps_its_record() {
    let (src, mut s, a, _) = pair("rename-after");
    s.execute("photo.checkEmbeddedMetadata", &json!({"scope": "all"})).unwrap();
    edit(&mut s, a, |m| m.title = "A here".into());
    write(&mut s, json!({"ids": [a.0], "confirm": true, "background": true}));
    hang(&mut s, Stage::Replace);
    s.hold_embedded_work(None);
    until("the file is replaced", || stated(&src.join("a.jpg")).title.as_deref() == Some("A here"));
    assert_eq!(rename(&mut s, a).unwrap()["renamed"], 1);
    let r = pump_out(&mut s);
    assert_eq!((r["result"]["written"].as_u64(), r["result"]["failed"].as_u64()), (Some(1), Some(0)), "{r}");
    assert!(recorded(&mut s, a, &src.join("moved.jpg")));
}

/// A photo whose file is renamed before its turn came is written under its new name.
#[test]
fn a_file_renamed_before_its_turn_is_written_under_its_new_name() {
    let (src, mut s, a, b) = pair("rename-before-turn");
    edit(&mut s, a, |m| m.title = "A here".into());
    edit(&mut s, b, |m| m.title = "B here".into());
    write(&mut s, json!({"ids": [a.0, b.0], "confirm": true, "overwrite": true, "background": true}));
    hang(&mut s, Stage::Write);
    rename(&mut s, b).unwrap();
    s.hold_embedded_work(None);
    let r = pump_out(&mut s);
    assert_eq!((r["result"]["written"].as_u64(), r["result"]["failed"].as_u64()), (Some(2), Some(0)), "{r}");
    assert_eq!(listing(&src), ["a.jpg", "moved.jpg"]);
    assert_eq!(stated(&src.join("moved.jpg")).title.as_deref(), Some("B here"));
    assert!(recorded(&mut s, b, &src.join("moved.jpg")));
}

/// A library photo of `photo.jpg` titled "Old", into which "New" was then written: the folder, the session, the photo, and
/// the file's bytes as they were before the write (a card's copy, a backup).
fn written_once(tag: &str) -> (lcc_testkit::TempDir, Session, PhotoId, Vec<u8>) {
    let (src, file, mut s, id) = imported(tag, Some(&packet(1, "Old")), None);
    let original = std::fs::read(&file).unwrap();
    assert_eq!(state(&check(&mut s)), "inSync");
    edit(&mut s, id, |m| m.title = "New, and longer than it was".into());
    assert_eq!(write_selected(&mut s)["written"].as_u64(), Some(1));
    (src, s, id, original)
}

fn bytes_hash(bytes: &[u8]) -> String {
    lcc_preview::hash_bytes(bytes).to_string()
}

fn path_of(s: &Session, id: PhotoId) -> PathBuf {
    PathBuf::from(crate::sidecar::file_path(s.catalog.photo(id).unwrap()).unwrap())
}

/// Takes the values of the file into the catalog wherever the file counts as the newer side, and says what the title is then.
fn title_after_a_sync(s: &mut Session, id: PhotoId) -> String {
    s.execute("photo.syncMetadataWithImageFiles", &json!({"ids": [id.0], "confirm": true, "conflicts": "catalog"})).unwrap();
    title(s, id)
}

/// What a record holds of a file that states the title `title`.
fn title_print(title: &str) -> Option<u64> {
    lcc_catalog::EmbeddedSnapshot { title: title.into(), ..Default::default() }.canonical().prints().get(TITLE).copied()
}

/// The record of photo `id` still has the catalog's half it had `before`, and for its file's title the one the file from
/// before the write states.
fn assert_holds_the_older_title(s: &Session, id: PhotoId, before: &lcc_catalog::Photo) {
    let (now, before) = (s.catalog.photo(id).unwrap().embedded.clone().unwrap(), before.embedded.clone().unwrap());
    assert_eq!((now.catalog, now.file.get(TITLE).copied()), (before.catalog, title_print("Old")));
}

/// A photo pointed at its file as it was before the app wrote into it does not take that file's values for newer ones.
/// Undo brings the record back.
#[test]
fn a_photo_located_at_its_file_from_before_a_write_does_not_take_its_values_for_newer() {
    let (src, mut s, id, original) = written_once("relink-earlier");
    let there = src.join("there.jpg");
    std::fs::write(&there, &original).unwrap();
    std::fs::remove_file(src.join("photo.jpg")).unwrap();
    let before = s.catalog.photo(id).unwrap().clone();
    crate::cmd::missing::FILES_HASHED.with(|n| n.set(0));
    s.execute("photo.relink", &json!({"id": id.0, "path": there.to_string_lossy()})).unwrap();
    // (what Locate reads of the file in any case serves)
    assert_eq!(crate::cmd::missing::FILES_HASHED.with(std::cell::Cell::get), 0);
    assert_holds_the_older_title(&s, id, &before);
    assert_ne!(state(&check(&mut s)), "fileNewer");
    // the photo has the content it had before the write again
    assert_eq!(s.catalog.photo(id).unwrap().content_hash, Some(bytes_hash(&original)));
    assert_eq!(s.catalog.photo(id).unwrap().file_size, original.len() as u64);
    assert_eq!(title_after_a_sync(&mut s, id), "New, and longer than it was");
    while path_of(&s, id) != src.join("photo.jpg") {
        s.execute("edit.undo", &json!({})).unwrap();
    }
    let now = s.catalog.photo(id).unwrap();
    assert_eq!((&now.content_hash, &now.embedded), (&before.content_hash, &before.embedded));
}

/// The same file found in another place keeps the record of how it stands, whether it is located or found.
#[test]
fn a_photo_located_at_the_same_file_keeps_its_record() {
    for find in [false, true] {
        let (src, mut s, id, _) = written_once(&format!("relink-same-{find}"));
        let before = s.catalog.photo(id).unwrap().clone();
        let there = src.join("moved");
        std::fs::create_dir_all(&there).unwrap();
        std::fs::rename(src.join("photo.jpg"), there.join("photo.jpg")).unwrap();
        if find {
            s.execute("library.findMissing", &json!({"folder": there.to_string_lossy()})).unwrap();
        } else {
            s.execute("photo.relink", &json!({"id": id.0, "path": there.join("photo.jpg").to_string_lossy()})).unwrap();
        }
        assert_eq!(path_of(&s, id), there.join("photo.jpg"), "find {find}");
        assert_eq!(s.catalog.photo(id).unwrap().embedded, before.embedded, "find {find}");
        assert_eq!(status(&mut s, id), ("inSync".to_string(), false), "find {find}");
    }
}

/// Find Missing Photos knows a file as it was before the app wrote into it, under the same name or another, and takes the
/// file as it is now where both are there.
#[test]
fn a_missing_photo_is_found_by_its_file_from_before_the_write() {
    for (name, both) in [("photo.jpg", false), ("renamed.jpg", false), ("renamed.jpg", true)] {
        let tag = format!("find-earlier-{}-{both}", name.trim_end_matches(".jpg"));
        let (src, mut s, id, original) = written_once(&tag);
        let there = temp_dir(&format!("emb-{tag}-there"));
        std::fs::write(there.join(name), &original).unwrap();
        if both {
            std::fs::copy(src.join("photo.jpg"), there.join("written.jpg")).unwrap();
        }
        std::fs::remove_file(src.join("photo.jpg")).unwrap();
        let r = s.execute("library.findMissing", &json!({"folder": there.to_string_lossy()})).unwrap();
        let expected = if both { "written.jpg" } else { name };
        assert_eq!(r["found"].as_array().map(Vec::len), Some(1), "{name}, both {both}: {r}");
        assert_eq!(path_of(&s, id), there.join(expected), "{name}, both {both}: {r}");
        if !both {
            let p = s.catalog.photo(id).unwrap();
            assert_eq!(p.content_hash.clone(), Some(bytes_hash(&original)), "{name}");
            assert_eq!(p.embedded.as_ref().map(|stamp| stamp.file.get(TITLE).copied()), Some(title_print("Old")), "{name}");
            assert_eq!(title_after_a_sync(&mut s, id), "New, and longer than it was", "{name}");
        }
    }
}

/// A file that is one photo's as it is now goes to that photo, not to an earlier one it was only the file of before a write.
#[test]
fn a_found_file_goes_first_to_the_photo_whose_content_it_has_now() {
    let (src, mut s, written, original) = written_once("find-order");
    let card = temp_dir("emb-find-order-card");
    std::fs::write(card.join("card.jpg"), &original).unwrap();
    let r = s.execute("library.import", &json!({"paths": [card.join("card.jpg").to_string_lossy()], "importDuplicates": true})).unwrap();
    let twin = PhotoId(r["imported"][0].as_u64().unwrap());
    assert!(twin.0 > written.0);
    let there = temp_dir("emb-find-order-there");
    std::fs::write(there.join("renamed.jpg"), &original).unwrap();
    std::fs::remove_file(src.join("photo.jpg")).unwrap();
    std::fs::remove_file(card.join("card.jpg")).unwrap();
    let r = s.execute("library.findMissing", &json!({"folder": there.to_string_lossy()})).unwrap();
    assert_eq!(path_of(&s, twin), there.join("renamed.jpg"), "{r}");
    assert_eq!(path_of(&s, written), src.join("photo.jpg"), "{r}");
    assert_eq!(r["missing"].as_u64(), Some(1), "{r}");
}

/// Synchronize Folder takes a file from before the app wrote into it for the photo's file, and does not remove the photo.
#[test]
fn synchronize_relinks_a_photo_to_its_file_from_before_the_write() {
    let (src, mut s, id, original) = written_once("sync-earlier");
    std::fs::remove_file(src.join("photo.jpg")).unwrap();
    std::fs::write(src.join("restored.jpg"), &original).unwrap();
    let r = s.execute("folder.synchronize", &json!({"path": src.to_string_lossy(), "removeMissing": true})).unwrap();
    assert_eq!((r["relinked"].as_u64(), r["removed"].as_u64(), r["imported"].as_u64()), (Some(1), Some(0), Some(0)), "{r}");
    assert_eq!(path_of(&s, id), src.join("restored.jpg"));
    let p = s.catalog.photo(id).unwrap();
    assert!(!p.deleted);
    assert_eq!(p.content_hash.clone(), Some(bytes_hash(&original)));
    assert_eq!(p.embedded.as_ref().map(|stamp| stamp.file.get(TITLE).copied()), Some(title_print("Old")));
}

/// Changes the rating a file's XMP states from `from` to `to`, leaving its length as it was.
fn rate_in_place(bytes: &[u8], from: u8, to: u8) -> Vec<u8> {
    let mut out = bytes.to_vec();
    let mut changed = 0;
    for name in [format!("xmp:Rating=\"{from}\""), format!("xmp:Rating>{from}<")] {
        let digit = name.len() - 2;
        let found: Vec<usize> = out.windows(name.len()).enumerate().filter(|(_, w)| *w == name.as_bytes()).map(|(at, _)| at).collect();
        for at in found {
            out[at + digit] = b'0' + to;
            changed += 1;
        }
    }
    assert!(changed > 0, "the file states its rating");
    out
}

/// Points photo `id`, whose file is in `src`, at `there/photo.jpg`, as the command `how` does it.
fn point_at(s: &mut Session, how: &str, id: PhotoId, src: &Path, there: &Path) {
    match how {
        "locate" => s.execute("photo.relink", &json!({"id": id.0, "path": there.join("photo.jpg").to_string_lossy()})),
        "relocate" => s.execute("folder.relocate", &json!({"path": src.to_string_lossy(), "to": there.to_string_lossy()})),
        _ => panic!("{how}"),
    }
    .unwrap();
    assert_eq!(path_of(s, id), there.join("photo.jpg"), "{how}");
}

/// A change that waits to be written goes on waiting when the photo is pointed at its own file in another place.
#[test]
fn a_waiting_change_still_waits_after_the_photo_is_pointed_at_its_file_elsewhere() {
    for how in ["locate", "relocate"] {
        let tag = format!("repoint-waits-{how}");
        let (src, file, mut s, id) = imported(&tag, Some(&packet(2, "Before")), None);
        assert_eq!(state(&check(&mut s)), "inSync");
        edit(&mut s, id, |m| m.title = "After, and longer".into());
        let there = temp_dir(&format!("emb-{tag}-there"));
        let other = there.join("photo.jpg");
        std::fs::copy(&file, &other).unwrap();
        std::fs::remove_file(&file).unwrap();
        point_at(&mut s, how, id, &src, &there);
        assert_eq!(status(&mut s, id), ("catalogNewer".to_string(), true), "{tag}");
        assert_eq!(write_selected(&mut s)["written"].as_u64(), Some(1), "{tag}");
        assert_eq!(stated(&other).title.as_deref(), Some("After, and longer"), "{tag}");
    }
}

/// A JPEG that states no metadata at all, made `len` bytes long by a comment.
fn strangers_jpeg(path: &Path, len: usize) -> Vec<u8> {
    strangers_jpeg_sized(path, (32, 24), len)
}

/// [`strangers_jpeg`] of an image of `size`.
fn strangers_jpeg_sized(path: &Path, size: (u16, u16), len: usize) -> Vec<u8> {
    let bare = jpeg_sized(path, size, None, None);
    let pad = len.checked_sub(bare.len() + 4).expect("longer than a bare JPEG");
    let bytes = with_segment(&bare, 0xfe, &vec![b'x'; pad]);
    assert_eq!(bytes.len(), len);
    std::fs::write(path, &bytes).unwrap();
    bytes
}

/// Points photo `id`, whose file was `photo.jpg` of `src`, at a file of the bytes `other`, as the command `how` does it
/// (the photo's own file has to be gone already): the folder made for it, and where it is then.
fn point_at_bytes(s: &mut Session, how: &str, id: PhotoId, src: &Path, tag: &str, other: &[u8]) -> (lcc_testkit::TempDir, PathBuf) {
    let there = temp_dir(&format!("emb-{tag}-there"));
    // (a synchronize looks at the folder the file was in, and takes no file of the same name)
    let path = if how == "synchronize" { src.join("renamed.jpg") } else { there.join("photo.jpg") };
    std::fs::write(&path, other).unwrap();
    match how {
        "locate" => s.execute("photo.relink", &json!({"id": id.0, "path": path.to_string_lossy()})),
        "relocate" => s.execute("folder.relocate", &json!({"path": src.to_string_lossy(), "to": there.to_string_lossy()})),
        "find" => s.execute("library.findMissing", &json!({"folder": there.to_string_lossy()})),
        "synchronize" => s.execute("folder.synchronize", &json!({"path": src.to_string_lossy()})),
        "restore" => {
            s.execute("photo.delete", &json!({"ids": [id.0]})).unwrap();
            s.execute("library.import", &json!({"paths": [path.to_string_lossy()], "onDeleted": "restore"}))
        }
        _ => panic!("{how}"),
    }
    .unwrap();
    assert_eq!(path_of(s, id), path, "{tag}");
    (there, path)
}

/// Forgets what content the catalog has of photo `id`, so that Synchronize Folder takes a file of its size and
/// dimensions for it.
fn forget_content(s: &mut Session, id: PhotoId) {
    let p = s.catalog.photo(id).unwrap().clone();
    let content = Op::SetContent {
        id,
        width: p.width,
        height: p.height,
        file_size: p.file_size,
        content_hash: None,
        preview_only: None,
        preview_checked: String::new(),
    };
    s.apply_system(content).unwrap();
}

/// `photo` with the path `path`, and the file name that goes with it: what pointing a photo at a file has always changed.
fn pointed_at(photo: &lcc_catalog::Photo, path: &Path) -> lcc_catalog::Photo {
    let mut photo = photo.clone();
    photo.source = Source::File { path: path.to_string_lossy().into_owned() };
    photo.file_name = path.file_name().unwrap().to_string_lossy().into_owned();
    photo
}

/// A file that is not, by its content, the photo's from before the app's first write into it or after its latest one is
/// taken as it is: the record of how the photo's metadata stood to its file's stays exactly as it was, by every way of
/// pointing the photo at the file, and through Undo and Redo.
#[test]
fn a_file_that_is_no_written_copy_leaves_the_record_as_it_was() {
    let kinds = ["stranger-unwritten", "edited-unwritten", "stranger", "edited", "between"];
    for kind in kinds {
        for how in ["locate", "relocate", "find", "synchronize"] {
            // (a synchronize knows a file between two writes for another file, and does not point the photo at it)
            if kind == "between" && how == "synchronize" {
                continue;
            }
            let tag = format!("as-it-was-{kind}-{how}");
            let (src, file, mut s, id) = imported(&tag, Some(&packet(1, "Old")), None);
            assert_eq!(state(&check(&mut s)), "inSync");
            let mut between = Vec::new();
            if !kind.ends_with("unwritten") {
                edit(&mut s, id, |m| m.title = "New one".into());
                assert_eq!(write_selected(&mut s)["written"].as_u64(), Some(1), "{tag}");
                if kind == "between" {
                    between = std::fs::read(&file).unwrap();
                    edit(&mut s, id, |m| m.title = "New two".into());
                    assert_eq!(write_selected(&mut s)["written"].as_u64(), Some(1), "{tag}");
                }
            }
            edit(&mut s, id, |m| m.caption = "Waiting".into());
            assert!(status(&mut s, id).1, "{tag}");
            let now = std::fs::read(&file).unwrap();
            // (a synchronize that knows no content takes a file of the photo's dimensions alone for it)
            let mut dimensions = (32, 24);
            let other = match kind {
                "between" => between,
                "edited" | "edited-unwritten" => rate_in_place(&now, 1, 3),
                // (of the same length, which is no reason to take it for the photo's)
                _ => {
                    if how != "synchronize" {
                        dimensions = (40, 30);
                    }
                    let scratch = src.join("stranger.tmp");
                    let bytes = strangers_jpeg_sized(&scratch, dimensions, now.len());
                    std::fs::remove_file(&scratch).unwrap();
                    bytes
                }
            };
            if how == "synchronize" {
                forget_content(&mut s, id);
            }
            std::fs::remove_file(&file).unwrap();
            let before = s.catalog.photo(id).unwrap().clone();
            let (_there, path) = point_at_bytes(&mut s, how, id, &src, &tag, &other);
            let after = s.catalog.photo(id).unwrap().clone();
            // what these commands have always changed, and nothing else: the path, and for Locate, which reads the file
            // it is given, as Find Missing does for a photo with no camera data, what it read of it
            let mut expected = pointed_at(&before, &path);
            if matches!(how, "locate" | "find") {
                (expected.content_hash, expected.file_size) = (Some(bytes_hash(&other)), other.len() as u64);
                (expected.width, expected.height) = (dimensions.0.into(), dimensions.1.into());
            }
            assert_eq!(*after, expected, "{tag}");
            while path_of(&s, id) != file {
                s.execute("edit.undo", &json!({})).unwrap();
            }
            assert_eq!(s.catalog.photo(id), Some(&before), "{tag} undone");
            while path_of(&s, id) != path {
                s.execute("edit.redo", &json!({})).unwrap();
            }
            assert_eq!(s.catalog.photo(id), Some(&after), "{tag} redone");
        }
    }
}

/// The same where a folder is said to be at a place that has no such file.
#[test]
fn a_folder_relocated_to_where_a_file_is_not_leaves_the_record_as_it_was() {
    let (src, mut s, id, _) = written_once("as-it-was-gone");
    let there = temp_dir("emb-as-it-was-gone-there");
    let before = s.catalog.photo(id).unwrap().clone();
    s.execute("folder.relocate", &json!({"path": src.to_string_lossy(), "to": there.to_string_lossy()})).unwrap();
    assert_eq!(path_of(&s, id), there.join("photo.jpg"));
    assert_eq!(**s.catalog.photo(id).unwrap(), pointed_at(&before, &there.join("photo.jpg")));
}

/// A restore finds the photo's file by its content alone; where that content is no written copy, the record stays as it
/// was.
#[test]
fn a_restore_for_content_that_is_no_written_copy_leaves_the_record_as_it_was() {
    for located_first in [false, true] {
        let tag = format!("restore-as-it-was-{located_first}");
        let (src, file, mut s, id) = imported(&tag, Some(&packet(2, "Before")), None);
        assert_eq!(state(&check(&mut s)), "inSync");
        let mut held = file.clone();
        if located_first {
            // written once, then pointed at some other file: the catalog has that one's content, which was never written
            edit(&mut s, id, |m| m.title = "Written".into());
            assert_eq!(write_selected(&mut s)["written"].as_u64(), Some(1), "{tag}");
            held = src.join("stranger.jpg");
            jpeg(&held, Some(&packet(5, "Somebody else's")), None);
            std::fs::remove_file(&file).unwrap();
            s.execute("photo.relink", &json!({"id": id.0, "path": held.to_string_lossy()})).unwrap();
        }
        edit(&mut s, id, |m| m.caption = "Waiting".into());
        let bytes = std::fs::read(&held).unwrap();
        let before = s.catalog.photo(id).unwrap().clone();
        s.execute("photo.delete", &json!({"ids": [id.0]})).unwrap();
        std::fs::remove_file(&held).unwrap();
        let there = temp_dir(&format!("emb-{tag}-there"));
        let path = there.join("moved.jpg");
        std::fs::write(&path, &bytes).unwrap();
        s.execute("library.import", &json!({"paths": [path.to_string_lossy()], "onDeleted": "restore"})).unwrap();
        assert_eq!(path_of(&s, id), path, "{tag}");
        assert_eq!(**s.catalog.photo(id).unwrap(), pointed_at(&before, &path), "{tag}");
    }
}

/// A photo in Recently Deleted comes back for a file by its content alone, so what waits goes on waiting; a file that
/// states nothing is imported beside it and is not written into.
#[test]
fn a_restored_photo_writes_into_no_file_but_its_own() {
    let (src, file, mut s, id) = imported("stranger-restore", Some(&packet(2, "Before")), None);
    turn_on(&mut s);
    assert_eq!(state(&check(&mut s)), "inSync");
    edit(&mut s, id, |m| m.title = "Waiting".into());
    s.execute("photo.delete", &json!({"ids": [id.0]})).unwrap();
    let there = temp_dir("emb-stranger-restore-there");
    let stranger = jpeg(&there.join("photo.jpg"), None, None);
    let moved = src.join("moved.jpg");
    std::fs::rename(&file, &moved).unwrap();
    let r = s.execute("library.import", &json!({"paths": [there.join("photo.jpg").to_string_lossy()], "onDeleted": "restore"})).unwrap();
    assert!(s.catalog.photo(id).unwrap().deleted, "{r}");
    let r = flush(&mut s, json!({"confirm": true}));
    assert_eq!((r["written"].as_u64(), std::fs::read(there.join("photo.jpg")).unwrap()), (Some(0), stranger), "{r}");
    let r = s.execute("library.import", &json!({"paths": [moved.to_string_lossy()], "onDeleted": "restore"})).unwrap();
    assert_eq!((s.catalog.photo(id).unwrap().deleted, path_of(&s, id)), (false, moved.clone()), "{r}");
    assert_eq!(status(&mut s, id), ("catalogNewer".to_string(), true));
    assert_eq!(flush(&mut s, json!({"confirm": true}))["written"].as_u64(), Some(1));
    assert_eq!(stated(&moved).title.as_deref(), Some("Waiting"));
}

/// Another program takes the keywords out of a file, and the folder is moved outside the app: Update Folder Location does
/// not have a waiting change write the old keywords back, whether the file kept its length or not.
#[test]
fn keywords_another_program_removed_are_not_written_back_after_a_folder_is_relocated() {
    for same_length in [false, true] {
        let tag = format!("removed-keywords-{same_length}");
        let meta = |keywords: &[&str]| lcc_meta::Metadata {
            title: Some("Before".into()),
            keywords: keywords.iter().map(|k| k.to_string()).collect(),
            ..Default::default()
        };
        let (src, file, mut s, id) = imported(&tag, Some(&lcc_meta::write_xmp(&meta(&["Beach", "Dog"]), None)), None);
        turn_on(&mut s);
        assert_eq!(state(&check(&mut s)), "inSync");
        edit(&mut s, id, |m| m.title = "Waiting".into());
        let there = temp_dir(&format!("emb-{tag}-there"));
        let other = there.join("photo.jpg");
        let mut stripped = jpeg(&other, Some(&lcc_meta::write_xmp(&meta(&[]), None)), None);
        if same_length {
            let len = std::fs::metadata(&file).unwrap().len() as usize;
            stripped = with_segment(&stripped, 0xfe, &vec![b'x'; len - stripped.len() - 4]);
            std::fs::write(&other, &stripped).unwrap();
        }
        std::fs::remove_file(&file).unwrap();
        point_at(&mut s, "relocate", id, &src, &there);
        flush(&mut s, json!({"confirm": true}));
        assert!(stated(&other).keywords.is_empty(), "{tag}");
    }
}

/// A written copy of the photo's file, from before the write or after it, is the photo's: what waits goes on waiting, the
/// catalog keeps its values, and the copy does not count as the newer side, by every way of pointing the photo at it.
#[test]
fn a_written_copy_keeps_the_catalogs_values_and_what_waits() {
    for which in ["before", "after"] {
        for how in ["locate", "relocate", "find", "synchronize", "restore"] {
            let tag = format!("written-copy-{which}-{how}");
            let (src, mut s, id, original) = written_once(&tag);
            let file = src.join("photo.jpg");
            let copy = if which == "before" { original } else { std::fs::read(&file).unwrap() };
            edit(&mut s, id, |m| m.caption = "Waiting".into());
            std::fs::remove_file(&file).unwrap();
            // (a folder pointed elsewhere keeps its files' names; a synchronize looks in the folder the file was in)
            let there = temp_dir(&format!("emb-{tag}-there"));
            let other = if how == "relocate" { there.join("photo.jpg") } else { src.join("restored.jpg") };
            std::fs::write(&other, &copy).unwrap();
            match how {
                "find" => drop(s.execute("library.findMissing", &json!({"folder": src.to_string_lossy()})).unwrap()),
                "synchronize" => drop(s.execute("folder.synchronize", &json!({"path": src.to_string_lossy()})).unwrap()),
                "locate" => drop(s.execute("photo.relink", &json!({"id": id.0, "path": other.to_string_lossy()})).unwrap()),
                "restore" => {
                    s.execute("photo.delete", &json!({"ids": [id.0]})).unwrap();
                    s.execute("library.import", &json!({"paths": [other.to_string_lossy()], "onDeleted": "restore"})).unwrap();
                }
                _ => point_at(&mut s, how, id, &src, &there),
            }
            assert_eq!(path_of(&s, id), other, "{tag}");
            let p = s.catalog.photo(id).unwrap();
            assert_eq!((p.content_hash.clone(), p.file_size), (Some(bytes_hash(&copy)), copy.len() as u64), "{tag}");
            let (stands, pending) = status(&mut s, id);
            assert!(pending, "{tag}: {stands}");
            assert_ne!(stands, "fileNewer", "{tag}");
            // nor once the copy itself is read
            s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
            assert_ne!(state(&check(&mut s)), "fileNewer", "{tag}");
            assert!(status(&mut s, id).1, "{tag}");
            assert_eq!(write_selected(&mut s)["written"].as_u64(), Some(1), "{tag}");
            assert_eq!(stated(&other).caption.as_deref(), Some("Waiting"), "{tag}");
            assert_eq!(title(&s, id), "New, and longer than it was", "{tag}");
        }
    }
}

/// A photo pointed back at its file from before a write is still the photo of the written copy: importing that finds it.
#[test]
fn a_photo_pointed_at_its_file_from_before_a_write_still_knows_the_written_one() {
    let (src, mut s, id, original) = written_once("repoint-both-forms");
    let file = src.join("photo.jpg");
    let written = std::fs::read(&file).unwrap();
    let there = temp_dir("emb-repoint-both-forms-there");
    std::fs::write(there.join("photo.jpg"), &original).unwrap();
    std::fs::remove_file(&file).unwrap();
    point_at(&mut s, "locate", id, &src, &there);
    let copy = there.join("card.jpg");
    std::fs::write(&copy, &written).unwrap();
    let r = s.execute("library.importPreview", &json!({"paths": [copy.to_string_lossy()]})).unwrap();
    assert_eq!((r["candidates"][0]["duplicate"].as_str(), r["candidates"][0]["existing"].as_u64()), (Some("content"), Some(id.0)), "{r}");
    // and it is found again, as the file it was written as
    std::fs::remove_file(there.join("photo.jpg")).unwrap();
    s.execute("library.findMissing", &json!({"folder": there.to_string_lossy()})).unwrap();
    assert_eq!(path_of(&s, id), copy);
    assert_eq!(s.catalog.photo(id).unwrap().content_hash, Some(bytes_hash(&written)));
}

/// Undo of a step that pointed the photo at its file from before a write brings back the record it had of the first file,
/// also after the app has written into that copy.
#[test]
fn undoing_a_relink_to_a_written_copy_gives_the_first_file_its_record_back() {
    for how in ["locate", "relocate"] {
        let tag = format!("undo-to-first-{how}");
        let (src, mut s, id, original) = written_once(&tag);
        let file = src.join("photo.jpg");
        edit(&mut s, id, |m| m.title = "Edited, not yet written".into());
        let there = temp_dir(&format!("emb-{tag}-there"));
        std::fs::write(there.join("photo.jpg"), &original).unwrap();
        point_at(&mut s, how, id, &src, &there);
        s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
        assert_eq!(write_selected(&mut s)["written"].as_u64(), Some(1), "{tag}");
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(path_of(&s, id), file, "{tag}");
        let (stands, pending) = status(&mut s, id);
        assert_eq!((stands.as_str(), pending), ("catalogNewer", true), "{tag}");
        assert_eq!(title_after_a_sync(&mut s, id), "Edited, not yet written", "{tag}");
        s.execute("edit.redo", &json!({})).unwrap();
        assert_eq!(path_of(&s, id), there.join("photo.jpg"), "{tag}");
        assert_eq!(state(&check(&mut s)), "inSync", "{tag}");
    }
}

/// Undo back to a written copy from a file that was none: the record by then can be of that other file, written into
/// since, and the file the photo is back at is asked about like any other. Redo takes that back too.
#[test]
fn undoing_a_relink_asks_about_the_file_the_photo_is_back_at() {
    for written_before in [false, true] {
        let tag = format!("undo-asks-{written_before}");
        let (src, file, mut s, id) = imported(&tag, Some(&packet(1, "Old")), None);
        assert_eq!(state(&check(&mut s)), "inSync");
        if written_before {
            edit(&mut s, id, |m| m.title = "New".into());
            assert_eq!(write_selected(&mut s)["written"].as_u64(), Some(1), "{tag}");
        }
        edit(&mut s, id, |m| m.title = "Written into the other file".into());
        let there = temp_dir(&format!("emb-{tag}-there"));
        // a photo the app has written: some other file; one it has not: a copy of its file, which the write makes one of
        // the two recorded contents
        if written_before {
            jpeg(&there.join("photo.jpg"), Some(&packet(1, "Somebody else's")), None);
        } else {
            std::fs::copy(&file, there.join("photo.jpg")).unwrap();
        }
        point_at(&mut s, "relocate", id, &src, &there);
        let r = write(&mut s, json!({"confirm": true, "overwrite": true}));
        assert_eq!(r["written"].as_u64(), Some(1), "{tag}: {r}");
        let written = s.catalog.photo(id).unwrap().clone();
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(path_of(&s, id), file, "{tag}");
        assert_ne!(status(&mut s, id).0, "fileNewer", "{tag}");
        s.execute("edit.redo", &json!({})).unwrap();
        let now = s.catalog.photo(id).unwrap();
        assert_eq!((&now.embedded, &now.content_hash, now.file_size), (&written.embedded, &written.content_hash, written.file_size), "{tag}");
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(title_after_a_sync(&mut s, id), "Written into the other file", "{tag}");
    }
}

/// Undo of a step that pointed the photo at some other file brings back no record and makes none.
#[test]
fn undoing_a_relink_to_another_file_leaves_the_record() {
    for written_there in [false, true] {
        let tag = format!("undo-other-{written_there}");
        let (src, file, mut s, id) = imported(&tag, Some(&packet(2, "Before")), None);
        edit(&mut s, id, |m| m.title = "There".into());
        let there = src.join("there.jpg");
        // (where it is to be written into, it has something to be written: a title of its own)
        jpeg(&there, Some(&packet(2, if written_there { "Other" } else { "There" })), None);
        s.execute("photo.relink", &json!({"id": id.0, "path": there.to_string_lossy()})).unwrap();
        // the record is made now, of the file there
        if written_there {
            assert_eq!(write(&mut s, json!({"confirm": true, "overwrite": true}))["written"].as_u64(), Some(1), "{tag}");
        } else {
            assert_eq!(state(&check(&mut s)), "inSync", "{tag}");
        }
        let of_there = s.catalog.photo(id).unwrap().embedded.clone();
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(path_of(&s, id), file, "{tag}");
        assert_eq!(s.catalog.photo(id).unwrap().embedded, of_there, "{tag}");
    }
}

/// Starts a write of a changed title in the background and holds it where the file is being replaced.
fn held_at_replace(tag: &str) -> (lcc_testkit::TempDir, PathBuf, Session, PhotoId) {
    let (src, file, mut s, id) = imported(tag, Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    edit(&mut s, id, |m| m.title = "After".into());
    write(&mut s, json!({"confirm": true, "background": true}));
    hang(&mut s, Stage::Replace);
    (src, file, s, id)
}

/// Lets a held replace of `file` go on and waits until the new file is there: what a command then still has to take in is
/// the word of it, which it does not wait long for.
fn let_it_replace(s: &Session, file: &Path) {
    s.hold_embedded_work(None);
    until("the file is replaced", || stated(file).title.as_deref() == Some("After"));
}

/// The record of photo `id` is that of the file at `file` as it was written.
fn assert_records_the_written_file(s: &Session, id: PhotoId, file: &Path) {
    let bytes = std::fs::read(file).unwrap();
    assert_eq!(stated(file).title.as_deref(), Some("After"));
    let p = s.catalog.photo(id).unwrap();
    assert_eq!((p.content_hash.clone(), p.file_size), (Some(bytes_hash(&bytes)), bytes.len() as u64));
    assert_eq!(p.rewritten.as_ref().map(|r| r.to.clone()), Some(bytes_hash(&bytes)));
}

/// A photo put into Recently Deleted while its file is replaced is recorded all the same, and restoring it brings back the
/// photo of that file.
#[test]
fn a_photo_deleted_while_its_file_is_replaced_records_the_file() {
    let (_src, file, mut s, id) = held_at_replace("gone-deleted");
    s.execute("photo.delete", &json!({"ids": [id.0]})).unwrap();
    s.hold_embedded_work(None);
    let r = pump_out(&mut s);
    assert_eq!(r["result"]["written"].as_u64(), Some(1), "{r}");
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(!s.catalog.photo(id).unwrap().deleted);
    assert_records_the_written_file(&s, id, &file);
}

/// A photo taken out of the library, or pointed at another file, before the word on its replaced file was taken in: the
/// record is made first, so that Undo brings back the photo of the written file.
#[test]
fn a_photo_removed_or_relinked_while_its_file_is_replaced_records_the_file_first() {
    for how in ["photo.deletePermanently", "photo.removeFromCatalog", "library.emptyRecentlyDeleted", "photo.relink"] {
        let (src, file, mut s, id) = held_at_replace(&format!("gone-{}", how.replace('.', "-")));
        let there = src.join("there.jpg");
        jpeg(&there, Some(&packet(2, "There")), None);
        if how == "library.emptyRecentlyDeleted" {
            s.execute("photo.delete", &json!({"ids": [id.0]})).unwrap();
        }
        let_it_replace(&s, &file);
        s.execute(how, &json!({"ids": [id.0], "id": id.0, "path": there.to_string_lossy()})).unwrap();
        pump_out(&mut s);
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(path_of(&s, id), file, "{how}");
        assert_records_the_written_file(&s, id, &file);
    }
}

/// Redoing Locate while the file it took the photo from is being replaced records that file first.
#[test]
fn redoing_locate_while_the_file_is_replaced_records_it_first() {
    let (src, file, mut s, id) = imported("gone-redo", Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    let there = src.join("there.jpg");
    jpeg(&there, Some(&packet(2, "Before")), None);
    edit(&mut s, id, |m| m.title = "After".into());
    s.execute("photo.relink", &json!({"id": id.0, "path": there.to_string_lossy()})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    write(&mut s, json!({"confirm": true, "overwrite": true, "background": true}));
    hang(&mut s, Stage::Replace);
    let_it_replace(&s, &file);
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(path_of(&s, id), there);
    pump_out(&mut s);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(path_of(&s, id), file);
    assert_records_the_written_file(&s, id, &file);
}

/// While the drive does not say what came of a file being replaced, nothing takes the photo out of the library or points
/// it at another file.
#[test]
fn nothing_moves_a_photo_while_the_replace_of_its_file_does_not_end() {
    for how in [
        "photo.deletePermanently",
        "photo.removeFromCatalog",
        "library.emptyRecentlyDeleted",
        "photo.relink",
        "folder.relocate",
        "library.findMissing",
        "folder.synchronize",
        "edit.redo",
    ] {
        let tag = format!("hung-{}", how.replace('.', "-"));
        let (src, file, mut s, id) = if how == "edit.redo" {
            let (src, file, mut s, id) = imported(&tag, Some(&packet(2, "Before")), None);
            assert_eq!(state(&check(&mut s)), "inSync");
            let there = src.join("there.jpg");
            jpeg(&there, Some(&packet(2, "Before")), None);
            edit(&mut s, id, |m| m.title = "After".into());
            s.execute("photo.relink", &json!({"id": id.0, "path": there.to_string_lossy()})).unwrap();
            s.execute("edit.undo", &json!({})).unwrap();
            write(&mut s, json!({"confirm": true, "overwrite": true, "background": true}));
            hang(&mut s, Stage::Replace);
            (src, file, s, id)
        } else {
            held_at_replace(&tag)
        };
        let there = temp_dir(&format!("emb-{tag}-there"));
        match how {
            "library.emptyRecentlyDeleted" => drop(s.execute("photo.delete", &json!({"ids": [id.0]})).unwrap()),
            // (moved by another program, so that it is missing: a search and a synchronize would relink it)
            "library.findMissing" | "folder.synchronize" => std::fs::rename(&file, src.join("moved.jpg")).unwrap(),
            _ => drop(jpeg(&there.join("photo.jpg"), Some(&packet(2, "There")), None)),
        }
        let before = (s.catalog.photo(id).unwrap().clone(), s.undo.len(), s.redo.len());
        let r = match how {
            "photo.relink" => s.execute(how, &json!({"id": id.0, "path": there.join("photo.jpg").to_string_lossy()})),
            "folder.relocate" => s.execute(how, &json!({"path": src.to_string_lossy(), "to": there.to_string_lossy()})),
            "library.findMissing" => s.execute(how, &json!({"folder": src.to_string_lossy()})),
            "folder.synchronize" => s.execute(how, &json!({"path": src.to_string_lossy(), "removeMissing": true, "importNew": false})),
            _ => s.execute(how, &json!({"ids": [id.0]})),
        };
        let said = match r {
            Ok(r) => r["failed"].to_string(),
            Err(e) => e.to_string(),
        };
        assert!(said.contains("still being written"), "{how}: {said}");
        let now = (s.catalog.photo(id).unwrap().clone(), s.undo.len(), s.redo.len());
        assert_eq!(now, before, "{how}");
        s.hold_embedded_work(None);
        pump_out(&mut s);
    }
}

/// Undoing Locate while the file located is being replaced records that file first.
#[test]
fn undoing_locate_while_the_file_is_replaced_records_it_first() {
    let (src, _file, mut s, id) = imported("gone-undo", Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    let there = src.join("there.jpg");
    jpeg(&there, Some(&packet(2, "Before")), None);
    edit(&mut s, id, |m| m.title = "After".into());
    s.execute("photo.relink", &json!({"id": id.0, "path": there.to_string_lossy()})).unwrap();
    write(&mut s, json!({"confirm": true, "overwrite": true, "background": true}));
    hang(&mut s, Stage::Replace);
    let_it_replace(&s, &there);
    s.execute("edit.undo", &json!({})).unwrap();
    pump_out(&mut s);
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(path_of(&s, id), there);
    assert_records_the_written_file(&s, id, &there);
}

/// A folder located elsewhere reads no file of a photo the app never wrote.
#[test]
fn a_relocated_folder_reads_no_file_of_a_never_written_photo() {
    let (src, file, mut s, id) = imported("relocate-reads", Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    let there = temp_dir("emb-relocate-reads-there");
    std::fs::write(there.join("photo.jpg"), std::fs::read(&file).unwrap()).unwrap();
    crate::cmd::missing::FILES_HASHED.with(|n| n.set(0));
    point_at(&mut s, "relocate", id, &src, &there);
    assert_eq!(crate::cmd::missing::FILES_HASHED.with(std::cell::Cell::get), 0);
}

/// A folder of written photos moved as it stands: Update Folder Location opens none of their files, and neither do Undo
/// and Redo, or pointing it back.
#[test]
fn an_ordinary_move_of_written_photos_reads_no_file() {
    let (src, mut s, a, b) = pair("ordinary-move");
    s.execute("photo.checkEmbeddedMetadata", &json!({"scope": "all"})).unwrap();
    edit(&mut s, a, |m| m.title = "A here, and longer".into());
    edit(&mut s, b, |m| m.title = "B here, and longer".into());
    assert_eq!(write(&mut s, json!({"ids": [a.0, b.0], "confirm": true}))["written"].as_u64(), Some(2));
    edit(&mut s, a, |m| m.caption = "Waiting".into());
    let there = temp_dir("emb-ordinary-move-there");
    let move_files = |from: &Path, to: &Path| {
        for name in ["a.jpg", "b.jpg"] {
            std::fs::copy(from.join(name), to.join(name)).unwrap();
            std::fs::remove_file(from.join(name)).unwrap();
        }
    };
    let records = |s: &Session| [a, b].map(|id| s.catalog.photo(id).unwrap().embedded.clone());
    let before = records(&s);
    crate::cmd::missing::FILES_HASHED.with(|n| n.set(0));
    let relocate = |s: &mut Session, from: &Path, to: &Path| {
        s.execute("folder.relocate", &json!({"path": from.to_string_lossy(), "to": to.to_string_lossy()})).unwrap();
    };
    move_files(&src, &there);
    relocate(&mut s, &src, &there);
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("edit.redo", &json!({})).unwrap();
    // (undone with the files back where they were, too)
    move_files(&there, &src);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(path_of(&s, a), src.join("a.jpg"));
    assert_eq!(crate::cmd::missing::FILES_HASHED.with(std::cell::Cell::get), 0);
    assert_eq!(records(&s), before);
    assert!(status(&mut s, a).1, "what waits still does");
}

/// A file is read whole where its length is not the one on record, by one byte either way, and not where it is.
#[test]
fn a_relocated_folder_reads_a_file_only_of_another_length_than_the_one_on_record() {
    let (src, s, _, _) = written_once("relocate-length");
    let written = std::fs::read(src.join("photo.jpg")).unwrap();
    drop(s);
    let mut same = written.clone();
    *same.last_mut().unwrap() ^= 1;
    let shorter = written[..written.len() - 1].to_vec();
    let mut longer = written.clone();
    longer.push(0);
    for (name, other, reads) in [("shorter", shorter, 1), ("same", same, 0), ("longer", longer, 1)] {
        let tag = format!("relocate-length-{name}");
        let (src, mut s, id, _) = written_once(&tag);
        let there = temp_dir(&format!("emb-{tag}-there"));
        std::fs::write(there.join("photo.jpg"), &other).unwrap();
        crate::cmd::missing::FILES_HASHED.with(|n| n.set(0));
        point_at(&mut s, "relocate", id, &src, &there);
        assert_eq!(crate::cmd::missing::FILES_HASHED.with(std::cell::Cell::get), reads, "{tag}");
    }
}

/// The length on record is that of the file the photo has: pointed back at the file from before a write, the written
/// one is the one of another length, and is read and recognised.
#[test]
fn a_folder_relocated_from_a_copy_before_a_write_to_the_written_one_is_recognised() {
    let (src, mut s, id, original) = written_once("relocate-back-and-forth");
    let written = std::fs::read(src.join("photo.jpg")).unwrap();
    assert_ne!(written.len(), original.len());
    let older = temp_dir("emb-relocate-back-and-forth-older");
    std::fs::write(older.join("photo.jpg"), &original).unwrap();
    std::fs::remove_file(src.join("photo.jpg")).unwrap();
    point_at(&mut s, "locate", id, &src, &older);
    let newer = temp_dir("emb-relocate-back-and-forth-newer");
    std::fs::write(newer.join("photo.jpg"), &written).unwrap();
    crate::cmd::missing::FILES_HASHED.with(|n| n.set(0));
    point_at(&mut s, "relocate", id, &older, &newer);
    assert_eq!(crate::cmd::missing::FILES_HASHED.with(std::cell::Cell::get), 1);
    let p = s.catalog.photo(id).unwrap();
    assert_eq!((p.content_hash.clone(), p.file_size), (Some(bytes_hash(&written)), written.len() as u64));
}

/// The limit of reading by length: where a write left the file as long as it was (here a rating changed in a file whose
/// rating another library had written before), Update Folder Location does not open the copy from before it, which counts
/// as any other file. So does Find Missing Photos, though its search knows the copy by content. Locate reads it, and
/// knows it.
#[test]
fn a_copy_as_long_as_the_written_file_is_not_opened_by_update_folder_location() {
    let camera = lcc_meta::Metadata { make: Some("Maker".into()), model: Some("Model".into()), ..Default::default() };
    for how in ["relocate", "find", "locate"] {
        let tag = format!("same-length-{how}");
        let (_seed, seeded, mut other, rated) = imported(&format!("{tag}-seed"), Some(&packet(1, "Old")), Some(&camera));
        assert_eq!(state(&check(&mut other)), "inSync");
        other.execute("photo.rate", &json!({"ids": [rated.0], "rating": 2})).unwrap();
        assert_eq!(write_selected(&mut other)["written"].as_u64(), Some(1), "{tag}");
        let original = std::fs::read(&seeded).unwrap();
        let src = temp_dir(&format!("emb-{tag}"));
        let file = src.join("photo.jpg");
        std::fs::write(&file, &original).unwrap();
        let mut s = Session::new().with_fs();
        s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
        let id = only(&s);
        s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
        assert_eq!(state(&check(&mut s)), "inSync");
        s.execute("photo.rate", &json!({"ids": [id.0], "rating": 3})).unwrap();
        assert_eq!(write_selected(&mut s)["written"].as_u64(), Some(1), "{tag}");
        assert_eq!(std::fs::metadata(&file).unwrap().len(), original.len() as u64, "{tag}");
        let there = temp_dir(&format!("emb-{tag}-there"));
        std::fs::write(there.join("photo.jpg"), &original).unwrap();
        std::fs::remove_file(&file).unwrap();
        let before = s.catalog.photo(id).unwrap().embedded.clone();
        if how == "find" {
            s.execute("library.findMissing", &json!({"folder": there.to_string_lossy()})).unwrap();
            assert_eq!(path_of(&s, id), there.join("photo.jpg"), "{tag}");
        } else {
            point_at(&mut s, how, id, &src, &there);
        }
        s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
        let recognised = how == "locate";
        assert_eq!(s.catalog.photo(id).unwrap().embedded == before, !recognised, "{tag}");
        assert_eq!(state(&check(&mut s)) == "fileNewer", !recognised, "{tag}");
    }
}

/// A written file that was only moved is the content the catalog has: pointing the photo at it holds nothing for Undo.
/// So after a write there, undoing the move and the edit before it leaves the record of what was written, and the
/// catalog's older value waits to be written back.
#[test]
fn a_moved_file_pointed_at_again_holds_no_older_record_for_undo() {
    let mut wrong = Vec::new();
    for how in ["locate", "relocate", "find", "synchronize", "restore"] {
        let tag = format!("undo-moved-{how}");
        let (src, mut s, id, _) = written_once(&tag);
        let file = src.join("photo.jpg");
        let there = temp_dir(&format!("emb-{tag}-there"));
        let moved = if how == "synchronize" { src.join("renamed.jpg") } else { there.join("photo.jpg") };
        std::fs::rename(&file, &moved).unwrap();
        edit(&mut s, id, |m| m.title = "Edited".into());
        match how {
            "find" => drop(s.execute("library.findMissing", &json!({"folder": there.to_string_lossy()})).unwrap()),
            "synchronize" => drop(s.execute("folder.synchronize", &json!({"path": src.to_string_lossy()})).unwrap()),
            "restore" => {
                s.execute("photo.delete", &json!({"ids": [id.0]})).unwrap();
                s.execute("library.import", &json!({"paths": [moved.to_string_lossy()], "onDeleted": "restore"})).unwrap();
            }
            _ => point_at(&mut s, how, id, &src, &there),
        }
        assert_eq!(path_of(&s, id), moved, "{tag}");
        s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
        assert_eq!(write_selected(&mut s)["written"].as_u64(), Some(1), "{tag}");
        for _ in 0..4 {
            if path_of(&s, id) != file || title(&s, id) != "New, and longer than it was" {
                s.execute("edit.undo", &json!({})).unwrap();
            }
        }
        assert_eq!((path_of(&s, id), title(&s, id)), (file.clone(), "New, and longer than it was".to_string()), "{tag}");
        if status(&mut s, id) != ("catalogNewer".to_string(), true) {
            wrong.push(how);
            continue;
        }
        s.execute("photo.relink", &json!({"id": id.0, "path": moved.to_string_lossy()})).unwrap();
        s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
        assert_eq!(title_after_a_sync(&mut s, id), "New, and longer than it was", "{tag}");
        assert_eq!(stated(&moved).title.as_deref(), Some("New, and longer than it was"), "{tag}");
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

/// The file from before a write states the earlier values. What waits is written into it, its values are not taken for
/// newer ones, and a change made afterwards is written too.
#[test]
fn a_waiting_change_is_written_into_the_file_from_before_a_write() {
    let mut wrong = Vec::new();
    for how in ["locate", "relocate", "find", "synchronize", "restore"] {
        for waiting in [true, false] {
            let tag = format!("waits-older-{how}-{waiting}");
            let (src, mut s, id, original) = written_once(&tag);
            let mut expected = "New, and longer than it was";
            if waiting {
                expected = "Newer, and waiting to be written";
                edit(&mut s, id, |m| m.title = expected.into());
            }
            std::fs::remove_file(src.join("photo.jpg")).unwrap();
            let (_there, path) = point_at_bytes(&mut s, how, id, &src, &tag, &original);
            let (stands, pending) = status(&mut s, id);
            s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
            let checked = state(&check(&mut s)).to_string();
            if stands == "fileNewer" || checked == "fileNewer" || pending != waiting || status(&mut s, id).1 != waiting {
                wrong.push(format!("{tag}: {stands} {pending}, checked {checked}"));
                continue;
            }
            if waiting {
                assert_eq!(write_selected(&mut s)["written"].as_u64(), Some(1), "{tag}");
                assert_eq!(stated(&path).title.as_deref(), Some(expected), "{tag}");
            }
            assert_eq!(title_after_a_sync(&mut s, id), expected, "{tag}");
            edit(&mut s, id, |m| m.title = "Later".into());
            if write_selected(&mut s)["written"].as_u64() != Some(1) {
                wrong.push(format!("{tag}: a later change is not written"));
                continue;
            }
            assert_eq!(stated(&path).title.as_deref(), Some("Later"), "{tag}");
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A copy from before a write whose header can't be read (here through a link, which the app does not follow to read
/// metadata) leaves the record as it was.
#[cfg(unix)]
#[test]
fn a_written_copy_whose_header_cannot_be_read_leaves_the_record() {
    for how in ["locate", "relocate"] {
        let tag = format!("unread-header-{how}");
        let (src, mut s, id, original) = written_once(&tag);
        edit(&mut s, id, |m| m.caption = "Waiting".into());
        std::fs::remove_file(src.join("photo.jpg")).unwrap();
        let kept = temp_dir(&format!("emb-{tag}-kept"));
        std::fs::write(kept.join("original.jpg"), &original).unwrap();
        let there = temp_dir(&format!("emb-{tag}-there"));
        std::os::unix::fs::symlink(kept.join("original.jpg"), there.join("photo.jpg")).unwrap();
        let before = s.catalog.photo(id).unwrap().clone();
        point_at(&mut s, how, id, &src, &there);
        let after = s.catalog.photo(id).unwrap();
        let mut expected = pointed_at(&before, &there.join("photo.jpg"));
        if how == "locate" {
            (expected.content_hash, expected.file_size) = (Some(bytes_hash(&original)), original.len() as u64);
        }
        assert_eq!(**after, expected, "{tag}");
    }
}

/// What a find plan says a file holds is not taken for what it holds: the file itself is read.
#[test]
fn a_content_hash_given_with_a_find_plan_is_not_taken_for_the_files() {
    let camera = lcc_meta::Metadata { make: Some("Maker".into()), model: Some("Model".into()), ..Default::default() };
    let (src, file, mut s, id) = imported("given-hash", Some(&packet(1, "Old")), Some(&camera));
    let original = std::fs::read(&file).unwrap();
    assert_eq!(state(&check(&mut s)), "inSync");
    edit(&mut s, id, |m| m.title = "New, and longer than it was".into());
    assert_eq!(write_selected(&mut s)["written"].as_u64(), Some(1));
    std::fs::remove_file(&file).unwrap();
    let other = src.join("stranger.jpg");
    strangers_jpeg(&other, original.len() + 100);
    let before = s.catalog.photo(id).unwrap().clone();
    let found = json!({"id": id.0, "from": file.to_string_lossy(), "to": other.to_string_lossy(), "by": "name", "hash": bytes_hash(&original)});
    s.execute("library.findMissing", &json!({"found": [found], "missing": 0, "ambiguous": []})).unwrap();
    assert_eq!(**s.catalog.photo(id).unwrap(), pointed_at(&before, &other));
}

/// A job that is writing when a folder is said to be elsewhere does not take itself to the files there: a photo it had
/// still to write is given up, as it is for any photo pointed at another file.
#[test]
fn a_running_job_does_not_follow_a_folder_located_elsewhere() {
    let (src, mut s, a, b) = pair("job-relocate");
    edit(&mut s, a, |m| m.title = "A here".into());
    edit(&mut s, b, |m| m.title = "B here".into());
    write(&mut s, json!({"ids": [a.0, b.0], "confirm": true, "overwrite": true, "background": true}));
    hang(&mut s, Stage::Write);
    let there = temp_dir("emb-job-relocate-there");
    let stranger = jpeg(&there.join("b.jpg"), Some(&packet(5, "Somebody else's")), None);
    jpeg(&there.join("a.jpg"), Some(&packet(5, "Somebody else's")), None);
    s.execute("folder.relocate", &json!({"path": src.to_string_lossy(), "to": there.to_string_lossy()})).unwrap();
    s.hold_embedded_work(None);
    pump_out(&mut s);
    assert_eq!(std::fs::read(there.join("b.jpg")).unwrap(), stranger);
}

/// A folder located elsewhere while one of its files is being replaced records that file first.
#[test]
fn a_folder_relocated_while_a_file_is_replaced_records_it_first() {
    let (src, file, mut s, id) = held_at_replace("gone-relocate");
    let there = temp_dir("emb-gone-relocate-there");
    jpeg(&there.join("photo.jpg"), Some(&packet(2, "There")), None);
    let_it_replace(&s, &file);
    s.execute("folder.relocate", &json!({"path": src.to_string_lossy(), "to": there.to_string_lossy()})).unwrap();
    pump_out(&mut s);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(path_of(&s, id), file);
    assert_records_the_written_file(&s, id, &file);
}

/// Two records of one file: a write touches the file once, says why not for the other, and both records describe the new
/// file.
#[test]
fn a_file_that_two_photos_name_is_written_once() {
    for confirm in [false, true] {
        let (src, mut s, a, b) = pair(&format!("twins-{confirm}"));
        std::fs::remove_file(src.join("b.jpg")).unwrap();
        s.execute("photo.relink", &json!({"id": b.0, "path": src.join("a.jpg").to_string_lossy()})).unwrap();
        edit(&mut s, a, |m| m.title = "A here".into());
        edit(&mut s, b, |m| m.title = "B here".into());
        let r = write(&mut s, json!({"ids": [a.0, b.0], "confirm": confirm, "overwrite": true}));
        assert_eq!(r["plan"]["write"].as_u64(), Some(1), "confirm {confirm}: {r}");
        assert_eq!(r["written"].as_u64().unwrap_or(0), u64::from(confirm), "{r}");
        assert_eq!(r["photos"][1]["why"].as_str(), Some(crate::embedded_sync::reasons::SAME_FILE), "confirm {confirm}: {r}");
        if confirm {
            assert_eq!(stated(&src.join("a.jpg")).title.as_deref(), Some("A here"));
            let bytes = std::fs::read(src.join("a.jpg")).unwrap();
            for id in [a, b] {
                let p = s.catalog.photo(id).unwrap();
                assert_eq!((p.content_hash.clone(), p.file_size), (Some(bytes_hash(&bytes)), bytes.len() as u64), "{id:?}");
            }
        }
    }
}

/// A job that is stopped while it replaces a file that two photos point at records the file for both of them.
#[test]
fn a_stopped_job_records_a_replaced_file_for_both_photos_that_point_at_it() {
    let (src, mut s, a, b) = pair("twins-stopped");
    std::fs::remove_file(src.join("b.jpg")).unwrap();
    s.execute("photo.relink", &json!({"id": b.0, "path": src.join("a.jpg").to_string_lossy()})).unwrap();
    edit(&mut s, a, |m| m.title = "A here".into());
    write(&mut s, json!({"ids": [a.0], "confirm": true, "overwrite": true, "background": true}));
    hang(&mut s, Stage::Replace);
    s.embedded_stop();
    s.hold_embedded_work(None);
    assert!(s.take_late_words(T), "the replace ends");
    let bytes = std::fs::read(src.join("a.jpg")).unwrap();
    assert_eq!(stated(&src.join("a.jpg")).title.as_deref(), Some("A here"));
    for id in [a, b] {
        let p = s.catalog.photo(id).unwrap();
        assert_eq!((p.content_hash.clone(), p.file_size), (Some(bytes_hash(&bytes)), bytes.len() as u64), "{id:?}");
        assert!(p.rewritten.is_some(), "{id:?}");
    }
}

/// A folder located at another one that holds a written copy of a file, the same or the one from before the write: the
/// record goes along to it.
#[test]
fn a_relocated_folder_brings_the_record_to_a_written_copy() {
    for same_file in [false, true] {
        let (src, mut s, id, original) = written_once(&format!("relocate-{same_file}"));
        let there = temp_dir(&format!("emb-relocate-{same_file}-there"));
        if same_file {
            std::fs::copy(src.join("photo.jpg"), there.join("photo.jpg")).unwrap();
        } else {
            std::fs::write(there.join("photo.jpg"), &original).unwrap();
        }
        let before = s.catalog.photo(id).unwrap().embedded.clone();
        s.execute("folder.relocate", &json!({"path": src.to_string_lossy(), "to": there.to_string_lossy()})).unwrap();
        let p = s.catalog.photo(id).unwrap();
        if same_file {
            assert_eq!(p.embedded, before);
        } else {
            assert_eq!(p.content_hash.clone(), Some(bytes_hash(&original)));
            assert_eq!(p.embedded.as_ref().map(|stamp| stamp.file.get(TITLE).copied()), Some(title_print("Old")));
            assert_eq!(title_after_a_sync(&mut s, id), "New, and longer than it was");
        }
    }
}

// ---- a position: what goes with it when it moves or is cleared ----

/// A position with its altitude, a destination and a place name.
fn placed_packet() -> String {
    let there = lcc_meta::Gps { latitude: 51.5, longitude: -0.125, altitude: Some(35.0) };
    let mut xmp = lcc_meta::write_xmp(&lcc_meta::Metadata { gps: Some(there), ..Default::default() }, None);
    let at = xmp.rfind("  </rdf:Description>").unwrap();
    xmp.insert_str(
        at,
        "   <exif:GPSDestLatitude>48,51.000N</exif:GPSDestLatitude>\n   <exif:GPSDestLongitude>2,21.000E</exif:GPSDestLongitude>\n   <exif:GPSAreaInformation>Home</exif:GPSAreaInformation>\n",
    );
    xmp
}

/// [`imported`] with [`placed_packet`], GPS compared, and checked.
fn placed_photo(tag: &str) -> (lcc_testkit::TempDir, PathBuf, Session, PhotoId) {
    let (src, file, mut s, id) = imported(tag, Some(&placed_packet()), None);
    s.execute("library.embeddedMetadataPreferences", &json!({"gps": true})).unwrap();
    assert_eq!(state(&check(&mut s)), "inSync");
    (src, file, s, id)
}

#[test]
fn a_moved_position_leaves_the_old_places_altitude_behind() {
    let (_src, file, mut s, id) = placed_photo("gps-move");
    edit(&mut s, id, |m| m.gps = Some((-33.856_8, 151.215_3)));
    let r = write_selected(&mut s);
    assert_eq!(r["written"].as_u64(), Some(1), "{r}");
    let packet = packet_of(&file);
    assert!(!packet.contains("exif:GPSAltitude"), "{packet}");
    // what a sidecar keeps on a move as well
    assert!(packet.contains("exif:GPSDestLatitude") && packet.contains("exif:GPSAreaInformation"), "{packet}");
    assert_eq!(stated(&file).gps.and_then(|g| g.altitude), None);
}

#[test]
fn a_position_corrected_by_half_a_metre_keeps_its_altitude() {
    let (_src, file, mut s, id) = placed_photo("gps-nudge");
    edit(&mut s, id, |m| m.gps = Some((51.500_005, -0.125)));
    let r = write_selected(&mut s);
    assert_eq!(r["written"].as_u64(), Some(1), "{r}");
    assert_eq!(stated(&file).gps.and_then(|g| g.altitude), Some(35.0), "{}", packet_of(&file));
}

#[test]
fn a_cleared_position_takes_everything_that_says_where() {
    let (_src, file, mut s, id) = placed_photo("gps-clear");
    edit(&mut s, id, |m| m.gps = None);
    let r = write_selected(&mut s);
    assert_eq!(r["written"].as_u64(), Some(1), "{r}");
    assert!(!packet_of(&file).contains("exif:GPS"), "{}", packet_of(&file));
    assert_eq!(state(&check(&mut s)), "inSync");
}

// ---- face regions: what the app does not model ----

/// `faces(["Ada"])` with `extra` inside the region's entry.
fn face_with(extra: &str) -> String {
    let mut xmp = faces(&["Ada"]);
    let at = xmp.rfind("</rdf:li>").unwrap();
    xmp.insert_str(at, extra);
    xmp
}

/// A write that renames the face is held, the file stays, and only `overwrite` replaces the list.
fn people_are_held(s: &mut Session, id: PhotoId, file: &Path) {
    let bytes = std::fs::read(file).unwrap();
    edit(s, id, |m| m.regions.iter_mut().filter(|r| r.name.is_some()).for_each(|r| r.name = Some("Bea".into())));
    let r = write_selected(s);
    assert_eq!((&r["photos"][0]["held"], r["written"].as_u64()), (&json!(["people"]), Some(0)), "{r}");
    assert_eq!(std::fs::read(file).unwrap(), bytes);
    let r = write(s, json!({"confirm": true, "overwrite": true}));
    assert_eq!((r["written"].as_u64(), people_of(&stated(file).regions)), (Some(1), vec!["face\u{1f}Bea".to_string()]), "{r}");
}

#[test]
fn region_details_the_app_does_not_keep_are_not_dropped() {
    for (tag, extra) in [
        ("extensions", "<mwg-rs:Extensions rdf:parseType=\"Resource\"><mwg-rs:Other>42</mwg-rs:Other></mwg-rs:Extensions>"),
        ("barcode", "<mwg-rs:BarCodeValue>123</mwg-rs:BarCodeValue>"),
    ] {
        let (_src, file, mut s, id) = imported(&format!("region-{tag}"), Some(&face_with(extra)), None);
        assert_eq!(state(&check(&mut s)), "inSync");
        people_are_held(&mut s, id, &file);
    }
    // on the area too
    let mut xmp = faces(&["Ada"]);
    xmp = xmp.replacen("stArea:unit=", "stArea:d=\"0.1\" stArea:unit=", 1);
    let (_src, file, mut s, id) = imported("region-diameter", Some(&xmp), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    people_are_held(&mut s, id, &file);
}

/// The same number of unnamed boxes, and not the same boxes.
#[test]
fn an_unnamed_box_moved_by_another_program_is_not_replaced() {
    let listed = |second_x: f64| {
        let face = |x: f64, name: Option<&str>| lcc_meta::Region {
            rect: lcc_meta::Rect { x0: x, y0: 0.1, x1: x + 0.15, y1: 0.4 },
            kind: lcc_meta::RegionKind::Face,
            name: name.map(str::to_string),
            description: None,
        };
        with_element(&lcc_meta::regions_element(&[face(0.05, Some("Ada")), face(second_x, None)], Some((32, 24))).unwrap())
    };
    let (_src, file, mut s, id) = imported("region-moved", Some(&listed(0.4)), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    jpeg(&file, Some(&listed(0.75)), None);
    assert_eq!(state(&check(&mut s)), "inSync", "boxes without a name are no difference");
    people_are_held(&mut s, id, &file);
    // a box where the catalog has it is no reason to hold anything
    let (_src, file, mut s, id) = imported("region-stayed", Some(&listed(0.4)), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    edit(&mut s, id, |m| m.regions.iter_mut().filter(|r| r.name.is_some()).for_each(|r| r.name = Some("Bea".into())));
    let r = write_selected(&mut s);
    assert_eq!((r["written"].as_u64(), stated(&file).regions.len()), (Some(1), 2), "{r}");
    // and naming that box keeps it
    edit(&mut s, id, |m| m.regions.iter_mut().filter(|r| r.name.is_none()).for_each(|r| r.name = Some("Cleo".into())));
    let r = write_selected(&mut s);
    assert_eq!(
        (r["written"].as_u64(), people_of(&stated(&file).regions)),
        (Some(1), vec!["face\u{1f}Bea".to_string(), "face\u{1f}Cleo".to_string()]),
        "{r}"
    );
}

/// `faces(names)` with the last entry's area made unreadable.
fn faces_but_the_last(names: &[&str]) -> String {
    let xmp = faces(names);
    let at = xmp.rfind("stArea:w=").unwrap();
    format!("{}stArea:width={}", &xmp[..at], &xmp[at + "stArea:w=".len()..])
}

#[test]
fn a_read_of_a_partly_unreadable_region_list_removes_nobody() {
    let (_src, file, mut s, id) = imported("region-partial", Some(&faces(&["Ada", "Grace"])), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    let people = |s: &Session| people_of(&s.catalog.photo(id).unwrap().meta.regions);
    let both = people(&s);
    assert_eq!(both.len(), 2);
    jpeg(&file, Some(&faces_but_the_last(&["Ada", "Grace"])), None);
    for r in [read_selected(&mut s), sync(&mut s, json!({"confirm": true}))] {
        assert_eq!((&r["photos"][0]["held"], &r["photos"][0]["changed"]), (&json!(["people"]), &json!([])), "{r}");
        assert_eq!(people(&s), both);
    }
    assert_eq!(status(&mut s, id).0, "fileNewer", "it goes on being reported");
    // told to, it takes what can be read
    let r = read(&mut s, json!({"confirm": true, "overwrite": true}));
    assert_eq!((r["read"].as_u64(), people(&s)), (Some(1), vec!["face\u{1f}Ada".to_string()]), "{r}");
}

/// A list with an entry that can't be read loses nothing where every name the catalog has is among the rest.
#[test]
fn a_read_of_a_partly_unreadable_region_list_takes_added_names() {
    let (_src, file, mut s, id) = imported("region-partial-add", Some(&faces(&["Ada"])), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    jpeg(&file, Some(&faces_but_the_last(&["Ada", "Cara", "Dee"])), None);
    let r = read_selected(&mut s);
    assert_eq!((r["read"].as_u64(), r["held"].as_u64()), (Some(1), Some(0)), "{r}");
    assert_eq!(people_of(&s.catalog.photo(id).unwrap().meta.regions), ["face\u{1f}Ada", "face\u{1f}Cara"]);
}

// ---- a packet that is not all there, and headers an import reads ----

#[test]
fn a_cut_off_packet_is_unreadable_and_clears_nothing() {
    let whole = lcc_meta::write_xmp(
        &lcc_meta::Metadata {
            rating: Some(4),
            title: Some("Dunes at dawn".into()),
            caption: Some("Sand".into()),
            keywords: vec!["Beach".into()],
            ..Default::default()
        },
        None,
    );
    let (_src, file, mut s, id) = imported("cut-packet", Some(&whole), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    let before = s.catalog.photo(id).unwrap().meta.clone();
    // cut after the title, inside it, and before any property
    for cut in [whole.find("</dc:title>").unwrap() + "</dc:title>".len(), whole.find("at dawn").unwrap(), whole.find("<rdf:Description").unwrap()] {
        jpeg(&file, Some(&whole[..cut]), None);
        for r in [check(&mut s), read_selected(&mut s), sync(&mut s, json!({"confirm": true}))] {
            assert_eq!(state(&r), "unreadable", "cut at {cut}: {r}");
            assert_eq!(r["photos"][0]["why"], json!("its XMP packet is cut off or too large to be read whole"), "{r}");
        }
        assert_eq!(s.catalog.photo(id).unwrap().meta, before, "cut at {cut}");
        assert_eq!(s.catalog.photo(id).unwrap().rating, 4);
    }
    jpeg(&file, Some(&whole), None);
    assert_eq!(state(&check(&mut s)), "inSync");
}

/// Keys so long that the reader leaves properties out: what is left out is not a value that was removed.
#[test]
fn a_packet_too_large_to_read_whole_is_unreadable() {
    let name = "n".repeat(2000);
    let open: String = (0..12).map(|i| format!("<xmp:{name}{i} rdf:parseType=\"Resource\">")).collect();
    let close: String = (0..12).rev().map(|i| format!("</xmp:{name}{i}>")).collect();
    let leaves: String = (0..60).map(|i| format!("<xmp:leaf{i}>v</xmp:leaf{i}>")).collect();
    let xmp = with_element(&format!("{open}{leaves}{close}\n"));
    assert!(lcc_meta::parse_xmp(&xmp).unwrap().properties_truncated, "the fixture");
    let (_src, _file, mut s, _id) = imported("huge-packet", Some(&xmp), None);
    assert_eq!(state(&check(&mut s)), "unreadable");
}

/// A packet of blanks says nothing, and is no damaged one.
#[test]
fn a_blank_packet_is_no_cut_off_one() {
    let (_src, file, mut s, _id) = imported("blank-packet", None, None);
    let plain = std::fs::read(&file).unwrap();
    std::fs::write(&file, with_segment(&plain, 0xe1, b"http://ns.adobe.com/xap/1.0/\0    \0")).unwrap();
    assert_eq!(state(&check(&mut s)), "inSync");
}

/// `bytes` with `extra` put in at `at`.
fn inserted(bytes: &[u8], at: usize, extra: &[u8]) -> Vec<u8> {
    [&bytes[..at], extra, &bytes[at..]].concat()
}

/// Where the segment that holds the XMP packet ends.
fn after_xmp(bytes: &[u8]) -> usize {
    let signature = b"http://ns.adobe.com/xap/1.0/\0";
    let at = bytes.windows(signature.len()).position(|w| w == signature).unwrap();
    at - 2 + usize::from(u16::from_be_bytes([bytes[at - 2], bytes[at - 1]]))
}

#[test]
fn a_header_the_import_reads_is_compared_and_not_written() {
    let (_src, file, mut s, id) = imported("odd-header", Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    let plain = std::fs::read(&file).unwrap();
    // a second start-of-image marker, and a byte that is no marker after the packet
    for bytes in [inserted(&plain, 2, &[0xff, 0xd8]), inserted(&plain, after_xmp(&plain), &[0x00])] {
        std::fs::write(&file, &bytes).unwrap();
        assert_eq!(lcc_meta::extract(&bytes).title.as_deref(), Some("Before"), "the import reads it");
        let r = check(&mut s);
        assert_eq!(state(&r), "inSync", "{r}");
    }
    // a new value before such a byte is taken only when told to
    let changed = jpeg(&file, Some(&packet(2, "There")), None);
    std::fs::write(&file, inserted(&changed, after_xmp(&changed), &[0x00])).unwrap();
    let r = read_selected(&mut s);
    assert_eq!((&r["photos"][0]["held"], title(&s, id).as_str()), (&json!(["title"]), "Before"), "{r}");
    let r = read(&mut s, json!({"confirm": true, "overwrite": true}));
    assert_eq!((r["read"].as_u64(), title(&s, id).as_str()), (Some(1), "There"), "{r}");
    // the writer still refuses both
    for bytes in [inserted(&plain, 2, &[0xff, 0xd8]), inserted(&plain, after_xmp(&plain), &[0x00])] {
        std::fs::write(&file, &bytes).unwrap();
        edit(&mut s, id, |m| m.title.push('!'));
        refused(&mut s, id, &file, "unreadable");
    }
}

/// A byte that is no marker hides everything behind it: what is not seen is not taken for removed.
#[test]
fn a_header_that_stops_early_clears_nothing() {
    let (_src, file, mut s, id) = imported("early-stop", Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    let plain = std::fs::read(&file).unwrap();
    // a comment, then the stray byte: the packet is behind it
    std::fs::write(&file, inserted(&with_segment(&plain, 0xfe, b"c"), 7, &[0x00])).unwrap();
    for p in [json!({"confirm": true}), json!({"confirm": true, "overwrite": true})] {
        let r = read(&mut s, p);
        assert_eq!((&r["photos"][0]["held"], r["read"].as_u64()), (&json!(["rating", "title"]), Some(0)), "{r}");
        assert_eq!((title(&s, id).as_str(), s.catalog.photo(id).unwrap().rating), ("Before", 2));
    }
    // nothing at all before it: no header to compare
    std::fs::write(&file, inserted(&plain, 2, &[0x00])).unwrap();
    assert_eq!(state(&check(&mut s)), "unreadable");
}

// ---- the preview says what the write will ----

#[test]
fn a_write_preview_says_what_the_write_would_refuse() {
    let (_src, file, mut s, id) = imported("preview-refusal", Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    let plain = std::fs::read(&file).unwrap();
    edit(&mut s, id, |m| m.title = "After".into());
    for (reason, why, bytes) in [
        ("trailingData", crate::embedded_sync::reasons::TRAILING_DATA, [plain.as_slice(), b"a second picture".as_slice()].concat()),
        ("unreadable", crate::embedded_sync::reasons::INVALID_JPEG, plain[..plain.len() - 2].to_vec()),
    ] {
        std::fs::write(&file, &bytes).unwrap();
        let r = write(&mut s, json!({}));
        let row = &r["photos"][0];
        assert_eq!((r["plan"]["write"].as_u64(), row["problem"].as_str(), row["why"].as_str()), (Some(0), Some(reason), Some(why)), "{r}");
        assert_eq!(std::fs::read(&file).unwrap(), bytes);
        assert_eq!((status(&mut s, id).1, problem(&mut s, id)), (true, None), "a preview records no refusal");
        assert_eq!(listing(file.parent().unwrap()), ["photo.jpg"]);
    }
}

// ---- a label under its colour's name ----

/// Names red "Urgent" in the catalog's label set.
fn red_is_urgent(s: &mut Session) {
    s.execute("label.setNames", &json!({"names": {"red": "Urgent"}})).unwrap();
}

/// A JPEG whose packet says `xmp:Label` `name`.
fn labelled(name: &str) -> String {
    lcc_meta::write_xmp(&lcc_meta::Metadata { label: Some(name.into()), title: Some("L".into()), ..Default::default() }, None)
}

/// A session whose label set names red "Urgent", with a JPEG labelled "Red" imported afterwards.
fn urgent_photo(tag: &str, lazy: bool) -> (lcc_testkit::TempDir, PathBuf, Session, PhotoId) {
    let src = temp_dir(&format!("emb-{tag}"));
    let file = src.join("photo.jpg");
    jpeg(&file, Some(&labelled("Red")), None);
    let mut s = Session::new().with_fs();
    red_is_urgent(&mut s);
    if lazy {
        turn_on(&mut s);
    }
    s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = only(&s);
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().label, Some(ColorLabel::Red), "the import reads the colour's name");
    (src, file, s, id)
}

fn relabel(s: &mut Session, id: PhotoId, label: ColorLabel) {
    s.commit("Label", Op::SetLabel { id, label: Some(label) }).unwrap();
}

#[test]
fn a_label_under_its_colours_name_agrees_and_a_later_change_is_written() {
    let (_src, file, mut s, id) = urgent_photo("alias", false);
    let bytes = std::fs::read(&file).unwrap();
    let r = check(&mut s);
    assert_eq!((state(&r), &r["photos"][0]["changed"]), ("inSync", &json!([])), "{r}");
    assert_eq!((status(&mut s, id), std::fs::read(&file).unwrap()), (("inSync".to_string(), false), bytes));
    relabel(&mut s, id, ColorLabel::Green);
    assert_eq!(status(&mut s, id), ("catalogNewer".to_string(), true));
    let r = write_selected(&mut s);
    assert_eq!((r["written"].as_u64(), stated(&file).label.as_deref()), (Some(1), Some("Green")), "{r}");
}

#[test]
fn a_label_changed_before_the_first_look_is_written() {
    let (_src, file, mut s, id) = urgent_photo("alias-lazy", true);
    relabel(&mut s, id, ColorLabel::Green);
    let r = flush(&mut s, json!({"confirm": true}));
    assert_eq!((r["written"].as_u64(), stated(&file).label.as_deref()), (Some(1), Some("Green")), "{r}");
}

/// Renaming the label set after the two agreed is still the catalog's change.
#[test]
fn a_renamed_label_set_is_still_written_over_the_colours_name() {
    let (_src, file, mut s, id) = urgent_photo("alias-rename", false);
    assert_eq!(state(&check(&mut s)), "inSync");
    s.execute("label.setNames", &json!({"names": {"red": "Hot"}})).unwrap();
    assert_eq!(status(&mut s, id), ("catalogNewer".to_string(), true));
    let r = write_selected(&mut s);
    assert_eq!((r["written"].as_u64(), stated(&file).label.as_deref()), (Some(1), Some("Hot")), "{r}");
}

// ---- a refusal that stands, looked at again ----

/// The refusal stays reported and off the queue.
fn still_refused(s: &mut Session, id: PhotoId, reason: &str) {
    check(s);
    assert_eq!((problem(s, id).as_deref(), shown(s, "problem"), status(s, id).1), (Some(reason), Some(1), false), "{reason}");
}

#[test]
fn a_check_keeps_a_refusal_until_the_file_is_fixed() {
    let (_src, file, mut s, id) = imported("refused-readonly", Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    edit(&mut s, id, |m| m.title = "After".into());
    let original = std::fs::metadata(&file).unwrap().permissions();
    let mut read_only = original.clone();
    read_only.set_readonly(true);
    std::fs::set_permissions(&file, read_only).unwrap();
    refused(&mut s, id, &file, "readOnly");
    still_refused(&mut s, id, "readOnly");
    still_refused(&mut s, id, "readOnly");
    std::fs::set_permissions(&file, original).unwrap();
    check(&mut s);
    assert_eq!((problem(&mut s, id), status(&mut s, id).1), (None, true));

    // another picture in the file: seen from its header too
    let plain = std::fs::read(&file).unwrap();
    std::fs::write(&file, with_segment(&plain, 0xe2, b"MPF\0II*\0")).unwrap();
    refused(&mut s, id, &file, "multiPicture");
    still_refused(&mut s, id, "multiPicture");
    std::fs::write(&file, &plain).unwrap();
    check(&mut s);
    assert_eq!((problem(&mut s, id), status(&mut s, id).1), (None, true));

    // what only the whole file shows is looked for in the whole file
    for (reason, bytes) in [("trailingData", [plain.as_slice(), b"more".as_slice()].concat()), ("unreadable", plain[..plain.len() - 2].to_vec())] {
        std::fs::write(&file, &bytes).unwrap();
        refused(&mut s, id, &file, reason);
        still_refused(&mut s, id, reason);
        assert_eq!(std::fs::read(&file).unwrap(), bytes);
        std::fs::write(&file, &plain).unwrap();
        check(&mut s);
        assert_eq!((problem(&mut s, id), status(&mut s, id).1), (None, true), "{reason}");
    }
    assert_eq!(write_selected(&mut s)["written"].as_u64(), Some(1));
    assert_eq!((problem(&mut s, id), status(&mut s, id)), (None, ("inSync".to_string(), false)));
}

/// A held value stays held on every look until the file would take it.
#[test]
fn a_check_keeps_a_held_change_until_the_file_takes_it() {
    let (_src, file, mut s, id) = imported("refused-held", Some(&face_with("<mwg-rs:BarCodeValue>1</mwg-rs:BarCodeValue>")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    edit(&mut s, id, |m| m.regions.iter_mut().for_each(|r| r.name = Some("Bea".into())));
    assert_eq!(write_selected(&mut s)["held"].as_u64(), Some(1));
    still_refused(&mut s, id, "held");
    // a preview and a sync look again too
    write(&mut s, json!({}));
    sync(&mut s, json!({"confirm": true}));
    assert_eq!((problem(&mut s, id).as_deref(), status(&mut s, id).1), (Some("held"), false));
    jpeg(&file, Some(&faces(&["Ada"])), None);
    check(&mut s);
    assert_eq!((problem(&mut s, id), status(&mut s, id).1), (None, true));
}

/// A change without a baseline, over a file that says something else, is not queued again by a look.
#[test]
fn a_check_keeps_a_change_without_a_baseline_held() {
    let src = temp_dir("emb-refused-unbased");
    let file = src.join("photo.jpg");
    jpeg(&file, Some(&packet(2, "Imported")), None);
    let mut s = Session::new().with_fs();
    turn_on(&mut s);
    s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = only(&s);
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    edit(&mut s, id, |m| m.title = "Here".into());
    jpeg(&file, Some(&packet(2, "There")), None);
    flush(&mut s, json!({"confirm": true}));
    still_refused(&mut s, id, "held");
    // the file as it was imported again: the catalog is the side that moved
    jpeg(&file, Some(&packet(2, "Imported")), None);
    check(&mut s);
    assert_eq!((problem(&mut s, id), status(&mut s, id)), (None, ("catalogNewer".to_string(), true)));
}

/// A header that could not be read once can be: the write that was refused for it waits again.
#[test]
fn a_check_lifts_a_refusal_for_a_header_that_reads_again() {
    let (_src, file, mut s, id) = imported("refused-header", Some(&packet(2, "Before")), None);
    assert_eq!(state(&check(&mut s)), "inSync");
    let plain = std::fs::read(&file).unwrap();
    edit(&mut s, id, |m| m.title = "After".into());
    std::fs::write(&file, vec![0x5au8; 512]).unwrap();
    refused(&mut s, id, &file, "unreadable");
    still_refused_unreadable(&mut s, id);
    std::fs::write(&file, &plain).unwrap();
    let r = check(&mut s);
    assert_eq!((state(&r), problem(&mut s, id), status(&mut s, id).1), ("catalogNewer", None, true), "{r}");
}

fn still_refused_unreadable(s: &mut Session, id: PhotoId) {
    let r = check(s);
    assert_eq!((state(&r), problem(s, id).as_deref(), status(s, id).1), ("unreadable", Some("unreadable"), false), "{r}");
}

/// A file that is gone for one look and back for the next is not said to be gone for ever because a write was refused for
/// another reason.
#[test]
fn a_check_says_missing_only_while_the_file_of_a_refused_change_is_gone() {
    let src = temp_dir("emb-refused-gone");
    let file = src.join("photo.jpg");
    jpeg(&file, Some(&packet(2, "Imported")), None);
    let mut s = Session::new().with_fs();
    turn_on(&mut s);
    s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = only(&s);
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    edit(&mut s, id, |m| m.title = "Here".into());
    jpeg(&file, Some(&packet(2, "There")), None);
    flush(&mut s, json!({"confirm": true}));
    still_refused(&mut s, id, "held");
    let away = src.join("away.jpg");
    for (bytes, reason) in [(None, "missing"), (Some(vec![0x5au8; 64]), "unreadable")] {
        std::fs::rename(&file, &away).unwrap();
        if let Some(bytes) = bytes {
            std::fs::write(&file, bytes).unwrap();
        }
        check(&mut s);
        assert_eq!(problem(&mut s, id).as_deref(), Some(reason));
        let _ = std::fs::remove_file(&file);
        std::fs::rename(&away, &file).unwrap();
        still_refused(&mut s, id, "held");
    }
}

/// A write that was refused once and then fails for a reason that passes waits again: it is not left off the queue with
/// nothing said of it.
#[test]
fn a_refused_change_waits_again_after_a_failure_that_passes() {
    for how in ["changedMeanwhile", "gone"] {
        let (src, file, mut s, id) = imported(&format!("refused-passing-{how}"), Some(&packet(2, "Before")), None);
        assert_eq!(state(&check(&mut s)), "inSync");
        edit(&mut s, id, |m| m.title = "After".into());
        let original = std::fs::metadata(&file).unwrap().permissions();
        let mut locked = original.clone();
        locked.set_readonly(true);
        std::fs::set_permissions(&file, locked).unwrap();
        refused(&mut s, id, &file, "readOnly");
        std::fs::set_permissions(&file, original).unwrap();
        let r = if how == "gone" {
            let away = src.join("away.jpg");
            std::fs::rename(&file, &away).unwrap();
            let r = write_selected(&mut s);
            std::fs::rename(&away, &file).unwrap();
            r
        } else {
            let _other = Meanwhile::new(|path| {
                let bytes = std::fs::read(path).unwrap();
                std::fs::write(path, with_segment(&bytes, 0xfe, b"touched")).unwrap();
            });
            write_selected(&mut s)
        };
        assert_eq!((r["written"].as_u64(), r["failed"].as_u64()), (Some(0), Some(1)), "{how}: {r}");
        assert!(status(&mut s, id).1, "{how}: it waits again");
        assert_eq!(flush(&mut s, json!({"confirm": true}))["written"].as_u64(), Some(1), "{how}");
    }
}

/// Another app's reject that the photo took over, then turned into a pick with stars: a write states both, so a check
/// that finds the file writable again lifts the refusal.
#[test]
fn a_check_lifts_a_refusal_where_the_flag_takes_back_a_reject_along_with_the_stars() {
    let (_src, file, mut s, id) = imported("refused-unreject", Some(&packet(-1, "Kept")), None);
    s.execute("library.embeddedMetadataPreferences", &json!({"pick": true})).unwrap();
    assert_eq!(state(&check(&mut s)), "inSync");
    s.commit("Flag", Op::SetFlag { id, flag: Flag::Pick }).unwrap();
    s.commit("Marks", Op::SetRating { id, rating: 3 }).unwrap();
    let original = std::fs::metadata(&file).unwrap().permissions();
    let mut locked = original.clone();
    locked.set_readonly(true);
    std::fs::set_permissions(&file, locked).unwrap();
    refused(&mut s, id, &file, "readOnly");
    still_refused(&mut s, id, "readOnly");
    std::fs::set_permissions(&file, original).unwrap();
    check(&mut s);
    assert_eq!((problem(&mut s, id), status(&mut s, id).1), (None, true));
    assert_eq!(write_selected(&mut s)["written"].as_u64(), Some(1));
    assert_eq!(stated(&file).rating, Some(3));
}

// ---- a photo that agreed with its file goes on agreeing ----

/// Files of the kinds the reading and writing rules treat with care. Unchanged since their import, they are in sync on
/// every look, none waits to be written and none is written.
#[test]
fn an_unchanged_photo_with_metadata_of_any_shape_stays_in_sync_and_unwritten() {
    let src = temp_dir("emb-unchanged");
    let files = [
        ("placed.jpg", placed_packet()),
        ("extensions.jpg", face_with("<mwg-rs:Extensions rdf:parseType=\"Resource\"><mwg-rs:Other>42</mwg-rs:Other></mwg-rs:Extensions>")),
        ("partial.jpg", faces_but_the_last(&["Ada", "Grace"])),
        ("red.jpg", labelled("Red")),
        ("plain.jpg", packet(3, "Plain")),
    ];
    let mut paths: Vec<PathBuf> = files.iter().map(|(name, _)| src.join(name)).collect();
    for (path, (_, xmp)) in paths.iter().zip(&files) {
        jpeg(path, Some(xmp), None);
    }
    let twice = src.join("twice.jpg");
    let bytes = jpeg(&twice, Some(&packet(1, "Twice")), None);
    std::fs::write(&twice, inserted(&bytes, 2, &[0xff, 0xd8])).unwrap();
    paths.push(twice);
    let before: Vec<Vec<u8>> = paths.iter().map(|p| std::fs::read(p).unwrap()).collect();

    let mut s = Session::new().with_fs();
    s.execute("library.embeddedMetadataPreferences", &json!({"gps": true})).unwrap();
    red_is_urgent(&mut s);
    turn_on(&mut s);
    let named: Vec<String> = paths.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    s.execute("library.import", &json!({"paths": named})).unwrap();
    for _ in 0..2 {
        let r = s.execute("photo.checkEmbeddedMetadata", &json!({"scope": "all"})).unwrap();
        assert_eq!((r["counts"]["inSync"].as_u64(), r["pending"].as_u64()), (Some(6), Some(0)), "{r}");
        settle(&mut s);
    }
    let r = flush(&mut s, json!({"confirm": true}));
    assert_eq!(r["written"].as_u64().unwrap_or(0), 0, "{r}");
    assert_eq!(shown(&mut s, "problem"), Some(0));
    for (path, bytes) in paths.iter().zip(&before) {
        assert_eq!(&std::fs::read(path).unwrap(), bytes, "{}", path.display());
    }
}
