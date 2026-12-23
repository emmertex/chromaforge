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
    assert_eq!(lcc_meta::extract(&e.contents().unwrap()).capture_time, None, "the file-date guess was exported as the capture time");
    // a capture time the user sets is the photo's own, and is written
    s.execute("photo.setCaptureTime", &json!({"ids": [id.0], "time": "2001-02-03T04:05:06"})).unwrap();
    let e = export_photo(&mut s, id, &ExportOptions::default(), 1).unwrap();
    assert_eq!(lcc_meta::extract(&e.contents().unwrap()).capture_time.map(|d| d.to_iso()).as_deref(), Some("2001-02-03T04:05:06"));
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
/// has the Exif part in its own IFDs as well as the XMP (FX-188); OpenEXR holds its standard header subset and says
/// what it left out (#1806).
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
            // the copyright is in the `owner` attribute (#1806); the title and keywords have none
            assert_eq!(exr_header(&e.contents().unwrap()).owner.map(|t| t.to_string()).as_deref(), Some("ContentsCopyright"));
            let w = e.warnings.join("\n");
            assert!(["OpenEXR", "title", "keywords"].iter().all(|word| w.contains(word)), "{format:?}: no word of what was left out: {w:?}");
            assert!(!w.contains("copyright,") && !w.contains("its copyright"), "{format:?}: the copyright was written: {w:?}");
            continue;
        }
        if format == ExportFormat::Tiff {
            // the Exif part in the TIFF's own IFDs (not only in its XMP), which readers that look at Exif only see
            let tiff = lcc_tiff::Tiff::parse(&e.contents().unwrap()).unwrap();
            let ifd0 = &tiff.ifds[0];
            assert_eq!(ifd0.string(lcc_tiff::tags::COPYRIGHT).as_deref(), Some("ContentsCopyright"), "{format:?}: the Exif copyright");
            assert!(ifd0.exif.is_some(), "{format:?}: an Exif IFD");
        }
        let back = lcc_meta::extract(&e.contents().unwrap());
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

