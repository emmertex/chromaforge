//! Which merge a linear raw is (`lcc_raw::linear_source`), read from the file alone: the app's merges are told apart by
//! their marker, and without one by what each kind writes; what is not known to be one of them is none.

use lcc_color::Mat3;
use lcc_raw::linear_source::{LinearSource, MergeMarker, MergeResult, linear_source, photo_merge_software};
use lcc_raw::merge_provenance::Provenance;
use lcc_raw::opcodes::{Opcode, OpcodeHeader};
use lcc_raw::{BlackLevel, Cfa, ColorData, DngWriteOptions, Orientation, RawData, RawFormat, RawImage, Rect, write_dng};

/// A linear DNG as Photo Merge writes it, before it is told apart by anything.
fn merge(float: bool) -> RawImage {
    let (w, h) = (32usize, 24usize);
    let value = |i: usize| 0.1 + ((i * 37) % 600) as f32 / 1000.0;
    RawImage {
        format: RawFormat::Dng,
        width: w,
        height: h,
        cpp: 3,
        data: if float {
            RawData::F32((0..w * h * 3).map(value).collect())
        } else {
            RawData::U16((0..w * h * 3).map(|i| (value(i) * 65535.0) as u16).collect())
        },
        cfa: None,
        bits: 16,
        black: BlackLevel::uniform(0.0),
        white: vec![if float { 1.0 } else { 65535.0 }],
        active_area: Rect::new(0, 0, w, h),
        crop: Rect::new(0, 0, w, h),
        orientation: Orientation::Normal,
        color: ColorData {
            illuminant: [21, 0],
            color_matrix: [Some(Mat3([[1.3, -0.2, -0.1], [-0.4, 1.5, 0.05], [0.0, -0.1, 0.8]])), None],
            as_shot_neutral: Some([0.5, 1.0, 0.7]),
            ..Default::default()
        },
        wb_multipliers: None,
        linearized: false,
        pixel_aspect: 1.0,
        opcodes: Default::default(),
        metadata: lcc_meta::Metadata {
            make: Some("NIKON CORPORATION".into()),
            model: Some("NIKON Z 8".into()),
            software: Some(photo_merge_software()),
            ..Default::default()
        },
        lens_metadata: Default::default(),
    }
}

fn written(raw: &RawImage) -> Vec<u8> {
    write_dng(raw, &DngWriteOptions::default()).unwrap()
}

fn written_with(raw: &RawImage, edit: impl Fn(&str) -> String) -> Vec<u8> {
    let xmp = edit(&lcc_meta::write_xmp(&raw.metadata, None));
    write_dng(raw, &DngWriteOptions { xmp: Some(xmp), ..Default::default() }).unwrap()
}

fn marked(raw: &RawImage, result: MergeResult, bayer: bool, scale: f32) -> Option<LinearSource> {
    linear_source(&written_with(raw, |x| MergeMarker { result, bayer, scale }.add_to_packet(x)))
}

fn lens_correction() -> Opcode {
    Opcode::WarpRectilinear { planes: vec![[1.0, 0.01, 0.0, 0.0, 0.0, 0.0]], center: [0.5, 0.5], header: OpcodeHeader::OPTIONAL }
}

/// Without a marker: floating-point samples are an HDR; integer ones a panorama, unless the file keeps a frame's lens
/// corrections or orientation, as only a focus stack does. An upright integer file without either is taken for a panorama
/// even when it is a focus stack: the known limit.
#[test]
fn files_from_before_the_marker_are_told_apart_by_what_each_merge_writes() {
    assert_eq!(linear_source(&written(&merge(true))), Some(LinearSource::Hdr));
    assert_eq!(linear_source(&written(&merge(false))), Some(LinearSource::Panorama));
    let mut with_lens = merge(false);
    with_lens.opcodes.list3 = vec![lens_correction()];
    assert_eq!(linear_source(&written(&with_lens)), None, "a focus stack: its reference's lens corrections");
    for o in [Orientation::Rotate90, Orientation::Rotate180, Orientation::Rotate270] {
        assert_eq!(linear_source(&written(&RawImage { orientation: o, ..merge(false) })), None, "a focus stack turned {o:?}");
    }
    // an HDR keeps both and is one all the same
    let mut hdr = RawImage { orientation: Orientation::Rotate90, ..merge(true) };
    hdr.opcodes.list3 = vec![lens_correction()];
    assert_eq!(linear_source(&written(&hdr)), Some(LinearSource::Hdr));
}

