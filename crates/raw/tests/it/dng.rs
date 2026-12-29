//! Synthetic DNG round trips: every storage variant we decode is written with our own TIFF writer (and LJ92
//! encoder) and must decode bit-exactly.

use lcc_color::{D65, Mat3, Xy};
use lcc_raw::OpcodeHeader;
use lcc_raw::opcodes::{Area, Opcode};
use lcc_raw::{
    BlackLevel, Cfa, ColorData, DngCompression, DngWriteOptions, Method, OpcodeLists, Orientation, RawData, RawFormat, RawImage, Rect, decode,
    embedded_preview, probe, probe_info, write_dng,
};
use lcc_tiff::tags::{self as t, compression, photometric};
use lcc_tiff::{ByteOrder, IfdBuilder, ImageData, TiffWriter, Value};

fn scene_value(x: usize, y: usize, c: u8, max: f32) -> f32 {
    let base = [0.55, 0.8, 0.4][c as usize];
    let v = base * (0.2 + 0.7 * ((x as f32 * 0.13).sin() * 0.5 + 0.5) * ((y as f32 * 0.07).cos() * 0.3 + 0.7));
    v * max
}

fn synthetic(w: usize, h: usize, cfa: Option<Cfa>, cpp: usize) -> RawImage {
    let black = 256.0;
    let white = 16000.0;
    let mut data = Vec::with_capacity(w * h * cpp);
    for y in 0..h {
        for x in 0..w {
            for s in 0..cpp {
                let c = match &cfa {
                    Some(p) => p.color_at(x, y),
                    None => s as u8,
                };
                data.push((black + scene_value(x, y, c, white - black)).round() as u16);
            }
        }
    }
    let color = ColorData {
        illuminant: [17, 21],
        color_matrix: [
            Some(Mat3([[0.9, 0.2, -0.15], [-0.3, 1.25, 0.08], [0.02, -0.12, 0.85]])),
            Some(Mat3([[0.7, 0.3, -0.1], [-0.35, 1.3, 0.1], [0.05, -0.2, 1.0]])),
        ],
        as_shot_neutral: Some([0.5, 1.0, 0.7]),
        baseline_exposure: 0.35,
        baseline_sharpness: Some(1.5),
        ..Default::default()
    };
    let metadata = lcc_meta::Metadata { make: Some("Synth".into()), model: Some("Cam 1".into()), rating: Some(3), ..Default::default() };
    RawImage {
        format: RawFormat::Dng,
        width: w,
        height: h,
        cpp,
        data: RawData::U16(data),
        cfa,
        bits: 14,
        black: BlackLevel::uniform(black),
        white: vec![white],
        active_area: Rect::new(2, 1, w - 4, h - 2),
        crop: Rect::new(3, 2, w - 12, h - 8),
        orientation: Orientation::Rotate90,
        color,
        wb_multipliers: None,
        linearized: false,
        pixel_aspect: 1.0,
        opcodes: OpcodeLists::default(),
        metadata,
        lens_metadata: Default::default(),
    }
}

/// `b` (a decode of the DNG written from `a`) describes the same raw image as `a`. `stored_bits` is the bit depth the file
/// says: 16 for storage that writes 16-bit words (uncompressed, Deflate), else the source's own (the LJ92 depth).
fn assert_same(a: &RawImage, b: &RawImage, stored_bits: u32) {
    assert_eq!((a.width, a.height, a.cpp), (b.width, b.height, b.cpp));
    assert_eq!(a.data, b.data);
    assert_eq!(b.bits, stored_bits, "the bit depth the file states");
    assert_eq!(a.linearized, b.linearized);
    assert_eq!(a.pixel_aspect, b.pixel_aspect, "the pixel shape is written (DefaultScale) and read back");
    assert_eq!(a.info().developed_size(), b.info().developed_size(), "the developed size survives");
    // the white balance travels as AsShotNeutral, the reciprocal of the multipliers (a source with the multipliers only)
    if let (Some(m), None, Some(n)) = (a.wb_multipliers, a.color.as_shot_neutral, b.color.as_shot_neutral) {
        assert!((0..3).all(|i| (n[i] * f64::from(m[i]) - 1.0).abs() < 1e-5), "neutral {n:?} for multipliers {m:?}");
    }
    assert_eq!(a.cfa, b.cfa);
    assert_eq!(a.active_area, b.active_area);
    assert_eq!(a.crop, b.crop);
    assert_eq!(a.orientation, b.orientation);
    assert!((0..a.cpp).all(|s| a.white_at(s) == b.white_at(s)));
    assert_eq!(a.black.values, b.black.values.iter().take(a.black.values.len()).copied().collect::<Vec<_>>());
    for i in 0..2 {
        let (x, y) = (a.color.color_matrix[i].unwrap(), b.color.color_matrix[i].unwrap());
        for r in 0..3 {
            for c in 0..3 {
                assert!((x.0[r][c] - y.0[r][c]).abs() < 1e-6);
            }
        }
    }
    assert_eq!(a.color.illuminant, b.color.illuminant);
    let (n1, n2) = (a.color.as_shot_neutral.unwrap(), b.color.as_shot_neutral.unwrap());
    assert!((0..3).all(|i| (n1[i] - n2[i]).abs() < 1e-6));
    assert!((a.color.baseline_exposure - b.color.baseline_exposure).abs() < 1e-6);
    assert!(b.color.baseline_sharpness.is_some_and(|v| (v - 1.5).abs() < 1e-6), "{:?}", b.color.baseline_sharpness);
    assert_eq!(b.metadata.make.as_deref(), Some("Synth"));
    assert_eq!(b.metadata.rating, Some(3));
}

#[test]
fn writer_camera_identity_tags_roundtrip() {
    let cases = [
        (Some("Canon"), Some("Canon EOS R6"), "Canon EOS R6"),
        (Some("CANON"), Some("cAnOn EOS R6"), "cAnOn EOS R6"),
        (Some("Canon"), Some("Canon"), "Canon"),
        (Some("Canon"), Some("Canon-EOS R6"), "Canon-EOS R6"),
        (Some("Canon"), Some("Canon_EOS R6"), "Canon Canon_EOS R6"),
        (Some("Canon"), Some("Canonic R6"), "Canon Canonic R6"),
        (Some("Canon"), Some("Canon2 R6"), "Canon Canon2 R6"),
        (Some("Canon"), Some("Canoné R6"), "Canon Canoné R6"),
        (Some("Canon"), Some("EOS R6"), "Canon EOS R6"),
        (Some("Eastman Kodak"), Some("eAsTmAn kOdAk DCS Pro"), "eAsTmAn kOdAk DCS Pro"),
        (Some("Eastman Kodak"), Some("Eastman Kodakish DCS Pro"), "Eastman Kodak Eastman Kodakish DCS Pro"),
        (Some("Eastman Kodak"), Some("Eastman DCS Pro"), "Eastman Kodak Eastman DCS Pro"),
        (Some(""), Some("EOS R6"), "EOS R6"),
        (Some("Canon"), Some(""), "Canon"),
        (Some(""), Some(""), lcc_brand::DISPLAY_NAME),
        (None, Some("EOS R6"), "EOS R6"),
        (Some("Canon"), None, "Canon"),
        (None, None, lcc_brand::DISPLAY_NAME),
    ];
    for (make, model, unique) in cases {
        let mut raw = synthetic(16, 16, Some(Cfa::bayer("RGGB").unwrap()), 1);
        raw.metadata.make = make.map(str::to_owned);
        raw.metadata.model = model.map(str::to_owned);
        for order in [ByteOrder::Little, ByteOrder::Big] {
            let bytes = write_dng(
                &raw,
                &DngWriteOptions {
                    compression: DngCompression::Uncompressed,
                    order,
                    xmp: None,
                    unique_camera_model: None,
                    exif: false,
                    preview: None,
                },
            )
            .unwrap();
            let tiff = lcc_tiff::Tiff::parse(&bytes).unwrap();
            let ifd = &tiff.ifds[0];
            assert_eq!(ifd.value(t::UNIQUE_CAMERA_MODEL), Some(&Value::Ascii(unique.into())), "{make:?} / {model:?}, {order:?}");
            for (tag, original) in [(t::MAKE, make), (t::MODEL, model)] {
                let expected = original.filter(|s| !s.is_empty()).map(|s| Value::Ascii(s.into()));
                assert_eq!(ifd.value(tag), expected.as_ref(), "tag {tag}, {make:?} / {model:?}, {order:?}");
            }
        }
    }
}

#[test]
fn writer_roundtrip_all_layouts() {
    for (w, h) in [(64, 48), (70, 45), (33, 17)] {
        for cfa in [Some(Cfa::bayer("RGGB").unwrap()), Some(Cfa::bayer("GBRG").unwrap()), Some(Cfa::xtrans()), None] {
            let cpp = if cfa.is_some() { 1 } else { 3 };
            let raw = synthetic(w, h, cfa, cpp);
            for comp in [DngCompression::Uncompressed, DngCompression::Lj92 { tile: 16 }, DngCompression::Lj92 { tile: 256 }] {
                for order in [ByteOrder::Little, ByteOrder::Big] {
                    let bytes = write_dng(
                        &raw,
                        &DngWriteOptions { compression: comp, order, xmp: None, unique_camera_model: None, exif: false, preview: None },
                    )
                    .unwrap();
                    assert_eq!(probe(&bytes), Some(RawFormat::Dng));
                    let back = decode(&bytes).unwrap();
                    assert_same(&raw, &back, if matches!(comp, DngCompression::Uncompressed) { 16 } else { 14 });
                    // the header-only probe describes the same image
                    assert_eq!(lcc_raw::probe_info(&bytes).unwrap(), back.info());
                }
            }
        }
    }
}

/// A D1X/D1H frame is stored squashed (pixel height over width 2) and the NEF reader says so in `pixel_aspect`. The DNG
/// written from it must say so too (`DefaultScale`, the only thing the reader derives the shape from): re-read, the
/// same pixel shape and the same developed size, in every storage the writer has. A square pixel writes no tag.
#[test]
fn a_tall_pixel_raw_keeps_its_shape_through_a_dng() {
    for aspect in [2.0f32, 1.5, 3.0, 4.0] {
        let mut raw = synthetic(64, 48, Some(Cfa::bayer("RGGB").unwrap()), 1);
        raw.pixel_aspect = aspect;
        raw.wb_multipliers = Some([2.0, 1.0, 1.5]);
        raw.color.as_shot_neutral = None;
        let (w, h) = raw.info().developed_size();
        assert_eq!((w, h), (64 - 12, ((48 - 8) as f32 * aspect).round() as usize), "fixture: the stretched crop");
        for comp in [DngCompression::Uncompressed, DngCompression::Lj92 { tile: 16 }, DngCompression::Deflate { tile: 32, half: false }] {
            let bytes = write_dng(&raw, &DngWriteOptions { compression: comp, ..Default::default() }).unwrap();
            let back = decode(&bytes).unwrap();
            assert_eq!(back.pixel_aspect, aspect, "{comp:?}, aspect {aspect}");
            assert_eq!(back.info().developed_size(), (w, h), "{comp:?}, aspect {aspect}");
            assert_eq!((back.metadata.width, back.metadata.height), (Some(w as u32), Some(h as u32)), "{comp:?}, aspect {aspect}: the metadata size");
            assert_eq!(lcc_raw::probe_info(&bytes).unwrap().developed_size(), (w, h), "{comp:?}: the header probe");
        }
    }
    // square pixels (also one within the rounding the stretch ignores) write no DefaultScale
    for aspect in [1.0f32, 1.005, 0.995] {
        let mut raw = synthetic(32, 24, Some(Cfa::bayer("RGGB").unwrap()), 1);
        raw.pixel_aspect = aspect;
        let bytes = write_dng(&raw, &DngWriteOptions::default()).unwrap();
        let tiff = lcc_tiff::Tiff::parse(&bytes).unwrap();
        assert!(!tiff.ifds[0].contains(t::DEFAULT_SCALE), "aspect {aspect}");
        assert_eq!(decode(&bytes).unwrap().pixel_aspect, 1.0);
    }
}

/// The writer writes `DefaultScale` for exactly what the reader keeps (a tall pixel, 1.5 to 4 inclusive): a ratio outside
/// that, wide or tall by a little or a lot, is not written (a tag the reader drops would only look like it kept the shape),
/// and a tall ratio that is not a whole number (`1.6`, `5/3`, `3.75`) comes back as the same `f32`, so the developed size
/// agrees to the row.
#[test]
fn only_the_ratios_the_reader_keeps_are_written_and_they_come_back_exactly() {
    for aspect in [1.2f32, 0.5, 6.0, 1.4999, 4.0001, 1.01, 0.99, 0.0, -2.0, f32::NAN, f32::INFINITY] {
        let mut raw = synthetic(32, 24, Some(Cfa::bayer("RGGB").unwrap()), 1);
        raw.pixel_aspect = aspect;
        let bytes = write_dng(&raw, &DngWriteOptions::default()).unwrap();
        let tiff = lcc_tiff::Tiff::parse(&bytes).unwrap();
        assert!(!tiff.ifds[0].contains(t::DEFAULT_SCALE), "aspect {aspect} is not a tall pixel: no tag");
        assert_eq!(decode(&bytes).unwrap().pixel_aspect, 1.0, "aspect {aspect}");
    }
    for aspect in [1.5f32, 4.0, 1.6, 5.0 / 3.0, 2.5, 3.75, 1.5001, 3.9999] {
        let mut raw = synthetic(64, 48, Some(Cfa::bayer("RGGB").unwrap()), 1);
        raw.pixel_aspect = aspect;
        let (w, h) = raw.info().developed_size();
        let bytes = write_dng(&raw, &DngWriteOptions::default()).unwrap();
        let back = decode(&bytes).unwrap();
        assert_eq!(back.pixel_aspect, aspect, "aspect {aspect}");
        assert_eq!(back.info().developed_size(), (w, h), "aspect {aspect}");
    }
}

/// A tile edge the caller asks for is a hint: the reader refuses a grid whose nominal samples pass four times the image (or
/// one 2048 x 2048 tile's worth), so a writer that took any edge up to its own bound wrote files this app could not read back
/// (three samples a pixel on a small image, or a long thin one under tiles taller than it). Every coding, one sample or
/// several, comes back as written whatever edge was asked for.
#[test]
fn a_tile_edge_the_reader_would_refuse_is_not_written() {
    let shapes = [(64usize, 48usize, 3usize), (1300, 10, 3), (1300, 12, 1), (5000, 16, 1), (16, 12, 3), (33, 2049, 1)];
    for (w, h, cpp) in shapes {
        for edge in [16u32, 256, 1024, 1184, 2048, 4096, u32::MAX] {
            let cfa = if cpp == 1 { Some(Cfa::bayer("RGGB").unwrap()) } else { None };
            let raw = synthetic(w, h, cfa, cpp);
            for comp in [DngCompression::Deflate { tile: edge, half: false }, DngCompression::Lj92 { tile: edge.min(2048) }] {
                let Ok(bytes) = write_dng(&raw, &DngWriteOptions { compression: comp, ..Default::default() }) else { continue };
                let back = decode(&bytes).unwrap_or_else(|e| panic!("{w}x{h}x{cpp} {comp:?}: the writer's own file is refused: {e}"));
                assert_eq!((back.width, back.height, back.cpp), (w, h, cpp), "{comp:?}");
                assert_same(&raw, &back, if matches!(comp, DngCompression::Lj92 { .. }) { 14 } else { 16 });
            }
        }
    }
}

