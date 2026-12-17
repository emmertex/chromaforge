//! One rule for "the default crop within the active area, or the whole area when there is none"
//! ([`lcc_raw::Rect::default_crop`]), read by `RawImage::develop_crop`, the developed size, the lens frame
//! (`embedded_lens`), the sensor placement (`placement_from`), the image area of a lens profile, the bin factors and the
//! lens-geometry proxy (review pass 20261208-21dd). Each had its own copy and the copies disagreed on a crop a pixel
//! wide; here every reader is run over crops 0, 1, 2 and a block's width wide and high and must give the one answer.

use lcc_raw::opcodes::OpticalFrame;
use lcc_raw::{Opcode, RawImage, Rect, SensorWindow};

use crate::camera_preview::{into_lens_geometry, lens_geometry};
use crate::files::{bin_factor, embedded_lens, export_bin_factor, placement_from};
use crate::lens_profiles::ImageArea;

const W: usize = 64;
const H: usize = 48;

/// An RGGB raw of `w × h` with the default crop `crop` and `list3`.
fn raw_of(w: usize, h: usize, crop: Rect, list3: Vec<Opcode>) -> RawImage {
    RawImage {
        format: lcc_raw::RawFormat::Dng,
        width: w,
        height: h,
        cpp: 1,
        data: lcc_raw::RawData::U16(vec![2000; w * h]),
        cfa: lcc_raw::Cfa::bayer("RGGB"),
        bits: 14,
        black: lcc_raw::BlackLevel::uniform(512.0),
        white: vec![16000.0],
        active_area: Rect::new(0, 0, w, h),
        crop,
        orientation: lcc_raw::Orientation::Normal,
        color: lcc_raw::ColorData::default(),
        wb_multipliers: None,
        linearized: false,
        pixel_aspect: 1.0,
        opcodes: lcc_raw::OpcodeLists { list3, ..Default::default() },
        metadata: Default::default(),
        lens_metadata: Default::default(),
    }
}

/// The crops the readers are run over: every width and height of 0, 1, 2, 3 (at the origin and off it).
fn crops() -> Vec<Rect> {
    let mut v = Vec::new();
    for (x, y) in [(0, 0), (5, 4)] {
        for width in 0..=3 {
            for height in 0..=3 {
                v.push(Rect::new(x, y, width, height));
            }
        }
    }
    v
}

/// What the picture of a develop that bins blocks of `block` is, written out by hand: the crop when it is at least 2 and a
/// block across each way, the whole `W × H` area otherwise (`block` 1: a full-size develop).
fn expected(crop: Rect, block: usize) -> Rect {
    let min = block.max(2);
    if crop.width >= min && crop.height >= min { crop } else { Rect::new(0, 0, W, H) }
}

/// The helper itself at its thresholds: a width or height of one under, at and one over the smallest a crop may have (2, or
/// the block size), the empty crop, a crop clipped to nothing or to a column, and a block of 0 (an empty crop never stands).
#[test]
fn the_default_crop_rule_at_its_thresholds() {
    for (block, min) in [(0usize, 2usize), (1, 2), (2, 2), (3, 3), (8, 8)] {
        for (cw, ch) in [(min - 1, 10), (min, 10), (min + 1, 10), (10, min - 1), (10, min), (10, min + 1), (min - 1, min - 1), (min, min)] {
            let crop = Rect::new(2, 1, cw, ch);
            let want = if cw >= min && ch >= min { crop } else { Rect::new(0, 0, W, H) };
            assert_eq!(crop.default_crop(W, H, block), want, "block {block}: {cw}x{ch}");
        }
    }
    // a crop one pixel wide or high is no crop in a full-size develop, one two wide is
    assert_eq!(Rect::new(2, 1, 1, 10).default_crop(W, H, 1), Rect::new(0, 0, W, H));
    assert_eq!(Rect::new(2, 1, 2, 10).default_crop(W, H, 1), Rect::new(2, 1, 2, 10));
    // clipped first: a crop that starts past the area has nothing left, and the whole area stands
    assert_eq!(Rect::new(W, 0, 10, 10).default_crop(W, H, 1), Rect::new(0, 0, W, H));
    assert_eq!(Rect::new(W - 1, 0, 10, 10).default_crop(W, H, 1), Rect::new(0, 0, W, H), "one column is left: no crop");
    assert_eq!(Rect::new(W - 2, 0, 10, 10).default_crop(W, H, 1), Rect::new(W - 2, 0, 2, 10), "two columns are left");
    assert_eq!(Rect::new(W - 2, 0, 10, 10).default_crop(W, H, 3), Rect::new(0, 0, W, H), "...and a block of 3 does not fit");
}