/// The metadata policy holds in every writer, read back from the file (FX-241): per format, per choice, with and without
/// Remove Location, the file carries exactly what the choice includes. None carries nothing; Copyright the notice and
/// creator only; Copyright & Contact adds the contact (which Copyright does not: the choices' one difference); All adds
/// the description, keywords, place and camera; No camera everything but the camera; Remove Location takes the position
/// and place names out of every choice that has them. A format without XMP (AVIF) holds the Exif part only.
#[test]
fn the_metadata_policy_holds_in_every_format() {
    let mut s = Session::with_demo();
    let id = s.visible_cloned()[0];
    let mut meta = s.catalog.photo(id).unwrap().meta.clone();
    meta.title = "PolicyTitle".into();
    meta.caption = "PolicyCaption".into();
    meta.keywords = vec!["policykw".into()];
    meta.copyright = "PolicyCopyright".into();
    meta.creator = "PolicyCreator".into();
    meta.contact.email = "policy@example.com".into();
    meta.camera_make = "PolicyMaker".into();
    meta.camera_model = "PolicyModel".into();
    meta.iso = Some(400);
    meta.gps = Some((48.8566, 2.3522));
    meta.city = "PolicyCity".into();
    s.catalog.apply(Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    let mut formats = vec![ExportFormat::Jpeg, ExportFormat::Png, ExportFormat::Tiff, ExportFormat::Webp, ExportFormat::Psd];
    if cfg!(not(target_arch = "wasm32")) {
        formats.extend([ExportFormat::Jxl, ExportFormat::Avif]);
    }
    let policies =
        [MetadataPolicy::None, MetadataPolicy::Copyright, MetadataPolicy::CopyrightContact, MetadataPolicy::All, MetadataPolicy::AllExceptCamera];
    for format in formats {
        let xmp = format != ExportFormat::Avif;
        for policy in policies {
            for remove_location in [false, true] {
                let at = format!("{format:?}, {policy:?}, remove location {remove_location}");
                let o = ExportOptions {
                    format,
                    metadata: policy,
                    remove_location,
                    resize: Some(crate::export::Resize::long_edge(64)),
                    ..Default::default()
                };
                let b = lcc_meta::extract(&export_photo(&mut s, id, &o, 1).unwrap().into_contents().unwrap());
                let rights = policy != MetadataPolicy::None;
                let contact = matches!(policy, MetadataPolicy::CopyrightContact | MetadataPolicy::All | MetadataPolicy::AllExceptCamera);
                let described = matches!(policy, MetadataPolicy::All | MetadataPolicy::AllExceptCamera);
                let camera = policy == MetadataPolicy::All;
                let place = described && !remove_location;
                let got = |name: &str, present: bool, want: bool| assert_eq!(present, want, "{at}: {name}");
                got("copyright", b.copyright.as_deref() == Some("PolicyCopyright"), rights);
                got("creator", b.artist.as_deref() == Some("PolicyCreator"), rights);
                got("contact", b.contact.email == "policy@example.com", contact && xmp);
                got("caption", b.caption.as_deref() == Some("PolicyCaption"), described);
                got("title", b.title.as_deref() == Some("PolicyTitle"), described && xmp);
                got("keywords", b.keywords == ["policykw"], described && xmp);
                got("camera make and model", (b.make.as_deref(), b.model.as_deref()) == (Some("PolicyMaker"), Some("PolicyModel")), camera);
                got("camera settings", b.iso == Some(400), camera);
                got("position", b.gps.is_some(), place);
                got("city", b.city.as_deref() == Some("PolicyCity"), place && xmp);
            }
        }
    }
}

/// The layer attributes of an exported OpenEXR.
fn exr_header(bytes: &[u8]) -> exr::meta::header::LayerAttributes {
    use exr::prelude::*;
    read()
        .no_deep_data()
        .largest_resolution_level()
        .all_channels()
        .first_valid_layer()
        .all_attributes()
        .from_buffered(std::io::Cursor::new(bytes))
        .expect("a readable EXR")
        .layer_data
        .attributes
}

/// #1806: an OpenEXR's header attributes follow the metadata choice and Remove Location like every other format's
/// metadata: the copyright as `owner` under every choice but None, the caption and capture date with the description,
/// the exposure with the camera details, the position unless the location is removed.
#[test]
fn the_metadata_policy_holds_in_openexr_headers() {
    let mut s = Session::with_demo();
    let id = s.visible_cloned()[0];
    let mut meta = s.catalog.photo(id).unwrap().meta.clone();
    meta.caption = "PolicyCaption".into();
    meta.copyright = "PolicyCopyright".into();
    meta.iso = Some(400);
    meta.gps = Some((48.8566, 2.3522));
    s.catalog.apply(Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
    for policy in
        [MetadataPolicy::None, MetadataPolicy::Copyright, MetadataPolicy::CopyrightContact, MetadataPolicy::All, MetadataPolicy::AllExceptCamera]
    {
        for remove_location in [false, true] {
            let at = format!("{policy:?}, remove location {remove_location}");
            let o = ExportOptions {
                format: ExportFormat::Exr,
                metadata: policy,
                remove_location,
                resize: Some(crate::export::Resize::long_edge(64)),
                ..Default::default()
            };
            let a = exr_header(&export_photo(&mut s, id, &o, 1).unwrap().into_contents().unwrap());
            let described = matches!(policy, MetadataPolicy::All | MetadataPolicy::AllExceptCamera);
            let got = |name: &str, present: bool, want: bool| assert_eq!(present, want, "{at}: {name}");
            got("owner", a.owner.map(|t| t.to_string()).as_deref() == Some("PolicyCopyright"), policy != MetadataPolicy::None);
            got("comments", a.comments.map(|t| t.to_string()).as_deref() == Some("PolicyCaption"), described);
            got("isoSpeed", a.iso_speed == Some(400.0), policy == MetadataPolicy::All);
            got("position", a.latitude.is_some() && a.longitude.is_some(), described && !remove_location);
        }
    }
}