/// A lossy DNG stores the developed picture, whose rows `develop` has already stretched: it must not be stretched a
/// second time on reading (no `DefaultScale`, a square pixel), and it has the source's developed size.
#[test]
fn a_lossy_dng_of_a_tall_pixel_raw_is_not_stretched_twice() {
    let mut raw = synthetic(64, 48, Some(Cfa::bayer("RGGB").unwrap()), 1);
    raw.pixel_aspect = 2.0;
    let (w, h) = raw.info().developed_size();
    let opts = DngWriteOptions { compression: DngCompression::LossyJpeg { tile: 32, quality: 90, long_edge: None }, ..Default::default() };
    let bytes = write_dng(&raw, &opts).unwrap();
    assert!(!lcc_tiff::Tiff::parse(&bytes).unwrap().ifds[0].contains(t::DEFAULT_SCALE));
    let back = decode(&bytes).unwrap();
    assert_eq!(back.pixel_aspect, 1.0);
    assert_eq!((back.crop.width, back.crop.height), (w, h), "the picture is the developed size, once");
    assert_eq!(back.info().developed_size(), (w, h));
}

#[test]
fn deflate_roundtrips_integer_and_float() {
    for (w, h) in [(64, 48), (70, 45)] {
        for cfa in [Some(Cfa::bayer("RGGB").unwrap()), None] {
            let cpp = if cfa.is_some() { 1 } else { 3 };
            let raw = synthetic(w, h, cfa, cpp);
            for order in [ByteOrder::Little, ByteOrder::Big] {
                let bytes = write_dng(
                    &raw,
                    &DngWriteOptions {
                        compression: DngCompression::Deflate { tile: 32, half: false },
                        order,
                        xmp: None,
                        unique_camera_model: None,
                        exif: false,
                        preview: None,
                    },
                )
                .unwrap();
                assert_same(&raw, &decode(&bytes).unwrap(), 16);
            }
        }
    }
    // linear float data: 32-bit exact, 16-bit within half precision
    let mut raw = synthetic(70, 45, None, 3);
    let vals: Vec<f32> = (0..70 * 45 * 3).map(|i| ((i % 97) as f32 / 97.0).powi(3) * 0.9 + 1e-4).collect();
    raw.data = RawData::F32(vals.clone());
    raw.black = BlackLevel::uniform(0.0);
    raw.white = vec![1.0];
    for half in [false, true] {
        let bytes = write_dng(&raw, &DngWriteOptions { compression: DngCompression::Deflate { tile: 32, half }, ..Default::default() }).unwrap();
        let back = decode(&bytes).unwrap();
        let RawData::F32(b) = &back.data else { panic!("float data expected") };
        for (a, b) in vals.iter().zip(b) {
            let tol = if half { a * 1e-3 + 1e-7 } else { 0.0 };
            assert!((a - b).abs() <= tol, "{a} vs {b} (half: {half})");
        }
    }
    // (the edge cases of the converter are pinned in `dngwrite`'s unit tests)
    assert_eq!(lcc_raw::dngwrite::f32_to_f16(1.0), 0x3c00);
}

#[test]
fn normalized_and_develop() {
    let mut raw = synthetic(40, 30, Some(Cfa::bayer("RGGB").unwrap()), 1);
    let n = raw.normalized().unwrap();
    assert_eq!((n.width, n.height), (36, 28));
    // the CFA is re-anchored at the active area origin (2, 1): RGGB shifted by (2,1) → GBRG
    assert_eq!(n.cfa.as_ref().unwrap().name(), "GBRG");
    let RawData::U16(d) = &raw.data else { unreachable!() };
    let expect = (d[40 + 2] as f32 - 256.0) / (16000.0 - 256.0);
    assert!((n.data[0] - expect).abs() < 1e-6);
    let rgb = raw.develop(Method::Ahd).unwrap();
    assert_eq!((rgb.width, rgb.height), (28, 22));
    // constant scene → constant output, exactly 0.5 after normalisation
    if let RawData::U16(d) = &mut raw.data {
        d.iter_mut().for_each(|v| *v = 256 + (16000 - 256) / 2);
    }
    for m in [Method::Bilinear, Method::Ppg, Method::Ahd] {
        let rgb = raw.develop(m).unwrap();
        assert!(rgb.data.iter().all(|p| p.iter().all(|v| (v - 0.5).abs() < 1e-4)), "{m:?}");
    }
}

// ---------------------------------------------------------------- hand-built variants

fn base_ifd(w: usize, h: usize, bits: u16, cpp: usize, cfa: bool) -> IfdBuilder {
    let mut ifd = IfdBuilder::new();
    ifd.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![0]));
    ifd.set(t::IMAGE_WIDTH, Value::Long(vec![w as u32]));
    ifd.set(t::IMAGE_LENGTH, Value::Long(vec![h as u32]));
    ifd.set(t::BITS_PER_SAMPLE, Value::Short(vec![bits; cpp]));
    ifd.set(t::SAMPLES_PER_PIXEL, Value::Short(vec![cpp as u16]));
    ifd.set(t::PHOTOMETRIC, Value::Short(vec![if cfa { photometric::CFA } else { photometric::LINEAR_RAW }]));
    if cfa {
        ifd.set(t::CFA_REPEAT_PATTERN_DIM, Value::Short(vec![2, 2]));
        ifd.set(t::CFA_PATTERN_EP, Value::Byte(vec![1, 0, 2, 1]));
    }
    ifd
}

fn dng(raw: IfdBuilder, order: ByteOrder) -> Vec<u8> {
    dng_with(raw, order, |_| {})
}

/// [`dng`] with extra IFD 0 tags (where DNG writers put camera-profile tags).
fn dng_with(raw: IfdBuilder, order: ByteOrder, extra: impl FnOnce(&mut IfdBuilder)) -> Vec<u8> {
    let mut ifd0 = IfdBuilder::new();
    ifd0.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![1]));
    ifd0.set(t::DNG_VERSION, Value::Byte(vec![1, 6, 0, 0]));
    ifd0.set(t::MAKE, Value::Ascii("Hand".into()));
    ifd0.set(t::COLOR_MATRIX_1, Value::SRational(vec![(1, 1), (0, 1), (0, 1), (0, 1), (1, 1), (0, 1), (0, 1), (0, 1), (1, 1)]));
    ifd0.set(t::CALIBRATION_ILLUMINANT_1, Value::Short(vec![21]));
    ifd0.set(t::AS_SHOT_WHITE_XY, Value::Rational(vec![(3127, 10000), (3290, 10000)]));
    // an 8-bit RGB thumbnail in IFD0 (must not be mistaken for the raw)
    ifd0.set(t::IMAGE_WIDTH, Value::Long(vec![4]));
    ifd0.set(t::IMAGE_LENGTH, Value::Long(vec![2]));
    ifd0.set(t::BITS_PER_SAMPLE, Value::Short(vec![8, 8, 8]));
    ifd0.set(t::SAMPLES_PER_PIXEL, Value::Short(vec![3]));
    ifd0.set(t::PHOTOMETRIC, Value::Short(vec![photometric::RGB]));
    ifd0.set_image(ImageData::Strips { rows_per_strip: 2, strips: vec![vec![128; 24]] });
    let mut exif = IfdBuilder::new();
    exif.set(t::ISO_SPEED, Value::Short(vec![200]));
    ifd0.set_child(t::EXIF_IFD, exif);
    ifd0.add_sub_ifd(raw);
    extra(&mut ifd0);
    TiffWriter::new(order, false).write(&[ifd0]).unwrap()
}

fn pattern(w: usize, h: usize, cpp: usize, bits: u32) -> Vec<u16> {
    let max = (1u32 << bits) - 1;
    (0..w * h * cpp).map(|i| ((i as u32).wrapping_mul(2654435761u32) >> 7) % (max + 1)).map(|v| v as u16).collect()
}

fn pack_msb(v: &[u16], bits: u32, w: usize) -> Vec<u8> {
    let mut out = Vec::new();
    for row in v.chunks(w) {
        let mut acc = 0u64;
        let mut n = 0;
        for &s in row {
            acc = (acc << bits) | s as u64;
            n += bits;
            while n >= 8 {
                out.push((acc >> (n - 8)) as u8);
                n -= 8;
            }
        }
        if n > 0 {
            out.push((acc << (8 - n)) as u8);
        }
    }
    out
}

fn u16_bytes(v: &[u16], order: ByteOrder) -> Vec<u8> {
    let mut b = Vec::new();
    v.iter().for_each(|&x| order.put_u16(&mut b, x));
    b
}

#[test]
fn packed_bit_depths() {
    let (w, h) = (13, 9);
    for bits in [10u32, 12, 14] {
        let px = pattern(w, h, 1, bits);
        let mut raw = base_ifd(w, h, bits as u16, 1, true);
        raw.set(t::COMPRESSION, Value::Short(vec![1]));
        let strips: Vec<Vec<u8>> = px.chunks(w * 4).map(|c| pack_msb(c, bits, w)).collect();
        raw.set_image(ImageData::Strips { rows_per_strip: 4, strips });
        let img = decode(&dng(raw, ByteOrder::Big)).unwrap();
        assert_eq!(img.data, RawData::U16(px), "{bits} bits");
        assert_eq!(img.white, vec![((1u32 << bits) - 1) as f32]);
        assert_eq!(img.cfa.unwrap().name(), "GRBG");
        assert_eq!(img.metadata.iso, Some(200));
        assert_eq!(img.color.as_shot_white_xy, Some(Xy::new(0.3127, 0.329)));
    }
}

#[test]
fn deflate_with_integer_predictors() {
    let (w, h, cpp) = (10, 6, 3);
    let px = pattern(w, h, cpp, 16);
    for (pred, factor) in [(1u16, 0usize), (2, 1), (34892, 2), (34893, 4)] {
        for order in [ByteOrder::Little, ByteOrder::Big] {
            let mut raw = base_ifd(w, h, 16, cpp, false);
            raw.set(t::COMPRESSION, Value::Short(vec![compression::ADOBE_DEFLATE]));
            raw.set(t::PREDICTOR, Value::Short(vec![pred]));
            raw.set_image(ImageData::Tiles {
                tile_width: 16,
                tile_height: 16,
                tiles: vec![{
                    // one 16×16 tile: re-lay the 10×6 image into the tile grid
                    let mut tile = vec![0u16; 16 * 16 * cpp];
                    for y in 0..h {
                        for x in 0..w * cpp {
                            tile[y * 16 * cpp + x] = px[y * w * cpp + x];
                        }
                    }
                    let mut te = tile.clone();
                    if factor > 0 {
                        for row in te.chunks_mut(16 * cpp) {
                            for i in (cpp * factor..row.len()).rev() {
                                row[i] = row[i].wrapping_sub(row[i - cpp * factor]);
                            }
                        }
                    }
                    miniz_oxide::deflate::compress_to_vec_zlib(&u16_bytes(&te, order), 6)
                }],
            });
            let img = decode(&dng(raw, order)).unwrap();
            assert_eq!(img.data, RawData::U16(px.clone()), "predictor {pred} {order:?}");
            assert!(img.cfa.is_none());
            assert_eq!(img.cpp, 3);
        }
    }
}

fn fp_encode(vals: &[f32], bytes_per: usize, stride: usize, w_samples: usize) -> Vec<u8> {
    // big-endian byte planes per row, then byte differencing
    let mut out = Vec::new();
    for row in vals.chunks(w_samples) {
        let be: Vec<[u8; 4]> = row
            .iter()
            .map(|&v| match bytes_per {
                4 => v.to_be_bytes(),
                2 => {
                    let h = f32_to_f16(v).to_be_bytes();
                    [h[0], h[1], 0, 0]
                }
                _ => {
                    let b = f32_to_f24(v).to_be_bytes();
                    [b[1], b[2], b[3], 0]
                }
            })
            .collect();
        let mut planes = vec![0u8; row.len() * bytes_per];
        for (i, b) in be.iter().enumerate() {
            for k in 0..bytes_per {
                planes[k * row.len() + i] = b[k];
            }
        }
        for i in (stride..planes.len()).rev() {
            planes[i] = planes[i].wrapping_sub(planes[i - stride]);
        }
        out.extend(planes);
    }
    out
}

fn f32_to_f16(v: f32) -> u16 {
    // the reference the reader's tests encode with (the writer's own converter is `half`'s too: not an oracle for it)
    half::f16::from_f32(v).to_bits()
}

fn f32_to_f24(v: f32) -> u32 {
    let b = v.to_bits();
    if v == 0.0 {
        return 0;
    }
    let sign = (b >> 31) << 23;
    let exp = (((b >> 23) & 0xff) as i32 - 127 + 63) as u32;
    sign | (exp << 16) | ((b >> 7) & 0xffff)
}

#[test]
fn floating_point_dngs() {
    let (w, h) = (12, 5);
    let vals: Vec<f32> = (0..w * h).map(|i| ((i * 37) % 200) as f32 / 64.0).collect();
    for (bits, pred, stride_factor) in [(32u16, 3u16, 1usize), (32, 34894, 2), (32, 34895, 4), (16, 3, 1), (24, 3, 1), (24, 34894, 2)] {
        let bp = bits as usize / 8;
        let mut raw = base_ifd(w, h, bits, 1, true);
        raw.set(t::SAMPLE_FORMAT, Value::Short(vec![3]));
        raw.set(t::COMPRESSION, Value::Short(vec![compression::DEFLATE]));
        raw.set(t::PREDICTOR, Value::Short(vec![pred]));
        let z = miniz_oxide::deflate::compress_to_vec_zlib(&fp_encode(&vals, bp, stride_factor, w), 6);
        raw.set_image(ImageData::Strips { rows_per_strip: h as u32, strips: vec![z] });
        let img = decode(&dng(raw, ByteOrder::Little)).unwrap();
        assert_eq!(img.data, RawData::F32(vals.clone()), "{bits}-bit predictor {pred}");
        assert_eq!(img.white, vec![1.0]);
    }
    // uncompressed half floats, big-endian file
    let mut raw = base_ifd(w, h, 16, 1, true);
    raw.set(t::SAMPLE_FORMAT, Value::Short(vec![3]));
    raw.set(t::COMPRESSION, Value::Short(vec![1]));
    let bytes: Vec<u8> = vals.iter().flat_map(|&v| f32_to_f16(v).to_be_bytes()).collect();
    raw.set_image(ImageData::Strips { rows_per_strip: h as u32, strips: vec![bytes] });
    assert_eq!(decode(&dng(raw, ByteOrder::Big)).unwrap().data, RawData::F32(vals));
}