/// The orientation that counts is the one the merge wrote into the DNG's own tag. One in the XMP, where editors keep a
/// turn made later, does not make a panorama a focus stack.
#[test]
fn a_turn_recorded_in_the_xmp_does_not_count() {
    let turned = |x: &str| {
        x.replacen("</rdf:RDF>", "<rdf:Description rdf:about=\"\" xmlns:tiff=\"http://ns.adobe.com/tiff/1.0/\" tiff:Orientation=\"6\"/></rdf:RDF>", 1)
    };
    let file = written_with(&merge(false), turned);
    assert!(String::from_utf8_lossy(&file).contains("tiff:Orientation=\"6\""), "the fixture has the turn");
    assert_eq!(linear_source(&file), Some(LinearSource::Panorama));
}

#[test]
fn a_marker_decides_whatever_the_file_looks_like() {
    let mut odd = RawImage { orientation: Orientation::Rotate90, ..merge(false) };
    odd.opcodes.list3 = vec![lens_correction()];
    for raw in [merge(false), merge(true), odd] {
        assert_eq!(marked(&raw, MergeResult::Hdr, true, 1.0), Some(LinearSource::Hdr));
        assert_eq!(marked(&raw, MergeResult::HdrPanorama, true, 1.0), Some(LinearSource::HdrPanorama));
        assert_eq!(marked(&raw, MergeResult::Panorama, true, 1.0), Some(LinearSource::Panorama));
        assert_eq!(marked(&raw, MergeResult::FocusStack, true, 1.0), None);
        // not Bayer, or not at the sources' size
        assert_eq!(marked(&raw, MergeResult::Panorama, false, 1.0), None);
        for scale in [0.5, 2.0, f32::NAN] {
            assert_eq!(marked(&raw, MergeResult::Panorama, true, scale), None, "scale {scale}");
        }
    }
}

/// A marker this version does not understand leaves the source unknown: it does not fall back to the guess for old files.
#[test]
fn a_marker_of_another_version_or_a_damaged_one_is_not_guessed_around() {
    let good = MergeMarker { result: MergeResult::Panorama, bayer: true, scale: 1.0 };
    for (from, to) in [
        ("lcmg:Version=\"1\"", "lcmg:Version=\"2\""),
        ("lcmg:Version=\"1\"", ""),
        ("\"panorama\"", "\"somethingNew\""),
        ("lcmg:Scale=\"1\"", "lcmg:Scale=\"one\""),
    ] {
        let file = written_with(&merge(false), |x| {
            let packet = good.add_to_packet(x);
            assert!(packet.contains(from), "{packet}");
            packet.replace(from, to)
        });
        assert_eq!(linear_source(&file), None, "{from} as {to}");
        assert!(lcc_raw::decode(&file).is_ok(), "the file still decodes");
    }
    // another program may rewrite attributes as elements: the same marker
    let file = written_with(&merge(false), |x| {
        let of = |n: &str, v: &str| format!("<lcmg:{n}>{v}</lcmg:{n}>");
        let body = [of("Version", "1"), of("Result", "hdrPanorama"), of("Sources", "bayer"), of("Scale", "1.0")].concat();
        x.replacen(
            "</rdf:RDF>",
            &format!("<rdf:Description rdf:about=\"\" xmlns:lcmg=\"{}\">{body}</rdf:Description></rdf:RDF>", MergeMarker::ns()),
            1,
        )
    });
    assert_eq!(linear_source(&file), Some(LinearSource::HdrPanorama));
    assert_eq!(good.add_to_packet("no rdf here"), "no rdf here");
}

#[test]
fn a_pixel_shift_merge_is_known_by_its_provenance() {
    let p = Provenance { engine: 1, shot_count: 16, reference: 1, scale: 2, window: None, frames: vec![], registration: None };
    let mut raw = RawImage { orientation: Orientation::Rotate90, ..merge(false) };
    raw.opcodes.list3 = vec![lens_correction()];
    assert_eq!(linear_source(&written_with(&raw, |x| p.add_to_packet(x))), Some(LinearSource::PixelShift));
    // a block that breaks its limits is no merge of known making
    let bad = Provenance { shot_count: 5, ..p };
    assert_eq!(linear_source(&written_with(&raw, |x| bad.add_to_packet(x))), None);
}