/// The full-size develop's readers: `develop_crop`, the info's `default_crop` and `developed_size`.
#[test]
fn the_developed_picture_is_the_same_for_every_reader_of_the_crop() {
    for crop in crops() {
        let raw = raw_of(W, H, crop, Vec::new());
        let want = expected(crop, 1);
        assert_eq!(raw.develop_crop(W, H), want, "{crop:?}");
        let info = raw.info();
        assert_eq!(info.default_crop(), want, "{crop:?}");
        assert_eq!(info.developed_size(), (want.width, want.height), "{crop:?}");
        // and the picture a develop makes is that size
        let developed = raw.develop(lcc_raw::Method::Bilinear).unwrap();
        assert_eq!((developed.width, developed.height), (want.width, want.height), "{crop:?}");
    }
}

/// The vignetting calibration's sensor frame holds the same crop and the developed size of it.
#[test]
fn the_sensor_frame_holds_the_developed_picture() {
    for crop in crops() {
        let want = expected(crop, 1);
        let f = lcc_raw::vignetting_calibration::SensorFrame::new([W, H], crop, 1.0, lcc_raw::Orientation::Normal);
        assert_eq!(f.crop, want, "{crop:?}");
        assert_eq!(f.developed, [want.width, want.height], "{crop:?}");
    }
}

/// `embedded_lens`: the lens keeps its centre in the pixel-edge units of the developed picture, which is the one the crop
/// rule gives, whatever the crop was.
#[test]
fn the_lens_frame_follows_the_developed_picture() {
    let centre = [0.4, 0.55];
    for crop in crops() {
        let raw = raw_of(W, H, crop, vec![Opcode::FixVignetteRadial { k: [0.1; 5], center: centre, header: Default::default() }]);
        let want = expected(crop, 1);
        let v = embedded_lens(&raw.info()).and_then(|l| l.vignette).unwrap_or_else(|| panic!("a vignette for {crop:?}"));
        let frame = OpticalFrame::new(W, H, centre);
        // the centre in pixel indices of the whole image, from the pipeline's edge units of the developed picture
        let (px, py) = (v.center.x * want.width as f64 - 0.5 + want.x as f64, v.center.y * want.height as f64 - 0.5 + want.y as f64);
        assert!((px - frame.centre()[0]).abs() < 1e-9 && (py - frame.centre()[1]).abs() < 1e-9, "{crop:?}: {px},{py}");
        assert!((v.radius * want.width.max(want.height) as f64 - frame.radius()).abs() < 1e-9, "{crop:?}");
    }
}

/// `placement_from` (and so `source_placement` and `placement_of`): the crop's rectangle as fractions of the active area.
#[test]
fn the_sensor_placement_is_the_developed_picture() {
    for crop in crops() {
        let want = expected(crop, 1);
        let p = placement_from(Rect::new(0, 0, W, H), crop, lcc_raw::Orientation::Normal, None, None);
        let rect = [want.x as f64 / W as f64, want.y as f64 / H as f64, want.width as f64 / W as f64, want.height as f64 / H as f64];
        assert_eq!(p.rect, rect, "{crop:?}");
    }
}

/// `ImageArea::new` (a lens profile for a cropped sensor area): the crop it keeps.
#[test]
fn the_image_area_keeps_the_developed_picture() {
    let (sensor, size) = ([8288, 5520], [6912, 5520]);
    let window = SensorWindow { sensor, origin: [688, 0], size };
    for crop in crops() {
        let area = ImageArea::new(window, size, crop, 1.0).unwrap_or_else(|| panic!("an area for {crop:?}"));
        let want = if crop.width >= 2 && crop.height >= 2 { crop } else { Rect::new(0, 0, size[0], size[1]) };
        assert_eq!(area.crop, want, "{crop:?}");
    }
}