#[test]
fn non_finite_float_samples_decode_and_develop() {
    // regression: NaN samples in a float CFA DNG panicked AHD and PPG (`f32::clamp` with NaN bounds)
    let (w, h) = (24, 20);
    let mut raw = synthetic(w, h, Some(Cfa::bayer("RGGB").unwrap()), 1);
    let mut vals: Vec<f32> = (0..w * h).map(|i| ((i * 37) % 200) as f32 / 256.0).collect();
    for (i, v) in vals.iter_mut().enumerate() {
        let (x, y) = (i % w, i / w);
        if (8..14).contains(&x) && (6..12).contains(&y) {
            *v = f32::NAN;
        } else if i % 11 == 0 {
            *v = if i % 2 == 0 { f32::INFINITY } else { f32::NEG_INFINITY };
        }
    }
    raw.data = RawData::F32(vals.clone());
    raw.black = BlackLevel::uniform(0.0);
    raw.white = vec![0.75];
    for compression in [DngCompression::Uncompressed, DngCompression::Deflate { tile: 16, half: false }] {
        let bytes = write_dng(&raw, &DngWriteOptions { compression, ..Default::default() }).unwrap();
        let img = decode(&bytes).unwrap();
        // NaN and −∞ read as black, +∞ as the white level; the fractional white is stored as 1 with the
        // samples rescaled by it (`WhiteLevel` is LONG only, #3191), bit-exactly
        let RawData::F32(got) = &img.data else { panic!("float data expected") };
        assert_eq!(img.white, vec![1.0]);
        for (a, b) in vals.iter().zip(got) {
            let want = match *a {
                f32::INFINITY => 1.0,
                v if v.is_finite() => v / 0.75,
                _ => 0.0,
            };
            assert_eq!(want.to_bits(), b.to_bits(), "{a} read as {b}");
        }
        for m in [Method::Bilinear, Method::Ppg, Method::Ahd] {
            let rgb = img.develop(m).unwrap();
            assert!(rgb.data.iter().all(|p| p.iter().all(|v| v.is_finite())), "{m:?}");
        }
    }
}

#[test]
fn lj92_strips_and_levels_and_linearization() {
    let (w, h) = (20, 12);
    let px = pattern(w, h, 1, 12);
    let mut raw = base_ifd(w, h, 12, 1, true);
    raw.set(t::COMPRESSION, Value::Short(vec![compression::JPEG]));
    let strips: Vec<Vec<u8>> = px.chunks(w * 5).map(|c| lcc_raw::ljpeg::encode(c, w, c.len() / w, 1, 12, 6, 0)).collect();
    raw.set_image(ImageData::Strips { rows_per_strip: 5, strips });
    let table: Vec<u16> = (0..4096u32).map(|i| (i * i / 4096) as u16).collect();
    raw.set(t::LINEARIZATION_TABLE, Value::Short(table.clone()));
    raw.set(t::BLACK_LEVEL_REPEAT_DIM, Value::Short(vec![2, 2]));
    raw.set(t::BLACK_LEVEL, Value::Rational(vec![(10, 1), (11, 1), (12, 1), (13, 1)]));
    raw.set(t::BLACK_LEVEL_DELTA_H, Value::SRational(vec![(1, 2); 16]));
    raw.set(t::BLACK_LEVEL_DELTA_V, Value::SRational(vec![(-1, 1); 10]));
    raw.set(t::WHITE_LEVEL, Value::Short(vec![4000]));
    raw.set(t::ACTIVE_AREA, Value::Long(vec![1, 2, 11, 18]));
    raw.set(t::DEFAULT_CROP_ORIGIN, Value::Rational(vec![(1, 1), (2, 1)]));
    raw.set(t::DEFAULT_CROP_SIZE, Value::Rational(vec![(12, 1), (6, 1)]));
    let img = decode(&dng(raw, ByteOrder::Little)).unwrap();
    let expect: Vec<u16> = px.iter().map(|&v| table[v as usize]).collect();
    assert_eq!(img.data, RawData::U16(expect.clone()));
    assert!(img.linearized);
    assert_eq!(img.active_area, Rect::new(2, 1, 16, 10));
    assert_eq!(img.crop, Rect::new(1, 2, 12, 6));
    assert_eq!(img.black.at(1, 1, 0, 1), 13.0 + 0.5 - 1.0);
    let n = img.normalized().unwrap();
    let v = expect[(1 + 1) * w + 2 + 1] as f32;
    let b = 13.0 + 0.5 - 1.0;
    assert!((n.data[16 + 1] - (v - b) / (4000.0 - 11.5)).abs() < 1e-5);
    let rgb = img.develop(Method::Ppg).unwrap();
    assert_eq!((rgb.width, rgb.height), (12, 6));
}

/// A 12-bit single-sample CFA DNG of `w × h` samples all stored as `stored`, black 0, white 8190, with the optional
/// `LinearizationTable` `i -> 2 i` and the given `OpcodeList1`: the DNG order is stored sample, list 1, table.
fn list1_dng(stored: u16, table: bool, list1: &[Opcode]) -> Vec<u8> {
    let table = table.then(|| (0..4096u16).map(|i| 2 * i).collect());
    list1_dng_with(stored, table, (!list1.is_empty()).then(|| lcc_raw::opcodes::write_list(list1)))
}

/// [`list1_dng`] with the table given (`None`: no table) and the `OpcodeList1` bytes as they are in the file.
fn list1_dng_with(stored: u16, table: Option<Vec<u16>>, list1: Option<Vec<u8>>) -> Vec<u8> {
    let (w, h) = (16usize, 8usize);
    let px = vec![stored; w * h];
    let mut raw = base_ifd(w, h, 12, 1, true);
    raw.set(t::COMPRESSION, Value::Short(vec![1]));
    let strips: Vec<Vec<u8>> = px.chunks(w * 4).map(|c| pack_msb(c, 12, w)).collect();
    raw.set_image(ImageData::Strips { rows_per_strip: 4, strips });
    raw.set(t::BLACK_LEVEL, Value::Rational(vec![(0, 1)]));
    raw.set(t::WHITE_LEVEL, Value::Short(vec![8190]));
    if let Some(table) = table {
        raw.set(t::LINEARIZATION_TABLE, Value::Short(table));
    }
    if let Some(list1) = list1 {
        raw.set(t::OPCODE_LIST_1, Value::Undefined(list1));
    }
    dng(raw, ByteOrder::Little)
}

/// `DeltaPerRow` over the whole 16 x 8 image adding `counts` raw counts (list 1 values are on the 65535 scale).
fn add_counts(counts: f32) -> Opcode {
    let area = Area { top: 0, left: 0, bottom: 8, right: 16, plane: 0, planes: 1, row_pitch: 1, col_pitch: 1 };
    Opcode::DeltaPerRow { area, deltas: vec![counts / 65535.0; 8], header: Default::default() }
}

/// OpcodeList1 acts on the stored samples, before the LinearizationTable maps them (the order `lcc_raw::opcodes` documents
/// for the lists): a stored 100 with a table `i -> 2 i` and a list that adds 50 counts is (100 + 50) * 2 = 300, not the
/// 2 * 100 + 50 = 250 of a list that sees the linearized value. Every other combination is as it always was.
#[test]
fn opcode_list_1_runs_on_the_stored_samples_before_the_linearization_table() {
    let white = 8190.0;
    let values = |img: &RawImage| match &img.data {
        RawData::U16(v) => v.clone(),
        RawData::F32(_) => panic!("integer data expected"),
    };
    let level = |img: &RawImage| {
        let n = img.normalized().unwrap();
        // every sample of the picture is the same here
        assert!(n.data.iter().all(|v| (v - n.data[0]).abs() < 1e-6), "a uniform picture stays uniform");
        n.data[0] * white
    };
    let add50 = [add_counts(50.0)];

    // the table and the list: stored value, list 1, table
    let both = decode(&list1_dng(100, true, &add50)).unwrap();
    assert!(values(&both).iter().all(|&v| v == 300), "(100 + 50) * 2");
    assert!(both.opcodes.list1_applied() && both.opcodes.list1 == add50, "applied while reading, and still listed for the summary");
    assert!(both.opcodes.pending_list1().is_empty());
    assert!((level(&both) - 300.0).abs() < 0.05, "normalized() does not run the list a second time: {}", level(&both));

    // the table alone, the list alone, neither
    let table_only = decode(&list1_dng(100, true, &[])).unwrap();
    assert!(values(&table_only).iter().all(|&v| v == 200) && !table_only.opcodes.list1_applied());
    assert!((level(&table_only) - 200.0).abs() < 0.05);
    let list_only = decode(&list1_dng(100, false, &add50)).unwrap();
    assert!(values(&list_only).iter().all(|&v| v == 100), "no table: the samples stay as stored and normalized() applies the list");
    assert!(!list_only.opcodes.list1_applied() && list_only.opcodes.pending_list1() == add50);
    assert!((level(&list_only) - 150.0).abs() < 0.05, "{}", level(&list_only));
    let neither = decode(&list1_dng(100, false, &[])).unwrap();
    assert!(values(&neither).iter().all(|&v| v == 100) && (level(&neither) - 100.0).abs() < 0.05);

    // a list with nothing to apply (an opcode the reader does not know) is not "applied": it is left as it was read
    let unknown = [Opcode::Unknown { id: 99, params: vec![], header: OpcodeHeader::OPTIONAL }];
    let ignored = decode(&list1_dng(100, true, &unknown)).unwrap();
    assert!(values(&ignored).iter().all(|&v| v == 200) && !ignored.opcodes.list1_applied() && ignored.opcodes.list1 == unknown);

    // a header-only read has no samples to run the list on: it reports the list as the file has it
    let info = lcc_raw::probe_info(&list1_dng(100, true, &add50)).unwrap();
    assert!(!info.opcodes.list1_applied() && info.opcodes.list1 == add50);
}

/// A decoded image's description is its header probe's, whatever the full decode did to its samples on the way: a table
/// with an applicable list 1 is the file where the decode runs the list while reading and the probe cannot, and the
/// description (which is what another decoder's samples get their opcodes from) must not carry that.
#[test]
fn the_description_of_a_decoded_dng_is_its_header_probe_with_a_table_and_a_list_1() {
    let add50 = [add_counts(50.0)];
    let unknown = Opcode::Unknown { id: 99, params: vec![], header: OpcodeHeader::OPTIONAL };
    for (what, bytes) in [
        ("table and an applicable list 1", list1_dng(100, true, &add50)),
        ("table and a list with an unapplicable opcode beside it", list1_dng(100, true, &[unknown.clone(), add50[0].clone()])),
        ("table and an unapplicable list 1", list1_dng(100, true, std::slice::from_ref(&unknown))),
        ("list 1 only", list1_dng(100, false, &add50)),
        ("table only", list1_dng(100, true, &[])),
    ] {
        let img = decode(&bytes).unwrap();
        let probed = probe_info(&bytes).unwrap();
        assert_eq!(img.info(), probed, "{what}: info()");
        assert_eq!(img.into_info(), probed, "{what}: into_info()");
    }
    // (and the decode itself did run the list while reading in the first of them, so the equality is not a vacuous one)
    assert!(decode(&list1_dng(100, true, &add50)).unwrap().opcodes.list1_applied());
}

/// Stored samples that a list 1 pushes outside the 16 bits a table is indexed by read as the table's ends: no panic, no
/// wrap (a hostile or broken list is a clipped picture, not a crash).
#[test]
fn opcode_list_1_results_outside_the_table_index_are_clipped() {
    let table_ends = |counts: f32| match decode(&list1_dng(100, true, &[add_counts(counts)])).unwrap().data {
        RawData::U16(v) => v,
        RawData::F32(_) => panic!("integer data expected"),
    };
    assert!(table_ends(1.0e6).iter().all(|&v| v == 2 * 4095), "far above the table: its last entry");
    assert!(table_ends(-1.0e6).iter().all(|&v| v == 0), "far below: its first entry");
    // at the edges of the table: 100 + 3995 = 4095 is the last index, one more reads as the last entry too
    assert!(table_ends(3995.0).iter().all(|&v| v == 2 * 4095));
    assert!(table_ends(3994.0).iter().all(|&v| v == 2 * 4094));
    assert!(table_ends(3996.0).iter().all(|&v| v == 2 * 4095));
}

/// What a decoded DNG with a table and a list 1 writes back is what it reads as: the writer stores the samples past the
/// table (and no table), so the list that was applied while reading must not be written (or read) again.
#[test]
fn a_dng_with_a_table_and_a_list_1_round_trips_through_the_writer() {
    let first = decode(&list1_dng(100, true, &[add_counts(50.0)])).unwrap();
    let bytes = write_dng(&first, &DngWriteOptions::default()).unwrap();
    let back = decode(&bytes).unwrap();
    assert_eq!(back.data, first.data);
    assert!(back.opcodes.list1.is_empty() && !back.opcodes.list1_applied(), "the applied list is not written");
    let (a, b) = (first.normalized().unwrap(), back.normalized().unwrap());
    assert_eq!(a.data, b.data);
    // a list 1 that is still to run is written, as before
    let pending = decode(&list1_dng(100, false, &[add_counts(50.0)])).unwrap();
    let back = decode(&write_dng(&pending, &DngWriteOptions::default()).unwrap()).unwrap();
    assert_eq!(back.opcodes.list1, pending.opcodes.list1);
    assert_eq!(pending.normalized().unwrap().data, back.normalized().unwrap().data);
}

/// What a rewrite does with a list 1 the reader only partly ran before the table: the opcodes it ran are in the samples
/// and are not written again, every other one (unrecognised, `TrimBounds`, one past the cost budget) is still to run and
/// is written, in the file's order.
#[test]
fn a_rewrite_keeps_the_list_1_opcodes_the_reader_did_not_run_and_not_the_ones_it_did() {
    let mandatory = Opcode::Unknown { id: 0x7f01, params: vec![1, 2, 3], header: Default::default() };
    let optional = Opcode::Unknown { id: 0x7f02, params: vec![], header: OpcodeHeader::OPTIONAL };
    let trim = Opcode::TrimBounds { top: 1, left: 2, bottom: 6, right: 14, header: Default::default() };
    let list = vec![mandatory.clone(), add_counts(50.0), trim.clone(), optional.clone()];
    let left = vec![mandatory, trim, optional];
    let first = decode(&list1_dng(100, true, &list)).unwrap();
    assert!(matches!(&first.data, RawData::U16(v) if v.iter().all(|&s| s == 300)), "(100 + 50) * 2: the one applicable opcode ran");
    assert_eq!(first.opcodes.list1, list, "the list as the file has it, for the summary");
    assert_eq!(first.opcodes.pending_list1(), &left[..], "what is still to run: the opcodes that were not run, in order");

    let back = decode(&write_dng(&first, &DngWriteOptions::default()).unwrap()).unwrap();
    assert_eq!(back.data, first.data, "the samples already carry the opcode that ran");
    assert_eq!(back.opcodes.list1, left, "written: the opcodes that did not run, and not the one that did");
    assert!(!back.opcodes.list1_applied(), "there is no table left in the written file");
    assert_eq!(back.normalized().unwrap().data, first.normalized().unwrap().data);

    // a table with nothing to run: every opcode is still to run, as written
    let none_run = [left[0].clone(), left[2].clone()];
    let first = decode(&list1_dng(100, true, &none_run)).unwrap();
    assert!(!first.opcodes.list1_applied() && first.opcodes.pending_list1() == none_run);
    let back = decode(&write_dng(&first, &DngWriteOptions::default()).unwrap()).unwrap();
    assert_eq!(back.opcodes.list1, none_run);
}

