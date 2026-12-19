//! The source colour of each format, read from files our own encoders wrote, and of raws and unknown bytes.

use lcc_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, TiffCompression};
use lcc_meta::{ColourModel, READER_VERSION};

use super::of_bytes;

const W: u32 = 16;
const H: u32 = 16;

fn p3() -> Vec<u8> {
    lcc_codecs::icc::write_named(lcc_codecs::space::NamedSpace::DisplayP3)
}

fn name_of(icc: &[u8]) -> String {
    lcc_meta::icc_description(icc).expect("our own profiles carry a description")
}

fn rgb8() -> Vec<u8> {
    (0..(W * H * 3)).map(|i| (i % 251) as u8).collect()
}

fn rgb16() -> Vec<u16> {
    (0..(W * H * 3)).map(|i| (i * 257 % 65521) as u16).collect()
}

fn read(bytes: &[u8]) -> (u8, ColourModel, String) {
    let c = of_bytes(bytes);
    assert_eq!(c.version, READER_VERSION);
    (c.bits, c.model, c.profile)
}

#[test]
fn a_jpeg_gives_its_depth_model_and_profile() {
    let (data, icc) = (rgb8(), p3());
    let img = EncodeImage::new(W, H, 3, Samples::U8(&data));
    let plain = lcc_codecs::encode_jpeg(&img, 90, ChromaSubsampling::S444, &EncodeMeta::default()).unwrap();
    assert_eq!(read(&plain), (8, ColourModel::Rgb, String::new()), "no profile reads as untagged");
    let tagged = lcc_codecs::encode_jpeg(&img, 90, ChromaSubsampling::S420, &EncodeMeta { icc: Some(&icc), ..Default::default() }).unwrap();
    assert_eq!(read(&tagged), (8, ColourModel::Rgb, name_of(&icc)));
    let gray: Vec<u8> = (0..W * H).map(|i| i as u8).collect();
    let g = lcc_codecs::encode_jpeg(&EncodeImage::new(W, H, 1, Samples::U8(&gray)), 90, ChromaSubsampling::S444, &EncodeMeta::default()).unwrap();
    assert_eq!(read(&g).1, ColourModel::Gray);
}

#[test]
fn a_png_gives_its_depth_model_and_profile() {
    let (d8, d16, icc) = (rgb8(), rgb16(), p3());
    let a = lcc_codecs::encode_png(&EncodeImage::new(W, H, 3, Samples::U8(&d8)), &EncodeMeta::default()).unwrap();
    assert_eq!(read(&a), (8, ColourModel::Rgb, String::new()));
    let b = lcc_codecs::encode_png(&EncodeImage::new(W, H, 3, Samples::U16(&d16)), &EncodeMeta { icc: Some(&icc), ..Default::default() }).unwrap();
    assert_eq!(read(&b), (16, ColourModel::Rgb, name_of(&icc)));
}

#[test]
fn a_tiff_gives_its_depth_model_and_profile() {
    let (d8, d16, icc) = (rgb8(), rgb16(), p3());
    let a = lcc_codecs::encode_tiff(
        &EncodeImage::new(W, H, 3, Samples::U16(&d16)),
        TiffCompression::None,
        &EncodeMeta { icc: Some(&icc), ..Default::default() },
    )
    .unwrap();
    assert_eq!(read(&a), (16, ColourModel::Rgb, name_of(&icc)));
    let b = lcc_codecs::encode_tiff(&EncodeImage::new(W, H, 3, Samples::U8(&d8)), TiffCompression::None, &EncodeMeta::default()).unwrap();
    assert_eq!(read(&b), (8, ColourModel::Rgb, String::new()));
}

#[test]
fn a_psd_and_a_webp_give_their_depth_model_and_profile() {
    let (d8, d16, icc) = (rgb8(), rgb16(), p3());
    let psd = lcc_codecs::encode_psd(&EncodeImage::new(W, H, 3, Samples::U16(&d16)), &EncodeMeta { icc: Some(&icc), ..Default::default() }).unwrap();
    assert_eq!(read(&psd), (16, ColourModel::Rgb, name_of(&icc)));
    let webp = lcc_codecs::encode_webp_lossless(&EncodeImage::new(W, H, 3, Samples::U8(&d8)), &EncodeMeta { icc: Some(&icc), ..Default::default() })
        .unwrap();
    assert_eq!(read(&webp), (8, ColourModel::Rgb, name_of(&icc)));
}

