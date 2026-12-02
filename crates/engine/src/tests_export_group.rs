//! FX-214 and FX-216: a photo's file and its sidecars are written as a group also under Overwrite (and for a sink with no
//! folder of its own), and `Exported::save` writes an export to a path as the Placer does: the same guard, the same names.

use serde_json::json;

use crate::Session;
use crate::export::{Conflict, Destination, ExportFormat, ExportOptions, export_batch_outcome, export_photo, write_file};
use crate::tests_xmp::temp_dir;

fn jpeg(level: u8) -> Vec<u8> {
    let pixels = [level; 12];
    let image = lcc_codecs::EncodeImage::new(2, 2, 3, lcc_codecs::Samples::U8(&pixels));
    lcc_codecs::encode_jpeg(&image, 90, lcc_codecs::ChromaSubsampling::S444, &Default::default()).unwrap()
}

/// `dir/src/IMG_7.jpg` imported, with an edit (so an Original export has a sidecar).
fn library(tag: &str) -> (Session, lcc_catalog::PhotoId, lcc_testkit::TempDir, std::path::PathBuf) {
    let dir = temp_dir(tag);
    let src = dir.join("src").join("IMG_7.jpg");
    std::fs::create_dir_all(src.parent().unwrap()).unwrap();
    std::fs::write(&src, jpeg(96)).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    s.execute("develop.set", &json!({"ids": [id.0], "control": "light.exposure", "value": 1.0})).unwrap();
    (s, id, dir, src)
}