/// The reader runs a list within its cost budget (32 passes over the picture); an opcode past it is not run, so it is
/// still to run and a rewrite keeps it. 32 full-image deltas fit, the 33rd does not: at, below and above the budget.
#[test]
fn a_list_1_opcode_past_the_cost_budget_is_kept_by_a_rewrite() {
    let one = add_counts(1.0);
    for (count, ran) in [(31usize, 31usize), (32, 32), (33, 32)] {
        let list = vec![one.clone(); count];
        let first = decode(&list1_dng(100, true, &list)).unwrap();
        let want = (100 + ran as u16) * 2;
        assert!(matches!(&first.data, RawData::U16(v) if v.iter().all(|&s| s == want)), "{count} deltas: {:?}", first.data);
        assert_eq!(first.opcodes.pending_list1().len(), count - ran, "{count} deltas");
        let back = decode(&write_dng(&first, &DngWriteOptions::default()).unwrap()).unwrap();
        assert_eq!(back.opcodes.list1.len(), count - ran, "{count} deltas: written what was not run");
    }
}

/// A rewrite of a file whose opcode lists were not read whole is refused: the opcodes the file declared and the reader did
/// not read (a list cut at the reader's cap, or a truncated one) have no bytes to write, so a copy would silently lose them.
/// The refusal is the typed `RawError::OpcodesUnread` with the count, from every compression that carries the lists; the
/// lossy one writes none (its picture has the opcodes that were read baked in) and is not refused. The file read back from a
/// rewrite of a whole list has nothing unread.
#[test]
fn a_rewrite_is_refused_when_the_reader_did_not_read_every_opcode() {
    let kept = Opcode::Unknown { id: 0x7f01, params: vec![9], header: OpcodeHeader::OPTIONAL };
    let mut blob = lcc_raw::opcodes::write_list(std::slice::from_ref(&kept));
    blob[..4].copy_from_slice(&5u32.to_be_bytes()); // declares five, holds one
    let first = decode(&list1_dng_with(100, None, Some(blob))).unwrap();
    assert_eq!((first.opcodes.list1.clone(), first.opcodes.unread), (vec![kept.clone()], 4));
    assert_eq!(first.opcodes.summary().unread, 4);
    for compression in [DngCompression::Uncompressed, DngCompression::Lj92 { tile: 16 }, DngCompression::Deflate { tile: 16, half: false }] {
        let e = write_dng(&first, &DngWriteOptions { compression, ..Default::default() }).unwrap_err();
        assert!(matches!(e, lcc_raw::RawError::OpcodesUnread { unread: 4 }), "{compression:?}: {e:?}");
        let said = e.to_string();
        assert!(said.contains("4 of its opcodes could not be read") && said.contains("original file is untouched"), "{said}");
    }
    // the list as the file has it, whole: written, and read back with nothing unread
    let mut whole = first.clone();
    whole.opcodes.unread = 0;
    let back = decode(&write_dng(&whole, &DngWriteOptions::default()).unwrap()).unwrap();
    assert_eq!((back.opcodes.list1, back.opcodes.unread), (vec![kept], 0));
}

/// With a table the list's result is rounded to a whole count before the table indexes it; without one it stays a float
/// into `normalized`. So a list leaving 100.6 counts reads as the count 101 through an identity table and as 100.6
/// without a table: the one place the table changes what a list does, and a count rounds to nearest (not down).
#[test]
fn a_list_1_result_is_rounded_to_a_count_before_a_table_and_stays_a_float_without_one() {
    let level = |img: &RawImage| img.normalized().unwrap().data[0] * 8190.0;
    let table = |f: fn(u16) -> u16| Some((0..4096u16).map(f).collect::<Vec<_>>());
    let list = |counts: f32| Some(lcc_raw::opcodes::write_list(&[add_counts(counts)]));
    let stored = |img: &RawImage| match &img.data {
        RawData::U16(v) => v[0],
        RawData::F32(_) => panic!("integer data expected"),
    };
    // 100.6 rounds up to 101 (doubled by the table), 100.4 rounds down to 100 (a floor would give 100 for both)
    assert_eq!(stored(&decode(&list1_dng_with(100, table(|i| 2 * i), list(0.6))).unwrap()), 202);
    assert_eq!(stored(&decode(&list1_dng_with(100, table(|i| 2 * i), list(0.4))).unwrap()), 200);
    // the same list in front of an identity table and in front of none
    let identity = decode(&list1_dng_with(100, table(|i| i), list(0.6))).unwrap();
    let plain = decode(&list1_dng_with(100, None, list(0.6))).unwrap();
    assert_eq!(stored(&identity), 101);
    assert!((level(&identity) - 101.0).abs() < 0.05, "{}", level(&identity));
    assert!((level(&plain) - 100.6).abs() < 0.05, "{}", level(&plain));
}

/// A float DNG's list 1 runs at the float scale, 1.0 = white: a delta of 0.1 adds 0.1 to a sample of 0.5, a polynomial
/// is evaluated at the sample itself. (It ran at 65535 for every sample type, so a delta of 0.1 added 6553.5.)
#[test]
fn opcode_list_1_on_float_samples_is_at_the_float_scale() {
    let (w, h) = (32usize, 24usize);
    let area = Area { top: 0, left: 0, bottom: h as u32, right: w as u32, plane: 0, planes: 1, row_pitch: 1, col_pitch: 1 };
    let delta = Opcode::DeltaPerRow { area, deltas: vec![0.1; h], header: Default::default() };
    let square = Opcode::MapPolynomial { area, coefficients: vec![0.0, 0.0, 1.0], header: Default::default() };
    for compression in [DngCompression::Uncompressed, DngCompression::Deflate { tile: 16, half: false }] {
        for (list, want) in [(vec![delta.clone()], 0.6f32), (vec![square.clone()], 0.25), (vec![delta.clone(), square.clone()], 0.36)] {
            let mut raw = synthetic(w, h, Some(Cfa::bayer("RGGB").unwrap()), 1);
            raw.data = RawData::F32(vec![0.5; w * h]);
            raw.black = BlackLevel::uniform(0.0);
            raw.white = vec![1.0];
            raw.opcodes.list1 = list.clone();
            let back = decode(&write_dng(&raw, &DngWriteOptions { compression, ..Default::default() }).unwrap()).unwrap();
            assert_eq!(back.opcodes.list1, list, "the list is read back");
            assert!(matches!(back.data, RawData::F32(_)) && !back.opcodes.list1_applied());
            let n = back.normalized().unwrap();
            assert!(n.data.iter().all(|v| (v - want).abs() < 1e-5), "{list:?}: {} vs {want}", n.data[0]);
        }
    }
}

/// Integer samples are held at their stored counts and list 1 runs at 65535 whatever the bit depth, so on a 12-bit file
/// (white 8190 here) a delta of 0.01 adds 0.01 * 65535 = 655 counts, not 1 % of the white level. The specification
/// (DNG 1.7.1.0 chapter 7) clips a list-1 result to 0 to 65535 up to 16 bits and does not scale by white level; the unit
/// of a FLOAT delta on those counts is not stated there, `65535 = 1.0` is this crate's reading (`RawData::opcode_scale`).
#[test]
fn opcode_list_1_on_integer_samples_below_16_bits_is_at_the_65535_scale() {
    let area = Area { top: 0, left: 0, bottom: 8, right: 16, plane: 0, planes: 1, row_pitch: 1, col_pitch: 1 };
    let delta = [Opcode::DeltaPerRow { area, deltas: vec![0.01; 8], header: Default::default() }];
    let img = decode(&list1_dng(100, false, &delta)).unwrap();
    assert_eq!(img.data.opcode_scale(), 65535.0);
    let n = img.normalized().unwrap();
    let counts = n.data[0] * 8190.0;
    assert!((counts - (100.0 + 0.01 * 65535.0)).abs() < 0.05, "{counts}");
    // the same list in front of a table is read at the same scale on the stored count
    let mapped = decode(&list1_dng(100, true, &delta)).unwrap();
    assert!(matches!(&mapped.data, RawData::U16(v) if v.iter().all(|&s| s == 2 * 755)), "{:?}", mapped.data);
}

/// Real OpcodeList1 operations through `decode` and `normalized()` on integer samples (list 1 at the 65535 scale): each
/// one gives the result in stored counts, with no table in the way.
#[test]
fn opcode_list_1_operations_give_their_result_in_stored_counts() {
    let (w, h) = (16usize, 8usize);
    let area = Area { top: 0, left: 0, bottom: h as u32, right: w as u32, plane: 0, planes: 1, row_pitch: 1, col_pitch: 1 };
    // the sample counts of the picture: stored 100, white 8190, black 0
    let counts = |list: Vec<Opcode>, stored: u16| -> Vec<f32> {
        let img = decode(&list1_dng(stored, false, &list)).unwrap();
        assert_eq!(img.opcodes.pending_list1(), &list[..], "read back as written");
        img.normalized().unwrap().data.iter().map(|v| v * 8190.0).collect()
    };
    let close = |got: f32, want: f32, what: &str| assert!((got - want).abs() <= 0.02 + want.abs() * 1e-4, "{what}: {got} vs {want}");

    // MapTable: the stored count indexes the table (entry i is 2 i), the entry is the new count
    let table: Vec<u16> = (0..4096u16).map(|i| 2 * i).collect();
    for (x, v) in counts(vec![Opcode::MapTable { area, table, header: Default::default() }], 100).into_iter().enumerate() {
        close(v, 200.0, &format!("MapTable at {x}"));
    }
    // MapPolynomial: evaluated at count / 65535, the result times 65535 (y = x^2 on a stored 4000)
    let t = 4000.0f64 / 65535.0;
    let want = (t * t * 65535.0) as f32;
    for v in counts(vec![Opcode::MapPolynomial { area, coefficients: vec![0.0, 0.0, 1.0], header: Default::default() }], 4000) {
        close(v, want, "MapPolynomial");
    }
    // DeltaPerRow and DeltaPerColumn: d adds d * 65535 counts (row y adds y counts, column x adds 2 x)
    let rows: Vec<f32> = (0..h).map(|y| y as f32 / 65535.0).collect();
    let cols: Vec<f32> = (0..w).map(|x| 2.0 * x as f32 / 65535.0).collect();
    let by_row = counts(vec![Opcode::DeltaPerRow { area, deltas: rows, header: Default::default() }], 100);
    let by_col = counts(vec![Opcode::DeltaPerColumn { area, deltas: cols, header: Default::default() }], 100);
    for i in 0..w * h {
        let (x, y) = (i % w, i / w);
        close(by_row[i], 100.0 + y as f32, &format!("DeltaPerRow at {x},{y}"));
        close(by_col[i], 100.0 + 2.0 * x as f32, &format!("DeltaPerColumn at {x},{y}"));
    }
    // ScalePerRow, ScalePerColumn and GainMap multiply: no scale in them
    let row_scales: Vec<f32> = (0..h).map(|y| 1.0 + 0.5 * y as f32).collect();
    let col_scales: Vec<f32> = (0..w).map(|x| 1.0 + 0.25 * x as f32).collect();
    let by_row = counts(vec![Opcode::ScalePerRow { area, scales: row_scales, header: Default::default() }], 100);
    let by_col = counts(vec![Opcode::ScalePerColumn { area, scales: col_scales, header: Default::default() }], 100);
    for i in 0..w * h {
        let (x, y) = (i % w, i / w);
        close(by_row[i], 100.0 * (1.0 + 0.5 * y as f32), &format!("ScalePerRow at {x},{y}"));
        close(by_col[i], 100.0 * (1.0 + 0.25 * x as f32), &format!("ScalePerColumn at {x},{y}"));
    }
    let gain = Opcode::GainMap {
        area,
        points_v: 1,
        points_h: 1,
        spacing: [1.0, 1.0],
        origin: [0.0, 0.0],
        map_planes: 1,
        gains: vec![1.5],
        header: Default::default(),
    };
    for v in counts(vec![gain], 100) {
        close(v, 150.0, "GainMap");
    }
}

#[test]
fn opcodes_are_parsed_and_applied() {
    let mut raw = synthetic(32, 24, Some(Cfa::bayer("RGGB").unwrap()), 1);
    let area = Area { top: 0, left: 0, bottom: 24, right: 32, plane: 0, planes: 1, row_pitch: 1, col_pitch: 1 };
    raw.opcodes.list2 = vec![Opcode::ScalePerRow { area, scales: vec![2.0; 24], header: Default::default() }];
    raw.opcodes.list3 = vec![
        Opcode::FixVignetteRadial { k: [0.0; 5], center: [0.5, 0.5], header: Default::default() },
        Opcode::Unknown { id: 99, params: vec![], header: OpcodeHeader::OPTIONAL },
    ];
    let bytes = write_dng(&raw, &DngWriteOptions::default()).unwrap();
    let back = decode(&bytes).unwrap();
    assert_eq!(back.opcodes, raw.opcodes);
    let plain = {
        let mut r = raw.clone();
        r.opcodes = Default::default();
        r.normalized().unwrap()
    };
    let scaled = back.normalized().unwrap();
    for (a, b) in plain.data.iter().zip(&scaled.data) {
        assert!((b - 2.0 * a).abs() < 1e-5);
    }
}

/// One well-formed opcode of every id (and one this reader has no variant for), each with the header words of `header(id)`.
fn one_of_every_kind(header: impl Fn(u32) -> OpcodeHeader) -> Vec<Opcode> {
    use lcc_raw::opcodes::{WR2_LEN, id};
    let area = Area { top: 0, left: 0, bottom: 24, right: 32, plane: 0, planes: 1, row_pitch: 1, col_pitch: 1 };
    let mut set = [0.0; WR2_LEN];
    set[..3].copy_from_slice(&[1.0, 0.05, -0.2]);
    (set[17], set[18]) = (0.0, 1.0);
    let ops = vec![
        Opcode::WarpRectilinear { planes: vec![[1.0, 0.01, 0.0, 0.0, 0.0, 0.0]], center: [0.5, 0.5], header: Default::default() },
        Opcode::WarpFisheye { planes: vec![[1.0, 0.1, 0.0, 0.0]], center: [0.5, 0.5], header: Default::default() },
        Opcode::FixVignetteRadial { k: [0.1, 0.0, 0.0, 0.0, 0.0], center: [0.5, 0.5], header: Default::default() },
        Opcode::FixBadPixelsConstant { constant: 0, bayer_phase: 1, header: Default::default() },
        Opcode::FixBadPixelsList { bayer_phase: 0, points: vec![(3, 4)], rects: vec![[1, 1, 2, 2]], header: Default::default() },
        Opcode::TrimBounds { top: 1, left: 1, bottom: 9, right: 9, header: Default::default() },
        Opcode::MapTable { area, table: vec![0, 100, 65535], header: Default::default() },
        Opcode::MapPolynomial { area, coefficients: vec![0.0, 1.0], header: Default::default() },
        Opcode::GainMap {
            area,
            points_v: 1,
            points_h: 1,
            spacing: [1.0, 1.0],
            origin: [0.0, 0.0],
            map_planes: 1,
            gains: vec![1.5],
            header: Default::default(),
        },
        Opcode::DeltaPerRow { area, deltas: vec![0.1; 24], header: Default::default() },
        Opcode::DeltaPerColumn { area, deltas: vec![0.1; 32], header: Default::default() },
        Opcode::ScalePerRow { area, scales: vec![1.1; 24], header: Default::default() },
        Opcode::ScalePerColumn { area, scales: vec![1.1; 32], header: Default::default() },
        Opcode::WarpRectilinear2 { planes: vec![set], center: [0.5, 0.5], reciprocal: false, header: Default::default() },
        Opcode::Unknown { id: 0x7001, params: vec![1, 2, 3], header: Default::default() },
    ];
    assert_eq!(ops.iter().map(Opcode::id).filter(|&i| id::is_known(i)).count(), 14, "every known id once");
    ops.into_iter().map(|op| op.clone().with_header(header(op.id()))).collect()
}