#[test]
fn an_exr_gives_its_sample_depth() {
    let data = vec![0.5f32; (W * H * 3) as usize];
    for (half, bits) in [(true, 16), (false, 32)] {
        let exr = lcc_codecs::encode_exr(W, H, 3, &data, &lcc_codecs::ExrOptions { half, primaries: lcc_codecs::ACESCG }).unwrap();
        assert_eq!(read(&exr), (bits, ColourModel::Rgb, String::new()), "half: {half}");
    }
}

#[test]
fn a_jpeg_xl_gives_its_depth_model_and_profile() {
    let (d8, d16, icc) = (rgb8(), rgb16(), p3());
    let lossless = lcc_codecs::JxlOptions { lossless: true, ..Default::default() };
    let a = lcc_codecs::encode_jxl(&EncodeImage::new(W, H, 3, Samples::U8(&d8)), &lossless, &EncodeMeta { icc: Some(&icc), ..Default::default() })
        .unwrap();
    assert_eq!(read(&a), (8, ColourModel::Rgb, name_of(&icc)));
    let b = lcc_codecs::encode_jxl(&EncodeImage::new(W, H, 3, Samples::U16(&d16)), &lossless, &EncodeMeta::default()).unwrap();
    assert_eq!((read(&b).0, read(&b).1), (16, ColourModel::Rgb));
}

#[test]
fn an_avif_gives_its_depth() {
    let d8 = rgb8();
    let Ok(avif) = lcc_codecs::encode_avif(&EncodeImage::new(W, H, 3, Samples::U8(&d8)), 60, 8, &EncodeMeta::default()) else {
        lcc_testkit::skip!(Feature, "this build has no AVIF encoder");
        return;
    };
    let (bits, model, _) = read(&avif);
    assert_eq!((bits, model), (10, ColourModel::Rgb), "the encoder widens 8-bit samples to 10-bit AV1");
}

/// A raw is a colour filter array of the depth its header says, and carries no profile.
#[test]
fn a_raw_is_a_colour_filter_array_of_its_stored_depth() {
    let (w, h) = (8usize, 8usize);
    let raw = lcc_raw::RawImage {
        format: lcc_raw::RawFormat::Dng,
        width: w,
        height: h,
        cpp: 1,
        data: lcc_raw::RawData::U16((0..w * h).map(|i| (200 + i * 13) as u16).collect()),
        cfa: lcc_raw::Cfa::bayer("RGGB"),
        bits: 12,
        black: lcc_raw::BlackLevel::uniform(64.0),
        white: vec![4095.0],
        active_area: lcc_raw::Rect::new(0, 0, w, h),
        crop: lcc_raw::Rect::new(0, 0, w, h),
        orientation: lcc_raw::Orientation::Normal,
        color: lcc_raw::ColorData::default(),
        wb_multipliers: None,
        linearized: false,
        opcodes: lcc_raw::OpcodeLists::default(),
        metadata: lcc_raw::Metadata { make: Some("Example".into()), model: Some("Example X1".into()), ..Default::default() },
        lens_metadata: Default::default(),
        pixel_aspect: 1.0,
    };
    let dng = lcc_raw::write_dng(&raw, &lcc_raw::DngWriteOptions::default()).unwrap();
    assert_eq!(read(&dng), (12, ColourModel::Raw, String::new()));
}

#[test]
fn what_no_reader_knows_says_nothing_and_a_cut_short_file_never_panics() {
    let c = of_bytes(b"not an image at all");
    assert_eq!((c.bits, c.model, c.profile.as_str(), c.version), (0, ColourModel::Other, "", READER_VERSION));
    assert_eq!(of_bytes(&[]).model, ColourModel::Other);
    let (d8, icc) = (rgb8(), p3());
    let jpeg = lcc_codecs::encode_jpeg(
        &EncodeImage::new(W, H, 3, Samples::U8(&d8)),
        90,
        ChromaSubsampling::S444,
        &EncodeMeta { icc: Some(&icc), ..Default::default() },
    )
    .unwrap();
    let jxl = lcc_codecs::encode_jxl(
        &EncodeImage::new(W, H, 3, Samples::U8(&d8)),
        &lcc_codecs::JxlOptions { lossless: true, ..Default::default() },
        &EncodeMeta::default(),
    )
    .unwrap();
    for file in [&jpeg, &jxl] {
        for n in (0..file.len()).step_by(7) {
            let _ = of_bytes(file.get(..n).unwrap_or_default());
        }
    }
}
