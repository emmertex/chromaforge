//! What a rendered export's file carries: the capture time the photo states (never the import's file-date guess), the
//! watermark the user chose (or no file at all), and every metadata field its format can hold (AVIF and OpenEXR say
//! what they can't).

use std::path::Path;

use lcc_catalog::{Op, PhotoId};
use serde_json::json;

use crate::Session;
use crate::export::{Destination, ExportFormat, ExportOptions, MetadataPolicy, Watermark, export_photo};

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

/// A watermark graphic that can't be read (moved, from a preset made on another computer, not an image) used to be
/// skipped with only a log line, every file exported without it. The export is now refused before anything is written,
/// with what to do; a graphic that reads is drawn as before.
#[test]
fn an_unreadable_watermark_graphic_refuses_the_export() {
    let dir = lcc_testkit::TempDir::new("lcc-export-watermark");
    let mut s = Session::with_demo();
    let ids: Vec<PhotoId> = s.visible_cloned().into_iter().take(2).collect();
    let not_an_image = dir.join("logo.png");
    std::fs::write(&not_an_image, b"not a picture").unwrap();
    let good = dir.join("good.png");
    let logo = lcc_raster::Rgba8::from_fn(8, 8, |_, _| [255, 0, 0, 255]);
    std::fs::write(&good, lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&logo), &lcc_codecs::EncodeMeta::default()).unwrap()).unwrap();
    for (i, (graphic, works)) in [(dir.join("moved.png"), false), (not_an_image, false), (good, true)].into_iter().enumerate() {
        let out = dir.join(format!("out-{i}"));
        let wm = Watermark { image: graphic.to_string_lossy().into(), ..Watermark::default() };
        let o = ExportOptions { watermark: Some(wm), resize: Some(crate::export::Resize::long_edge(64)), ..Default::default() };
        let to = Destination::on_disk(out.to_string_lossy().into(), None);
        let r = crate::export::export_batch(&mut s, &ids, &o, &to, &mut crate::export::write_file, &|p| Path::new(p).exists());
        let written = std::fs::read_dir(&out).map(|d| d.count()).unwrap_or(0);
        if works {
            assert!(r.is_ok() && written == 2, "{}: {r:?}, {written} files", graphic.display());
        } else {
            let e = r.expect_err("an export without its watermark");
            assert!(e.contains("watermark") && e.contains(&*graphic.to_string_lossy()), "{e}");
            assert_eq!(written, 0, "{}: files were written without the watermark", graphic.display());
        }
    }
    // no watermark, or a text one, needs no graphic
    let out = dir.join("text");
    let o = ExportOptions {
        watermark: Some(Watermark { text: "© me".into(), ..Watermark::default() }),
        resize: Some(crate::export::Resize::long_edge(64)),
        ..Default::default()
    };
    let to = Destination::on_disk(out.to_string_lossy().into(), None);
    assert!(crate::export::export_batch(&mut s, &ids, &o, &to, &mut crate::export::write_file, &|p| Path::new(p).exists()).is_ok());
}

/// Per rendered format, what the file carries of a photo's metadata under "All": every format that can hold XMP has the
/// title and keywords; AVIF (the app writes Exif only) has the Exif part and says per file what it left out; a TIFF
/// has the Exif part in its own IFDs as well as the XMP (FX-188); OpenEXR holds none and says so.
#[test]
fn every_format_carries_the_metadata_or_says_what_it_left_out() {
    let mut s = Session::with_demo();
    let id = s.visible_cloned()[0];
    let mut meta = s.catalog.photo(id).unwrap().meta.clone();
    meta.title = "ContentsTitle".into();
    meta.keywords = vec!["contentskw".into()];
    meta.copyright = "ContentsCopyright".into();
    s.catalog.apply(Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    let mut formats = vec![ExportFormat::Jpeg, ExportFormat::Png, ExportFormat::Tiff, ExportFormat::Webp, ExportFormat::Psd, ExportFormat::Exr];
    if cfg!(not(target_arch = "wasm32")) {
        formats.extend([ExportFormat::Jxl, ExportFormat::Avif]);
    }
    for format in formats {
        let o = ExportOptions { format, metadata: MetadataPolicy::All, resize: Some(crate::export::Resize::long_edge(64)), ..Default::default() };
        let e = export_photo(&mut s, id, &o, 1).unwrap();
        if format == ExportFormat::Exr {
            let w = e.warnings.join("\n");
            assert!(
                ["OpenEXR", "copyright", "title", "keywords"].iter().all(|word| w.contains(word)),
                "{format:?}: no word of what was left out: {w:?}"
            );
            continue;
        }
        if format == ExportFormat::Tiff {
            // the Exif part in the TIFF's own IFDs (not only in its XMP), which readers that look at Exif only see
            let tiff = lcc_tiff::Tiff::parse(&e.bytes).unwrap();
            let ifd0 = &tiff.ifds[0];
            assert_eq!(ifd0.string(lcc_tiff::tags::COPYRIGHT).as_deref(), Some("ContentsCopyright"), "{format:?}: the Exif copyright");
            assert!(ifd0.exif.is_some(), "{format:?}: an Exif IFD");
        }
        let back = lcc_meta::extract(&e.bytes);
        assert_eq!(back.copyright.as_deref(), Some("ContentsCopyright"), "{format:?}: the copyright");
        if format == ExportFormat::Avif {
            let w = e.warnings.join("\n");
            assert!(w.contains("AVIF") && w.contains("title") && w.contains("keywords"), "{format:?}: no word of what was left out: {w:?}");
        } else {
            assert_eq!((back.title.as_deref(), back.keywords.as_slice()), (Some("ContentsTitle"), &["contentskw".to_string()][..]), "{format:?}");
            assert!(e.warnings.iter().all(|w| !w.contains("XMP")), "{format:?}: {:?}", e.warnings);
        }
    }
    // an AVIF with nothing beyond what Exif holds says nothing
    if cfg!(not(target_arch = "wasm32")) {
        let o = ExportOptions {
            format: ExportFormat::Avif,
            metadata: MetadataPolicy::Copyright,
            resize: Some(crate::export::Resize::long_edge(64)),
            ..Default::default()
        };
        let e = export_photo(&mut s, id, &o, 1).unwrap();
        assert!(e.warnings.is_empty(), "{:?}", e.warnings);
    }
    // an OpenEXR with no metadata asked for says nothing
    let o = ExportOptions {
        format: ExportFormat::Exr,
        metadata: MetadataPolicy::None,
        resize: Some(crate::export::Resize::long_edge(64)),
        ..Default::default()
    };
    let e = export_photo(&mut s, id, &o, 1).unwrap();
    assert!(e.warnings.is_empty(), "{:?}", e.warnings);
}