/// What a rewrite carries of an opcode's header, end to end (`write_dng` then `decode`, every storage the writer has): every
/// kind of opcode in each of the three lists keeps its flag bits (the optional bit, the preview bit, bits this reader knows
/// nothing of) and its version word (the version of its id, an earlier or a later one than 1.7 included), so an optional
/// opcode is not rewritten as a required one nor a newer specification's opcode as a 1.3 one. A required opcode of a version
/// the reader cannot open (past 1.7) still leaves a file the app opens.
#[test]
fn a_rewritten_dng_keeps_the_header_of_every_opcode() {
    const FLAGS: [u32; 6] = [0, 1, 2, 3, 0x8000_0000, 0xffff_fffd];
    const VERSIONS: [u32; 6] = [0x0103_0000, 0x0106_0000, 0x0107_0000, 0x0108_0000, 0x0200_0000, 0x0103_0001];
    let compressions = [DngCompression::Uncompressed, DngCompression::Lj92 { tile: 16 }, DngCompression::Deflate { tile: 16, half: false }];
    for compression in compressions {
        // (every flag/version pair meets every kind: the pairs are dealt out by position, and the lists are rotated)
        let header = |k: usize| move |op_id: u32| OpcodeHeader::read(op_id, VERSIONS[(op_id as usize + k) % 6], FLAGS[(op_id as usize / 2 + k) % 6]);
        let mut raw = synthetic(32, 24, Some(Cfa::bayer("RGGB").unwrap()), 1);
        raw.opcodes.list1 = one_of_every_kind(header(0));
        raw.opcodes.list2 = one_of_every_kind(header(1));
        raw.opcodes.list3 = one_of_every_kind(header(2));
        assert!(raw.opcodes.list3.iter().any(|op| !op.is_optional()) && raw.opcodes.list3.iter().any(Opcode::is_optional));
        let bytes = write_dng(&raw, &DngWriteOptions { compression, ..Default::default() }).unwrap_or_else(|e| panic!("{compression:?}: {e}"));
        let back = decode(&bytes).unwrap_or_else(|e| panic!("{compression:?}: the app opens what it wrote: {e}"));
        assert_eq!(back.opcodes.unread, 0, "{compression:?}");
        for (n, (written, read)) in
            [(&raw.opcodes.list1, &back.opcodes.list1), (&raw.opcodes.list2, &back.opcodes.list2), (&raw.opcodes.list3, &back.opcodes.list3)]
                .into_iter()
                .enumerate()
        {
            assert_eq!(written.len(), read.len(), "{compression:?}: list {}", n + 1);
            for (w, r) in written.iter().zip(read) {
                assert_eq!(w, r, "{compression:?}: list {}, opcode {}", n + 1, w.id());
                assert_eq!((w.version_word(), w.header().flags()), (r.version_word(), r.header().flags()));
            }
        }
        // and writing what was read gives the same lists again (a rewrite of a rewrite)
        let again = decode(&write_dng(&back, &DngWriteOptions { compression, ..Default::default() }).unwrap()).unwrap();
        assert_eq!(again.opcodes.list3, raw.opcodes.list3, "{compression:?}: second rewrite");
    }
}

/// A lens correction re-expressed for a crop (as a merge does for the default crop it keeps) is what a reader gets back
/// from the written DNG, and is applied: a `WarpRectilinear2` whose valid radii end at 1 came back as an unknown opcode
/// when the crop did not keep the image's farthest corner, and the merged DNG lost its correction without a word.
#[test]
fn a_cropped_lens_correction_comes_back_from_the_dng_and_is_applied() {
    let mut raw = synthetic(64, 48, Some(Cfa::bayer("RGGB").unwrap()), 1);
    let (aw, ah) = (raw.active_area.width, raw.active_area.height);
    let crop = Rect::new(3, 2, aw - 9, ah - 7);
    let mut set = [0.0; lcc_raw::opcodes::WR2_LEN];
    set[..3].copy_from_slice(&[1.0, 0.05, -0.2]);
    (set[17], set[18]) = (0.0, 1.0);
    let wr2 = |reciprocal| Opcode::WarpRectilinear2 { planes: vec![set; 3], center: [0.5, 0.5], reciprocal, header: Default::default() };
    let sources = [
        Opcode::WarpRectilinear { planes: vec![[1.0, -0.3, 0.1, 0.0, 0.0, 0.0]], center: [0.5, 0.5], header: Default::default() },
        wr2(false),
        wr2(true),
        Opcode::FixVignetteRadial { k: [0.4, -0.1, 0.0, 0.0, 0.0], center: [0.5, 0.5], header: Default::default() },
    ];
    let plain = {
        let mut r = raw.clone();
        r.opcodes = OpcodeLists::default();
        r.develop(Method::Bilinear).unwrap()
    };
    for source in sources {
        let cropped = source.cropped(aw, ah, crop).unwrap();
        raw.opcodes.list3 = vec![cropped.clone()];
        let back = decode(&write_dng(&raw, &DngWriteOptions::default()).unwrap()).unwrap();
        assert_eq!(back.opcodes.list3, vec![cropped], "{source:?}");
        assert!(back.opcodes.list3[0].is_lens_correction() && back.opcodes.list3[0].is_applied());
        let developed = back.develop(Method::Bilinear).unwrap();
        assert_ne!(developed.data, plain.data, "{source:?}: the correction was not applied");
    }
}

/// Non-finite and absurd numbers in opcode lists of all three kinds (as a hostile or broken writer could put them)
/// read as refused opcodes and change nothing: no NaN reaches `normalized` or the developed picture. A list the reader
/// accepts at the largest allowed values still gives a finite picture.
#[test]
fn hostile_numbers_in_opcode_lists_never_reach_the_picture() {
    let mut raw = synthetic(32, 24, Some(Cfa::bayer("RGGB").unwrap()), 1);
    let area = Area { top: 0, left: 0, bottom: 24, right: 32, plane: 0, planes: 3, row_pitch: 1, col_pitch: 1 };
    let nan_gain = Opcode::GainMap {
        area,
        points_v: 2,
        points_h: 2,
        spacing: [1.0, 1.0],
        origin: [0.0, 0.0],
        map_planes: 1,
        gains: vec![1.0, f32::NAN, 1.0, 1.0],
        header: Default::default(),
    };
    let plain = {
        let mut r = raw.clone();
        r.opcodes = OpcodeLists::default();
        (r.normalized().unwrap(), r.develop(Method::Ppg).unwrap())
    };
    raw.opcodes.list1 = vec![Opcode::DeltaPerRow { area, deltas: vec![f32::NAN; 24], header: Default::default() }];
    raw.opcodes.list2 = vec![nan_gain.clone(), Opcode::ScalePerColumn { area, scales: vec![f32::INFINITY; 32], header: Default::default() }];
    raw.opcodes.list3 = vec![
        nan_gain,
        Opcode::FixVignetteRadial { k: [1.0; 5], center: [1e308, 0.5], header: Default::default() },
        Opcode::WarpRectilinear { planes: vec![[1.7e308, 1.7e308, 0.0, 0.0, 0.0, 0.0]], center: [0.5, 0.5], header: Default::default() },
    ];
    let back = decode(&write_dng(&raw, &DngWriteOptions::default()).unwrap()).unwrap();
    for list in [&back.opcodes.list1, &back.opcodes.list2, &back.opcodes.list3] {
        assert!(list.iter().all(|op| matches!(op, Opcode::Unknown { .. }) && !op.is_applied()), "{list:?}");
    }
    let (n, rgb) = (back.normalized().unwrap(), back.develop(Method::Ppg).unwrap());
    assert!(n.data.iter().all(|v| v.is_finite()) && rgb.data.iter().all(|p| p.iter().all(|v| v.is_finite())));
    assert_eq!(n.data, plain.0.data, "a refused opcode changes nothing");
    assert_eq!(rgb.data, plain.1.data);

    // accepted, at the limits: many of them multiply, and the result is still finite
    let vignette = Opcode::FixVignetteRadial { k: [1e9; 5], center: [4.0, -4.0], header: Default::default() };
    let gain = Opcode::GainMap {
        area,
        points_v: 1,
        points_h: 1,
        spacing: [1.0, 1.0],
        origin: [0.0, 0.0],
        map_planes: 1,
        gains: vec![1.0e6],
        header: Default::default(),
    };
    raw.opcodes = OpcodeLists { list2: vec![gain.clone(); 12], list3: vec![vignette; 8], ..Default::default() };
    let back = decode(&write_dng(&raw, &DngWriteOptions::default()).unwrap()).unwrap();
    assert!(back.opcodes.list2.iter().chain(&back.opcodes.list3).all(|op| op.is_applied()), "the extremes are accepted");
    let rgb = back.develop(Method::Ppg).unwrap();
    assert!(back.normalized().unwrap().data.iter().all(|v| v.is_finite()));
    assert!(rgb.data.iter().all(|p| p.iter().all(|v| v.is_finite())));
}

/// The opcodes a DNG carries that the picture does not show are reported by the file's opcode summary, by what each is:
/// before, a `WarpFisheye`, a `TrimBounds`, an opcode of a newer specification that a faithful reading needs, and a
/// known opcode with refused numbers were all skipped without a trace.
#[test]
fn opcodes_in_the_file_but_not_in_the_picture_are_reported() {
    let mut raw = synthetic(32, 24, Some(Cfa::bayer("RGGB").unwrap()), 1);
    let area = Area { top: 0, left: 0, bottom: 24, right: 32, plane: 0, planes: 1, row_pitch: 1, col_pitch: 1 };
    let bad_gain = Opcode::GainMap {
        area,
        points_v: 1,
        points_h: 1,
        spacing: [1.0, 1.0],
        origin: [0.0, 0.0],
        map_planes: 1,
        gains: vec![f32::NAN],
        header: Default::default(),
    };
    raw.opcodes.list2 = vec![Opcode::ScalePerRow { area, scales: vec![1.0; 24], header: Default::default() }, bad_gain];
    raw.opcodes.list3 = vec![
        Opcode::WarpFisheye { planes: vec![[1.0, 0.0, 0.0, 0.0]], center: [0.5, 0.5], header: Default::default() },
        Opcode::TrimBounds { top: 1, left: 1, bottom: 20, right: 20, header: Default::default() },
        Opcode::Unknown { id: 0x4242, params: vec![1, 2, 3], header: Default::default() },
        Opcode::Unknown { id: 0x4243, params: vec![], header: OpcodeHeader::OPTIONAL },
        Opcode::FixVignetteRadial { k: [0.0; 5], center: [0.5, 0.5], header: Default::default() },
    ];
    let bytes = write_dng(&raw, &DngWriteOptions::default()).unwrap();
    let back = decode(&bytes).unwrap();
    // (the summary is there for the full decode and for the description of a file without its samples alike)
    let s = back.opcodes.summary();
    assert_eq!(s, lcc_raw::probe_info(&bytes).unwrap().opcodes.summary());
    assert_eq!((s.applied, s.not_implemented, s.unrecognised_mandatory, s.unrecognised_optional, s.malformed_mandatory), (2, 2, 1, 1, 1), "{s:?}");
    assert_eq!((s.malformed_optional, s.skipped_by_rule, s.unread), (0, 0, 0));
    assert_eq!((s.mandatory_left_out(), s.left_out()), (2, 5));
    // the opcodes that were not understood come back byte for byte
    assert_eq!(back.opcodes.list3[2], raw.opcodes.list3[2]);
    assert_eq!(back.opcodes.list3[3], raw.opcodes.list3[3]);
}

#[test]
fn preview_and_probe() {
    let raw = synthetic(16, 16, Some(Cfa::bayer("RGGB").unwrap()), 1);
    let bytes = write_dng(&raw, &DngWriteOptions::default()).unwrap();
    // the raw tiles are lossless JPEG: never offered as a preview
    assert!(embedded_preview(&bytes).is_none());
    assert_eq!(probe(&bytes), Some(RawFormat::Dng));
}

#[test]
fn colour_transform_from_decoded_dng() {
    let raw = decode(&write_dng(&synthetic(16, 16, Some(Cfa::bayer("RGGB").unwrap()), 1), &DngWriteOptions::default()).unwrap()).unwrap();
    let xy = lcc_raw::color::as_shot_white_xy(&raw);
    let t = lcc_raw::color::camera_transform(&raw, xy);
    assert!(!t.matrix_is_fallback);
    // as-shot neutral (0.5, 1, 0.7) → multipliers (2, 1, 1/0.7) up to normalisation
    assert!((t.wb[0] / t.wb[1] - 2.0).abs() < 1e-3, "{:?}", t.wb);
    assert!((t.wb[2] / t.wb[1] - 1.0 / 0.7).abs() < 1e-3);
    assert!((t.baseline_exposure - 0.35).abs() < 1e-6);
    let (m, _) = lcc_raw::color::camera_to_rec2020(&raw, D65);
    let o = m.apply([1.0; 3]);
    assert!(o.iter().all(|v| (v - 1.0).abs() < 1e-9));
}

/// Issue #212: a NEF converted to DNG came out dark and green. NEF white balance is vendor multipliers
/// (no colour matrix, no `AsShotNeutral`); the DNG must carry them as its as-shot neutral.
#[test]
fn vendor_white_balance_survives_dng_conversion() {
    let mut raw = synthetic(16, 16, Some(Cfa::bayer("RGGB").unwrap()), 1);
    raw.color = ColorData::default();
    raw.wb_multipliers = Some([2.25, 1.0, 1.7421875]);
    let before = lcc_raw::color::camera_transform(&raw, lcc_raw::color::as_shot_white_xy(&raw));
    let back = decode(&write_dng(&raw, &DngWriteOptions::default()).unwrap()).unwrap();
    let after = lcc_raw::color::camera_transform(&back, lcc_raw::color::as_shot_white_xy(&back));
    for c in 0..3 {
        assert!((before.wb[c] - after.wb[c]).abs() < 1e-3, "{:?} vs {:?}", before.wb, after.wb);
    }
    assert!((after.wb[0] - 2.25).abs() < 1e-3 && (after.wb[2] - 1.7421875).abs() < 1e-3, "{:?}", after.wb);
}

#[test]
fn rejects_unsupported_and_broken() {
    let (w, h) = (8, 8);
    let mut raw = base_ifd(w, h, 8, 1, true);
    raw.set(t::COMPRESSION, Value::Short(vec![compression::LOSSY_JPEG]));
    raw.set_image(ImageData::Strips { rows_per_strip: 8, strips: vec![vec![0; 10]] });
    // lossy JPEG DNGs decode now; a strip that isn't a JPEG is reported as corrupt
    assert!(matches!(decode(&dng(raw, ByteOrder::Little)), Err(lcc_raw::RawError::Corrupt(_))));
    let mut raw = base_ifd(w, h, 16, 1, true);
    raw.set(t::CFA_PATTERN_EP, Value::Byte(vec![0, 1, 3, 1]));
    raw.set(t::COMPRESSION, Value::Short(vec![1]));
    raw.set_image(ImageData::Strips { rows_per_strip: 8, strips: vec![vec![0; 128]] });
    assert!(decode(&dng(raw, ByteOrder::Little)).is_err());
}