fn names(dir: &std::path::Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

/// The first photo's entry of an Overwrite Original export into `out`, the sink failing the file named `.fail` (the
/// extension; `None`: no failure).
fn overwrite(s: &mut Session, id: lcc_catalog::PhotoId, out: &std::path::Path, fail: Option<&str>) -> (crate::export::BatchOutcome, usize) {
    let o = ExportOptions { format: ExportFormat::Original, naming: "{name}".into(), conflict: Conflict::Overwrite, ..Default::default() };
    let to = Destination::on_disk(out.to_string_lossy().into(), None);
    let mut writes = 0;
    let mut sink = |p: &str, b: &[u8]| {
        writes += 1;
        if fail.is_some_and(|x| std::path::Path::new(p).extension().is_some_and(|e| e == x)) {
            return Err(format!("{p}: disk full"));
        }
        write_file(p, b)
    };
    let outcome = export_batch_outcome(s, &[id], &o, &to, &mut sink, &|p| std::path::Path::new(p).exists()).unwrap();
    (outcome, writes)
}

/// FX-214: an Original export under Overwrite into a folder with nothing of it: when its sidecar can't be written the
/// copy is removed again (an Original copy without its edits is not what was asked for), and the error names the sidecar
/// and says so. Before, the copy stayed, unreported.
#[test]
fn overwrite_removes_a_new_copy_whose_sidecar_failed() {
    let (mut s, id, dir, _) = library("group-fresh");
    let out = dir.join("out");
    let (outcome, writes) = overwrite(&mut s, id, &out, Some("xmp"));
    assert_eq!(writes, 2, "the file, then the sidecar that failed");
    let error = outcome.files[0]["error"].as_str().unwrap();
    assert!(error.contains("IMG_7.xmp: disk full"), "names the sidecar: {error}");
    assert!(error.contains("IMG_7.jpg removed again"), "says what became of the copy: {error}");
    assert!(outcome.files[0].get("kept").is_none(), "{:?}", outcome.files);
    assert!(!outcome.wrote_any());
    assert!(names(&out).is_empty(), "nothing left: {:?}", names(&out));
}

/// FX-214: under Overwrite over a file and sidecar of an earlier run, a sidecar that can't be written leaves the new file
/// (the old one can't be put back): the photo is an error naming the sidecar and the file that stays, the file is listed
/// as `kept`, and a later photo of the batch never takes its name. The earlier sidecar is as it was.
#[test]
fn overwrite_reports_the_file_that_stays_when_its_sidecar_failed() {
    let (mut s, id, dir, _) = library("group-replaced");
    let out = dir.join("out");
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(out.join("IMG_7.jpg"), b"last week's copy").unwrap();
    std::fs::write(out.join("IMG_7.xmp"), b"last week's edits").unwrap();
    let (outcome, _) = overwrite(&mut s, id, &out, Some("xmp"));
    let entry = &outcome.files[0];
    let error = entry["error"].as_str().unwrap();
    assert!(error.contains("IMG_7.xmp: disk full"), "{error}");
    assert!(error.contains("written and kept"), "{error}");
    let kept = entry["kept"].as_array().unwrap();
    assert_eq!(kept.len(), 1, "{entry}");
    assert!(kept[0].as_str().unwrap().ends_with("IMG_7.jpg"), "{entry}");
    assert!(!outcome.wrote_any(), "a photo with a missing sidecar is not an exported photo");
    assert_ne!(std::fs::read(out.join("IMG_7.jpg")).unwrap(), b"last week's copy", "the new copy replaced it");
    assert_eq!(std::fs::read(out.join("IMG_7.xmp")).unwrap(), b"last week's edits", "the sidecar is as it was");
    assert_eq!(names(&out), ["IMG_7.jpg", "IMG_7.xmp"], "no temp file left");
}

/// FX-214: a main file that can't be written leaves the earlier files as they were, and nothing is `kept`.
#[test]
fn overwrite_whose_file_failed_changes_nothing() {
    let (mut s, id, dir, _) = library("group-main-fails");
    let out = dir.join("out");
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(out.join("IMG_7.jpg"), b"last week's copy").unwrap();
    std::fs::write(out.join("IMG_7.xmp"), b"last week's edits").unwrap();
    let (outcome, writes) = overwrite(&mut s, id, &out, Some("jpg"));
    assert_eq!(writes, 1, "the sidecar is not written after a file that failed");
    assert!(outcome.files[0]["error"].as_str().unwrap().contains("IMG_7.jpg: disk full"), "{:?}", outcome.files);
    assert!(outcome.files[0].get("kept").is_none());
    assert_eq!(std::fs::read(out.join("IMG_7.jpg")).unwrap(), b"last week's copy");
    assert_eq!(std::fs::read(out.join("IMG_7.xmp")).unwrap(), b"last week's edits");
}

/// FX-214: the same for a destination with no folder of its own (`write_new: None`): files are never removed there (the
/// sink's names mean nothing on this disk), and the file that stays is reported.
#[test]
fn a_sink_without_a_folder_reports_the_file_that_stays() {
    let (mut s, id, dir, _) = library("group-sink");
    let out = dir.join("out");
    let o = ExportOptions { format: ExportFormat::Original, naming: "{name}".into(), conflict: Conflict::Overwrite, ..Default::default() };
    let to = Destination { dir: out.to_string_lossy().into(), exact: None, ..Default::default() };
    let mut sink = |p: &str, b: &[u8]| if p.ends_with(".xmp") { Err(format!("{p}: disk full")) } else { write_file(p, b) };
    let outcome = export_batch_outcome(&mut s, &[id], &o, &to, &mut sink, &|p| std::path::Path::new(p).exists()).unwrap();
    assert!(outcome.files[0]["error"].as_str().unwrap().contains("IMG_7.xmp: disk full"), "{:?}", outcome.files);
    assert_eq!(outcome.files[0]["kept"].as_array().map(Vec::len), Some(1), "{:?}", outcome.files);
    assert_eq!(names(&out), ["IMG_7.jpg"]);
}

/// FX-216: `Exported::save` names the sidecar as the Placer does (the stem rule: everything before the last dot), writes
/// the file and the sidecar, and replaces what it finds.
#[test]
fn save_writes_the_file_and_its_sidecar_as_the_placer_names_them() {
    let (mut s, id, dir, _) = library("save-names");
    let e = export_photo(&mut s, id, &ExportOptions { format: ExportFormat::Original, ..Default::default() }, 1).unwrap();
    assert_eq!(e.sidecars.len(), 1);
    let out = dir.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let target = out.join("album.v1.final.jpg");
    std::fs::write(out.join("album.v1.final.xmp"), b"earlier").unwrap();
    let sidecars = e.save(&target.to_string_lossy(), &s.original_guard()).unwrap();
    assert_eq!(sidecars, [out.join("album.v1.final.xmp").to_string_lossy()]);
    assert_eq!(names(&out), ["album.v1.final.jpg", "album.v1.final.xmp"]);
    assert_eq!(std::fs::read(&target).unwrap(), e.bytes);
    assert_eq!(std::fs::read(out.join("album.v1.final.xmp")).unwrap(), e.sidecars[0].1, "replaced");
}

/// FX-216: `Exported::save` never writes over a catalogued original or its sidecar, and writes nothing when one of its
/// files would: `IMG_7.tif` is free, but its sidecar `IMG_7.xmp` is the original's (once it exists), so nothing is
/// written, not even the `.tif`. Before, `save` had no guard (each caller kept its own).
#[test]
fn save_refuses_an_original_and_its_sidecar_and_writes_nothing() {
    let (mut s, id, dir, src) = library("save-guard");
    let e = export_photo(&mut s, id, &ExportOptions { format: ExportFormat::Original, ..Default::default() }, 1).unwrap();
    let sidecar = src.with_extension("xmp");
    std::fs::write(&sidecar, b"the original's sidecar").unwrap();
    let before = std::fs::read(&src).unwrap();
    let guard = s.original_guard();
    // the original itself, its sidecar named as a file, and a new file whose sidecar is the original's
    for target in [src.clone(), sidecar.clone(), src.with_extension("tif")] {
        let err = e.save(&target.to_string_lossy(), &guard).unwrap_err();
        assert!(err.contains("original"), "{target:?}: {err}");
    }
    assert_eq!(std::fs::read(&src).unwrap(), before);
    assert_eq!(std::fs::read(&sidecar).unwrap(), b"the original's sidecar");
    assert!(!src.with_extension("tif").exists(), "nothing written for a group one of whose files is refused");
    drop(dir);
}

/// FX-216 / FX-214: `Exported::save` is all or none for what it creates too: a sidecar that can't be written (its name is
/// a folder) leaves no copy of the file.
#[test]
fn save_whose_sidecar_fails_leaves_no_new_file() {
    let (mut s, id, dir, _) = library("save-sidecar-fails");
    let e = export_photo(&mut s, id, &ExportOptions { format: ExportFormat::Original, ..Default::default() }, 1).unwrap();
    let out = dir.join("out");
    std::fs::create_dir_all(out.join("copy.xmp")).unwrap();
    let err = e.save(&out.join("copy.jpg").to_string_lossy(), &s.original_guard()).unwrap_err();
    assert!(err.contains("copy.xmp"), "names the sidecar: {err}");
    assert_eq!(names(&out), ["copy.xmp"], "no copy without its sidecar");
}

/// FX-214: a file that stays although its photo failed is taken: the next photo of the batch, with the same file name,
/// takes the next free name instead of replacing it (as it does for a file the batch wrote).
#[test]
fn the_next_photo_does_not_replace_a_file_that_stays() {
    let (mut s, first, dir, _) = library("group-taken");
    let src2 = dir.join("src2").join("IMG_7.jpg");
    std::fs::create_dir_all(src2.parent().unwrap()).unwrap();
    std::fs::write(&src2, jpeg(200)).unwrap();
    s.execute("library.import", &json!({"paths": [src2.to_string_lossy()]})).unwrap();
    let second = s.catalog.photos().map(|p| p.id).find(|i| *i != first).expect("a second photo (not a duplicate)");
    let out = dir.join("out");
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(out.join("IMG_7.jpg"), b"last week's copy").unwrap();
    std::fs::write(out.join("IMG_7.xmp"), b"last week's edits").unwrap();
    let o = ExportOptions { format: ExportFormat::Original, naming: "{name}".into(), conflict: Conflict::Overwrite, ..Default::default() };
    let to = Destination::on_disk(out.to_string_lossy().into(), None);
    let items = crate::export::prepare_batch(&mut s, &[first, second], &o).unwrap();
    let mut failed = false;
    let mut sink = |p: &str, b: &[u8]| {
        if p.ends_with(".xmp") && !std::mem::replace(&mut failed, true) {
            return Err(format!("{p}: disk full"));
        }
        write_file(p, b)
    };
    let outcome = crate::export::run_batch_outcome(items, &o, &to, &mut sink, &|p| std::path::Path::new(p).exists(), false, &mut |_, _| true);
    assert_eq!(outcome.files.len(), 2, "{:?}", outcome.files);
    assert!(outcome.files[0]["error"].is_string() && outcome.files[0]["kept"].is_array(), "{:?}", outcome.files);
    let second_path = outcome.files[1]["path"].as_str().unwrap();
    assert!(second_path.ends_with("IMG_7-2.jpg"), "{:?}", outcome.files);
    assert_eq!(names(&out), ["IMG_7-2.jpg", "IMG_7-2.xmp", "IMG_7.jpg", "IMG_7.xmp"]);
    assert_ne!(std::fs::read(out.join("IMG_7.jpg")).unwrap(), b"last week's copy", "the first photo's new file is still there");
}