#[test]
fn other_raws_have_no_known_merge() {
    // another program's linear DNG, and this app's own that are not merges
    for software in [None, Some("Other Converter 1.0"), Some("Photo Merge")] {
        for float in [false, true] {
            let mut raw = merge(float);
            raw.metadata.software = software.map(str::to_string);
            assert_eq!(linear_source(&written(&raw)), None, "{software:?}");
        }
    }
    // a merge of rendered photos: its "camera" is a colour space
    for float in [false, true] {
        let mut raw = merge(float);
        let to_xyz = lcc_color::bradford(lcc_color::D65, lcc_color::D50).mul(&lcc_color::SRGB.to_xyz());
        raw.color = ColorData {
            illuminant: [21, 0],
            color_matrix: [lcc_color::SRGB.to_xyz().inverse(), None],
            forward_matrix: [Some(to_xyz), None],
            as_shot_neutral: Some([1.0; 3]),
            ..Default::default()
        };
        assert!(lcc_raw::color::is_rendered_rgb(&raw.color), "the fixture is a rendered source");
        assert_eq!(linear_source(&written(&raw)), None);
        assert_eq!(marked(&raw, MergeResult::Hdr, true, 1.0), None);
    }
    // an old merge of a maker whose sensors may have another mosaic than Bayer
    let mut fuji = merge(true);
    fuji.metadata.make = Some("FUJIFILM".into());
    assert_eq!(linear_source(&written(&fuji)), None);
    // a mosaic, whatever its metadata says
    let mut mosaic = merge(false);
    mosaic.cpp = 1;
    mosaic.cfa = Cfa::bayer("RGGB");
    mosaic.data = RawData::U16(vec![9000; 32 * 24]);
    assert_eq!(linear_source(&written(&mosaic)), None);
    for junk in [&b""[..], b"II*\0", b"not a raw at all", &written(&merge(true))[..200]] {
        assert_eq!(linear_source(junk), None);
    }
}

/// The view is the picture the whole develop gives without `OpcodeList3`: the crop, the black and the white, whatever
/// lens correction the file has; a raw that is not plain linear RGB has none.
#[test]
fn the_linear_view_is_the_stored_picture_without_lens_corrections() {
    let mut raw = merge(false);
    raw.black = BlackLevel { values: vec![900.0, 1000.0, 1100.0], ..BlackLevel::uniform(0.0) };
    raw.white = vec![60000.0];
    raw.active_area = Rect::new(2, 1, 28, 22);
    raw.crop = Rect::new(3, 4, 20, 15);
    let plain = raw.develop(lcc_raw::Method::Ahd).unwrap();
    raw.opcodes.list3 =
        vec![Opcode::WarpRectilinear { planes: vec![[0.9, 0.05, 0.0, 0.0, 0.0, 0.0]], center: [0.5, 0.5], header: OpcodeHeader::OPTIONAL }];
    assert_ne!(raw.develop(lcc_raw::Method::Ahd).unwrap(), plain, "the fixture's correction moves pixels");
    let view = raw.linear_view().unwrap();
    assert_eq!((view.width, view.height), (plain.width, plain.height));
    for y in 0..view.height {
        for x in 0..view.width {
            assert_eq!(view.at(x, y), plain.get(x, y), "({x}, {y})");
        }
    }
    let floor = view.floor();
    assert!((floor[0] + 900.0 / 59100.0).abs() < 1e-6 && (floor[2] + 1100.0 / 58900.0).abs() < 1e-6, "{floor:?}");
    assert_eq!((view.at(view.width, 0), view.at(0, usize::MAX)), ([0.0; 3], [0.0; 3]));
    let mut mosaic = merge(false);
    mosaic.cpp = 1;
    mosaic.cfa = Cfa::bayer("RGGB");
    mosaic.data = RawData::U16(vec![9000; 32 * 24]);
    assert!(mosaic.linear_view().is_none());
    raw.black.delta_h = vec![1.0; 28];
    assert!(raw.linear_view().is_none(), "a black level that varies");
    raw.black.delta_h.clear();
    raw.data = RawData::U16(vec![0; 5]);
    assert!(raw.linear_view().is_none(), "samples missing");
}