/// A Lightroom-style DNG: profile look tags in IFD 0, LinearRaw data in a SubIFD (issue #138).
fn profile_dng(order: ByteOrder, extra: impl FnOnce(&mut IfdBuilder)) -> Vec<u8> {
    let (w, h) = (8, 6);
    let px = pattern(w, h, 3, 16);
    let mut raw = base_ifd(w, h, 16, 3, false);
    raw.set(t::COMPRESSION, Value::Short(vec![1]));
    raw.set_image(ImageData::Strips { rows_per_strip: h as u32, strips: vec![u16_bytes(&px, order)] });
    dng_with(raw, order, extra)
}

fn hsv_floats(h: usize, s: usize, v: usize, f: impl Fn(usize, usize, usize) -> [f32; 3]) -> Vec<f32> {
    (0..v).flat_map(|vi| (0..h).flat_map(move |hi| (0..s).map(move |si| (vi, hi, si)))).flat_map(|(vi, hi, si)| f(vi, hi, si)).collect()
}

#[test]
fn profile_look_tags_are_read_from_ifd0() {
    for order in [ByteOrder::Little, ByteOrder::Big] {
        let bytes = profile_dng(order, |ifd0| {
            ifd0.set(t::PROFILE_HUE_SAT_MAP_DIMS, Value::Long(vec![6, 3, 1]));
            ifd0.set(t::PROFILE_HUE_SAT_MAP_DATA_1, Value::Float(hsv_floats(6, 3, 1, |_, h, s| [h as f32, 1.0 + s as f32 * 0.1, 1.0])));
            ifd0.set(t::PROFILE_HUE_SAT_MAP_DATA_2, Value::Float(hsv_floats(6, 3, 1, |_, _, _| [0.0, 1.0, 1.0])));
            ifd0.set(t::PROFILE_LOOK_TABLE_DIMS, Value::Long(vec![4, 2, 3]));
            ifd0.set(t::PROFILE_LOOK_TABLE_DATA, Value::Float(hsv_floats(4, 2, 3, |v, _, _| [0.0, 1.0, 1.0 - v as f32 * 0.05])));
            ifd0.set(t::PROFILE_LOOK_TABLE_ENCODING, Value::Long(vec![1]));
            ifd0.set(t::PROFILE_TONE_CURVE, Value::Float(vec![0.0, 0.0, 0.25, 0.15, 0.5, 0.55, 1.0, 1.0]));
        });
        let img = decode(&bytes).unwrap();
        assert_eq!(img.cpp, 3);
        let p = &img.color.profile;
        let hsm = p.hue_sat_map[0].as_ref().unwrap();
        assert_eq!((hsm.hue_divisions, hsm.sat_divisions, hsm.val_divisions), (6, 3, 1));
        // value-major, hue-middle, saturation-minor: entry (h = 2, s = 1) is at 2·3 + 1
        assert_eq!(hsm.data[7], [2.0, 1.1, 1.0]);
        assert!(p.hue_sat_map[1].is_some());
        let look = p.look_table.as_ref().unwrap();
        assert_eq!((look.hue_divisions, look.sat_divisions, look.val_divisions, look.srgb_value), (4, 2, 3, true));
        assert_eq!(look.data[2 * 4 * 2], [0.0, 1.0, 0.9]);
        assert_eq!(p.tone_curve.as_ref().unwrap().points.len(), 4);
        // the header-only probe sees the same profile
        assert_eq!(lcc_raw::probe_info(&bytes).unwrap().color.profile, *p);
        // our DNG writer keeps the look with the data (conversions, smart previews)
        let again = decode(&write_dng(&img, &DngWriteOptions::default()).unwrap()).unwrap();
        assert_eq!(again.color.profile, *p);
    }
}

/// The kept tags (noise profile, green split, default user crop, render hints) are read where a DNG puts them: in IFD 0
/// (Adobe's layout, the raw in a SubIFD) or in the raw directory, which wins when both have one; the header-only probe sees
/// the same; and a DNG export writes them back.
#[test]
fn the_noise_profile_and_other_kept_tags_are_read_from_ifd0_or_the_raw_directory() {
    for order in [ByteOrder::Little, ByteOrder::Big] {
        let from_ifd0 = profile_dng(order, |ifd0| {
            ifd0.set(t::NOISE_PROFILE, Value::Double(vec![1e-3, 2e-5]));
            ifd0.set(t::BAYER_GREEN_SPLIT, Value::Long(vec![7]));
            ifd0.set(t::DEFAULT_USER_CROP, Value::Rational(vec![(0, 1), (0, 1), (1, 1), (1, 1)]));
        });
        let img = decode(&from_ifd0).unwrap();
        let tags: Vec<u16> = img.color.passthrough.iter().map(|(tag, _)| *tag).collect();
        assert_eq!(tags, [t::BAYER_GREEN_SPLIT, t::NOISE_PROFILE, t::DEFAULT_USER_CROP], "{order:?}: in tag order");
        assert_eq!(img.color.passthrough[1].1, Value::Double(vec![1e-3, 2e-5]));
        assert_eq!(lcc_raw::probe_info(&from_ifd0).unwrap().color.passthrough, img.color.passthrough, "the probe");
        let again = decode(&write_dng(&img, &DngWriteOptions { order, ..Default::default() }).unwrap()).unwrap();
        assert_eq!(again.color.passthrough, img.color.passthrough, "{order:?}: written back");
        // the raw directory's own tag wins over IFD 0's
        let (w, h) = (8, 6);
        let mut raw = base_ifd(w, h, 16, 3, false);
        raw.set(t::COMPRESSION, Value::Short(vec![1]));
        raw.set_image(ImageData::Strips { rows_per_strip: h as u32, strips: vec![u16_bytes(&pattern(w, h, 3, 16), order)] });
        raw.set(t::NOISE_PROFILE, Value::Double(vec![5e-3, 6e-5]));
        let both = dng_with(raw, order, |ifd0| {
            ifd0.set(t::NOISE_PROFILE, Value::Double(vec![1e-3, 2e-5]));
        });
        assert_eq!(decode(&both).unwrap().color.passthrough, [(t::NOISE_PROFILE, Value::Double(vec![5e-3, 6e-5]))], "{order:?}");
    }
    // a file with none of them has none
    assert!(decode(&profile_dng(ByteOrder::Little, |_| {})).unwrap().color.passthrough.is_empty());
}

/// Lossless JPEG XL codestream of `px` (`w × h × cpp` interleaved), 16-bit unless `eight`.
fn jxl_encode(px: &[u16], w: usize, h: usize, cpp: usize, eight: bool) -> Vec<u8> {
    use zune_core::bit_depth::BitDepth;
    use zune_core::colorspace::ColorSpace;
    use zune_core::options::EncoderOptions;
    let cs = if cpp == 1 { ColorSpace::Luma } else { ColorSpace::RGB };
    let (bytes, depth): (Vec<u8>, _) = if eight {
        (px.iter().map(|&v| v as u8).collect(), BitDepth::Eight)
    } else {
        (px.iter().flat_map(|v| v.to_ne_bytes()).collect(), BitDepth::Sixteen)
    };
    let mut out = Vec::new();
    zune_jpegxl::JxlSimpleEncoder::new(&bytes, EncoderOptions::new(w, h, cs, depth)).encode(&mut out).unwrap();
    out
}

/// A bare codestream wrapped in the ISO-BMFF container (signature, `ftyp`, `jxlc`).
fn jxl_container(cs: &[u8]) -> Vec<u8> {
    let mut b = vec![0, 0, 0, 0x0c, b'J', b'X', b'L', b' ', 0x0d, 0x0a, 0x87, 0x0a, 0, 0, 0, 0x14];
    b.extend_from_slice(b"ftypjxl \0\0\0\0jxl ");
    b.extend_from_slice(&((cs.len() + 8) as u32).to_be_bytes());
    b.extend_from_slice(b"jxlc");
    b.extend_from_slice(cs);
    b
}

/// A tiled JPEG XL raw IFD of `px`. Edge tiles alternate between being coded at their in-image size
/// and padded to the nominal tile size (with junk the decoder must drop); tiles alternate between bare
/// codestreams and containers.
fn jxl_tiled(px: &[u16], w: usize, h: usize, cpp: usize, bits: u16, cfa: bool, tile: (usize, usize)) -> IfdBuilder {
    let (tw, th) = tile;
    let mut tiles = Vec::new();
    for ty in 0..h.div_ceil(th) {
        for tx in 0..w.div_ceil(tw) {
            let i = tiles.len();
            let (vw, vh) = (tw.min(w - tx * tw), th.min(h - ty * th));
            let (cw, ch) = if i % 2 == 0 { (tw, th) } else { (vw, vh) };
            let mut t = vec![bits.min(8) * 7; cw * ch * cpp];
            for y in 0..vh {
                for x in 0..vw {
                    for s in 0..cpp {
                        t[(y * cw + x) * cpp + s] = px[((ty * th + y) * w + tx * tw + x) * cpp + s];
                    }
                }
            }
            let cs = jxl_encode(&t, cw, ch, cpp, bits == 8);
            tiles.push(if i % 3 == 1 { jxl_container(&cs) } else { cs });
        }
    }
    let mut raw = base_ifd(w, h, bits, cpp, cfa);
    raw.set(t::COMPRESSION, Value::Short(vec![compression::JPEG_XL]));
    raw.set_image(ImageData::Tiles { tile_width: tw as u32, tile_height: th as u32, tiles });
    raw
}

#[test]
fn jpeg_xl_tiles_decode_bit_exactly() {
    let (w, h) = (37, 29);
    // LinearRaw 3 × 16-bit, the full code range
    let px = pattern(w, h, 3, 16);
    let bytes = dng(jxl_tiled(&px, w, h, 3, 16, false, (16, 16)), ByteOrder::Big);
    let img = decode(&bytes).unwrap();
    assert_eq!((img.width, img.height, img.cpp), (w, h, 3));
    assert_eq!(img.data, RawData::U16(px));
    assert_eq!(lcc_raw::probe_info(&bytes).unwrap(), img.info());
    // CFA 1 × 8/12/14-bit
    for bits in [8u32, 12, 14] {
        let px = pattern(w, h, 1, bits);
        let img = decode(&dng(jxl_tiled(&px, w, h, 1, bits as u16, true, (16, 8)), ByteOrder::Little)).unwrap();
        assert_eq!(img.data, RawData::U16(px), "{bits} bits");
        assert_eq!(img.white, vec![((1u32 << bits) - 1) as f32]);
        assert_eq!(img.cfa.unwrap().name(), "GRBG");
    }
    // strips: a single JPEG XL strip per 8 rows (the last one shorter)
    let px = pattern(w, h, 1, 12);
    let strips = px.chunks(w * 8).map(|c| jxl_encode(c, w, c.len() / w, 1, false)).collect();
    let mut raw = base_ifd(w, h, 12, 1, true);
    raw.set(t::COMPRESSION, Value::Short(vec![compression::JPEG_XL]));
    raw.set_image(ImageData::Strips { rows_per_strip: 8, strips });
    assert_eq!(decode(&dng(raw, ByteOrder::Big)).unwrap().data, RawData::U16(px));
}

#[test]
fn malformed_jpeg_xl_tiles_are_errors() {
    use lcc_raw::RawError;
    let (w, h) = (16, 16);
    let px = pattern(w, h, 1, 12);
    let good = jxl_encode(&px, w, h, 1, false);
    let one = |tile: Vec<u8>, cpp: usize| {
        let mut raw = base_ifd(w, h, 12, cpp, cpp == 1);
        raw.set(t::COMPRESSION, Value::Short(vec![compression::JPEG_XL]));
        raw.set_image(ImageData::Tiles { tile_width: w as u32, tile_height: h as u32, tiles: vec![tile] });
        dng(raw, ByteOrder::Little)
    };
    // garbage, every truncation, and flipped bytes: errors (or, for a truncation that only drops
    // trailing padding, the exact samples), never panics
    let mut garbage = vec![0xff, 0x0a];
    garbage.extend((0..400u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8));
    assert!(matches!(decode(&one(garbage, 1)), Err(RawError::Corrupt(_))));
    for n in 0..good.len() {
        let bytes = one(good[..n].to_vec(), 1);
        if let Ok(img) = decode(&bytes) {
            assert_eq!(img.data, RawData::U16(px.clone()), "truncated to {n}");
        }
        let _ = lcc_raw::probe_info(&bytes);
    }
    for i in 0..good.len() {
        let mut b = good.clone();
        b[i] ^= 0x5a;
        let _ = decode(&one(b, 1));
    }
    // a tile of the wrong size, or the wrong plane count for the IFD
    let small = jxl_encode(&px[..w * 8], w, 8, 1, false);
    assert!(matches!(decode(&one(small, 1)), Err(RawError::Corrupt(_))));
    assert!(matches!(decode(&one(good.clone(), 3)), Err(RawError::Corrupt(_))));
    assert!(matches!(lcc_raw::probe_info(&one(good, 3)), Err(RawError::Corrupt(_))));
}

/// One undecodable tile makes the whole image an error: it is never returned with a black tile.
#[test]
fn a_jpeg_xl_tile_that_fails_is_an_error_for_the_image() {
    use lcc_raw::RawError;
    let (w, h) = (32, 16);
    let px = pattern(w, h, 1, 12);
    let tile = |x0: usize| -> Vec<u16> { (0..16).flat_map(|y| px[y * w + x0..y * w + x0 + 16].to_vec()).collect() };
    let two = |second: Vec<u8>| {
        let mut raw = base_ifd(w, h, 12, 1, true);
        raw.set(t::COMPRESSION, Value::Short(vec![compression::JPEG_XL]));
        raw.set_image(ImageData::Tiles { tile_width: 16, tile_height: 16, tiles: vec![jxl_encode(&tile(0), 16, 16, 1, false), second] });
        dng(raw, ByteOrder::Little)
    };
    assert_eq!(decode(&two(jxl_encode(&tile(16), 16, 16, 1, false))).unwrap().data, RawData::U16(px.clone()));
    // the second tile is cut short; the first one alone is not an image
    let good = jxl_encode(&tile(16), 16, 16, 1, false);
    assert!(matches!(decode(&two(good[..good.len() / 2].to_vec())), Err(RawError::Corrupt(_))));
    assert!(matches!(decode(&two(vec![0xff, 0x0a, 1, 2, 3])), Err(RawError::Corrupt(_))));
}