/// The bin factors predict a binned develop, which bins the default crop when it holds a block and the whole area when it
/// does not (`RawImage::develop_binned`): a crop 2 or 3 wide is a crop for a block of 2 and the whole area for a block of
/// 4 or more, and the factor is the one for the picture that develop gets.
#[test]
fn the_bin_factors_are_for_the_picture_a_binned_develop_gets() {
    // 1280 × 960: a 3-pixel-wide crop is the picture for a block of 2, the whole area for a block of 4 and up
    let (w, h) = (1280usize, 960usize);
    let thin = |width: usize| raw_of(w, h, Rect::new(0, 0, width, h), Vec::new());
    // for a preview of 300: blocks of 8 and 6 leave 160 and 213 of the whole area, a block of 4 leaves 320 (>= 270)
    assert_eq!(bin_factor(&thin(3), 300), Some(4), "3 wide: the whole area is binned by 4, the crop is not a picture there");
    assert_eq!(bin_factor(&thin(1), 300), Some(4), "1 wide: the whole area");
    assert_eq!(bin_factor(&thin(0), 300), Some(4), "no crop: the whole area");
    assert_eq!(bin_factor(&thin(w), 300), Some(4), "the whole area as a crop");
    // a block of 2 is for a crop that holds one (2 wide is the picture: 960 high, 480 after binning, enough for 450 / 0.9)
    assert_eq!(bin_factor(&thin(2), 500), Some(2), "2 wide holds a block of 2: a 960 long crop, 480 binned");
    assert_eq!(bin_factor(&thin(1), 500), Some(2), "1 wide does not: the whole 1280 area, 640 binned");
    // export: the smallest block, kept if the picture after it still has the pixels asked for
    assert_eq!(export_bin_factor(&thin(2), 481), None, "2 wide is a picture for a block of 2: 960 long, 480 after it");
    assert_eq!(export_bin_factor(&thin(2), 480), Some(2));
    assert_eq!(export_bin_factor(&thin(1), 481), Some(2), "1 wide is not: the whole 1280 area, 640 after it");
    assert_eq!(export_bin_factor(&thin(0), 640), Some(2), "no crop: the whole area");
    assert_eq!(export_bin_factor(&thin(0), 641), None);
}

/// The lens-geometry proxy of a `k`-binned develop is of the crop when it holds a block, else the whole area: only that
/// size is accepted, as the develop gives it.
#[test]
fn the_lens_proxy_is_of_the_picture_a_binned_develop_gets() {
    let list3 = vec![Opcode::WarpRectilinear { planes: vec![[1.0, 0.01, 0.0, 0.0, 0.0, 0.0]], center: [0.5, 0.5], header: Default::default() }];
    let lens = lens_geometry(&list3).expect("radial terms only");
    for k in [2usize, 4] {
        for crop in crops() {
            let raw = raw_of(W, H, crop, list3.clone());
            let want = expected(crop, k);
            let proxy = lcc_raster::Rgb32f::new(want.width / k, want.height / k);
            assert!(want.width / k > 0 && want.height / k > 0, "k {k} {crop:?}");
            let out = into_lens_geometry(&proxy, &raw, k, &lens).unwrap_or_else(|| panic!("k {k} {crop:?}: a proxy of {want:?} / {k}"));
            assert_eq!((out.width, out.height), (want.width / k, want.height / k));
            // a proxy of the other picture is not this raw's
            let other = if want == Rect::new(0, 0, W, H) { crop } else { Rect::new(0, 0, W, H) };
            if other.width / k > 0 && other.height / k > 0 && (other.width / k, other.height / k) != (want.width / k, want.height / k) {
                let proxy = lcc_raster::Rgb32f::new(other.width / k, other.height / k);
                assert!(into_lens_geometry(&proxy, &raw, k, &lens).is_none(), "k {k} {crop:?}");
            }
        }
    }
}

/// The binned develop itself (the source of the rule `k`): a crop a block wide is binned, a thinner one is not, the whole
/// area is.
#[test]
fn a_binned_develop_bins_the_crop_only_when_it_holds_a_block() {
    for k in [2usize, 4] {
        for width in [0usize, 1, k - 1, k, k + 1, 3 * k] {
            let crop = Rect::new(0, 0, width, 3 * k);
            let raw = raw_of(W, H, crop, Vec::new());
            let want = expected(crop, k);
            let img = raw.develop_binned(k, 1.0).unwrap().unwrap_or_else(|| panic!("k {k} width {width}: binned"));
            assert_eq!((img.width, img.height), (want.width / k, want.height / k), "k {k} width {width}");
        }
    }
}
