//! Metadata ▸ Update DNG Preview & Metadata (`photo.updateDngPreview`): the file is rewritten with a
//! preview and the photo's XMP and the raw stays what it was; files that must not be touched are left
//! byte for byte as they were.

use std::path::PathBuf;

use serde_json::{Value, json};

use crate::Session;
use crate::tests_xmp::{synthetic_dng_with, temp_dir};

/// A session holding the one DNG `bytes` written to a scratch folder.
fn with_dng(tag: &str, bytes: &[u8]) -> (Session, lcc_testkit::TempDir, PathBuf) {
    let dir = temp_dir(tag);
    let file = dir.join("shot.dng");
    std::fs::write(&file, bytes).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    (s, dir, file)
}

fn pixels(file: &[u8]) -> Vec<u16> {
    match lcc_raw::decode(file).unwrap().data {
        lcc_raw::RawData::U16(v) => v,
        other => panic!("unexpected data {other:?}"),
    }
}

fn xmp_of(file: &[u8]) -> String {
    String::from_utf8(lcc_raw::dngupdate::embedded_xmp(file).unwrap().expect("an embedded XMP packet")).unwrap()
}

#[test]
fn the_dng_gets_a_preview_and_the_current_xmp_merged_and_keeps_its_raw() {
    // (another writer's XMP is already in the file)
    let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
      <rdf:Description rdf:about="" xmlns:foo="http://example.com/foo/" foo:Keep="precious"/></rdf:RDF></x:xmpmeta>"#;
    let original = synthetic_dng_with(Some(xmp), lcc_meta::Metadata::default());
    let (mut s, dir, file) = with_dng("dng-update", &original);
    s.execute("photo.rate", &json!({"rating": 4})).unwrap();
    // bad parameters are reported, and change nothing
    for bad in [json!({"longEdge": 10}), json!({"longEdge": "big"}), json!({"quality": 0}), json!({"quality": 101}), json!({"ids": ["x"]})] {
        assert!(s.execute("photo.updateDngPreview", &bad).is_err(), "{bad}");
    }
    assert_eq!(std::fs::read(&file).unwrap(), original, "a refused update leaves the file alone");
    let r = s.execute("photo.updateDngPreview", &json!({})).unwrap();
    assert_eq!(r["updated"].as_array().map(Vec::len), Some(1), "{r}");
    assert_eq!(r["updated"][0]["replacedPreviews"], 0);
    let after = std::fs::read(&file).unwrap();
    assert_eq!(pixels(&after), pixels(&original), "the raw decodes the same");
    assert!(xmp_of(&after).contains("Rating"), "the rating is in the embedded XMP");
    assert!(xmp_of(&after).contains("precious"), "the other writer's XMP in the file is kept: {}", xmp_of(&after));
    let tiff = lcc_tiff::Tiff::parse(&after).unwrap();
    let preview = tiff.ifds[0].sub_ifds.last().expect("a preview IFD");
    let (at, len) = (preview.u32(lcc_tiff::tags::STRIP_OFFSETS).unwrap() as usize, preview.u32(lcc_tiff::tags::STRIP_BYTE_COUNTS).unwrap() as usize);
    assert_eq!(after.get(at..at + 2), Some(&[0xFF, 0xD8][..]), "a JPEG preview");
    assert!(len > 100);
    // the update leaves no activity row behind, and a second one replaces the preview
    assert!(s.activity.list().is_empty());
    let again = s.execute("photo.updateDngPreview", &json!({"longEdge": 512})).unwrap();
    assert_eq!(again["updated"][0]["replacedPreviews"], 1, "{again}");
    let twice = std::fs::read(&file).unwrap();
    assert_eq!(lcc_tiff::Tiff::parse(&twice).unwrap().ifds[0].sub_ifds.len(), 1);
    assert_eq!(pixels(&twice), pixels(&original));
    let r: Value = s.execute("photo.updateDngPreview", &json!({"quality": 60})).unwrap();
    assert_eq!(r["failed"].as_array().map(Vec::len), Some(0));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn files_it_must_not_touch_are_left_byte_for_byte() {
    // a photo that is not a DNG
    let mut demo = Session::with_demo();
    let e = demo.execute("photo.updateDngPreview", &json!({})).unwrap_err().to_string();
    assert!(e.contains("DNG"), "{e}");
    // Written by Adobe software
    let good = synthetic_dng_with(None, lcc_meta::Metadata::default());
    let sw = lcc_tiff::Tiff::parse(&good).unwrap().ifds[0].get(lcc_tiff::tags::SOFTWARE).unwrap().offset as usize;
    let mut adobe = good.clone();
    adobe[sw..sw + 5].copy_from_slice(b"Adobe");
    let (mut s, dir, file) = with_dng("dng-update-adobe", &adobe);
    let e = s.execute("photo.updateDngPreview", &json!({})).unwrap_err().to_string();
    assert!(e.contains("Adobe"), "{e}");
    assert_eq!(std::fs::read(&file).unwrap(), adobe);
    assert!(s.activity.list().is_empty());
    let _ = std::fs::remove_dir_all(&dir);

    // an embedded XMP packet that cannot be read
    let (mut s, dir, file) = with_dng("dng-update-badxmp", &synthetic_dng_with(Some("<x:xmpmeta><unclosed"), lcc_meta::Metadata::default()));
    let before = std::fs::read(&file).unwrap();
    let e = s.execute("photo.updateDngPreview", &json!({})).unwrap_err().to_string();
    assert!(e.contains("XMP"), "{e}");
    assert_eq!(std::fs::read(&file).unwrap(), before);
    let _ = std::fs::remove_dir_all(&dir);

    // a damaged file: an error, no panic, no change
    let mut cut = good.clone();
    cut.truncate(good.len() / 2);
    let (mut s, dir, file) = with_dng("dng-update-cut", &good);
    std::fs::write(&file, &cut).unwrap();
    assert!(s.execute("photo.updateDngPreview", &json!({})).is_err());
    assert_eq!(std::fs::read(&file).unwrap(), cut);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A new file that doesn't read back as written (a failing drive, a flaky network volume) never replaces the
/// original: the photo is reported failed and the DNG is left byte for byte as it was.
#[test]
fn a_dng_whose_new_file_reads_back_different_is_left_as_it_was() {
    let original = synthetic_dng_with(None, lcc_meta::Metadata::default());
    let (mut s, dir, file) = with_dng("dng-update-read-back", &original);
    s.execute("photo.rate", &json!({"rating": 3})).unwrap();
    let r = {
        let _spoil = lcc_catalog::safe_file::spoil_written_files();
        s.execute("photo.updateDngPreview", &json!({}))
    };
    let e = r.expect_err("a single photo that failed is an error");
    assert!(e.to_string().contains("read back different"), "{e}");
    assert_eq!(std::fs::read(&file).unwrap(), original, "the original is left byte for byte");
    // with the volume working again, the same update goes through
    let ok = s.execute("photo.updateDngPreview", &json!({})).unwrap();
    assert_eq!(ok["updated"].as_array().map(Vec::len), Some(1), "{ok}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A virtual copy shares its master's file; its edits live only in the catalog. Updating it must not write the
/// copy's XMP and render into the master's original (every other writer of files refuses virtual copies): the copy
/// is skipped with the reason, and with only copies selected the command is not available.
#[test]
fn a_virtual_copy_never_writes_into_its_masters_dng() {
    let (mut s, dir, file) = with_dng("dng-update-copy", &synthetic_dng_with(None, lcc_meta::Metadata::default()));
    let master = s.catalog.photos().next().unwrap().id;
    s.execute("photo.virtualCopy", &json!({"ids": [master.0]})).unwrap();
    let copy = s.catalog.photos().find(|p| p.copy_of == Some(master)).expect("a virtual copy").id;
    s.execute("photo.rate", &json!({"ids": [copy.0], "rating": 5})).unwrap();
    let before = std::fs::read(&file).unwrap();
    // named: refused, the file untouched
    let e = s.execute("photo.updateDngPreview", &json!({"ids": [copy.0]})).unwrap_err().to_string();
    assert!(e.contains("virtual copy"), "{e}");
    assert_eq!(std::fs::read(&file).unwrap(), before, "the master's DNG is left byte for byte");
    // selected: the menu item is not available
    s.selection.ids = vec![copy];
    s.selection.active = Some(copy);
    let e = s.execute("photo.updateDngPreview", &json!({})).unwrap_err();
    assert!(matches!(e, crate::EngineError::Disabled(..)), "{e:?}");
    assert_eq!(std::fs::read(&file).unwrap(), before);

    // master and copy together: the master's own edit is written, once; the copy is skipped
    s.execute("photo.rate", &json!({"ids": [master.0], "rating": 2})).unwrap();
    let r = s.execute("photo.updateDngPreview", &json!({"ids": [master.0, copy.0]})).unwrap();
    let ids = |k: &str| r[k].as_array().unwrap().iter().map(|v| v["id"].as_u64().unwrap()).collect::<Vec<_>>();
    assert_eq!((ids("updated"), ids("skipped"), ids("failed")), (vec![master.0], vec![copy.0], vec![]), "{r}");
    assert!(r["skipped"][0]["reason"].as_str().unwrap().contains("virtual copy"), "{r}");
    let xmp = xmp_of(&std::fs::read(&file).unwrap());
    assert!(xmp.contains("Rating=\"2\"") || xmp.contains("<xmp:Rating>2<"), "the master's rating: {xmp}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Two catalog records of one file (whatever made them) rewrite it once: the first named; the other is skipped.
#[test]
fn one_file_is_updated_once_however_many_photos_name_it() {
    let (mut s, dir, _file) = with_dng("dng-update-same-file", &synthetic_dng_with(None, lcc_meta::Metadata::default()));
    let first = s.catalog.photos().next().unwrap().id;
    let mut twin = (**s.catalog.photo(first).unwrap()).clone();
    twin.id = s.catalog.alloc_photo_id();
    let second = twin.id;
    s.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(twin) }).unwrap();
    let r = s.execute("photo.updateDngPreview", &json!({"ids": [first.0, second.0]})).unwrap();
    assert_eq!(r["updated"].as_array().map(Vec::len), Some(1), "{r}");
    assert_eq!(r["skipped"][0]["id"].as_u64(), Some(second.0), "{r}");
    assert!(r["skipped"][0]["reason"].as_str().unwrap().contains("same file"), "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A preview without one of the photo's spots is not written into the file.
#[test]
fn a_dng_whose_preview_would_be_missing_a_spot_is_left_alone() {
    let original = synthetic_dng_with(None, lcc_meta::Metadata::default());
    let (mut s, dir, file) = with_dng("dng-update-spot", &original);
    let id = s.visible_cloned()[0];
    let mut d = (*s.develop_of(id).expect("develop")).clone();
    d.spots = vec![lcc_develop::Spot {
        points: vec![lcc_geom::Point::new(0.43, 0.57)],
        size: 0.2,
        source_offset: Some(lcc_geom::Point::new(0.2, 0.0)),
        ..Default::default()
    }];
    s.set_develop(id, d, "Heal").expect("set");
    lcc_pipeline::spot_memory::hold_notices_for_test();
    lcc_pipeline::spot_memory::limit_for_test(Some(1));
    let r = s.execute("photo.updateDngPreview", &json!({}));
    lcc_pipeline::spot_memory::limit_for_test(None);
    assert_eq!(std::fs::read(&file).unwrap(), original, "nothing is written: {r:?}");
    assert!(format!("{r:?}").contains("healing or fill spot"), "{r:?}");
    let r = s.execute("photo.updateDngPreview", &json!({})).unwrap();
    assert_eq!(r["updated"].as_array().map(Vec::len), Some(1), "with room for the spot the file is updated: {r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Run the update of the one photo in `s` while `meanwhile` happens to its file (another program, during the render).
fn update_while(s: &mut Session, meanwhile: impl Fn(&std::path::Path) + 'static) -> crate::Result<Value> {
    crate::dng_update::WHILE_RENDERING.with(|h| *h.borrow_mut() = Some(Box::new(meanwhile)));
    let r = s.execute("photo.updateDngPreview", &json!({}));
    crate::dng_update::WHILE_RENDERING.with(|h| *h.borrow_mut() = None);
    r
}

/// Another program changes the DNG while its preview renders, keeping its size and modification time (as
/// `exiftool -P` does, or within a volume's timestamp granularity): the update leaves that program's change alone.
/// (Length and modification time alone used to be the check; removing it failed no test.)
#[test]
fn a_dng_changed_while_it_renders_is_left_alone_even_at_the_same_size_and_time() {
    let original = synthetic_dng_with(None, lcc_meta::Metadata::default());
    let (mut s, dir, file) = with_dng("dng-update-changed", &original);
    let theirs = {
        let mut b = original.clone();
        let last = b.len() - 1;
        b[last] ^= 0xff;
        b
    };
    let edit = theirs.clone();
    let e = update_while(&mut s, move |p| {
        let mtime = std::fs::metadata(p).unwrap().modified().unwrap();
        std::fs::write(p, &edit).unwrap();
        std::fs::File::options().write(true).open(p).unwrap().set_modified(mtime).unwrap();
    })
    .unwrap_err();
    assert!(e.to_string().contains("changed"), "{e}");
    assert_eq!(std::fs::read(&file).unwrap(), theirs, "the other program's change is kept");
    // a plain change (another length) too
    let longer = [original.as_slice(), b"more"].concat();
    let edit = longer.clone();
    assert!(update_while(&mut s, move |p| std::fs::write(p, &edit).unwrap()).is_err());
    assert_eq!(std::fs::read(&file).unwrap(), longer);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A DNG moved or deleted while its preview renders is not brought back at its old path.
#[test]
fn a_dng_removed_while_it_renders_is_not_recreated() {
    let (mut s, dir, file) = with_dng("dng-update-removed", &synthetic_dng_with(None, lcc_meta::Metadata::default()));
    let moved = dir.join("moved.dng");
    let to = moved.clone();
    let e = update_while(&mut s, move |p| std::fs::rename(p, &to).unwrap()).unwrap_err();
    assert!(!file.exists(), "the file was recreated at its old path: {e}");
    assert!(moved.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A tiny Bayer DNG like [`synthetic_dng_with`] whose raw has the orientation `o` (a camera held sideways).
fn turned_dng(o: lcc_geom::Orientation) -> Vec<u8> {
    use lcc_raw::*;
    let raw = decode(&synthetic_dng_with(None, lcc_meta::Metadata::default())).unwrap();
    write_dng(&RawImage { orientation: o, ..raw }, &DngWriteOptions::default()).unwrap()
}

/// The photo rendered upright as 8-bit sRGB at a long edge of 256, as the update renders its preview.
fn upright_render(s: &mut Session, id: lcc_catalog::PhotoId) -> lcc_raster::Rgba8 {
    let opts = crate::export::ExportOptions::from_json(
        &json!({"format": "tiff", "tiffCompression": "none", "bitDepth": 8, "longEdge": 256, "colorSpace": "srgb", "metadata": "none"}),
    );
    let tiff = crate::export::prepare_export(s, id, &opts, 1).unwrap().run().unwrap().into_contents().unwrap();
    lcc_codecs::decode(&tiff, lcc_codecs::DecodeOptions::default()).unwrap().to_srgb8()
}

/// Mean absolute difference per channel of two images of one size (`None` for different sizes).
fn mean_diff(a: &lcc_raster::Rgba8, b: &lcc_raster::Rgba8) -> Option<f64> {
    ((a.width, a.height) == (b.width, b.height)).then(|| {
        // (colour channels only: the alpha is opaque in both)
        let sum: u64 = a.data.iter().zip(&b.data).flat_map(|(x, y)| x.iter().zip(y).take(3)).map(|(x, y)| u64::from(x.abs_diff(*y))).sum();
        sum as f64 / (a.data.len().max(1) * 3) as f64
    })
}

/// A reader turns a DNG's preview by the file's orientation, as it does the raw. The preview is stored turned back by
/// it, so the app's own reader shows it upright for every orientation (it used to be stored upright and so turned
/// twice: 32 × 24 shown for a 24 × 32 photo).
#[test]
fn the_updated_preview_of_a_turned_dng_shows_upright() {
    use lcc_geom::Orientation as O;
    for o in [O::Normal, O::Rotate90, O::Rotate270, O::Rotate180, O::FlipH, O::FlipV, O::Transpose, O::Transverse] {
        let (mut s, _dir, file) = with_dng("dng-turned", &turned_dng(o));
        let id = s.catalog.photos().next().unwrap().id;
        let upright = upright_render(&mut s, id);
        // fixture: the gradient is not symmetric, so a wrong turn shows
        assert!(mean_diff(&upright, &upright.oriented(O::Rotate180)).unwrap() > 20.0, "{o:?}: the fixture can't tell turns apart");
        let r = s.execute("photo.updateDngPreview", &json!({"longEdge": 256})).unwrap();
        assert_eq!(r["updated"].as_array().map(Vec::len), Some(1), "{o:?}: {r}");
        let shown = crate::files::embedded_preview_srgb(&std::fs::read(&file).unwrap(), 4096).expect("an embedded preview");
        let diff = mean_diff(&shown, &upright);
        assert!(
            diff.is_some_and(|d| d < 6.0),
            "{o:?}: the preview the app shows ({}x{}) is not the upright render ({}x{}); mean difference {diff:?}",
            shown.width,
            shown.height,
            upright.width,
            upright.height
        );
        // the result reports the preview as stored, before the file's orientation turns it
        let stored = (r["updated"][0]["preview"][0].as_u64().unwrap(), r["updated"][0]["preview"][1].as_u64().unwrap());
        let swapped = o.swaps_axes();
        assert_eq!(
            stored,
            if swapped { (upright.height as u64, upright.width as u64) } else { (upright.width as u64, upright.height as u64) },
            "{o:?}"
        );
    }
}

/// After the rewrite the catalog describes the file on disk: its size and content hash (Find Missing's size filter,
/// duplicate detection and Same Content match on them), for the photo and its virtual copies, which share the file.
/// The SHA-1 is left as it was, as Reload leaves it (what it should be after the bytes change is an open question).
#[test]
fn the_catalog_describes_the_rewritten_file() {
    let (mut s, _dir, file) = with_dng("dng-facts", &synthetic_dng_with(None, lcc_meta::Metadata::default()));
    let id = s.catalog.photos().next().unwrap().id;
    s.execute("photo.virtualCopy", &json!({"ids": [id.0]})).unwrap();
    let copy = s.catalog.photos().find(|p| p.copy_of == Some(id)).expect("a virtual copy").id;
    let (size_before, sha1_before) = (s.catalog.photo(id).unwrap().file_size, s.catalog.photo(id).unwrap().sha1.clone());
    let facts = |s: &Session, id| s.catalog.photo(id).map(|p| (p.file_size, p.content_hash.clone()));
    for long_edge in [256, 1024] {
        s.execute("photo.updateDngPreview", &json!({"ids": [id.0], "longEdge": long_edge})).unwrap();
        let on_disk = std::fs::read(&file).unwrap();
        // as a fresh import would describe it
        let probe = crate::files::probe_bytes("shot.dng", &on_disk).unwrap();
        assert_eq!(probe.file_size, on_disk.len() as u64);
        assert_ne!(probe.file_size, size_before, "fixture: the update changed the file's length");
        for who in [id, copy] {
            assert_eq!(facts(&s, who), Some((probe.file_size, probe.content_hash.clone())), "photo {who:?} (long edge {long_edge})");
        }
        assert_eq!(s.catalog.photo(id).unwrap().sha1, sha1_before, "the SHA-1 is left as Reload leaves it");
    }
    // a duplicate imported on purpose keeps its mark
    let p = s.catalog.photo(id).unwrap().clone();
    s.apply_system(lcc_catalog::Op::SetContent {
        id,
        width: p.width,
        height: p.height,
        file_size: p.file_size,
        content_hash: Some("0:dup7".into()),
        preview_only: p.preview_only.clone(),
        preview_checked: p.preview_checked.clone(),
    })
    .unwrap();
    s.execute("photo.updateDngPreview", &json!({"ids": [id.0], "longEdge": 512})).unwrap();
    let probe = crate::files::probe_bytes("shot.dng", &std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().content_hash, probe.content_hash.map(|h| format!("{h}:dup7")));
    // the record follows the file, which no undo takes back
    let size_now = s.catalog.photo(id).unwrap().file_size;
    let _ = s.execute("edit.undo", &json!({}));
    assert_eq!(s.catalog.photo(id).unwrap().file_size, size_now, "an undo put back the old file's size");
}

/// Only a DNG on disk is updated: a JPEG beside it is reported skipped as "not a DNG" and never read or rewritten,
/// the extension is matched in any case, and a selection with no DNG is refused before anything runs.
#[test]
fn a_photo_that_is_not_a_dng_is_skipped_and_left_alone() {
    let pixels = [96u8; 12];
    let jpeg = lcc_codecs::encode_jpeg(
        &lcc_codecs::EncodeImage::new(2, 2, 3, lcc_codecs::Samples::U8(&pixels)),
        90,
        Default::default(),
        &Default::default(),
    )
    .unwrap();
    let dng = synthetic_dng_with(None, lcc_meta::Metadata::default());
    let dir = temp_dir("dng-update-not-dng");
    let (jpg_file, dng_file) = (dir.join("beside.jpg"), dir.join("SHOT.DNG"));
    std::fs::write(&jpg_file, &jpeg).unwrap();
    std::fs::write(&dng_file, &dng).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [jpg_file.to_string_lossy(), dng_file.to_string_lossy()]})).unwrap();
    let id_of = |s: &Session, name: &str| s.catalog.photos().find(|p| p.file_name == name).map(|p| p.id.0).unwrap();
    let (jpg_id, dng_id) = (id_of(&s, "beside.jpg"), id_of(&s, "SHOT.DNG"));

    // the JPEG alone: refused, nothing read or written
    let e = s.execute("photo.updateDngPreview", &json!({"ids": [jpg_id]})).unwrap_err().to_string();
    assert!(e.contains("none of the selected photos is a DNG"), "{e}");
    assert_eq!(std::fs::read(&jpg_file).unwrap(), jpeg);

    // both: the DNG (upper-case extension) is updated, the JPEG skipped as not a DNG, not failed
    let r = s.execute("photo.updateDngPreview", &json!({"ids": [jpg_id, dng_id]})).unwrap();
    let ids = |k: &str| r[k].as_array().map(|a| a.iter().filter_map(|v| v["id"].as_u64()).collect::<Vec<_>>()).unwrap_or_default();
    assert_eq!(ids("updated"), vec![dng_id], "{r}");
    assert_eq!(ids("skipped"), vec![jpg_id], "{r}");
    assert_eq!(ids("failed"), Vec::<u64>::new(), "{r}");
    assert!(r["skipped"][0]["reason"].as_str().is_some_and(|m| m.contains("not a DNG")), "{r}");
    assert_eq!(std::fs::read(&jpg_file).unwrap(), jpeg, "the JPEG is left byte for byte");
    assert_ne!(std::fs::read(&dng_file).unwrap(), dng, "the DNG was rewritten");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Update DNG Metadata merges by the sidecar save's rules (FX-13): after the capture time is set to a year alone and
/// the position cleared, the file's XMP no longer states the older full time or the cleared position, which would
/// otherwise win on the next read. (The DNG's own Exif date and GPS directory: [`a_cleared_position_and_a_corrected_date_reach_the_dngs_exif`].)
#[test]
fn a_year_only_date_and_a_cleared_position_reach_the_dngs_xmp() {
    let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
      <rdf:Description rdf:about="" xmlns:exif="http://ns.adobe.com/exif/1.0/"
        exif:DateTimeOriginal="2026-01-14T05:58:48" exif:GPSLatitude="48,51.5N" exif:GPSLongitude="2,17.4E"/></rdf:RDF></x:xmpmeta>"#;
    let (mut s, _dir, file) = with_dng("dng-update-partial-date", &synthetic_dng_with(Some(xmp), lcc_meta::Metadata::default()));
    let id = s.catalog.photos().next().unwrap().id;
    assert!(s.catalog.photo(id).unwrap().meta.gps.is_some(), "the position was read from the file");
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("photo.setCaptureTime", &json!({"time": "1974"})).unwrap();
    s.execute("photo.setMeta", &json!({"gps": null})).unwrap();
    let r = s.execute("photo.updateDngPreview", &json!({})).unwrap();
    assert_eq!(r["updated"].as_array().map(Vec::len), Some(1), "{r}");
    let after = xmp_of(&std::fs::read(&file).unwrap());
    let read = lcc_meta::parse_xmp(&after).unwrap();
    assert_eq!(read.properties.get("photoshop:DateCreated"), Some(&vec!["1974".to_string()]), "{after}");
    assert_eq!(read.properties.get("exif:DateTimeOriginal"), None, "the older full time is gone: {after}");
    assert_eq!(read.metadata.gps, None, "the cleared position is gone: {after}");
}

/// A DNG whose camera Exif states `when` (`YYYY-MM-DDTHH:MM:SS`) and a position, as a camera with GPS writes it.
fn located_dng(when: &str) -> Vec<u8> {
    let mut raw = lcc_raw::decode(&synthetic_dng_with(None, lcc_meta::Metadata::default())).unwrap();
    raw.metadata.capture_time = lcc_meta::DateTime::parse_iso(when);
    let plain = lcc_raw::write_dng(&raw, &lcc_raw::DngWriteOptions { exif: true, ..Default::default() }).unwrap();
    assert!(lcc_meta::extract(&plain).capture_time.is_some(), "fixture: the camera's date is in its Exif");
    let jpeg_options = crate::export::ExportOptions::from_json(&json!({"format": "jpeg", "quality": 80}));
    let jpeg = crate::export::encode_image(&lcc_raster::Rgba8::new(8, 6), &jpeg_options).unwrap();
    let gps = lcc_raw::dngupdate::GpsEdit::Set { latitude: 48.8584, longitude: 2.2945 };
    let edits = lcc_raw::dngupdate::ExifEdits { gps, ..Default::default() };
    let (made, written) = lcc_raw::dngupdate::update_with_exif(
        &plain,
        &jpeg,
        br#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"/></x:xmpmeta>"#,
        &edits,
    )
    .unwrap();
    assert!(written.gps, "fixture");
    made.bytes
}

/// Issue #1638 entry 9: Update DNG brings the camera's own Exif in line with the photo, since a reader takes Exif
/// first: a cleared position leaves no GPS directory, a corrected full capture time replaces DateTimeOriginal, and
/// a moved position replaces the old one. A year alone, which Exif can't say, leaves the camera's date as it was.
#[test]
fn a_cleared_position_and_a_corrected_date_reach_the_dngs_exif() {
    let (mut s, _dir, file) = with_dng("dng-update-exif", &located_dng("2026-01-14T05:58:48"));
    let id = s.catalog.photos().next().unwrap().id;
    let gps = s.catalog.photo(id).unwrap().meta.gps.expect("the position was read from the Exif");
    assert!((gps.0 - 48.8584).abs() < 1e-5, "{gps:?}");
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("photo.setCaptureTime", &json!({"time": "2025-03-04T05:06:07"})).unwrap();
    s.execute("photo.setMeta", &json!({"gps": null})).unwrap();
    let r = s.execute("photo.updateDngPreview", &json!({})).unwrap();
    assert_eq!((r["updated"][0]["exifDate"].as_bool(), r["updated"][0]["exifGps"].as_bool()), (Some(true), Some(true)), "{r}");
    let read = lcc_meta::extract(&std::fs::read(&file).unwrap());
    assert_eq!(read.gps, None, "the cleared position doesn't come back from the Exif");
    assert_eq!(read.capture_time.map(|t| t.to_exif()).as_deref(), Some("2025:03:04 05:06:07"));

    s.execute("photo.setMeta", &json!({"gps": [-33.8568, 151.2153]})).unwrap();
    s.execute("photo.setCaptureTime", &json!({"time": "1974"})).unwrap();
    let r = s.execute("photo.updateDngPreview", &json!({})).unwrap();
    assert_eq!((r["updated"][0]["exifDate"].as_bool(), r["updated"][0]["exifGps"].as_bool()), (Some(false), Some(true)), "{r}");
    let read = lcc_meta::extract(&std::fs::read(&file).unwrap());
    let g = read.gps.expect("the new position");
    assert!((g.latitude + 33.8568).abs() < 1e-5 && (g.longitude - 151.2153).abs() < 1e-5, "{g:?}");
    assert_eq!(read.capture_time.map(|t| t.to_exif()).as_deref(), Some("2025:03:04 05:06:07"), "a year alone isn't written to Exif");

    // in step: nothing to change
    s.execute("photo.setCaptureTime", &json!({"time": "2025-03-04T05:06:07"})).unwrap();
    let r = s.execute("photo.updateDngPreview", &json!({})).unwrap();
    assert_eq!((r["updated"][0]["exifDate"].as_bool(), r["updated"][0]["exifGps"].as_bool()), (Some(false), Some(false)), "{r}");
}

/// Which merge a linear DNG is (it decides the colour NR's noise model) is read from what the merge stored in the file. A
/// turn in the app is an edit: it does not touch the file, and the app's own rewrite of the file, with the photo's
/// XMP, leaves the orientation the merge stored. So a panorama turned in the app stays a panorama, and a focus stack
/// turned back upright stays one.
#[test]
fn turning_a_merge_in_the_app_never_changes_what_merge_it_is() {
    use lcc_geom::Orientation as O;
    use lcc_raw::linear_source::{LinearSource, linear_source, photo_merge_software};
    let merge = |orientation: O| {
        let camera = lcc_raw::ColorData {
            illuminant: [21, 0],
            color_matrix: [Some(lcc_color::Mat3([[1.3, -0.2, -0.1], [-0.4, 1.5, 0.05], [0.0, -0.1, 0.8]])), None],
            as_shot_neutral: Some([0.5, 1.0, 0.7]),
            ..Default::default()
        };
        let image = lcc_raster::Rgb32f::from_fn(64, 48, |x, y| [0.1 + x as f32 / 200.0, 0.1 + y as f32 / 150.0, 0.2]);
        let metadata = lcc_meta::Metadata {
            make: Some("NIKON CORPORATION".into()),
            model: Some("NIKON Z 8".into()),
            software: Some(photo_merge_software()),
            ..Default::default()
        };
        let colour = lcc_merge::FrameColor::Camera(Box::new(camera));
        lcc_merge::write_linear_dng(&image, &colour, orientation, &metadata, 0.0, lcc_merge::DngSamples::U16, &[], 0).unwrap()
    };
    for (stored, turns, source) in [(O::Normal, 1, Some(LinearSource::Panorama)), (O::Rotate90, 3, None)] {
        let original = merge(stored);
        assert_eq!(linear_source(&original), source, "the fixture, stored {stored:?}");
        let (mut s, _dir, file) = with_dng("dng-merge-turned", &original);
        let id = s.catalog.photos().next().unwrap().id;
        for _ in 0..turns {
            s.execute("photo.rotateRight", &json!({})).unwrap();
        }
        assert_ne!(s.develop_of(id).unwrap_or_default().orientation, O::Normal, "the edit has the turn");
        assert_eq!(std::fs::read(&file).unwrap(), original, "a turn leaves the file alone");
        let r = s.execute("photo.updateDngPreview", &json!({})).unwrap();
        assert_eq!(r["updated"].as_array().map(Vec::len), Some(1), "{r}");
        let rewritten = std::fs::read(&file).unwrap();
        assert_ne!(rewritten, original, "the update rewrote the file");
        assert_eq!(linear_source(&rewritten), source, "stored {stored:?}, after the rewrite");
    }
}

/// The readers look at 1 MiB of XMP: an update that would push a merged DNG's packet past it would lose what merge the
/// file is (and its source frames), so it is refused and the file left as it was.
#[test]
fn an_update_that_would_lose_what_merge_a_dng_is_is_refused() {
    use lcc_raw::linear_source::{LinearSource, linear_source};
    use lcc_raw::merge_provenance::{MAX_PACKET_BYTES, Provenance};
    let block = Provenance { engine: 1, shot_count: 4, reference: 1, scale: 1, window: None, frames: vec![], registration: None };
    let packet = |filler: usize| {
        block.add_to_packet(&format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:foo="http://example.com/foo/" foo:Big="{}"/></rdf:RDF></x:xmpmeta>"#,
            "a".repeat(filler)
        ))
    };
    let merged = |filler: usize| {
        let rgb: Vec<f32> = (0..64 * 48 * 3).map(|i| (i % 97) as f32 / 200.0).collect();
        let opts = lcc_raw::DngWriteOptions { xmp: Some(packet(filler)), ..Default::default() };
        lcc_raw::write_rendered_dng_with(64, 48, &rgb, &lcc_color::SRGB, &Default::default(), opts, false).unwrap()
    };
    // the premise: a packet just under the limit is a merge to the readers
    let full = merged(MAX_PACKET_BYTES - packet(0).len() - 16);
    assert_eq!(linear_source(&full), Some(LinearSource::PixelShift));
    let (mut s, _dir, file) = with_dng("dng-update-merge-limit", &full);
    s.execute("photo.rate", &json!({"rating": 4})).unwrap();
    let e = s.execute("photo.updateDngPreview", &json!({})).unwrap_err().to_string();
    assert!(e.contains("merge"), "{e}");
    assert_eq!(std::fs::read(&file).unwrap(), full, "the DNG is left byte for byte");
    // a packet with room takes the update and stays the merge it was
    let small = merged(100);
    let (mut s, _dir, file) = with_dng("dng-update-merge-room", &small);
    s.execute("photo.rate", &json!({"rating": 4})).unwrap();
    s.execute("photo.updateDngPreview", &json!({})).unwrap();
    let after = std::fs::read(&file).unwrap();
    assert_ne!(after, small);
    assert_eq!(linear_source(&after), Some(LinearSource::PixelShift));
}