/// The decoder's memory is bounded by the tile: a grey tile that also codes an alpha channel needs
/// about twice what one plane may use, and is an error rather than an allocation the header asks
/// for. The same samples without the alpha channel decode.
#[test]
fn jpeg_xl_tiles_beyond_their_decode_budget_are_errors() {
    use lcc_raw::RawError;
    use zune_core::bit_depth::BitDepth;
    use zune_core::colorspace::ColorSpace;
    use zune_core::options::EncoderOptions;
    let (w, h) = (512, 512);
    let grey: Vec<u16> = (0..w * h).map(|i| ((i % w) * 97 + (i / w) * 31) as u16 & 0x0fff).collect();
    let with_alpha: Vec<u8> = grey.iter().flat_map(|&v| [v, 4095 - v]).flat_map(u16::to_ne_bytes).collect();
    let mut tile = Vec::new();
    zune_jpegxl::JxlSimpleEncoder::new(&with_alpha, EncoderOptions::new(w, h, ColorSpace::LumaA, BitDepth::Sixteen)).encode(&mut tile).unwrap();
    let one = |tile: Vec<u8>| {
        let mut raw = base_ifd(w, h, 12, 1, true);
        raw.set(t::COMPRESSION, Value::Short(vec![compression::JPEG_XL]));
        raw.set_image(ImageData::Tiles { tile_width: w as u32, tile_height: h as u32, tiles: vec![tile] });
        dng(raw, ByteOrder::Little)
    };
    assert!(matches!(decode(&one(tile)), Err(RawError::Corrupt(_))));
    assert_eq!(decode(&one(jxl_encode(&grey, w, h, 1, false))).unwrap().data, RawData::U16(grey));
}

#[test]
fn jpeg_xl_preview_ifd_is_offered() {
    let raw = synthetic(16, 16, Some(Cfa::bayer("RGGB").unwrap()), 1);
    let RawData::U16(px) = &raw.data else { unreachable!() };
    let mut sub = base_ifd(16, 16, 14, 1, true);
    sub.set(t::COMPRESSION, Value::Short(vec![compression::JPEG_XL]));
    sub.set_image(ImageData::Tiles { tile_width: 16, tile_height: 16, tiles: vec![jxl_encode(px, 16, 16, 1, false)] });
    let preview = jxl_container(&jxl_encode(&[200; 4 * 2 * 3], 4, 2, 3, true));
    let bytes = dng_with(sub, ByteOrder::Big, |ifd0| {
        ifd0.set(t::COMPRESSION, Value::Short(vec![compression::JPEG_XL]));
        ifd0.set_image(ImageData::Strips { rows_per_strip: 2, strips: vec![preview.clone()] });
    });
    // the rendered RGB preview is offered whole; the (single-tile) CFA raw never is
    assert_eq!(embedded_preview(&bytes).unwrap(), preview);
    assert_eq!(decode(&bytes).unwrap().data, raw.data);
}

/// `ProfileGainTableMap` / `ProfileGainTableMap2` bytes in `order`: a `dims` = (V, H, N) grid with
/// spacing 0.5 and origin 0.25, green-only input weights, `v2` = (data type, gamma, gain min,
/// gain max), then `data` (the stored gains, already in `order`).
fn gain_map_tag(order: ByteOrder, dims: [u32; 3], v2: Option<(u32, f32, f32, f32)>, data: &[u8]) -> Vec<u8> {
    let be = order == ByteOrder::Big;
    let u = |v: u32| if be { v.to_be_bytes() } else { v.to_le_bytes() };
    let mut b = Vec::new();
    b.extend_from_slice(&u(dims[0]));
    b.extend_from_slice(&u(dims[1]));
    for v in [0.5f64, 0.5, 0.25, 0.25] {
        b.extend_from_slice(&if be { v.to_be_bytes() } else { v.to_le_bytes() });
    }
    b.extend_from_slice(&u(dims[2]));
    for w in [0.0f32, 1.0, 0.0, 0.0, 0.0] {
        b.extend_from_slice(&u(w.to_bits()));
    }
    if let Some((dt, gamma, min, max)) = v2 {
        for v in [dt, gamma.to_bits(), min.to_bits(), max.to_bits()] {
            b.extend_from_slice(&u(v));
        }
    }
    b.extend_from_slice(data);
    b
}

fn f32_bytes(v: &[f32], order: ByteOrder) -> Vec<u8> {
    v.iter().flat_map(|f| if order == ByteOrder::Big { f.to_be_bytes() } else { f.to_le_bytes() }).collect()
}

/// [`profile_dng`] with binary tags in the raw IFD (where Apple writes `ProfileGainTableMap`) and
/// in IFD 0.
fn gain_map_dng(order: ByteOrder, raw_tags: &[(u16, &[u8])], ifd0_tags: &[(u16, &[u8])]) -> Vec<u8> {
    let (w, h) = (8, 6);
    let px = pattern(w, h, 3, 16);
    let mut raw = base_ifd(w, h, 16, 3, false);
    raw.set(t::COMPRESSION, Value::Short(vec![1]));
    raw.set_image(ImageData::Strips { rows_per_strip: h as u32, strips: vec![u16_bytes(&px, order)] });
    for (tag, b) in raw_tags {
        raw.set(*tag, Value::Undefined(b.to_vec()));
    }
    dng_with(raw, order, |ifd0| {
        for (tag, b) in ifd0_tags {
            ifd0.set(*tag, Value::Undefined(b.to_vec()));
        }
    })
}

#[test]
fn gain_table_maps_follow_dng_precedence() {
    const V1: u16 = t::PROFILE_GAIN_TABLE_MAP;
    const V2: u16 = t::PROFILE_GAIN_TABLE_MAP_2;
    for order in [ByteOrder::Big, ByteOrder::Little] {
        let v1 = gain_map_tag(order, [2, 2, 4], None, &f32_bytes(&(1..=16).map(|i| i as f32 * 0.25).collect::<Vec<_>>(), order));
        // Apple's layout: version 1 in the raw IFD, in the file's byte order
        let apple = gain_map_dng(order, &[(V1, &v1[..])], &[]);
        let img = decode(&apple).unwrap();
        let map = img.color.profile.gain_table_map.clone().expect("gain table map");
        assert_eq!((map.points_v, map.points_h, map.points_n, map.gamma), (2, 2, 4, 1.0));
        assert_eq!((map.spacing_v, map.origin_h, map.weights[1]), (0.5, 0.25, 1.0));
        assert_eq!(map.gains[5], 1.5);
        assert_eq!(lcc_raw::probe_info(&apple).unwrap().color.profile, img.color.profile);
        // our DNG writer keeps it
        let again = decode(&write_dng(&img, &DngWriteOptions::default()).unwrap()).unwrap();
        assert_eq!(again.color.profile.gain_table_map.as_ref(), Some(&map));
        // version 1 in IFD 0 (where DNG 1.7 says it was meant to go) is read too
        let in_ifd0 = decode(&gain_map_dng(order, &[], &[(V1, &v1[..])])).unwrap();
        assert_eq!(in_ifd0.color.profile.gain_table_map.as_ref(), Some(&map));
        // version 2 in IFD 0 supersedes version 1: 8-bit gains over 0.5..=1.5, gamma 2
        let v2 = gain_map_tag(order, [1, 1, 2], Some((0, 2.0, 0.5, 1.5)), &[0, 255]);
        let img = decode(&gain_map_dng(order, &[(V1, &v1[..])], &[(V2, &v2[..])])).unwrap();
        let map2 = img.color.profile.gain_table_map.clone().unwrap();
        assert_eq!((map2.points_n, map2.gamma, map2.gains.clone()), (2, 2.0, vec![0.5, 1.5]));
        // a gamma ≠ 1 survives our writer (as version 2)
        let again = decode(&write_dng(&img, &DngWriteOptions::default()).unwrap()).unwrap();
        assert_eq!(again.color.profile.gain_table_map, Some(map2));
        // a malformed version 2 (gamma outside 0.25..=4) falls back to version 1
        let bad_v2 = gain_map_tag(order, [1, 1, 2], Some((0, 9.0, 0.5, 1.5)), &[0, 255]);
        assert_eq!(decode(&gain_map_dng(order, &[(V1, &v1[..])], &[(V2, &bad_v2[..])])).unwrap().color.profile.gain_table_map, Some(map));
    }
}

#[test]
fn malformed_gain_maps_profile_looks_and_semantic_masks_are_ignored() {
    let order = ByteOrder::Little;
    let ok = gain_map_tag(order, [1, 1, 2], None, &f32_bytes(&[1.0, 2.0], order));
    let cases: Vec<(&str, Vec<u8>, bool)> = vec![
        ("valid", ok.clone(), false),
        ("empty", vec![], false),
        ("header only", ok[..64].to_vec(), false),
        ("one byte short", ok[..ok.len() - 1].to_vec(), false),
        ("NaN gain", gain_map_tag(order, [1, 1, 2], None, &f32_bytes(&[1.0, f32::NAN], order)), false),
        ("negative gain", gain_map_tag(order, [1, 1, 2], None, &f32_bytes(&[1.0, -2.0], order)), false),
        ("huge dimensions", gain_map_tag(order, [u32::MAX, u32::MAX, u32::MAX], None, &f32_bytes(&[1.0, 2.0], order)), false),
        ("zero points", gain_map_tag(order, [1, 0, 2], None, &[]), false),
        ("unknown data type", gain_map_tag(order, [1, 1, 2], Some((9, 1.0, 0.0, 1.0)), &[0, 0]), true),
        ("NaN gain range", gain_map_tag(order, [1, 1, 2], Some((0, 1.0, f32::NAN, 1.0)), &[0, 255]), true),
    ];
    for (what, bytes, v2) in cases {
        let tag = if v2 { t::PROFILE_GAIN_TABLE_MAP_2 } else { t::PROFILE_GAIN_TABLE_MAP };
        let img = decode(&gain_map_dng(order, &[(tag, &bytes[..])], &[])).unwrap_or_else(|e| panic!("{what}: {e}"));
        assert_eq!(img.color.profile.gain_table_map.is_some(), what == "valid", "{what}");
    }
    // malformed profile look tags are ignored
    {
        let bytes = profile_dng(ByteOrder::Little, |ifd0| {
            // data count doesn't match the dimensions
            ifd0.set(t::PROFILE_HUE_SAT_MAP_DIMS, Value::Long(vec![6, 3, 1]));
            ifd0.set(t::PROFILE_HUE_SAT_MAP_DATA_1, Value::Float(vec![0.0, 1.0, 1.0]));
            // one saturation division is not allowed
            ifd0.set(t::PROFILE_LOOK_TABLE_DIMS, Value::Long(vec![2, 1, 1]));
            ifd0.set(t::PROFILE_LOOK_TABLE_DATA, Value::Float(vec![0.0, 1.0, 1.0, 0.0, 1.0, 1.0]));
            // decreasing inputs and a NaN
            ifd0.set(t::PROFILE_TONE_CURVE, Value::Float(vec![0.0, 0.0, 0.6, 0.5, 0.4, f32::NAN, 1.0, 1.0]));
        });
        let img = decode(&bytes).unwrap();
        assert!(img.color.profile.is_empty(), "{:?}", img.color.profile);
        // and without any of the tags there is nothing to apply
        let plain = decode(&profile_dng(ByteOrder::Little, |_| {})).unwrap();
        assert!(plain.color.profile.is_empty());
    }
    // malformed semantic masks are skipped
    // Malformed semantic masks are skipped (never a panic), and so is the `MaskSubArea` of a mask it
    // doesn't fit; the raw image still decodes.
    {
        let bytes = profile_dng(ByteOrder::Little, |ifd0| {
            ifd0.add_sub_ifd(mask_ifd(2, 2, "", vec![1, 2, 3, 4])); // no SemanticName
            let mut rgb = mask_ifd(2, 2, "rgb", vec![0; 12]);
            rgb.set(t::SAMPLES_PER_PIXEL, Value::Short(vec![3]));
            rgb.set(t::BITS_PER_SAMPLE, Value::Short(vec![8, 8, 8]));
            ifd0.add_sub_ifd(rgb);
            let mut huge = mask_ifd(2, 2, "huge", vec![0; 4]);
            huge.set(t::IMAGE_WIDTH, Value::Long(vec![100_000]));
            huge.set(t::IMAGE_LENGTH, Value::Long(vec![100_000]));
            ifd0.add_sub_ifd(huge);
            let mut tiny = mask_ifd(2, 2, "tiny data", vec![0; 4]);
            tiny.set(t::IMAGE_WIDTH, Value::Long(vec![4000]));
            tiny.set(t::IMAGE_LENGTH, Value::Long(vec![3000]));
            ifd0.add_sub_ifd(tiny);
            let mut jxl = mask_ifd(2, 2, "unknown coding", vec![0; 4]);
            jxl.set(t::COMPRESSION, Value::Short(vec![60_000]));
            ifd0.add_sub_ifd(jxl);
            let mut zero = mask_ifd(2, 2, "zero size", vec![0; 4]);
            zero.set(t::IMAGE_WIDTH, Value::Long(vec![0]));
            ifd0.add_sub_ifd(zero);
            let mut short = mask_ifd(4, 4, "short strip", vec![200; 3]);
            short.set(t::MASK_SUB_AREA, Value::Long(vec![u32::MAX, u32::MAX, u32::MAX, u32::MAX]));
            ifd0.add_sub_ifd(short);
            let mut outside = mask_ifd(2, 2, "sub area too small", vec![255; 4]);
            outside.set(t::MASK_SUB_AREA, Value::Long(vec![3, 0, 2, 4]));
            ifd0.add_sub_ifd(outside);
        });
        assert_eq!(decode(&bytes).unwrap().cpp, 3);
        let masks = lcc_raw::semantic_masks(&bytes);
        let names: Vec<&str> = masks.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["short strip", "sub area too small"]);
        assert!(masks.iter().all(|m| m.sub_area.is_none()), "sub areas the mask doesn't fit are ignored");
        for m in &masks {
            let d = m.developed(Rect::new(0, 0, 8, 6), Rect::new(0, 0, 8, 6)).unwrap();
            assert_eq!((d.width, d.height), (m.width, m.height));
            assert!(m.developed(Rect::new(0, 0, 8, 6), Rect::new(8, 6, 0, 0)).is_none());
            // a crop that is none (empty, or a pixel across: the develop keeps the whole area then) has no mask, one two across has
            assert!(m.developed(Rect::new(0, 0, 8, 6), Rect::new(2, 1, 1, 4)).is_none());
            assert!(m.developed(Rect::new(0, 0, 8, 6), Rect::new(2, 1, 4, 1)).is_none());
            assert!(m.developed(Rect::new(0, 0, 8, 6), Rect::new(2, 1, 2, 2)).is_some());
        }
        // not a TIFF at all
        assert!(lcc_raw::semantic_masks(b"not a dng").is_empty());
    }
}

/// The map is read in the file's byte order, else big-endian (`lcc_raw::gaintable`): a
/// big-endian payload in a little-endian file is read, a little-endian one in a big-endian file
/// is not.
#[test]
fn gain_table_map_byte_orders() {
    use ByteOrder::{Big, Little};
    let payload = |o: ByteOrder| gain_map_tag(o, [1, 1, 2], None, &f32_bytes(&[1.0, 2.0], o));
    for (file, data, read) in [(Little, Little, true), (Little, Big, true), (Big, Big, true), (Big, Little, false)] {
        let img = decode(&gain_map_dng(file, &[(t::PROFILE_GAIN_TABLE_MAP, &payload(data)[..])], &[])).unwrap();
        assert_eq!(img.color.profile.gain_table_map.map(|m| m.gains), read.then(|| vec![1.0, 2.0]), "{data:?} payload, {file:?} file");
    }
}

/// A semantic mask IFD (8-bit, uncompressed) named `name`.
fn mask_ifd(w: usize, h: usize, name: &str, px: Vec<u8>) -> IfdBuilder {
    let mut m = IfdBuilder::new();
    m.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![t::SUBFILE_SEMANTIC_MASK]));
    m.set(t::IMAGE_WIDTH, Value::Long(vec![w as u32]));
    m.set(t::IMAGE_LENGTH, Value::Long(vec![h as u32]));
    m.set(t::BITS_PER_SAMPLE, Value::Short(vec![8]));
    m.set(t::SAMPLES_PER_PIXEL, Value::Short(vec![1]));
    m.set(t::PHOTOMETRIC, Value::Short(vec![photometric::MASK]));
    m.set(t::COMPRESSION, Value::Short(vec![1]));
    if !name.is_empty() {
        m.set(t::SEMANTIC_NAME, Value::Ascii(name.into()));
    }
    m.set_image(ImageData::Strips { rows_per_strip: h as u32, strips: vec![px] });
    m
}

/// Semantic masks: a cropped mask is placed by its `MaskSubArea` (zero outside it), mapped onto the
/// developed image (default crop of the active area), and doesn't disturb the raw decode.
#[test]
fn semantic_masks_are_read_and_placed() {
    use lcc_raw::semantic::MaskSubArea;
    for order in [ByteOrder::Little, ByteOrder::Big] {
        let bytes = profile_dng(order, |ifd0| {
            // a 4 × 2 crop at (top 1, left 2) of an 8 × 4 mask over the 8 × 6 image
            let mut sky = mask_ifd(4, 2, "sky", vec![10, 20, 30, 40, 50, 60, 70, 255]);
            sky.set(t::MASK_SUB_AREA, Value::Long(vec![1, 2, 8, 4]));
            ifd0.add_sub_ifd(sky);
            let mut skin = mask_ifd(2, 2, "skin", vec![0, 255, 255, 0]);
            skin.set(t::SEMANTIC_INSTANCE_ID, Value::Ascii("person_a".into()));
            ifd0.add_sub_ifd(skin);
        });
        let raw = decode(&bytes).unwrap();
        assert_eq!((raw.width, raw.height, raw.cpp), (8, 6, 3), "the masks are not the raw image");
        let masks = lcc_raw::semantic_masks(&bytes);
        assert_eq!(masks.len(), 2);
        let (sky, skin) = (&masks[0], &masks[1]);
        assert_eq!((sky.name.as_str(), sky.instance_id.as_deref(), sky.width, sky.height), ("sky", None, 4, 2));
        assert_eq!(sky.sub_area, Some(MaskSubArea { top: 1, left: 2, full_width: 8, full_height: 4 }));
        assert_eq!((sky.data[0], sky.data[7]), (10 * 257, 65535));
        assert_eq!((skin.name.as_str(), skin.instance_id.as_deref(), skin.sub_area), ("skin", Some("person_a"), None));
        // positions are in uncropped-mask pixels: zero outside the stored crop
        assert!((sky.value_at(2.5, 1.5) - 10.0 / 255.0).abs() < 1e-4);
        assert!((sky.value_at(5.5, 2.5) - 1.0).abs() < 1e-4);
        assert_eq!((sky.value_at(1.5, 1.5), sky.value_at(2.5, 0.5), sky.value_at(6.5, 1.5)), (0.0, 0.0, 0.0));
        // over the whole image: the uncropped mask's 8 × 4 grid
        let full = sky.developed(Rect::new(0, 0, 8, 6), Rect::new(0, 0, 8, 6)).unwrap();
        assert_eq!((full.width, full.height), (8, 4));
        assert_eq!((full.get(2, 1), full.get(5, 2), full.get(1, 1), full.get(6, 2), full.get(2, 0)), (10, 255, 0, 0, 0));
        // a default crop keeping columns 2..6 of the image: the stored crop fills it
        let cropped = sky.developed(Rect::new(0, 0, 8, 6), Rect::new(2, 0, 4, 6)).unwrap();
        assert_eq!((cropped.width, cropped.height), (4, 4));
        assert_eq!((cropped.get(0, 1), cropped.get(3, 2), cropped.get(0, 0)), (10, 255, 0));
    }
}

/// Only the first `MAX_MASKS` mask IFDs are decoded, malformed ones included, so a file full of
/// mask IFDs costs a bounded number of decodes: here the first `MAX_MASKS` can't be decoded, and
/// the valid masks after them are never looked at.
#[test]
fn semantic_mask_ifds_past_the_cap_are_not_decoded() {
    use lcc_raw::semantic::MAX_MASKS;
    let with = |undecodable: usize, valid: usize| {
        profile_dng(ByteOrder::Little, |ifd0| {
            for i in 0..undecodable {
                let mut m = mask_ifd(2, 2, &format!("undecodable {i}"), vec![0; 4]);
                m.set(t::COMPRESSION, Value::Short(vec![60_000]));
                ifd0.add_sub_ifd(m);
            }
            for i in 0..valid {
                ifd0.add_sub_ifd(mask_ifd(2, 2, &format!("valid {i}"), vec![255; 4]));
            }
        })
    };
    let bytes = with(MAX_MASKS, 3 * MAX_MASKS);
    assert_eq!(decode(&bytes).unwrap().cpp, 3);
    assert!(lcc_raw::semantic_masks(&bytes).is_empty());
    // one fewer undecodable mask leaves room for exactly one valid one
    let names: Vec<String> = lcc_raw::semantic_masks(&with(MAX_MASKS - 1, 3 * MAX_MASKS)).into_iter().map(|m| m.name).collect();
    assert_eq!(names, ["valid 0"]);
}

/// `BaselineSharpness` is read from IFD 0; a zero, negative or absurd value is ignored.
#[test]
fn baseline_sharpness_is_read_when_plausible() {
    for (value, want) in [((3, 2), Some(1.5)), ((0, 1), None), ((1, 0), None), ((100, 1), None)] {
        let bytes = profile_dng(ByteOrder::Big, |ifd0| {
            ifd0.set(t::BASELINE_SHARPNESS, Value::Rational(vec![value]));
        });
        assert_eq!(decode(&bytes).unwrap().color.baseline_sharpness, want, "{value:?}");
    }
    let bytes = profile_dng(ByteOrder::Big, |ifd0| {
        ifd0.set(t::BASELINE_SHARPNESS, Value::SRational(vec![(-1, 1)]));
    });
    assert_eq!(decode(&bytes).unwrap().color.baseline_sharpness, None);
    assert_eq!(decode(&profile_dng(ByteOrder::Big, |_| {})).unwrap().color.baseline_sharpness, None);
}

/// The DNG CFAPattern is anchored at the top-left of the ActiveArea: a DNG whose area starts on an odd row or
/// column still demosaics with the pattern the tag states (#1086), and the writer states it back the same way.
#[test]
fn cfa_pattern_is_relative_to_the_active_area() {
    let (w, h) = (20, 12);
    for (top, left, sensor_name) in [(0u32, 0u32, "GRBG"), (1, 0, "BGGR"), (0, 1, "RGGB"), (1, 1, "GBRG"), (3, 5, "GBRG"), (2, 4, "GRBG")] {
        let mut raw = base_ifd(w, h, 16, 1, true);
        raw.set_image(ImageData::Strips { rows_per_strip: h as u32, strips: vec![u16_bytes(&pattern(w, h, 1, 16), ByteOrder::Little)] });
        raw.set(t::WHITE_LEVEL, Value::Short(vec![65535]));
        raw.set(t::ACTIVE_AREA, Value::Long(vec![top, left, h as u32 - 1, w as u32 - 1]));
        let img = decode(&dng(raw, ByteOrder::Little)).unwrap();
        assert_eq!(img.cfa.as_ref().unwrap().name(), sensor_name, "sensor anchor for area at ({left}, {top})");
        assert_eq!(img.normalized().unwrap().cfa.unwrap().name(), "GRBG", "tag pattern for area at ({left}, {top})");
        let back = decode(
            &write_dng(
                &img,
                &DngWriteOptions {
                    compression: DngCompression::Uncompressed,
                    order: ByteOrder::Little,
                    xmp: None,
                    unique_camera_model: None,
                    exif: false,
                    preview: None,
                },
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(back.cfa.as_ref().unwrap().name(), sensor_name);
        assert_eq!(back.normalized().unwrap().cfa.unwrap().name(), "GRBG");
    }
}

/// Two samples a pixel are neither one colour nor RGB. A DNG with them decoded, and developing it read a third sample
/// past each pixel, a panic in release builds too (issue #1511). Such data is refused with a reason, and the demosaic
/// itself no longer reads past a pixel; one, three and four samples develop as before.
#[test]
fn two_samples_per_pixel_are_refused_not_a_panic() {
    let (w, h) = (8, 6);
    let file = |cpp: usize| {
        let mut raw = base_ifd(w, h, 16, cpp, false);
        raw.set_image(ImageData::Strips { rows_per_strip: h as u32, strips: vec![u16_bytes(&pattern(w, h, cpp, 16), ByteOrder::Little)] });
        dng(raw, ByteOrder::Little)
    };
    let err = decode(&file(2)).unwrap_err();
    assert!(matches!(err, lcc_raw::RawError::Unsupported(ref m) if m.contains("2 samples")), "{err}");
    for cpp in [1, 3, 4] {
        decode(&file(cpp)).unwrap().develop(Method::Bilinear).unwrap();
    }
    // a raw image built with two samples is refused when it develops
    let raw = synthetic(16, 12, None, 2);
    let err = raw.develop(Method::Ahd).unwrap_err();
    assert!(matches!(err, lcc_raw::RawError::Unsupported(_)), "{err}");
    // the demosaic of such data repeats the last sample instead of reading past the pixel
    let n = lcc_raw::Normalized { width: 2, height: 1, cpp: 2, data: vec![0.1, 0.2, 0.3, 0.4], cfa: None };
    assert_eq!(lcc_raw::demosaic(&n, Method::Ahd).data, vec![[0.1, 0.2, 0.2], [0.3, 0.4, 0.4]]);
}

/// DNGs the app wrote before the writer anchored the pattern at the ActiveArea carry a bare app-name Software
/// tag (this name or a previous one) and a sensor-origin pattern; they keep that reading, while the current writer marks its files differently.
#[test]
fn legacy_app_dng_keeps_the_sensor_anchored_pattern() {
    let (w, h) = (20, 12);
    let build = |software: &str| {
        let mut raw = base_ifd(w, h, 16, 1, true);
        raw.set_image(ImageData::Strips { rows_per_strip: h as u32, strips: vec![u16_bytes(&pattern(w, h, 1, 16), ByteOrder::Little)] });
        raw.set(t::WHITE_LEVEL, Value::Short(vec![65535]));
        raw.set(t::ACTIVE_AREA, Value::Long(vec![1, 0, h as u32 - 1, w as u32 - 1]));
        raw.set(t::SOFTWARE, Value::Ascii(software.into()));
        decode(&dng(raw, ByteOrder::Little)).unwrap()
    };
    assert!(!lcc_brand::LEGACY_BARE_SOFTWARE_NAMES.is_empty(), "this app's brand lists the names of its older DNG writers");
    for legacy in lcc_brand::LEGACY_BARE_SOFTWARE_NAMES {
        assert_eq!(build(legacy).cfa.unwrap().name(), "GRBG", "{legacy}");
    }
    assert_eq!(build("Adobe Photoshop Lightroom").cfa.unwrap().name(), "BGGR");
    assert!(!lcc_raw::dngwrite::is_legacy_software(&lcc_raw::dngwrite::software()));
    assert_eq!(build(&lcc_raw::dngwrite::software()).cfa.unwrap().name(), "BGGR");
}

/// A DNG written without naming the app (`write_dng_anonymous`: no Software tag, no XMP packet unless given) reads its
/// pattern and samples exactly as the same raw written by `write_dng`: no tag is no legacy file.
#[test]
fn a_dng_without_a_software_tag_reads_like_the_current_writers() {
    let (w, h) = (20, 12);
    let mut ifd = base_ifd(w, h, 16, 1, true);
    ifd.set_image(ImageData::Strips { rows_per_strip: h as u32, strips: vec![u16_bytes(&pattern(w, h, 1, 16), ByteOrder::Little)] });
    ifd.set(t::WHITE_LEVEL, Value::Short(vec![65535]));
    ifd.set(t::ACTIVE_AREA, Value::Long(vec![1, 0, h as u32 - 1, w as u32 - 1]));
    let raw = decode(&dng(ifd, ByteOrder::Little)).unwrap();
    let named = lcc_raw::write_dng(&raw, &lcc_raw::DngWriteOptions::default()).unwrap();
    let anonymous = lcc_raw::write_dng_anonymous(&raw, &lcc_raw::DngWriteOptions::default()).unwrap();
    let ifd0 = |b: &[u8]| lcc_tiff::Tiff::parse(b).unwrap().ifds.remove(0);
    assert!(ifd0(&named).contains(t::SOFTWARE) && ifd0(&named).contains(t::XMP));
    assert!(!ifd0(&anonymous).contains(t::SOFTWARE) && !ifd0(&anonymous).contains(t::XMP));
    let (a, b) = (decode(&named).unwrap(), decode(&anonymous).unwrap());
    assert_eq!(a.cfa, b.cfa);
    assert_eq!(a.cfa.unwrap().name(), "BGGR");
    assert_eq!(a.active_area, b.active_area);
    assert_eq!(a.data, b.data);
}

/// A white level raised to the sensor's saturation point (CR3) travels into a DNG: without it a converted file fits its
/// look against another clip level than the original.
#[test]
fn the_white_extension_survives_a_dng_round_trip() {
    let mut img = decode(&profile_dng(ByteOrder::Little, |_| {})).unwrap();
    assert_eq!(img.color.white_extension_ev, 0.0);
    img.color.baseline_exposure = 0.375;
    img.color.white_extension_ev = 0.375;
    for bytes in [write_dng(&img, &DngWriteOptions::default()).unwrap(), lcc_raw::write_dng_anonymous(&img, &DngWriteOptions::default()).unwrap()] {
        let back = decode(&bytes).unwrap();
        assert_eq!((back.color.baseline_exposure, back.color.white_extension_ev), (0.375, 0.375));
        // the header probe and the decode describe it alike, as for the original
        assert_eq!(lcc_raw::probe_info(&bytes).unwrap(), back.info());
    }
}

/// Only a value this app wrote, and a plausible one, is read back.
#[test]
fn a_foreign_or_implausible_white_extension_tag_is_ignored() {
    for text in ["0.5", "white-extension-ev:", "white-extension-ev:nan", "white-extension-ev:inf", "white-extension-ev:-1", "white-extension-ev:9"] {
        let bytes = profile_dng(ByteOrder::Little, |ifd0| {
            ifd0.set(65103, Value::Ascii(text.into()));
        });
        assert_eq!(decode(&bytes).unwrap().color.white_extension_ev, 0.0, "{text}");
    }
    let bytes = profile_dng(ByteOrder::Little, |ifd0| {
        ifd0.set(65103, Value::Long(vec![1]));
    });
    assert_eq!(decode(&bytes).unwrap().color.white_extension_ev, 0.0);
}
