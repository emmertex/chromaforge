//! Nikon NEF / NRW — uncompressed, Huffman-compressed and High Efficiency variants.
//!
//! Sources: TIFF 6.0 (the raw image is a standard CFA SubIFD), Laurent Clévy's NEF structure notes (prose: IFD
//! layout, SubIFDs, maker note header) and the ExifTool Nikon tag-name documentation (`0x000c` WB_RBLevels,
//! `0x003d` BlackLevel, `0x0096` NEFLinearizationTable). The Huffman-compressed data (compression 34713) is decoded
//! by [`super::nefc`], which documents its clean-room sources; "lossy after split" files are decoded when their strip follows the
//! rule documented there. High Efficiency NEFs (HE / HE★) keep compression 34713 but carry a JPEG XS-derived
//! wavelet codestream with no `0x0096` table; [`super::nefhe`] decodes its verified four-component profile.
//! Unsupported variants still report a specific reason and retain their embedded-preview fallback. A table-less 34713
//! strip of exactly three bytes per pixel is Nikon small raw ([`small_raw`]); the two-field Coolpix layouts are
//! in [`super::coolpix`].
//! Other strips labelled 34713 without a `0x0096` linearization table are packed uncompressed data in several
//! measured layouts ([`PackedLayout`]).

use super::{active_rows, coolpix, nefc, nefhe, white_from_data};
use crate::tiffraw::{Packing, check_image, read_image};
use crate::{BlackLevel, Cfa, ColorData, Mode, OpcodeLists, RawData, RawError, RawFormat, RawImage, Rect, Result};
use lcc_geom::Orientation;
use lcc_tiff::image::ImageInfo;
use lcc_tiff::tags::{self as t, photometric};
use lcc_tiff::{ByteOrder, Ifd, Tiff, makernote};

pub(super) const WB_RB_LEVELS: u16 = 0x000c;
/// ColorBalance (named in the ExifTool Nikon tag-name documentation, which gives the channel order per version but
/// not where the levels sit): a 4-character version, then, in the versions that aren't enciphered, the as-shot
/// levels as four `u16` in the maker note's byte order: `0102` (D2H) RGGB from byte 10, `0103` (D70, D70s) RGBG
/// from byte 20. The two offsets were first taken from ExifTool's source (its ColorBalance0102/0103 tables in
/// `Nikon.pm`), not from its documentation; no code was taken from it. They were then checked on the CC0
/// raw.pixls.us files 5227 (D2H), 2060 (D70) and 1117 (D70s): they are the only places in each block where four
/// `u16` hold two greens of 256 in the order's green slots and two gains between 1 and 4 (563 256 256 373, 555 256
/// 388 256, 589 256 366 256), and the gains they give are within 2 to 8 % of what the neutral areas of each camera
/// JPEG imply. The D50's `0205` is enciphered.
const COLOR_BALANCE: u16 = 0x0097;
pub(super) const BLACK_LEVEL: u16 = 0x003d;
const LINEARIZATION_TABLE: u16 = 0x0096;
const CROP_AREA: u16 = 0x0045;
/// Maker note `0x0014`, the "NRW" data block of Coolpix raws: `"NRW "` + a 4-character version, then fields. In
/// version `0104` the `u32` at byte `0x20` is the black level in sample units (200 in the four 12-bit files here
/// that have 200 as their darkest samples, 0 in the one whose samples reach 0).
const NRW_DATA: u16 = 0x0014;
const NRW_BLACK_AT: usize = 0x20;

/// The NRW data block, when the maker note has one.
fn nrw_data(mn: Option<&makernote::MakerNote>) -> Option<(&[u8], ByteOrder)> {
    let m = mn?;
    m.ifd.bytes(NRW_DATA).filter(|b| b.starts_with(b"NRW ")).map(|b| (b, m.order))
}

/// Black level from the NRW data block, bounded to a quarter of the sample range so an unknown version's field
/// can't turn into a large offset.
fn nrw_black(mn: Option<&makernote::MakerNote>, bits: u32) -> Option<f32> {
    let (b, order) = nrw_data(mn)?;
    let v = order.u32(b.get(NRW_BLACK_AT..NRW_BLACK_AT + 4)?.try_into().ok()?);
    (u64::from(v) < (1u64 << bits.min(16)) / 4).then_some(v as f32)
}

/// As-shot white balance from the NRW data block, for bodies whose maker note has no `0x000c`: the first entry of the
/// block's colour-temperature table (byte `0x34`) is five `u32`s, kelvin, R, G, G, B, in the same 1/256 units as
/// `0x000c` (the same R and B values in the P950, B700, P1000 and P1100 files, which carry both). Only used when the
/// table's sixteenth entry (offset `0x70`), a kelvin-only slot, repeats the first entry's kelvin (the P7000); the P7100
/// keeps its as-shot kelvin there (3195) while entry 0 is the 3000 K preset, so that body gets no white balance from here
/// (commit 4f51f051e, lost in the merge 77dc170ed and not restored with the rest of that fix by NEFDNG-26).
fn nrw_wb(mn: Option<&makernote::MakerNote>) -> Option<[f32; 3]> {
    let (b, order) = nrw_data(mn)?;
    let at = |i: usize| -> Option<u32> { Some(order.u32(b.get(0x34 + 4 * i..0x38 + 4 * i)?.try_into().ok()?)) };
    let (kelvin, r, g1, g2, bl) = (at(0)?, at(1)?, at(2)?, at(3)?, at(4)?);
    let sane = |v: u32| (64..=2560).contains(&v);
    let mirrored = at(15)? == kelvin;
    (mirrored && (2000..=12000).contains(&kelvin) && g1 == 512 && g2.abs_diff(512) <= 8 && sane(r) && sane(bl))
        .then(|| [r as f32 / 256.0, 1.0, bl as f32 / 256.0])
}

/// Exclusive upper bound of a maker-note black level (`0x003d`): the 14-bit range, the units of the tag.
const MAKER_BLACK_LIMIT: f64 = 16384.0;
/// Exclusive bounds of an as-shot white-balance gain (`0x000c`, and the ColorBalance levels as a ratio to green):
/// outside them the field is some other quantity, not a gain.
const GAIN_MIN: f64 = 0.1;
const GAIN_MAX: f64 = 10.0;

/// A black level a maker note can state: from 0 up to the limit, not at it. NaN and the infinities fail the range.
fn plausible_black(v: f64) -> bool {
    (0.0..MAKER_BLACK_LIMIT).contains(&v)
}

/// A white-balance gain: strictly between [`GAIN_MIN`] and [`GAIN_MAX`] (NaN is out).
fn plausible_gain(v: f64) -> bool {
    v > GAIN_MIN && v < GAIN_MAX
}

/// Maker note `0x003d`, the as-shot black levels in colour order `[R, G1, G2, B]` (G1 the green on the red's row, G2
/// the one on the blue's; 14-bit units whatever the sample depth), or `None` unless the tag holds exactly four values
/// that are all [`plausible_black`]. The one reading of the tag, shared by the camera NEF ([`black_in_mosaic_order`])
/// and the merged NEFX (which keeps the colours apart), so the two cannot disagree on what a level is.
pub(super) fn maker_black(mn: Option<&makernote::MakerNote>) -> Option<[f64; 4]> {
    let values = mn?.ifd.f64s(BLACK_LEVEL)?;
    let [r, g1, g2, b] = <[f64; 4]>::try_from(values.as_slice()).ok()?;
    [r, g1, g2, b].into_iter().all(plausible_black).then_some([r, g1, g2, b])
}

/// Maker note `0x000c`, the as-shot red and blue multipliers (relative to green, which is 1), or `None` unless the
/// tag starts with two [`plausible_gain`]s. Shared by the camera NEF and the NEFX.
pub(super) fn maker_wb(mn: Option<&makernote::MakerNote>) -> Option<[f32; 3]> {
    let values = mn?.ifd.f64s(WB_RB_LEVELS)?;
    let [r, b, ..] = values.as_slice() else { return None };
    (plausible_gain(*r) && plausible_gain(*b)).then_some([*r as f32, 1.0, *b as f32])
}

/// The colour-ordered levels of [`maker_black`] as the four values of a 2 x 2 repeat over the mosaic `cfa`: each
/// colour's level at its own sites (the maker note names colours, not positions: on RGGB the two orders coincide, on
/// BGGR the first site is the blue's). A mosaic that isn't one red, one blue and a green on each of their rows has no
/// such reading, and gets the mean of the four at every site.
fn black_in_mosaic_order(levels: [f64; 4], cfa: &Cfa) -> [f64; 4] {
    let [r, g1, g2, b] = levels;
    let sites = |colour: u8| -> Vec<usize> { cfa.pattern.iter().enumerate().filter(|(_, c)| **c == colour).map(|(i, _)| i).collect() };
    let row = |site: usize| site / 2;
    if cfa.width == 2
        && cfa.height == 2
        && let ([red], [green_a, green_b], [blue]) = (sites(0).as_slice(), sites(1).as_slice(), sites(2).as_slice())
    {
        // the green sharing the red's row is G1, the one sharing the blue's row G2
        let (on_red_row, on_blue_row) = if row(*green_a) == row(*red) { (*green_a, *green_b) } else { (*green_b, *green_a) };
        if row(*red) != row(*blue) && row(on_red_row) == row(*red) && row(on_blue_row) == row(*blue) {
            let mut out = [0.0; 4];
            for (site, level) in [(*red, r), (on_red_row, g1), (on_blue_row, g2), (*blue, b)] {
                if let Some(slot) = out.get_mut(site) {
                    *slot = level;
                }
            }
            return out;
        }
    }
    [(r + g1 + g2 + b) / 4.0; 4]
}

/// As-shot multipliers from the plain ColorBalance layouts ([`COLOR_BALANCE`]), for the bodies that write no
/// `0x000c` (D2H, D70, D70s); G is the mean of the two green levels.
fn color_balance_wb(mn: Option<&makernote::MakerNote>) -> Option<[f32; 3]> {
    let m = mn?;
    let b = m.ifd.bytes(COLOR_BALANCE)?;
    let (at, [r, g1, bl, g2]) = match b.get(..4)? {
        b"0102" => (10, [0, 1, 3, 2]),
        b"0103" => (20, [0, 1, 2, 3]),
        _ => return None,
    };
    let level = |i: usize| Some(f32::from(m.order.u16(b.get(at + 2 * i..at + 2 * i + 2)?.try_into().ok()?)));
    let g = f64::from(level(g1)? + level(g2)?) / 2.0;
    let (r, bl) = (f64::from(level(r)?) / g, f64::from(level(bl)?) / g);
    (g > 0.0 && plausible_gain(r) && plausible_gain(bl)).then_some([r as f32, 1.0, bl as f32])
}

/// Nikon CropArea is `[left, top, width, height]` in sensor pixels (maker-note tag documentation).
/// Keep the active area/CFA origin unchanged: the default crop is applied after demosaicing.
pub(super) fn default_crop(mn: Option<&makernote::MakerNote>, w: usize, h: usize) -> Rect {
    let fallback = Rect::new(0, 0, w, h);
    let Some(values) = mn.and_then(|m| m.ifd.u64s(CROP_AREA)) else { return fallback };
    let [x, y, width, height] = values.as_slice() else { return fallback };
    if *width == 0 || *height == 0 || x.checked_add(*width).is_none_or(|v| v > w as u64) || y.checked_add(*height).is_none_or(|v| v > h as u64) {
        return fallback;
    }
    Rect::new(*x as usize, *y as usize, *width as usize, *height as usize)
}

/// Maker note `0x001b` (CropHiSpeed): where the stored frame sits on the full sensor. The tag's name, its type
/// (seven `u16`) and its mode codes (2 DX, 3 5:4, 6 16:9, 11 FX uncropped, 17 FX 1:1) are from ExifTool's Nikon
/// tag-name documentation; no ExifTool code or tables were used. That documentation doesn't give the order of the
/// seven values; ours, `[mode, sensor width, sensor height, stored width, stored height, x, y]` in sensor pixels,
/// comes from 20 Z 7 and Z 8 files (3:2 `11, 8288, 5520, 8288, 5520, 0, 0`; the Z 7's 5:4 `3, 8288, 5520, 6912,
/// 5520, 688, 0`; the Z 8's 1:1, DX and 16:9 likewise): in every one the stored size is the decoded active area and
/// the origin centres it on the sensor.
const CROP_HI_SPEED: u16 = 0x001b;

/// What a file says about where its stored frame sits on the full sensor ([`CROP_HI_SPEED`]).
pub(crate) enum Stated {
    /// The tag describes a window inside the sensor: `(sensor size, origin, size)`.
    Window([usize; 2], [usize; 2], [usize; 2]),
    /// The file has no such tag (not a Nikon NEF, an older body, or a header that doesn't parse as TIFF with a maker note):
    /// it says nothing.
    Nothing,
    /// The tag is there but its values don't describe a window inside the sensor (not seven numbers, a size of 0, a window
    /// past the sensor, a number too large): the file says something that cannot be read.
    Unreadable,
}

/// What the file states about where its stored frame sits ([`Stated`]). Only a tag that is present and unreadable is
/// [`Stated::Unreadable`]: every other way of not having a window is [`Stated::Nothing`], which the callers treat as
/// "not stated" (a photo of any other camera has none).
pub(crate) fn stated_window(bytes: &[u8]) -> Stated {
    let Ok(tiff) = Tiff::parse(bytes) else { return Stated::Nothing };
    let make = tiff.ifds.first().and_then(|i| i.string(t::MAKE)).unwrap_or_default();
    let Some(mn) =
        tiff.exif().and_then(|x| x.get(t::MAKER_NOTE)).and_then(|e| makernote::parse_makernote(bytes, e.offset, e.count() as u64, tiff.order, &make))
    else {
        return Stated::Nothing;
    };
    let Some(values) = mn.ifd.u64s(CROP_HI_SPEED) else { return Stated::Nothing };
    match window_from_crop_hi_speed(&values) {
        Some((sensor, origin, size)) => Stated::Window(sensor, origin, size),
        None => Stated::Unreadable,
    }
}

/// Where a NEF's stored frame sits on the full sensor ([`CROP_HI_SPEED`]): `(sensor size, origin, size)`, or `None`
/// when the file has no such tag or its values don't describe a window inside the sensor ([`stated_window`] tells the
/// two apart).
#[cfg(test)]
pub(crate) fn sensor_window(bytes: &[u8]) -> Option<([usize; 2], [usize; 2], [usize; 2])> {
    match stated_window(bytes) {
        Stated::Window(sensor, origin, size) => Some((sensor, origin, size)),
        Stated::Nothing | Stated::Unreadable => None,
    }
}

fn window_from_crop_hi_speed(v: &[u64]) -> Option<([usize; 2], [usize; 2], [usize; 2])> {
    let [_, sw, sh, cw, ch, cx, cy] = v else { return None };
    let n = |v: &u64| usize::try_from(*v).ok();
    let (sw, sh, cw, ch, cx, cy) = (n(sw)?, n(sh)?, n(cw)?, n(ch)?, n(cx)?, n(cy)?);
    let inside = cw > 0 && ch > 0 && cx.checked_add(cw)? <= sw && cy.checked_add(ch)? <= sh;
    inside.then_some(([sw, sh], [cx, cy], [cw, ch]))
}

/// A body that records no CropArea, measured on its own files: the image area inside the sensor data (where the
/// camera's full-size JPEG sits when the two are aligned) and, when the data's own top would be wrong, the level
/// where its channels clip. Without that level, the white is measured inside the image area only, so what lies
/// beyond it can't pass for saturation.
struct MeasuredBody {
    model: &'static str,
    /// Sensor data size and sample depth of the measured files.
    size: (usize, usize),
    bits: u32,
    /// Image area in sensor pixels: x, y, width, height.
    crop: (usize, usize, usize, usize),
    white: Option<f32>,
}

/// * **NIKON D4** (148 uncompressed 14-bit NEFs from one body, 2023–2026, ISO 100–10000): the data is 4992 × 3292,
///   with 2 columns of optical black left of the image and 42 right of it, then 8 empty ones; the camera's
///   4928 × 3280 JPEG sits at (8, 6). Without this area the optical black shows as purple stripes on both sides.
///   Green saturates at 15546–15672 while red and blue run on to 15687–16383, so the data's own top (~16300) leaves
///   clipped highlights magenta; one level of 15520 for every channel turns them white and keeps the white balance.
/// * **NIKON D7100** (issue #1248; 14-bit NEFs from the public zjqc/photographing-art repository, with their
///   Lightroom Classic exports): the data holds picture, not masked lines, beyond the camera's frame. In full frame
///   it is 6036 × 4020 and the camera's JPEG is 6000 × 4000; in the 1.3x crop mode it is 4812 × 3212 and the JPEG
///   4800 × 3200. Fitting renders of the full data to Lightroom's exports (feature matches, homography) puts
///   Lightroom's frame, the camera JPEG's size, at (18, 10) and (6, 6): within 0.5 px mean on DSC_1316, DSC_2763
///   and DSC_1486. Without it, renders are larger than Lightroom's and its crops land up to 6 px off (18 px in
///   full frame). NOTICE records this black-box measurement
///   (source app, method, sample set); only the offsets ship.
/// * **NIKON D90** (550 compressed 12-bit NEFs from one body, 10 measured): the data is 4352 × 2868 and its last 42
///   columns (from 4310) are filler at a flat ~254 whatever the exposure, above the dark image samples (black 0), so
///   the masked-column test keeps them and they develop as a pink band on the right. The camera's 4288 × 2848 JPEG
///   sits at (10, 10). Green saturates at 3840–3851 while red and blue run on to 4095; one level of 3830 keeps
///   clipped highlights white.
/// * **NIKON D7000** and **NIKON D5100** (and the Coolpix A, the same readout): the data is 4992 × 3280, the picture its
///   first 4948 columns, then 36 masked ones at one level (~600, with a black level of 0) and 8 of 0. The masked
///   columns sit above the dark-column trim's threshold, so without this area they show as a coloured bar on the right
///   edge (the top in portrait; issue #976). The camera's 4928 × 3264 JPEG sits at (8, 8): in the D5100's 3 CC0
///   samples, and in the D7000's one clean one, with the D5100 and Coolpix A as siblings (see below).
/// * **NIKON D5000** (issue #1627; 2 CC0 compressed 12-bit NEFs from raw.pixls.us): the D90's sensor, with the
///   same 4352 × 2868 data and the same flat ~255 filler from column 4310, which shows as a band on the right.
///   Green tops out at the D90's 3840, so it takes the D90's level of 3830.
/// * **NIKON D600 and D610** (issue #1627; 4 CC0 NEFs of each from raw.pixls.us, 12- and 14-bit, lossless and
///   lossy): the data is 6080 × 4028. Columns 6034–6041 are filler at a flat 150 (12-bit) or 601 (14-bit),
///   6042–6047 hold noise up to the top of the range, and only the last 32 are dark, so the masked-column test keeps
///   the first 14 and they develop as a bright band on the right. The noise columns also read as a saturation
///   plateau: the white measured from the whole data came out at 3174–3182 (12-bit) and 12707–12729 (14-bit) on the
///   D600's files while their pictures reach 3450–3731 and 14902–16308, so their brightest samples were cut off as
///   clipped. Measured inside the image area it is the data's top, or the real plateau where the picture clips (4080
///   and 16320 on the D610's).
/// * **The other bodies** below keep masked or dark lines inside the whole data (a survey of every Nikon raw on raw.pixls.us):
///   each crop is its camera JPEG's frame as `cargo xtask raw-frame` measures it on raw.pixls.us CC0 samples (the
///   D200, D3200 and Nikon 1 V1 also on other publicly posted sample files), with at least 3 clean
///   files agreeing: of the model (bit depths pooled: both read out the same area), or, with at least
///   one of its own, together with models of the same readout (data and JPEG size) that agree on the same frame
///   (*siblings*). The D4's 12-bit mode reads out the 14-bit area measured above; the Df, the same readout, agrees on
///   (8, 6) in 6 files. Bodies whose crop holds only picture beyond the camera frame have no entry (no change).
const MEASURED_BODIES: &[MeasuredBody] = &[
    MeasuredBody { model: "NIKON D4", size: (4992, 3292), bits: 14, crop: (8, 6, 4928, 3280), white: Some(15520.0) },
    MeasuredBody { model: "NIKON D4", size: (4992, 3292), bits: 12, crop: (8, 6, 4928, 3280), white: None },
    MeasuredBody { model: "NIKON D7100", size: (6036, 4020), bits: 14, crop: (18, 10, 6000, 4000), white: None },
    MeasuredBody { model: "NIKON D7100", size: (4812, 3212), bits: 14, crop: (6, 6, 4800, 3200), white: None },
    MeasuredBody { model: "NIKON D90", size: (4352, 2868), bits: 12, crop: (10, 10, 4288, 2848), white: Some(3830.0) },
    MeasuredBody { model: "NIKON D7000", size: (4992, 3280), bits: 14, crop: (8, 8, 4928, 3264), white: None },
    MeasuredBody { model: "NIKON D7000", size: (4992, 3280), bits: 12, crop: (8, 8, 4928, 3264), white: None },
    MeasuredBody { model: "NIKON D5100", size: (4992, 3280), bits: 14, crop: (8, 8, 4928, 3264), white: None },
    // siblings: D7000 (4), D5100 (3); masked: right 36
    MeasuredBody { model: "COOLPIX A", size: (4992, 3280), bits: 14, crop: (8, 8, 4928, 3264), white: None },
    // 6 files each; masked: left 2, right 2
    MeasuredBody { model: "NIKON D3", size: (4288, 2844), bits: 12, crop: (15, 6, 4256, 2832), white: None },
    MeasuredBody { model: "NIKON D3", size: (4288, 2844), bits: 14, crop: (15, 6, 4256, 2832), white: None },
    MeasuredBody { model: "NIKON D3S", size: (4288, 2844), bits: 12, crop: (15, 6, 4256, 2832), white: None },
    MeasuredBody { model: "NIKON D3S", size: (4288, 2844), bits: 14, crop: (15, 6, 4256, 2832), white: None },
    MeasuredBody { model: "NIKON D700", size: (4288, 2844), bits: 12, crop: (15, 6, 4256, 2832), white: None },
    MeasuredBody { model: "NIKON D700", size: (4288, 2844), bits: 14, crop: (15, 6, 4256, 2832), white: None },
    // 6 and 4 files; masked: right up to 32
    MeasuredBody { model: "NIKON D300", size: (4352, 2868), bits: 12, crop: (15, 10, 4288, 2848), white: None },
    MeasuredBody { model: "NIKON D300", size: (4352, 2868), bits: 14, crop: (15, 10, 4288, 2848), white: None },
    MeasuredBody { model: "NIKON D300S", size: (4352, 2868), bits: 12, crop: (15, 10, 4288, 2848), white: None },
    MeasuredBody { model: "NIKON D300S", size: (4352, 2868), bits: 14, crop: (15, 10, 4288, 2848), white: None },
    // D2X (1) and D2Xs (2) as siblings; dark: right 1
    MeasuredBody { model: "NIKON D2Xs", size: (4320, 2868), bits: 12, crop: (16, 10, 4288, 2848), white: None },
    // D3000, D40X, D60, D80: one file each, siblings; masked: right 4, bottom 3
    MeasuredBody { model: "NIKON D3000", size: (3904, 2616), bits: 12, crop: (14, 9, 3872, 2592), white: None },
    MeasuredBody { model: "NIKON D40X", size: (3904, 2616), bits: 12, crop: (14, 9, 3872, 2592), white: None },
    MeasuredBody { model: "NIKON D60", size: (3904, 2616), bits: 12, crop: (14, 9, 3872, 2592), white: None },
    MeasuredBody { model: "NIKON D80", size: (3904, 2616), bits: 12, crop: (14, 9, 3872, 2592), white: None },
    // 3 files; masked: left 1, right 3 (the D80's data size, framed elsewhere)
    MeasuredBody { model: "NIKON D200", size: (3904, 2616), bits: 12, crop: (16, 12, 3872, 2592), white: None },
    // 22 files; masked: right 46
    MeasuredBody { model: "NIKON D3200", size: (6080, 4012), bits: 12, crop: (8, 6, 6016, 4000), white: None },
    // 8 clean of 19, the rest ~0.3 px between pixels on the same frame; dark: bottom 2
    MeasuredBody { model: "NIKON 1 V1", size: (3904, 2606), bits: 12, crop: (12, 6, 3872, 2592), white: None },
    // Best guesses, short of the evidence rule; every frame below keeps the masked lines out by several pixels.
    // D3100: 3 of 4 clean files at (24, 6), the 4th at (22, 7); masked: left 6, right 22
    MeasuredBody { model: "NIKON D3100", size: (4672, 3084), bits: 12, crop: (24, 6, 4608, 3072), white: None },
    // D5000: 4 of 5 clean files at (11, 10), the 5th at (11, 12); the D90's sensor, whose own files also align at
    // x = 11; masked: right 42 (the same filler as the D90's)
    MeasuredBody { model: "NIKON D5000", size: (4352, 2868), bits: 12, crop: (11, 10, 4288, 2848), white: Some(3830.0) },
    // D40: 2 of 2 clean files at (16, 9); masked: right 1. The D50 / D70 / D70s share its data size but not its frame
    MeasuredBody { model: "NIKON D40", size: (3040, 2014), bits: 12, crop: (16, 9, 3008, 2000), white: None },
    // D50, D70, D70s (one readout): one clean D50 and one clean D70 file at (15, 7); the D70s's 2 files align
    // between pixels next to it, at (15.4, 6.9) and (15.6, 6.4); masked: right 1
    MeasuredBody { model: "NIKON D50", size: (3040, 2014), bits: 12, crop: (15, 7, 3008, 2000), white: None },
    MeasuredBody { model: "NIKON D70", size: (3040, 2014), bits: 12, crop: (15, 7, 3008, 2000), white: None },
    MeasuredBody { model: "NIKON D70s", size: (3040, 2014), bits: 12, crop: (15, 7, 3008, 2000), white: None },
    // 3 files; dark: bottom 4
    MeasuredBody { model: "NIKON D4S", size: (4936, 3288), bits: 12, crop: (4, 4, 4928, 3280), white: None },
    MeasuredBody { model: "NIKON D4S", size: (4936, 3288), bits: 14, crop: (4, 4, 4928, 3280), white: None },
    // 4 files; dark: bottom up to 4
    MeasuredBody { model: "NIKON D5600", size: (6016, 4016), bits: 12, crop: (8, 8, 6000, 4000), white: None },
    MeasuredBody { model: "NIKON D5600", size: (6016, 4016), bits: 14, crop: (8, 8, 6000, 4000), white: None },
    // 4 files each; masked: right 8
    MeasuredBody { model: "NIKON D600", size: (6080, 4028), bits: 12, crop: (8, 6, 6016, 4016), white: None },
    MeasuredBody { model: "NIKON D600", size: (6080, 4028), bits: 14, crop: (8, 6, 6016, 4016), white: None },
    MeasuredBody { model: "NIKON D610", size: (6080, 4028), bits: 12, crop: (8, 6, 6016, 4016), white: None },
    MeasuredBody { model: "NIKON D610", size: (6080, 4028), bits: 14, crop: (8, 6, 6016, 4016), white: None },
    // D800: 6 files; D800E: 2, with the D800 as sibling; masked: right 14 (issue #914, the top in portrait)
    MeasuredBody { model: "NIKON D800", size: (7424, 4924), bits: 12, crop: (8, 6, 7360, 4912), white: None },
    MeasuredBody { model: "NIKON D800", size: (7424, 4924), bits: 14, crop: (8, 6, 7360, 4912), white: None },
    MeasuredBody { model: "NIKON D800E", size: (7424, 4924), bits: 12, crop: (8, 6, 7360, 4912), white: None },
    MeasuredBody { model: "NIKON D800E", size: (7424, 4924), bits: 14, crop: (8, 6, 7360, 4912), white: None },
    // 3 files; dark: bottom 1
    MeasuredBody { model: "NIKON D810", size: (7380, 4928), bits: 12, crop: (12, 8, 7360, 4912), white: None },
    MeasuredBody { model: "NIKON D810", size: (7380, 4928), bits: 14, crop: (12, 8, 7360, 4912), white: None },
    // 6 files; masked: left 2, right 42 (the D4's readout)
    MeasuredBody { model: "NIKON Df", size: (4992, 3292), bits: 12, crop: (8, 6, 4928, 3280), white: None },
    MeasuredBody { model: "NIKON Df", size: (4992, 3292), bits: 14, crop: (8, 6, 4928, 3280), white: None },
];

fn measured_body(model: &str, w: usize, h: usize, bits: u32) -> Option<&'static MeasuredBody> {
    MEASURED_BODIES.iter().find(|b| b.model == model.trim() && b.size == (w, h) && b.bits == bits)
}

/// Pixel height over width from the raw IFD's resolution tags: the D1X and D1H write 600 x 300 per inch for a
/// 4028 x 1324 frame, rows twice as tall as the columns are wide. When the tags give no such ratio (a D1X on
/// firmware Ver.1.01 writes 600 x 600), a `frame` over twice as wide as it is tall, which no square-pixel body has,
/// falls back to its shape over the embedded preview's (within 0.1 of a whole number). Only a tall pixel
/// ([`crate::tall_pixel_ratio`], 1.5 to 4 inclusive, the rule the DNG reader shares) counts; the ratio is then
/// rounded to a whole number, because both sources are estimates of the whole-number ratio the camera used (so a
/// resolution ratio of exactly 1.5 gives 2, where `DefaultScale` in a DNG keeps its stated 1.5).
pub(crate) fn pixel_aspect_of(raw: &Ifd, bytes: &[u8], frame: Rect) -> f32 {
    let tall = |r: f64| crate::tall_pixel_ratio(r).map(f64::round);
    let tagged = match (raw.f64(t::X_RESOLUTION), raw.f64(t::Y_RESOLUTION)) {
        (Some(x), Some(y)) if x > 0.0 && y > 0.0 => tall(x / y),
        _ => None,
    };
    let previewed = || {
        let (pw, ph) = crate::preview::embedded_preview_size(bytes).filter(|&(pw, ph)| pw > 0 && ph > 0)?;
        let r = (frame.width as f64 * f64::from(ph)) / (frame.height as f64 * f64::from(pw));
        tall(r).filter(|n| (r - n).abs() <= 0.1)
    };
    tagged.or_else(|| (frame.width > frame.height.saturating_mul(2)).then(previewed).flatten()).unwrap_or(1.0) as f32
}

fn raw_ifd(tiff: &Tiff) -> Option<&Ifd> {
    tiff.all_ifds()
        .into_iter()
        .filter(|i| i.u16(t::PHOTOMETRIC) == Some(photometric::CFA))
        .max_by_key(|i| i.u64(t::IMAGE_WIDTH).unwrap_or(0).saturating_mul(i.u64(t::IMAGE_LENGTH).unwrap_or(0)))
}

/// Rows the masked-column test reads, from the top of the frame. The header probe ([`Mode::Header`]) decodes
/// only these (a compressed strip is one sequential Huffman stream, so it can stop here; an uncompressed one reads
/// just its first strips), and the full decode judges the active width from the same rows, so
/// [`crate::probe_info`] equals [`RawImage::info`] of the decoded image (issue #708) with two exceptions: a High
/// Efficiency NEF's probe reads no samples and keeps the stored width ([`stored_active_width`]), and a Huffman NEF
/// cut off below row `MASK_ROWS` probes as readable and fails the full decode, which reads every row. On every corpus NEF the
/// answer is the same for 8 to 512 rows as for the whole frame: the masked columns decode to 0 (compressed) or
/// ~19 (uncompressed) while live columns sit at the black level (~150 at 12 bit, ~600 at 14 bit) or above.
pub(crate) const MASK_ROWS: usize = 128;

/// Width without the optically masked columns some bodies append on the right (the D5100 and D7000 write 8, with
/// no maker-note tag that says so, in compressed and uncompressed files alike): trailing columns (at most 64) whose
/// mean over the first [`MASK_ROWS`] rows of `d` is below 1% of the nominal white level and a tenth of the image
/// interior. Kept even for CFA phase.
pub(crate) fn trailing_masked_columns(d: &[u16], w: usize, bits: u32) -> usize {
    let rows = d.len().checked_div(w).unwrap_or(0).min(MASK_ROWS);
    if w < 128 || rows == 0 {
        return w;
    }
    let col_mean = |x: usize| (0..rows).map(|y| d.get(y * w + x).copied().unwrap_or(0) as f64).sum::<f64>() / rows as f64;
    // (the step makes 32 columns only when `w` is a multiple of 64; otherwise 33 or more)
    let interior_cols: Vec<f64> = (w / 4..w * 3 / 4).step_by(w / 64).map(col_mean).collect();
    let interior = interior_cols.iter().sum::<f64>() / interior_cols.len().max(1) as f64;
    let white = ((1u32 << bits.clamp(1, 16)) - 1) as f64;
    let dark = (white * 0.01).min(interior * 0.1);
    let mut aw = w;
    while aw > w - 64 && col_mean(aw - 1) < dark {
        aw -= 1;
    }
    aw & !1
}

/// Width left after trimming trailing masked columns from the stored samples. A High Efficiency
/// header probe carries no samples (issue #1304), so it keeps the stored width `w`; every full
/// decode, High Efficiency included, trims.
fn stored_active_width(data: &RawData, high_efficiency: bool, mode: Mode, w: usize, bits: u32) -> usize {
    match data {
        RawData::U16(_) if high_efficiency && mode == Mode::Header => w,
        RawData::U16(samples) => trailing_masked_columns(samples, w, bits),
        _ => w,
    }
}

/// The three measured field-stored originals use the binary maker-note version 0.2.0.0,
/// compression 1 and a single tight 12-bit strip. Restrict the scene heuristic to this
/// legacy dialect: brightness transitions in unrelated ordinary rasters can pass it.
/// This is a measured scope discriminator, not a TIFF declaration of field storage.
fn legacy_field_layout(info: &ImageInfo, mn: Option<&makernote::MakerNote>, file_len: usize) -> bool {
    let legacy = mn.and_then(|m| m.ifd.bytes(0x0001)) == Some(&[0, 2, 0, 0]);
    let expected = (info.width as u64).checked_mul(info.height as u64).and_then(|n| n.checked_mul(3)).map(|n| n / 2);
    legacy
        && info.compression == 1
        && info.samples_per_pixel == 1
        && info.bits() == 12
        && matches!(info.chunks(file_len as u64).as_slice(), [c] if Some(c.len) == expected)
}

pub(crate) fn decode(bytes: &[u8], mode: Mode) -> Result<RawImage> {
    let tiff = Tiff::parse(bytes)?;
    let ifd0 = &tiff.ifds[0];
    let Some(raw) = raw_ifd(&tiff) else {
        // no CFA image IFD: a merged pixel-shift image from NX Studio keeps its RGB samples in a raw SubIFD of its own
        return match super::nefx::raw_ifd(&tiff) {
            Some(raw) => super::nefx::decode(bytes, &tiff, raw, mode),
            None => Err(RawError::Unsupported("NEF without a CFA image IFD".into())),
        };
    };
    let info = raw.image()?;
    let (w, h) = (info.width as usize, info.height as usize);
    let bits = info.bits() as u32;
    let make = ifd0.string(t::MAKE).unwrap_or_default();
    let mn =
        tiff.exif().and_then(|e| e.get(t::MAKER_NOTE)).and_then(|e| makernote::parse_makernote(bytes, e.offset, e.count() as u64, tiff.order, &make));
    if let Some(strip) = small_raw_strip(&info, bytes.len(), mn.as_ref()) {
        return small_raw(bytes, &tiff, &info, strip, mode);
    }
    // the header probe reads only the rows the masked-column test needs
    let rows = match mode {
        Mode::Full => h,
        Mode::Header => h.min(MASK_ROWS),
    };
    let (mut data, he_black) = if info.compression == t::compression::NIKON {
        compressed(bytes, &info, mn.as_ref(), rows, mode)?
    } else {
        (uncompressed(bytes, &info, tiff.order, mn.as_ref(), rows)?, None)
    };
    // Header probes inspect stored rows. Judge masked columns before rearranging the full
    // image too, so the probe and full decoder use the same prefix. Exception: a High Efficiency
    // header probe reads no samples, so it reports the stored width while the full decode trims any
    // trailing masked columns; for such a frame the probe can be wider than the decoded image.
    let stored_active_w = stored_active_width(&data, he_black.is_some(), mode, w, bits);
    let model = ifd0.string(t::MODEL).unwrap_or_default();
    // Some CCD Coolpix bodies write two interlaced fields one after the other.
    // Only the measured legacy maker-note dialect and tightly packed layout enter the scene test.
    // The field order comes from the model (see `coolpix`).
    if let (Mode::Full, RawData::U16(d)) = (mode, &mut data)
        && raw.u16(t::ORIENTATION).unwrap_or(1) == 1
        && ifd0.u16(t::ORIENTATION).unwrap_or(1) == 1
        && legacy_field_layout(&info, mn.as_ref(), bytes.len())
        && coolpix::fields_stacked(d, w, h, raw.bytes(t::CFA_PATTERN_EP).unwrap_or(&[0, 1, 1, 2]), coolpix::first_field_even(&model))
        && coolpix::preview_confirms_fields(bytes, d, w, h, coolpix::first_field_even(&model))
        && let Some(img) = coolpix::deinterlace(d, w, h, coolpix::first_field_even(&model))
    {
        *d = img;
    }
    // the E5700's four-colour (CYGM) filter becomes linear RGB (gray-world balance, approximate colour). This runs
    // for the colour-filter tag alone, whether or not the field de-interlacing above took place: a CYGM mosaic has no
    // other way to be developed, and a file whose preview-agreement gate failed is still two stacked fields, which no
    // conversion can turn into a picture (it is converted anyway; pinned by
    // `cygm_conversion_runs_when_the_fields_were_not_interleaved`)
    let cygm = matches!(
        (raw.u64s(t::CFA_REPEAT_PATTERN_DIM).as_deref(), raw.bytes(t::CFA_PATTERN_EP)),
        (Some([2, 2]), Some(p)) if p == coolpix::CYGM_PATTERN
    ) && info.compression != t::compression::NIKON
        && info.samples_per_pixel == 1;
    let mut cygm_white = None;
    if cygm && let (Mode::Full, RawData::U16(d)) = (mode, &data) {
        let (rgb, white) =
            coolpix::cygm_to_rgb(d, w, h, coolpix::CYGM_PATTERN).ok_or_else(|| RawError::Corrupt("Coolpix: bad CYGM mosaic".into()))?;
        cygm_white = Some(white);
        data = RawData::U16(rgb);
    }
    let RawData::U16(ref samples) = data else { return Err(RawError::Unsupported("float NEF".into())) };

    // Maker note 0x003d is in 14-bit units whatever the sample depth: 12-bit files from the D750, D780, D850,
    // D7500 and Z 50 store 600 / 1008 / 400 / 400 / 1008 while their darkest samples are 150 / ~252 / 99 / 99 / ~250
    // (our measurements on CC0 raw.pixls.us samples; the same bodies' 14-bit files match the tag as is).
    let black_scale = if bits == 12 { 0.25 } else { 1.0 };
    // a NEF names its colour-filter layout; one that doesn't (no tag, another repeat, an index past blue) is read as
    // RGGB, the layout of every Nikon body measured (nothing in the file says it was assumed)
    let cfa = super::cfa_2x2(raw).unwrap_or_else(|| Cfa::bayer_static("RGGB"));
    let black = if let Some(black) = he_black {
        BlackLevel::uniform(black as f32)
    } else if !cygm && let Some(levels) = maker_black(mn.as_ref()) {
        // (the CYGM conversion has folded the four mosaic sites into three colours: its levels are not read here)
        BlackLevel {
            repeat_rows: 2,
            repeat_cols: 2,
            values: black_in_mosaic_order(levels, &cfa).iter().map(|v| (*v * black_scale) as f32).collect(),
            ..Default::default()
        }
    } else {
        BlackLevel::uniform(nrw_black(mn.as_ref(), bits).unwrap_or_else(|| be16_black(&info, bytes.len() as u64, mn.as_ref(), samples)))
    };
    let wb = maker_wb(mn.as_ref()).or_else(|| nrw_wb(mn.as_ref())).or_else(|| color_balance_wb(mn.as_ref()));
    // the converted CYGM data is already balanced
    let wb = if cygm { Some([1.0; 3]) } else { wb };
    let body = measured_body(&model, w, h, bits);
    let active_w = if cygm { w } else { stored_active_w };
    let measured = match body {
        Some(&MeasuredBody { crop: (x, y, cw, ch), .. }) if x + cw <= active_w && y + ch <= h => Some(Rect::new(x, y, cw, ch)),
        _ => None,
    };
    let crop = measured.unwrap_or_else(|| default_crop(mn.as_ref(), active_w, h));
    // the white level is measured from the whole image (only its measured area, for a body with one: the columns
    // past it can read as a saturation plateau), or known for a measured body; the probe (no samples in its result)
    // takes the nominal one
    let white = match (body.and_then(|b| b.white), mode, measured) {
        // a High Efficiency NEF's codestream is 14-bit (see `nefhe`)
        _ if he_black.is_some() => 16383.0,
        _ if cygm_white.is_some() => cygm_white.unwrap_or_default(),
        (Some(white), _, _) => white,
        (None, Mode::Full, Some(area)) => white_from_data(&active_rows(samples, w, area), bits),
        (None, Mode::Full, None) => white_from_data(samples, bits),
        (None, Mode::Header, _) => ((1u32 << bits.clamp(1, 16)) - 1) as f32,
    };
    let pixel_aspect = pixel_aspect_of(raw, bytes, crop);
    let mut metadata = lcc_meta::from_tiff(&tiff);
    metadata.width = Some(crop.width as u32);
    metadata.height = Some(crate::stretched_height(crop.height, pixel_aspect) as u32);
    let img = RawImage {
        format: RawFormat::Nef,
        width: w,
        height: h,
        cpp: if cygm { 3 } else { 1 },
        data: match mode {
            Mode::Full => data,
            Mode::Header => RawData::U16(Vec::new()),
        },
        cfa: if cygm { None } else { Some(cfa) },
        bits,
        black,
        white: vec![white],
        active_area: Rect::new(0, 0, active_w, h),
        crop,
        orientation: Orientation::from_exif(ifd0.u16(t::ORIENTATION).unwrap_or(1)),
        color: ColorData { kelvin_presets: crate::kelvin_builtin::find(Some(&make), &model), ..Default::default() },
        wb_multipliers: wb,
        linearized: false,
        pixel_aspect,
        // Nikon's in-file distortion correction, about the optical centre (which follows the sensor shift)
        opcodes: OpcodeLists {
            list3: super::nef_lens::distortion(&model, raw, Rect::new(0, 0, active_w, h), crop).into_iter().collect(),
            ..Default::default()
        },
        metadata,
        lens_metadata: Default::default(),
    };
    img.validate_for(mode)?;
    Ok(img)
}

/// Uncompressed strips: 16-bit words or 12-bit packed, told apart by the strip size. Packed 12-bit data is an MSB-first
/// byte stream, except in files with an NRW data block (Coolpix), where it is MSB-first inside little-endian 32-bit
/// words (the rows are whole words). Reads the first `rows` rows (the strips that hold them) of the `info.height`.
fn uncompressed(bytes: &[u8], info: &ImageInfo, order: ByteOrder, mn: Option<&makernote::MakerNote>, rows: usize) -> Result<RawData> {
    let (w, h) = (info.width as usize, info.height as usize);
    let bits = info.bits() as u32;
    // a mosaic has one sample per pixel (the other branches refuse more, and so does the full decode's check, which
    // the header probe never reaches)
    if info.samples_per_pixel != 1 {
        return Err(RawError::Unsupported(format!("NEF uncompressed with {} samples per pixel", info.samples_per_pixel)));
    }
    let row_samples = w;
    let chunks = info.chunks(bytes.len() as u64);
    let rows_in_first = chunks.first().map(|c| c.height as usize).unwrap_or(h).max(1);
    let bytes_per_row = chunks.first().map(|c| c.len as usize / rows_in_first).unwrap_or(0);
    // (saturating: header values, which a 32-bit `usize` could wrap)
    let row_bits = bytes_per_row.saturating_mul(8);
    let packing = if bytes_per_row >= row_samples.saturating_mul(2) {
        Packing::Word16
    } else if bits == 12 && row_bits >= row_samples.saturating_mul(12) && row_bits < row_samples.saturating_mul(13) {
        // the row's own size (a strip may be padded past the last row, which skews `bytes_per_row`)
        if nrw_data(mn).is_some() && row_samples.saturating_mul(12).div_ceil(8).is_multiple_of(4) { Packing::Words32Msb } else { Packing::Msb }
    } else if info.compression == 1 && bits != 8 && bits != 16 {
        return Err(RawError::Unsupported(format!("NEF uncompressed packing ({bytes_per_row} bytes per {row_samples}-sample row)")));
    } else {
        Packing::Msb
    };
    if rows >= h {
        return read_image(bytes, info, order, packing);
    }
    // the whole image's limits apply either way (`read_image` below sees `rows` rows only); then only the strips
    // holding the first `rows` rows are unpacked
    check_image(bytes, info)?;
    let top = ImageInfo { height: rows as u32, ..info.clone() };
    read_image(bytes, &top, order, packing)
}

/// Packed layouts of strips that are labelled compression 34713 but have no linearization table (maker note
/// `0x0096`): they hold plain packed samples, not Huffman codes. The layouts were measured from CC0 raw.pixls.us
/// files by a clean-room black-box analysis (strip byte-count identity, same-colour smoothness and correlation with
/// the camera JPEG against at least eight alternative packings). Every layout is a single strip with
/// `stride = StripByteCounts / height`, selected only when `stride * height` equals the strip size exactly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PackedLayout {
    /// LSB-first bit stream of `bits` per sample (12: 3 bytes per 2 samples, 14: 7 bytes per 4), rows byte aligned:
    /// `w * bits / 8` bytes or that padded to 16 bytes (12-bit: older bodies unpadded, Z 6 and D6 padded; 14-bit: the
    /// Z 6II's "Packed 14 bits", issue #769, padded).
    Lsb { stride: usize },
    /// D100: 16-byte chunks of fifteen data bytes holding ten MSB-first 12-bit samples, plus one zero pad byte. The
    /// rows carry more samples than the IFD width (3040 against 3034); the extra columns are not image.
    Chunked16 { stride: usize },
    /// Coolpix NRW: one big-endian 16-bit word per pixel, rows `2w` bytes with no header or padding; the 12-bit sample
    /// is the upper 12 bits of the word (the low nibble is zero, rarely 8).
    Be16,
}

fn packed_layout(w: usize, h: usize, bits: u32, strip: u64) -> Option<PackedLayout> {
    if w == 0 || h == 0 || !matches!(bits, 12 | 14) {
        return None;
    }
    let strip = usize::try_from(strip).ok()?;
    if !strip.is_multiple_of(h) {
        return None;
    }
    let stride = strip / h;
    let tight = w.checked_mul(bits as usize)?.div_ceil(8);
    let tight = if bits == 12 && w.is_multiple_of(2) || bits == 14 && w.is_multiple_of(4) { tight } else { return None };
    let padded = tight.checked_next_multiple_of(16)?;
    // 12-bit rows are tight or padded to 16 bytes; 14-bit rows padded (Z 6II "Packed 14 bits") or tight
    if stride == tight || stride == padded {
        return Some(PackedLayout::Lsb { stride });
    }
    None
}

fn d100_layout(w: usize, h: usize, bits: u32, strip: u64) -> Option<PackedLayout> {
    let strip = usize::try_from(strip).ok()?;
    if bits != 12 || h == 0 || !strip.is_multiple_of(h) {
        return None;
    }
    let stride = strip / h;
    let per_row = stride / 16 * 10;
    (stride.is_multiple_of(16) && per_row >= w && per_row < w.checked_add(10)?).then_some(PackedLayout::Chunked16 { stride })
}

/// 12-bit strips of exactly `2 * w * h` bytes: big-endian 16-bit words (Coolpix P330, P7700, P7800 NRW, found by a
/// clean-room black-box analysis of the CC0 files). Tried after the other layouts, whose strides (`1.5w` to
/// `1.5w + 15`, or ten samples per 16 bytes) only reach `2w` for rows narrower than 40 samples, so it can't take a
/// strip they handle.
fn be16_layout(w: usize, h: usize, bits: u32, strip: u64) -> Option<PackedLayout> {
    let want = w.checked_mul(h)?.checked_mul(2)?;
    (bits == 12 && w > 0 && h > 0 && usize::try_from(strip).ok()? == want).then_some(PackedLayout::Be16)
}

/// Black level of the big-endian 16-bit layout, which carries neither `0x003d` nor an NRW block and has no masked
/// pixels (the borders of the frame are image). The darkest samples of the three measured bodies are 214 (P330),
/// 217 (P7700) and 201 (P7800, the only one with a dark enough frame: its per-channel 1st percentile is 209 / 225 /
/// 223), and the other 12-bit Coolpix NRWs state 200 in their NRW block; so 200, never above the darkest sample.
const BE16_BLACK: f32 = 200.0;

fn be16_black(info: &ImageInfo, file_len: u64, mn: Option<&makernote::MakerNote>, samples: &[u16]) -> f32 {
    let has_table = mn.is_some_and(|m| m.ifd.bytes(LINEARIZATION_TABLE).is_some());
    let single = matches!(info.chunks(file_len).as_slice(), [c] if be16_layout(info.width as usize, info.height as usize, info.bits() as u32, c.len).is_some());
    if info.compression != t::compression::NIKON || has_table || info.samples_per_pixel != 1 || !single {
        return 0.0;
    }
    let darkest = samples.iter().copied().min().unwrap_or(0);
    BE16_BLACK.min(f32::from(darkest))
}

/// Unpack a [`PackedLayout`] strip into `w * h` samples. Short input leaves the missing samples zero.
fn unpack_packed(src: &[u8], w: usize, h: usize, bits: u32, layout: PackedLayout) -> Vec<u16> {
    use rayon::prelude::*;
    let mut out = vec![0u16; w.saturating_mul(h)];
    if w == 0 {
        return out;
    }
    let stride = match layout {
        PackedLayout::Lsb { stride } | PackedLayout::Chunked16 { stride } => stride,
        PackedLayout::Be16 => w.saturating_mul(2),
    };
    out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        // short input leaves the missing rows zero
        let Some(line) = y.checked_mul(stride).and_then(|o| src.get(o..)) else { return };
        let line = line.get(..stride).unwrap_or(line);
        match layout {
            PackedLayout::Lsb { .. } => crate::unpack::unpack_lsb(line, bits, row),
            PackedLayout::Be16 => {
                let (words, _) = line.as_chunks::<2>();
                for (dst, word) in row.iter_mut().zip(words) {
                    *dst = u16::from_be_bytes(*word) >> 4;
                }
            }
            PackedLayout::Chunked16 { .. } => {
                let mut samples = vec![0u16; line.len() / 16 * 10];
                for (i, dst) in samples.chunks_mut(10).enumerate() {
                    if let Some(chunk) = line.get(i * 16..(i * 16).saturating_add(15)) {
                        crate::unpack::unpack_msb(chunk, 12, dst);
                    }
                }
                for (dst, v) in row.iter_mut().zip(samples) {
                    *dst = v;
                }
            }
        }
    });
    out
}

/// Nikon Huffman-compressed strip (see [`super::nefc`]); the decode table is maker note `0x0096`. Decodes the first
/// `rows` rows of the `info.height`. Without a table the strip may be packed uncompressed data (see [`PackedLayout`]).
fn compressed(bytes: &[u8], info: &ImageInfo, mn: Option<&makernote::MakerNote>, rows: usize, mode: Mode) -> Result<(RawData, Option<u16>)> {
    let starts_with = |magic: &[u8]| {
        let start = info.chunks(bytes.len() as u64).first().and_then(|c| usize::try_from(c.offset).ok());
        start.and_then(|o| bytes.get(o..o.checked_add(magic.len())?)) == Some(magic)
    };
    if starts_with(&nefhe::MAGIC) {
        let chunks = info.chunks(bytes.len() as u64);
        let [chunk] = chunks.as_slice() else { return Err(RawError::Unsupported("Nikon High Efficiency NEF (requires one strip)".into())) };
        if info.samples_per_pixel != 1 {
            return Err(RawError::Unsupported("Nikon High Efficiency NEF (requires one sample per pixel)".into()));
        }
        // the codestream only decodes whole: a strip cut off by the end of the file is an error, not a short picture
        let src = lcc_tiff::image::chunk_bytes(bytes, chunk)
            .filter(|src| u64::try_from(src.len()).ok() == Some(chunk.len))
            .ok_or_else(|| RawError::Corrupt("Nikon High Efficiency NEF: strip outside the file".into()))?;
        // The wavelet codestream only decodes whole (its top rows are the last precincts and every level spans the
        // full height), so the header probe reads just the codestream headers and no samples (issue #1304).
        // The probe therefore cannot see masked columns; the full decode still trims them.
        let (w, h, bits) = (info.width as usize, info.height as usize, info.bits() as u32);
        if mode == Mode::Header {
            return Ok((RawData::U16(Vec::new()), Some(nefhe::probe(src, w, h, bits)?)));
        }
        let (samples, black) = nefhe::decode(src, w, h, bits)?;
        return Ok((RawData::U16(samples), Some(black)));
    }
    let Some(table) = mn.and_then(|m| Some((m.ifd.bytes(LINEARIZATION_TABLE)?, m.order))) else {
        return Ok((packed(bytes, info, rows)?, None));
    };
    if info.samples_per_pixel != 1 {
        return Err(RawError::Unsupported(format!("Nikon compressed NEF with {} samples per pixel", info.samples_per_pixel)));
    }
    let bits = info.bits() as u32;
    let table = nefc::parse_table(table.0, table.1, bits)?;
    // one strip in every sample; several would be contiguous parts of the same bit stream
    let chunks = info.chunks(bytes.len() as u64);
    let (Some(first), Some(last)) = (chunks.first(), chunks.last()) else { return Err(RawError::Corrupt("NEF: no image data".into())) };
    // the strips are contiguous parts of one stream; a stream cut off by the end of the file decodes what is there (the
    // decoder says if that is too little), one that starts outside the file is corrupt
    let whole = last.offset.checked_sub(first.offset).and_then(|d| d.checked_add(last.len)).map(|len| lcc_tiff::image::Chunk { len, ..*first });
    let src = whole.and_then(|whole| lcc_tiff::image::chunk_bytes(bytes, &whole));
    let src = src.ok_or_else(|| RawError::Corrupt("NEF: image data outside the file".into()))?;
    Ok((RawData::U16(nefc::decode_rows(src, info.width as usize, info.height as usize, rows, bits, &table)?), None))
}

/// A table-less "compressed" strip: packed samples when the strip size matches a measured layout exactly (see
/// [`PackedLayout`]), else unsupported. Nikon small raw is routed to [`small_raw`] before this.
fn packed(bytes: &[u8], info: &ImageInfo, rows: usize) -> Result<RawData> {
    let (w, h) = (info.width as usize, info.height as usize);
    let bits = info.bits() as u32;
    let chunks = info.chunks(bytes.len() as u64);
    let layout = match chunks.as_slice() {
        [c] if info.samples_per_pixel == 1 => {
            packed_layout(w, h, bits, c.len).or_else(|| d100_layout(w, h, bits, c.len)).or_else(|| be16_layout(w, h, bits, c.len)).map(|l| (l, c))
        }
        _ => None,
    };
    let Some((layout, c)) = layout else {
        return Err(RawError::Unsupported("Nikon compressed NEF without a linearization table (maker note 0x96)".into()));
    };
    crate::checked_samples(&[w, h])?;
    check_image(bytes, info)?;
    // a truncated file leaves the missing rows black (as the fork's packed reader always has),
    // rather than refusing the whole photo; a strip that starts outside the file is corrupt
    let src = lcc_tiff::image::chunk_bytes(bytes, c).ok_or_else(|| RawError::Corrupt("NEF: image data outside the file".into()))?;
    // ...but a big strip may not be mostly missing: `packed_layout` goes by the strip length the file claims, so a few
    // hundred kilobytes naming 2^30 samples would otherwise open as a black 32768 x 32768 picture
    if crate::tiffraw::truncated_beyond_salvage(src.len() as u64, c.len) {
        return Err(RawError::Corrupt(format!("NEF: {} of the {} bytes of packed image data are in the file", src.len(), c.len)));
    }
    Ok(RawData::U16(unpack_packed(src, w, rows.min(h), bits, layout)))
}

/// Nikon small raw (sRAW), measured clean-room from the CC0 raw.pixls.us D810 (2036) and D4S (2227) samples. The raw SubIFD is labelled compression 34713,
/// 12 bits, one CFA sample per pixel, but it carries no linearization table (maker note `0x0096`) and its single strip
/// is exactly `3 * width * height` bytes. It holds a YCbCr 4:2:2 image of the IFD size, not a CFA mosaic (the CFA
/// tags are dummies):
///
/// - the strip is an LSB-first 12-bit stream (`s0 = b0 | (b1 & 0x0f) << 8`, `s1 = b1 >> 4 | b2 << 4`), a row is `3 * width`
///   bytes with no padding, i.e. `2 * width` samples;
/// - the samples come in groups of four, `[Y_left, Y_right, Cb, Cr]`, for the pixel pair `(2k, 2k + 1)`: chroma is
///   halved horizontally and not vertically;
/// - luma is linear and already black-subtracted (the darkest samples are near 0) and never uses the top two bits
///   (maxima 873 and 1004 of 4095), so the white level is 1023; chroma is centred on 2048 (fitted neutral 2045-2049).
///
/// The chroma is a camera colour-difference scale, not JFIF Cb/Cr. In linear terms the stored values behave as
/// `R - Y = R_GAIN * (Cr - 2048)` and `B - Y = B_GAIN * (Cb - 2048)` on the luma scale: regressing the camera JPEG's
/// linear `(R - Y) / Y` and `(B - Y) / Y` on `(Cr - 2048) / Y` and `(Cb - 2048) / Y` over mid-tone pixels gave slopes
/// 4.92 / 5.09 (D810, correlation 0.94 / 0.88) and 3.52 / 3.73 (D4S, 0.98 / 0.97); the gains below are the rounded
/// means. They are approximate (the two bodies differ by about 30 %), the luma is not tone-mapped, and the data is
/// treated as already white balanced (neutral D4S areas have `Cb`, `Cr` within 2 of 2048 and equal JPEG R, G, B). G
/// follows from the luma equation with the BT.601 weights. The chroma is upsampled horizontally with linear
/// interpolation, centred between the two pixels of a pair. Output is linear RGB scaled by 16 (to a 14-bit range),
/// like Sony's downsized ARWs.
///
/// Provenance of the gains: NOTICE (ported with the decoder from the upstream project's pull request #673; the regression's sample files are not recorded).
///
/// **Limit:** the gains are applied to every NEF with this layout, whatever the body (the model is not consulted, and
/// [`RawImage`] has no flag that its colour is approximate): sRAW from a body other than the two fitted ones can have its
/// chroma off by up to the spread between them, about 30 %. A model gate (refuse or flag the unfitted bodies) is an open
/// question; until it is answered the behaviour is pinned by a test.
const SMALL_RAW_WHITE: f32 = 1023.0;
const SMALL_RAW_SCALE: f32 = 16.0;
const SMALL_RAW_CHROMA_ZERO: f32 = 2048.0;
const SMALL_RAW_R_GAIN: f32 = 4.2;
const SMALL_RAW_B_GAIN: f32 = 4.4;

/// The strip of a small raw: compression 34713, 12 bits, no maker note `0x0096`, one strip of exactly
/// `3 * width * height` bytes (even width).
fn small_raw_strip(info: &ImageInfo, file_len: usize, mn: Option<&makernote::MakerNote>) -> Option<lcc_tiff::image::Chunk> {
    if info.compression != t::compression::NIKON || info.bits() != 12 || info.samples_per_pixel != 1 {
        return None;
    }
    if mn.is_some_and(|m| m.ifd.bytes(LINEARIZATION_TABLE).is_some()) {
        return None;
    }
    let (w, h) = (info.width as u64, info.height as u64);
    let chunks = info.chunks(file_len as u64);
    match chunks.as_slice() {
        [c] if w.is_multiple_of(2) && w > 0 && h > 0 && w.checked_mul(h).and_then(|n| n.checked_mul(3)) == Some(c.len) => Some(*c),
        _ => None,
    }
}

/// Decode one row of a small raw (`3 * width` bytes) into `3 * width` linear RGB values on the 14-bit scale.
/// Short input reads as zero bytes.
fn small_raw_row(src: &[u8], w: usize, out: &mut [u16]) {
    let Some(n) = w.checked_mul(3).filter(|n| *n <= out.len() && *n <= crate::MAX_SAMPLES) else { return };
    if w == 0 || !w.is_multiple_of(2) {
        return;
    }
    let mut s = vec![0u16; 2 * w];
    crate::unpack::unpack_lsb(&src[..src.len().min(n)], 12, &mut s);
    let pairs = w / 2;
    let chroma = |k: usize| {
        let g = &s[4 * k + 2..4 * k + 4];
        (f32::from(g[0]) - SMALL_RAW_CHROMA_ZERO, f32::from(g[1]) - SMALL_RAW_CHROMA_ZERO)
    };
    for k in 0..pairs {
        let (cb, cr) = chroma(k);
        for side in 0..2 {
            let (nb, nr) = if side == 0 { chroma(k.saturating_sub(1)) } else { chroma((k + 1).min(pairs - 1)) };
            let (u, v) = (0.75 * cb + 0.25 * nb, 0.75 * cr + 0.25 * nr);
            let y = f32::from(s[4 * k + side]);
            let r = y + SMALL_RAW_R_GAIN * v;
            let b = y + SMALL_RAW_B_GAIN * u;
            let g = (y - 0.299 * r - 0.114 * b) / 0.587;
            let dst = (2 * k + side) * 3;
            for (i, value) in [r, g, b].into_iter().enumerate() {
                out[dst + i] = (value * SMALL_RAW_SCALE).round().clamp(0.0, 65535.0) as u16;
            }
        }
    }
}

fn small_raw(bytes: &[u8], tiff: &Tiff, info: &ImageInfo, strip: lcc_tiff::image::Chunk, mode: Mode) -> Result<RawImage> {
    use rayon::prelude::*;
    let (w, h) = (info.width as usize, info.height as usize);
    let count = crate::checked_nonzero_samples(&[w, 3, h])?;
    // (at most `count`, so it cannot overflow)
    let stride = w * 3;
    // the whole strip, or the file is damaged: the message says how much of it is there
    let present = lcc_tiff::image::chunk_bytes(bytes, &strip);
    let src = present.filter(|src| u64::try_from(src.len()).ok() == Some(strip.len)).ok_or_else(|| {
        RawError::Corrupt(format!("NEF: {} of the {} bytes of the small raw image strip are in the file", present.map_or(0, <[u8]>::len), strip.len))
    })?;
    let data = match mode {
        Mode::Full => {
            let mut data = vec![0u16; count];
            data.par_chunks_mut(stride).enumerate().for_each(|(y, out)| {
                small_raw_row(src.get(y * stride..).unwrap_or(&[]), w, out);
            });
            data
        }
        Mode::Header => Vec::new(),
    };
    let mut metadata = lcc_meta::from_tiff(tiff);
    metadata.width = Some(w as u32);
    metadata.height = Some(h as u32);
    let img = RawImage {
        format: RawFormat::Nef,
        width: w,
        height: h,
        cpp: 3,
        data: RawData::U16(data),
        cfa: None,
        bits: 14,
        black: BlackLevel::uniform(0.0),
        white: vec![SMALL_RAW_WHITE * SMALL_RAW_SCALE],
        active_area: Rect::new(0, 0, w, h),
        crop: Rect::new(0, 0, w, h),
        orientation: Orientation::from_exif(tiff.ifds.first().and_then(|i| i.u16(t::ORIENTATION)).unwrap_or(1)),
        color: ColorData::default(),
        // the stored colour is already white balanced (see above)
        wb_multipliers: Some([1.0; 3]),
        linearized: false,
        pixel_aspect: 1.0,
        opcodes: OpcodeLists::default(),
        metadata,
        lens_metadata: Default::default(),
    };
    img.validate_for(mode)?;
    Ok(img)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use lcc_tiff::{ByteOrder, IfdBuilder, ImageData, TiffWriter, Value};

    fn pack_lsb(samples: &[u16], bits: u32, stride: usize, w: usize) -> Vec<u8> {
        let mut out = Vec::new();
        for row in samples.chunks(w) {
            let (mut acc, mut n, mut line) = (0u64, 0u32, Vec::new());
            for &s in row {
                acc |= u64::from(s) << n;
                n += bits;
                while n >= 8 {
                    line.push(acc as u8);
                    acc >>= 8;
                    n -= 8;
                }
            }
            line.resize(stride, 0);
            out.extend(line);
        }
        out
    }

    #[test]
    fn table_less_34713_strips_decode_as_packed_lsb() {
        // 14-bit rows padded to 16 bytes (Z 6II), 12-bit rows unpadded (D850 class)
        for (bits, w, stride) in [(14u32, 12usize, 32usize), (12, 8, 12), (12, 12, 32)] {
            let h = 4;
            let samples: Vec<u16> = (0..w * h).map(|i| (i as u16 * 37) & ((1 << bits) - 1)).collect();
            let strip = pack_lsb(&samples, bits, stride, w);
            let bytes = nef(t::compression::NIKON, bits as u16, vec![strip], w as u32, h as u32, h as u32);
            let img = crate::decode(&bytes).unwrap();
            assert_eq!(img.data, RawData::U16(samples), "{bits}-bit, stride {stride}");
        }
    }

    #[test]
    fn table_less_34713_strip_of_another_size_stays_unsupported() {
        assert_eq!(packed_layout(6064, 4040, 14, 10624 * 4040), Some(PackedLayout::Lsb { stride: 10624 }), "the Z 6II geometry of #769");
        assert_eq!(packed_layout(8, 4, 12, 13 * 4), None);
        assert_eq!(packed_layout(0, 4, 12, 0), None);
        let bytes = nef(t::compression::NIKON, 14, vec![vec![0; 50]], 12, 4, 4);
        assert!(matches!(crate::decode(&bytes), Err(RawError::Unsupported(_))));
        // a strip cut off by the end of the file decodes what is there (any cut but the whole strip), without panicking;
        // a strip with nothing left of it is corrupt (the file's IFD must stay whole, so the strip goes last first)
        let bytes = with_strip_last(nef(t::compression::NIKON, 14, vec![vec![0; 128]], 12, 4, 4));
        for cut in [1usize, 11, 40, 100, 127] {
            assert!(crate::decode(&bytes[..bytes.len() - cut]).is_ok(), "{cut} bytes short");
        }
        assert!(matches!(crate::decode(&bytes[..bytes.len() - 128]), Err(RawError::Corrupt(_))), "the whole strip gone");
    }

    fn nef(compression: u16, bits: u16, strips: Vec<Vec<u8>>, w: u32, h: u32, rps: u32) -> Vec<u8> {
        nef_with_note(compression, bits, strips, w, h, rps, None)
    }

    #[test]
    fn crop_hi_speed_places_the_stored_frame_on_the_sensor() {
        let with = |v: Vec<u16>| {
            let mut mn = IfdBuilder::new();
            mn.set(CROP_HI_SPEED, Value::Short(v));
            nef_with_note(t::compression::NONE, 16, vec![vec![0; 8 * 4 * 2]], 8, 4, 4, Some(mn))
        };
        // the Z 7's 5:4 image area, centred on its 8288 × 5520 sensor
        assert_eq!(sensor_window(&with(vec![3, 8288, 5520, 6912, 5520, 688, 0])), Some(([8288, 5520], [688, 0], [6912, 5520])));
        assert_eq!(sensor_window(&with(vec![11, 8288, 5520, 8288, 5520, 0, 0])), Some(([8288, 5520], [0, 0], [8288, 5520])));
        // past the sensor, empty, short, absent: none (never a panic)
        for bad in [vec![3, 8288, 5520, 6912, 5520, 1400, 0], vec![3, 8288, 5520, 0, 5520, 0, 0], vec![3, 8288, 5520], vec![]] {
            assert_eq!(sensor_window(&with(bad.clone())), None, "{bad:?}");
        }
        assert_eq!(sensor_window(&nef(t::compression::NONE, 16, vec![vec![0; 64]], 8, 4, 4)), None);
        assert_eq!(sensor_window(b"not a tiff"), None);
        assert_eq!(window_from_crop_hi_speed(&[3, u64::MAX, 5520, u64::MAX, 5520, 1, 0]), None);
        // the public reader gives a window only for an active area of its size
        let bytes = with(vec![3, 8288, 5520, 6912, 5520, 688, 0]);
        let w = crate::sensor_window(&bytes, [6912, 5520]).unwrap();
        assert_eq!((w.sensor, w.origin, w.size), ([8288, 5520], [688, 0], [6912, 5520]));
        assert_eq!(crate::sensor_window(&bytes, [6900, 5520]), None, "a stored frame that isn't the active area");
        assert_eq!(crate::sensor_window(&bytes, [8288, 5520]), None);
    }

    /// What the file said, told apart (F28): a window of the active area's size, a window of another size, no tag or no
    /// Nikon maker note at all, and a tag that cannot be read. The window-or-nothing reader gives the same answers as before
    /// for every one of them.
    #[test]
    fn the_typed_window_reader_tells_what_the_file_said() {
        use crate::{SensorWindow, WindowRead};
        let with = |v: Vec<u16>| {
            let mut mn = IfdBuilder::new();
            mn.set(CROP_HI_SPEED, Value::Short(v));
            nef_with_note(t::compression::NONE, 16, vec![vec![0; 8 * 4 * 2]], 8, 4, 4, Some(mn))
        };
        let five_four = SensorWindow { sensor: [8288, 5520], origin: [688, 0], size: [6912, 5520] };
        let bytes = with(vec![3, 8288, 5520, 6912, 5520, 688, 0]);
        assert_eq!(crate::read_sensor_window(&bytes, [6912, 5520]), WindowRead::Window(five_four));
        // a stated window of another size than the active area's: told, with what it stated
        for other in [[6900, 5520], [6912, 5519], [8288, 5520], [0, 0]] {
            assert_eq!(crate::read_sensor_window(&bytes, other), WindowRead::DoesNotMatchTheActiveArea(five_four), "{other:?}");
        }
        // the tag is there and cannot be read: past the sensor, no width, too few numbers
        for bad in [
            vec![3, 8288, 5520, 6912, 5520, 1400, 0],
            vec![3, 8288, 5520, 0, 5520, 0, 0],
            vec![3, 8288, 5520],
            vec![3, 8288, 5520, 6912, 5520, 688, 0, 9],
        ] {
            assert_eq!(crate::read_sensor_window(&with(bad.clone()), [6912, 5520]), WindowRead::Unparsed, "{bad:?}");
            assert_eq!(crate::sensor_window(&with(bad.clone()), [6912, 5520]), None, "{bad:?}");
        }
        // it says nothing: no maker note tag, not a TIFF, not even bytes, an empty file
        let silent = nef(t::compression::NONE, 16, vec![vec![0; 64]], 8, 4, 4);
        for (what, bytes) in [("no tag", silent), ("not a tiff", b"not a tiff".to_vec()), ("empty", Vec::new())] {
            assert_eq!(crate::read_sensor_window(&bytes, [8, 4]), WindowRead::NotStated, "{what}");
        }
        // (the window-or-nothing reader is the typed one's window)
        assert_eq!(crate::read_sensor_window(&bytes, [6912, 5520]).window(), crate::sensor_window(&bytes, [6912, 5520]));
        assert_eq!(WindowRead::NotStated.window(), None);
        assert_eq!(WindowRead::Unparsed.window(), None);
        assert_eq!(WindowRead::DoesNotMatchTheActiveArea(five_four).window(), None);
    }

    /// [`nef`] with an optional maker note (`Nikon\0` v2 header + embedded big-endian TIFF holding `note`).
    fn nef_with_note(compression: u16, bits: u16, strips: Vec<Vec<u8>>, w: u32, h: u32, rps: u32, note: Option<IfdBuilder>) -> Vec<u8> {
        nef_in(ByteOrder::Big, compression, bits, strips, w, h, rps, note)
    }

    /// [`nef_with_note`] in either byte order (file and maker note).
    #[allow(clippy::too_many_arguments)]
    fn nef_in(order: ByteOrder, compression: u16, bits: u16, strips: Vec<Vec<u8>>, w: u32, h: u32, rps: u32, note: Option<IfdBuilder>) -> Vec<u8> {
        nef_model_in(order, "NIKON TEST", compression, bits, strips, w, h, rps, note)
    }

    /// [`nef_in`] from camera `model`.
    #[allow(clippy::too_many_arguments)]
    fn nef_model_in(
        order: ByteOrder,
        model: &str,
        compression: u16,
        bits: u16,
        strips: Vec<Vec<u8>>,
        w: u32,
        h: u32,
        rps: u32,
        note: Option<IfdBuilder>,
    ) -> Vec<u8> {
        nef_raw_in(order, model, cfa_ifd(compression, bits, strips, w, h, rps), note)
    }

    /// A NEF of camera `model` around the raw SubIFD `raw` (and the maker note `note`, when given).
    fn nef_raw_in(order: ByteOrder, model: &str, raw: IfdBuilder, note: Option<IfdBuilder>) -> Vec<u8> {
        let mut ifd0 = IfdBuilder::new();
        ifd0.set(t::MAKE, Value::Ascii("NIKON CORPORATION".into()));
        ifd0.set(t::MODEL, Value::Ascii(model.into()));
        if let Some(mn) = note {
            let mut bytes = b"Nikon\0\x02\x10\0\0".to_vec();
            bytes.extend(TiffWriter::new(order, false).write(&[mn]).unwrap());
            let mut exif = IfdBuilder::new();
            exif.set(t::MAKER_NOTE, Value::Undefined(bytes));
            ifd0.set_child(t::EXIF_IFD, exif);
        }
        ifd0.add_sub_ifd(raw);
        TiffWriter::new(order, false).write(&[ifd0]).unwrap()
    }

    /// The raw CFA SubIFD that [`nef_model_in`] writes.
    fn cfa_ifd(compression: u16, bits: u16, strips: Vec<Vec<u8>>, w: u32, h: u32, rps: u32) -> IfdBuilder {
        let mut raw = raw_ifd_without_layout(compression, bits, strips, w, h, rps);
        raw.set(t::CFA_REPEAT_PATTERN_DIM, Value::Short(vec![2, 2]));
        raw.set(t::CFA_PATTERN_EP, Value::Byte(vec![2, 1, 1, 0]));
        raw
    }

    /// [`cfa_ifd`] without its colour-filter tags.
    fn raw_ifd_without_layout(compression: u16, bits: u16, strips: Vec<Vec<u8>>, w: u32, h: u32, rps: u32) -> IfdBuilder {
        let mut raw = IfdBuilder::new();
        raw.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![0]));
        raw.set(t::IMAGE_WIDTH, Value::Long(vec![w]));
        raw.set(t::IMAGE_LENGTH, Value::Long(vec![h]));
        raw.set(t::BITS_PER_SAMPLE, Value::Short(vec![bits]));
        raw.set(t::COMPRESSION, Value::Short(vec![compression]));
        raw.set(t::PHOTOMETRIC, Value::Short(vec![photometric::CFA]));
        raw.set_image(ImageData::Strips { rows_per_strip: rps, strips });
        raw
    }

    /// A D1X NEF with a `w` x `h` raw at `resolution` (X, Y per inch) and, when given, a JPEG preview of that size.
    fn d1x((w, h): (usize, usize), resolution: (u32, u32), preview: Option<(u16, u16)>) -> Vec<u8> {
        let mut raw = cfa_ifd(1, 14, vec![vec![0x10; w * h * 2]], w as u32, h as u32, h as u32);
        raw.set(t::X_RESOLUTION, Value::Rational(vec![(resolution.0, 1)]));
        raw.set(t::Y_RESOLUTION, Value::Rational(vec![(resolution.1, 1)]));
        let mut ifd0 = IfdBuilder::new();
        ifd0.set(t::MAKE, Value::Ascii("NIKON CORPORATION".into()));
        ifd0.set(t::MODEL, Value::Ascii("NIKON D1X".into()));
        if let Some((pw, ph)) = preview {
            let mut jpeg = Vec::new();
            let px = vec![128; usize::from(pw) * usize::from(ph) * 3];
            jpeg_encoder::Encoder::new(&mut jpeg, 90).encode(&px, pw, ph, jpeg_encoder::ColorType::Rgb).unwrap();
            let mut p = IfdBuilder::new();
            p.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![1]));
            p.set(t::IMAGE_WIDTH, Value::Long(vec![u32::from(pw)]));
            p.set(t::IMAGE_LENGTH, Value::Long(vec![u32::from(ph)]));
            p.set(t::BITS_PER_SAMPLE, Value::Short(vec![8, 8, 8]));
            p.set(t::SAMPLES_PER_PIXEL, Value::Short(vec![3]));
            p.set(t::COMPRESSION, Value::Short(vec![7]));
            p.set(t::PHOTOMETRIC, Value::Short(vec![photometric::RGB]));
            p.set_image(ImageData::Strips { rows_per_strip: u32::from(ph), strips: vec![jpeg] });
            ifd0.add_sub_ifd(p);
        }
        ifd0.add_sub_ifd(raw);
        TiffWriter::new(ByteOrder::Big, false).write(&[ifd0]).unwrap()
    }

    /// A D1X on firmware Ver.1.01 writes 600 / 600 for its 2:1 pixels.
    #[test]
    fn d1x_square_resolution_tags_take_the_pixel_shape_from_the_preview() {
        let aspect = |frame, res, preview| decode(&d1x(frame, res, preview), Mode::Header).unwrap().pixel_aspect;
        assert_eq!(aspect((96, 32), (600, 300), None), 2.0);
        assert_eq!(aspect((96, 32), (600, 600), Some((48, 32))), 2.0);
        assert_eq!(aspect((96, 32), (600, 600), Some((96, 32))), 1.0);
        assert_eq!(aspect((96, 32), (600, 600), Some((64, 48))), 1.0);
        assert_eq!(aspect((96, 32), (600, 600), None), 1.0);
        assert_eq!(aspect((64, 32), (600, 600), Some((32, 32))), 1.0);
        let full = decode(&d1x((96, 32), (600, 600), Some((48, 32))), Mode::Full).unwrap();
        assert_eq!(full.info().developed_size(), (96, 64));
    }

    /// The NEF reader's tall-pixel edges (the shared [`crate::tall_pixel_ratio`] rule, then rounded): resolution tags
    /// of 3:2 and 4:1 count, a hair beyond either does not; preview shapes round within 0.1 of a whole number only.
    #[test]
    fn nef_tall_pixel_edges_come_from_the_shared_rule() {
        let aspect = |res, preview| decode(&d1x((96, 32), res, preview), Mode::Header).unwrap().pixel_aspect;
        assert_eq!(aspect((449, 300), None), 1.0, "1.497 is below 1.5");
        assert_eq!(aspect((450, 300), None), 2.0, "1.5 counts, and rounds to the whole number 2");
        assert_eq!(aspect((451, 300), None), 2.0);
        assert_eq!(aspect((1199, 300), None), 4.0, "3.997 rounds to 4");
        assert_eq!(aspect((1200, 300), None), 4.0, "4 counts");
        assert_eq!(aspect((1201, 300), None), 1.0, "4.003 is above 4");
        assert_eq!(aspect((300, 600), None), 1.0, "a wide pixel is left alone");
        // the preview route: the frame is 96 x 32, so the ratio is 3 * preview height / preview width
        assert_eq!(aspect((600, 600), Some((1000, 683))), 2.0, "2.049: within 0.1 of 2");
        assert_eq!(aspect((600, 600), Some((1000, 717))), 1.0, "2.151: not within 0.1 of a whole number");
        assert_eq!(aspect((600, 600), Some((1000, 650))), 2.0, "1.95: within 0.1 of 2");
        assert_eq!(aspect((600, 600), Some((1000, 617))), 1.0, "1.851: not within 0.1");
        assert_eq!(aspect((600, 600), Some((1000, 1000))), 3.0, "a 3:1 frame over a square preview is 3");
        assert_eq!(aspect((600, 600), Some((1000, 500))), 1.0, "1.5 is a tall pixel and 1.5 is not within 0.1 of 2");
    }

    /// A Nikon PreviewIFD offset that overflows the note's base counts as no preview.
    #[test]
    fn wide_frame_with_an_overflowing_preview_ifd_pointer_does_not_panic() {
        let mut mn = IfdBuilder::new();
        mn.set(0x0011, Value::Long8(vec![u64::MAX]));
        let bytes = nef_model_in(ByteOrder::Big, "NIKON D1X", 1, 14, vec![vec![0x10; 96 * 32 * 2]], 96, 32, 32, Some(mn));
        assert_eq!(decode(&bytes, Mode::Header).unwrap().pixel_aspect, 1.0);
        assert_eq!(decode(&bytes, Mode::Full).unwrap().pixel_aspect, 1.0);
    }

    /// A Z 6II NEF carrying NikonNEFInfo gets Nikon's distortion correction as one warp, in the header probe and
    /// the full decode alike, and keeps it through DNG export; another body with the same data gets none.
    #[test]
    fn nikon_in_file_distortion_becomes_a_warp() {
        use super::super::nef_lens::tests::{distortion_block, nef_info_blob, offset_block};
        let (w, h) = (48u32, 32u32);
        let file = |model: &str| {
            let words: Vec<u8> = (0..w * h).flat_map(|i| (600 + (i % 97) as u16 * 50).to_be_bytes()).collect();
            let mut raw = IfdBuilder::new();
            raw.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![0]));
            raw.set(t::IMAGE_WIDTH, Value::Long(vec![w]));
            raw.set(t::IMAGE_LENGTH, Value::Long(vec![h]));
            raw.set(t::BITS_PER_SAMPLE, Value::Short(vec![14]));
            raw.set(t::COMPRESSION, Value::Short(vec![1]));
            raw.set(t::PHOTOMETRIC, Value::Short(vec![photometric::CFA]));
            raw.set(t::CFA_REPEAT_PATTERN_DIM, Value::Short(vec![2, 2]));
            raw.set(t::CFA_PATTERN_EP, Value::Byte(vec![0, 1, 1, 2]));
            let info = nef_info_blob(&[
                (0x0005, distortion_block(3, 21.6, 4, [0.039895, 0.019211, -0.127218], -0.025043)),
                (0x0008, offset_block(1.5, -0.75)),
            ]);
            raw.set(0xc7d5, Value::Undefined(info));
            raw.set_image(ImageData::Strips { rows_per_strip: h, strips: vec![words] });
            let mut ifd0 = IfdBuilder::new();
            ifd0.set(t::MAKE, Value::Ascii("NIKON CORPORATION".into()));
            ifd0.set(t::MODEL, Value::Ascii(model.into()));
            ifd0.add_sub_ifd(raw);
            TiffWriter::new(ByteOrder::Little, false).write(&[ifd0]).unwrap()
        };
        let bytes = file("NIKON Z 6_2");
        let header = decode(&bytes, Mode::Header).unwrap();
        let full = decode(&bytes, Mode::Full).unwrap();
        assert_eq!(header.info(), full.info());
        assert_eq!(header.opcodes.list3, full.opcodes.list3);
        let [crate::Opcode::WarpRectilinear { planes, center, .. }] = full.opcodes.list3.as_slice() else { panic!("{:?}", full.opcodes.list3) };
        assert!((planes[0][0] - 1.0 / (1.0 - 0.025043)).abs() < 1e-5, "{planes:?}");
        assert!((center[0] * 47.0 - (23.5 + 1.5)).abs() < 0.01 && (center[1] * 31.0 - (15.5 - 0.75)).abs() < 0.01, "{center:?}");
        let dng = crate::write_dng(&full, &Default::default()).unwrap();
        assert_eq!(crate::decode(&dng).unwrap().opcodes.list3, full.opcodes.list3);
        full.develop(crate::Method::Bilinear).unwrap();
        assert!(decode(&file("NIKON D850"), Mode::Full).unwrap().opcodes.list3.is_empty());
    }

    #[test]
    fn preview_color_space_is_read_from_the_nikon_note() {
        for (value, expected) in [(1, Some(crate::PreviewColorSpace::Srgb)), (2, Some(crate::PreviewColorSpace::AdobeRgb)), (3, None)] {
            let mut mn = IfdBuilder::new();
            mn.set(0x001e, Value::Short(vec![value]));
            let bytes = nef_with_note(1, 14, vec![vec![0; 128]], 8, 8, 8, Some(mn));
            assert_eq!(crate::embedded_preview_color_space(&bytes), expected);
        }
        assert_eq!(crate::embedded_preview_color_space(&nef(1, 14, vec![vec![0; 128]], 8, 8, 8)), None);
        assert_eq!(crate::embedded_preview_color_space(b"not a TIFF"), None);
    }

    /// Issue #778: any make's raw falls back to its EXIF ColorSpace, with Uncalibrated + InteropIndex "R03" read as
    /// Adobe RGB; the Nikon note wins; a DNG is left alone.
    #[test]
    fn preview_color_space_falls_back_to_the_exif_color_space() {
        let file = |make: &str, cs: u16, interop: Option<&str>, note: Option<u16>, dng: bool| {
            let mut exif = IfdBuilder::new();
            exif.set(0xA001, Value::Short(vec![cs]));
            if let Some(i) = interop {
                let mut io = IfdBuilder::new();
                io.set(0x0001, Value::Ascii(i.into()));
                exif.set_child(t::INTEROP_IFD, io);
            }
            if let Some(v) = note {
                let mut mn = IfdBuilder::new();
                mn.set(0x001e, Value::Short(vec![v]));
                let mut bytes = b"Nikon   ".to_vec();
                bytes.extend(TiffWriter::new(ByteOrder::Little, false).write(&[mn]).unwrap());
                exif.set(t::MAKER_NOTE, Value::Undefined(bytes));
            }
            let mut ifd0 = IfdBuilder::new();
            ifd0.set(t::MAKE, Value::Ascii(make.into()));
            if dng {
                ifd0.set(t::DNG_VERSION, Value::Byte(vec![1, 4, 0, 0]));
            }
            ifd0.set_child(t::EXIF_IFD, exif);
            TiffWriter::new(ByteOrder::Little, false).write(&[ifd0]).unwrap()
        };
        use crate::PreviewColorSpace::{AdobeRgb, Srgb};
        let f = crate::embedded_preview_color_space;
        assert_eq!(f(&file("SONY", 0xFFFF, Some("R03"), None, false)), Some(AdobeRgb));
        assert_eq!(f(&file("SONY", 1, Some("R98"), None, false)), Some(Srgb));
        assert_eq!(f(&file("SONY", 0xFFFF, Some("R98"), None, false)), None);
        assert_eq!(f(&file("SONY", 0xFFFF, None, None, false)), None);
        assert_eq!(f(&file("Canon", 0xFFFF, Some("R03"), None, false)), Some(AdobeRgb));
        assert_eq!(f(&file("NIKON CORPORATION", 1, Some("R98"), Some(2), false)), Some(AdobeRgb));
        assert_eq!(f(&file("NIKON CORPORATION", 0xFFFF, Some("R03"), None, false)), Some(AdobeRgb));
        assert_eq!(f(&file("Canon", 0xFFFF, Some("R03"), None, true)), None);
    }

    #[test]
    fn nikon_crop_area_preserves_sensor_origin_and_rejects_invalid_rectangles() {
        let (w, h) = (32, 24);
        let words: Vec<u8> = (0..w * h).flat_map(|i| (100 + i as u16).to_be_bytes()).collect();
        for (values, expected) in [
            (vec![2, 4, 28, 16], Rect::new(2, 4, 28, 16)),
            (vec![31, 4, 28, 16], Rect::new(0, 0, 32, 24)),
            (vec![2, 4, 0, 16], Rect::new(0, 0, 32, 24)),
            (vec![u32::MAX, 4, 28, 16], Rect::new(0, 0, 32, 24)),
            (vec![2, 4, 28], Rect::new(0, 0, 32, 24)),
        ] {
            let mut mn = IfdBuilder::new();
            mn.set(CROP_AREA, Value::Long(values));
            let bytes = nef_with_note(1, 14, vec![words.clone()], w, h, h, Some(mn));
            let raw = crate::decode(&bytes).unwrap();
            assert_eq!(raw.crop, expected);
            assert_eq!(raw.active_area, Rect::new(0, 0, 32, 24));
            assert_eq!(raw.metadata.width, Some(expected.width as u32));
            assert_eq!(raw.metadata.height, Some(expected.height as u32));
            let developed = raw.develop(crate::Method::Bilinear).unwrap();
            assert_eq!((developed.width, developed.height), (expected.width, expected.height));
        }
    }

    /// The D4 records no CropArea: its measured image area and saturation level apply to files of its data size and
    /// depth only.
    #[test]
    fn measured_d4_image_area_and_white_level() {
        let (w, h) = (4992usize, 3292usize);
        let decode_as = |model: &str, bits: u16| {
            crate::decode(&nef_model_in(ByteOrder::Big, model, 1, bits, vec![vec![0x10; w * h * 2]], w as u32, h as u32, h as u32, None)).unwrap()
        };
        let d4 = decode_as("NIKON D4", 14);
        assert_eq!(d4.crop, Rect::new(8, 6, 4928, 3280));
        assert_eq!(d4.white, vec![15520.0]);
        assert_eq!((d4.metadata.width, d4.metadata.height), (Some(4928), Some(3280)));
        // the 12-bit mode reads out the same area but keeps the white level from its data
        let d4_12 = decode_as("NIKON D4", 12);
        assert_eq!(d4_12.crop, Rect::new(8, 6, 4928, 3280));
        assert_ne!(d4_12.white, vec![15520.0]);
        let other = decode_as("NIKON D5", 14);
        assert_eq!(other.crop, Rect::new(0, 0, w, h));
        assert_ne!(other.white, vec![15520.0]);
    }

    /// Issue #976: the D7000 and D5100 record no CropArea, and their 36 masked columns at ~600 were developed as a
    /// coloured bar. Their measured area applies to the measured models, data sizes and depths only.
    #[test]
    fn measured_d7000_and_d5100_image_area() {
        let (w, h) = (4992usize, 3280usize);
        let decode_as = |model: &str, bits: u16| {
            let nef = nef_model_in(ByteOrder::Big, model, 1, bits, vec![vec![0x10; w * h * 2]], w as u32, h as u32, h as u32, None);
            crate::decode(&nef).unwrap()
        };
        for (model, bits) in [("NIKON D7000", 14), ("NIKON D7000", 12), ("NIKON D5100", 14)] {
            let raw = decode_as(model, bits);
            assert_eq!(raw.crop, Rect::new(8, 8, 4928, 3264), "{model} {bits}-bit");
            assert_eq!((raw.metadata.width, raw.metadata.height), (Some(4928), Some(3264)));
        }
        // another model, or the D5100's unmeasured 12-bit mode, keeps the whole data
        for (model, bits) in [("NIKON D7100", 14), ("NIKON D5100", 12), ("NIKON D7000 ", 16)] {
            assert_eq!(decode_as(model, bits).crop, Rect::new(0, 0, w, h), "{model} {bits}-bit");
        }
    }

    /// Every measured entry is a crop inside its data, once per model, data size and depth, with a white level (if
    /// any) inside its bit range.
    #[test]
    fn measured_bodies_are_consistent() {
        let mut seen = std::collections::HashSet::new();
        for b in MEASURED_BODIES {
            let (x, y, w, h) = b.crop;
            assert!(w > 0 && h > 0 && x + w <= b.size.0 && y + h <= b.size.1, "{}: crop outside its data", b.model);
            assert!(seen.insert((b.model, b.size, b.bits)), "{} {:?} {}-bit listed twice", b.model, b.size, b.bits);
            assert!(matches!(b.bits, 12 | 14), "{}: {}-bit", b.model, b.bits);
            assert!(b.white.is_none_or(|v| v > 0.0 && v < (1u32 << b.bits) as f32), "{}: white level", b.model);
            assert_eq!(b.model.trim(), b.model, "{}: model names are matched trimmed", b.model);
        }
    }

    /// Issue #1248: the D7100 records no CropArea, and its data holds picture beyond Lightroom's frame in both
    /// image areas (full frame and 1.3x crop), so renders came out larger and Lightroom crops landed off.
    #[test]
    fn measured_d7100_image_area() {
        let decode_as = |model: &str, (w, h): (usize, usize)| {
            crate::decode(&nef_model_in(ByteOrder::Big, model, 1, 14, vec![vec![0x10; w * h * 2]], w as u32, h as u32, h as u32, None)).unwrap()
        };
        for (size, crop) in [((6036, 4020), Rect::new(18, 10, 6000, 4000)), ((4812, 3212), Rect::new(6, 6, 4800, 3200))] {
            let d7100 = decode_as("NIKON D7100", size);
            assert_eq!(d7100.crop, crop);
            assert_eq!((d7100.metadata.width, d7100.metadata.height), (Some(crop.width as u32), Some(crop.height as u32)));
            assert_ne!(d7100.white, vec![15520.0]);
            assert_eq!(decode_as("NIKON D7200", size).crop, Rect::new(0, 0, size.0, size.1));
        }
    }

    /// The D90's last 42 columns are filler at a flat ~254, above its dark image samples: without the measured
    /// area they stay in the image and develop as a pink band on the right.
    #[test]
    fn measured_d90_drops_the_filler_columns() {
        let (w, h) = (4352usize, 2868usize);
        let mut px = vec![40u16; w * h];
        for row in px.chunks_mut(w) {
            row[4310..].fill(254);
        }
        let strip = px.iter().flat_map(|v| v.to_le_bytes()).collect();
        let d90 = crate::decode(&nef_model_in(ByteOrder::Little, "NIKON D90", 1, 12, vec![strip], w as u32, h as u32, h as u32, None)).unwrap();
        assert_eq!(d90.crop, Rect::new(10, 10, 4288, 2848));
        assert!(d90.crop.x + d90.crop.width <= 4310, "the filler columns are outside the image");
        assert_eq!(d90.white, vec![3830.0]);
        assert_eq!((d90.metadata.width, d90.metadata.height), (Some(4288), Some(2848)));
    }

    /// Issue #1627: the D600's and D610's data runs 14 columns of filler and noise past the image before the dark
    /// ones; they develop as a bright band on the right unless the measured area leaves them out, and the noise must
    /// not read as the white level (a flat run below the picture's own top is a plateau to the whole-data estimate,
    /// which then clips the picture above it). The D5000 has the D90's filler and its green clip.
    #[test]
    fn measured_d600_d610_and_d5000_drop_the_columns_past_the_image() {
        let file = |model: &str, (w, h): (usize, usize), bits: u16, row: &dyn Fn(usize, &mut [u16])| {
            let mut px = vec![0u16; w * h];
            px.chunks_mut(w).enumerate().for_each(|(y, r)| row(y, r));
            let strip: Vec<u8> = px.iter().flat_map(|v| v.to_be_bytes()).collect();
            crate::decode(&nef_model_in(ByteOrder::Big, model, 1, bits, vec![strip], w as u32, h as u32, h as u32, None)).unwrap()
        };
        for (model, bits, fill, top) in [("NIKON D610", 12u16, 150u16, 4095u16), ("NIKON D600", 14, 601, 16383)] {
            // the noise columns' plateau, 20% below the range; the picture runs up to just under it, with no spike
            let plateau = top / 5 * 4;
            let d = file(model, (6080, 4028), bits, &|y, row| {
                let (lo, hi) = (u32::from(fill) * 2, u32::from(plateau) - 100);
                for (x, v) in row[..6034].iter_mut().enumerate() {
                    *v = (lo + ((x + y * 7) % 1000) as u32 * (hi - lo) / 1000) as u16;
                }
                row[6034..6042].fill(fill);
                row[6042..6048].fill(plateau);
            });
            assert_eq!(d.crop, Rect::new(8, 6, 6016, 4016), "{model} {bits}");
            assert_eq!((d.metadata.width, d.metadata.height), (Some(6016), Some(4016)));
            assert_eq!(d.white, vec![f32::from(top)], "{model} {bits}: the white is measured inside the image, which isn't clipped");
            let developed = d.develop(crate::Method::Bilinear).unwrap();
            assert_eq!((developed.width, developed.height), (6016, 4016));
        }
        let d5000 = file("NIKON D5000", (4352, 2868), 12, &|_, row| {
            row.fill(40);
            row[4310..].fill(255);
        });
        assert_eq!(d5000.crop, Rect::new(11, 10, 4288, 2848));
        assert_eq!(d5000.white, vec![3830.0]);
        // the D5100 of the same data size has neither the area nor the level
        let d5100 = file("NIKON D5100", (4352, 2868), 12, &|_, row| row.fill(40));
        assert_eq!(d5100.crop, Rect::new(0, 0, 4352, 2868));
        assert_ne!(d5100.white, vec![3830.0]);
    }

    /// The D800E writes the D800's sensor readout at both sample depths, so its 12-bit files must hit the
    /// measured area too: the lookup is keyed on depth, and a miss leaves the filler columns to the
    /// masked-column test, which keeps them (they sit above its threshold) and they develop as a magenta
    /// bar on the right (upstream #3574).
    #[test]
    fn measured_d800e_covers_both_bit_depths() {
        for bits in [12u32, 14] {
            let body = measured_body("NIKON D800E", 7424, 4924, bits).expect("the 12-bit readout is the D800's");
            let d800 = measured_body("NIKON D800", 7424, 4924, bits).expect("the D800 is measured at both depths");
            assert_eq!(body.crop, d800.crop, "the D800E reads out the D800's area at {bits} bits");
            assert!(body.crop.0 + body.crop.2 <= 7368, "the masked columns are outside the image");
        }
        // the lookup is keyed on size and depth: a D800E frame of another size or depth has no measured area
        assert!(measured_body("NIKON D800E", 7424, 4924, 16).is_none());
        assert!(measured_body("NIKON D800E", 7424, 4925, 14).is_none());
    }

    /// Issue #708: the active width is judged from the first [`MASK_ROWS`] rows in both modes, so the header probe
    /// (which reads only those rows' strips) and the full decode agree whether the masked columns are there or not.
    #[test]
    fn masked_columns_are_judged_from_the_top_rows_in_both_modes() {
        let (w, h, rps) = (256usize, MASK_ROWS + 64, 8u32);
        let file = |masked_rows: std::ops::Range<usize>| {
            let words: Vec<u8> = (0..w * h)
                .map(|i| if masked_rows.contains(&(i / w)) && i % w >= w - 8 { 0u16 } else { 1000 + (i % 7) as u16 })
                .flat_map(|v| v.to_be_bytes())
                .collect();
            nef(1, 14, words.chunks(w * 2 * rps as usize).map(|c| c.to_vec()).collect(), w as u32, h as u32, rps)
        };
        for (masked_rows, expected_width) in [(0..h, w - 8), (0..MASK_ROWS, w - 8), (MASK_ROWS..h, w), (0..0, w)] {
            let bytes = file(masked_rows.clone());
            let full = crate::decode(&bytes).unwrap();
            assert_eq!(full.active_area.width, expected_width, "masked rows {masked_rows:?}");
            assert_eq!(full.crop.width, expected_width);
            assert_eq!(crate::probe_info(&bytes).unwrap(), full.info(), "masked rows {masked_rows:?}");
        }
        // the shared rule on its own: nominal white, trailing columns at most 64, even width
        let d: Vec<u16> = (0..w * 4).map(|i| if i % w >= w - 9 { 0 } else { 600 }).collect();
        assert_eq!(trailing_masked_columns(&d, w, 14), w - 10, "nine dark columns trim to an even width");
        assert_eq!(trailing_masked_columns(&d, w, 12), w - 10);
        assert_eq!(trailing_masked_columns(&d[..w - 1], w, 14), w, "less than a row of samples leaves the width alone");
        assert_eq!(trailing_masked_columns(&[0; 64], 64, 14), 64, "narrow images are left alone");
        assert_eq!(trailing_masked_columns(&[], 0, 14), 0);
    }

    #[test]
    fn black_level_tag_is_in_14_bit_units() {
        let (w, h) = (16usize, 4usize);
        let words: Vec<u8> = (0..w * h).flat_map(|i| (100 + i as u16).to_be_bytes()).collect();
        let note = || {
            let mut mn = IfdBuilder::new();
            mn.set(BLACK_LEVEL, Value::Short(vec![400, 404, 408, 412]));
            mn
        };
        // the fixture's mosaic is BGGR: the tag's colours R, G1, G2, B land on its sites as 100, 101, 102, 103 at 12 bit
        let black = |bits| crate::decode(&nef_with_note(1, bits, vec![words.clone()], w as u32, h as u32, h as u32, Some(note()))).unwrap().black;
        assert_eq!(black(12).values, vec![103.0, 102.0, 101.0, 100.0]);
        assert_eq!(black(14).values, vec![412.0, 408.0, 404.0, 400.0]);
    }

    /// A 16 x 4 14-bit RGGB camera NEF's raw SubIFD, for the NEFX parity test.
    pub(crate) fn cfa_ifd_for_parity(w: usize, h: usize) -> IfdBuilder {
        let words: Vec<u8> = (0..w * h).flat_map(|i| (100 + i as u16).to_be_bytes()).collect();
        let mut raw = cfa_ifd(1, 14, vec![words], w as u32, h as u32, h as u32);
        raw.set(t::CFA_PATTERN_EP, Value::Byte(vec![0, 1, 1, 2]));
        raw
    }

    /// A camera NEF around `raw` with a maker note holding `0x000c` as `wb` and `0x003d` as `black`.
    pub(crate) fn nef_for_parity(raw: IfdBuilder, wb: Value, black: Value) -> Vec<u8> {
        let mut mn = IfdBuilder::new();
        mn.set(WB_RB_LEVELS, wb);
        mn.set(BLACK_LEVEL, black);
        nef_raw_in(ByteOrder::Little, "NIKON TEST", raw, Some(mn))
    }

    /// The maker note of a NEF written around `note`, parsed as the decoder does.
    fn parsed_note(note: IfdBuilder) -> makernote::MakerNote {
        let bytes = nef_with_note(1, 14, vec![vec![0; 128]], 8, 8, 8, Some(note));
        let tiff = Tiff::parse(&bytes).unwrap();
        let e = tiff.exif().unwrap().get(t::MAKER_NOTE).unwrap();
        makernote::parse_makernote(&bytes, e.offset, e.count() as u64, tiff.order, "NIKON CORPORATION").unwrap()
    }

    fn note_with(tag: u16, value: Value) -> makernote::MakerNote {
        let mut mn = IfdBuilder::new();
        mn.set(tag, value);
        parsed_note(mn)
    }

    /// The black-level window (`0 <= v < 16384`, finite) at each edge, in each of the four slots, and the counts
    /// that are not a black level at all.
    #[test]
    fn maker_black_window_is_pinned_at_each_edge() {
        let black = |v: Vec<f64>| maker_black(Some(&note_with(BLACK_LEVEL, Value::Double(v))));
        let good = [100.0, 101.0, 102.0, 103.0];
        assert_eq!(black(good.to_vec()), Some(good));
        for slot in 0..4 {
            for (v, accepted) in [
                (0.0, true),
                (-0.5, false),
                (-1e30, false),
                (16383.5, true),
                (16384.0, false),
                (16384.5, false),
                (f64::NAN, false),
                (f64::INFINITY, false),
                (f64::NEG_INFINITY, false),
            ] {
                let mut levels = good;
                levels[slot] = v;
                assert_eq!(black(levels.to_vec()).is_some(), accepted, "slot {slot}, value {v}");
            }
        }
        // anything but four values is no black level; so is no tag and no maker note
        for n in [1, 2, 3, 5, 8] {
            assert_eq!(black(vec![100.0; n]), None, "{n} values");
        }
        assert_eq!(maker_black(Some(&note_with(CROP_AREA, Value::Short(vec![1, 2, 3, 4])))), None);
        assert_eq!(maker_black(None), None);
    }

    /// The white-balance gain window (`0.1 < v < 10`, strict) for red and for blue, the count, and that extra
    /// values are ignored.
    #[test]
    fn maker_wb_window_is_pinned_at_each_edge() {
        let wb = |v: Vec<f64>| maker_wb(Some(&note_with(WB_RB_LEVELS, Value::Double(v))));
        assert_eq!(wb(vec![1.5, 1.25]), Some([1.5, 1.0, 1.25]));
        assert_eq!(wb(vec![1.5, 1.25, 7.0, -3.0]), Some([1.5, 1.0, 1.25]), "values after the pair are not read");
        for slot in 0..2 {
            for (v, accepted) in [
                (0.0, false),
                (-1.5, false),
                (0.1, false),
                (0.100_000_1, true),
                (9.999_999, true),
                (10.0, false),
                (10.000_001, false),
                (f64::NAN, false),
                (f64::INFINITY, false),
            ] {
                let mut pair = [1.5, 1.25];
                pair[slot] = v;
                assert_eq!(wb(pair.to_vec()).is_some(), accepted, "slot {slot}, value {v}");
            }
        }
        assert_eq!(wb(vec![1.5]), None);
        assert_eq!(maker_wb(None), None);
    }

    /// A black level with 1 to 3 or 5 values, or a white balance with one value or out of its window, is not read
    /// and the next source takes over (silently, by design: pinned here).
    #[test]
    fn unreadable_maker_levels_fall_through_to_the_next_source() {
        let (w, h) = (16usize, 6usize);
        let px: Vec<u16> = (0..w * h).map(|i| (200 + i * 131 % 3800) as u16).collect();
        let strip = words32(&px, w, ByteOrder::Little);
        let decode = |mn| crate::decode(&nef_in(ByteOrder::Little, 1, 12, vec![strip.clone()], w as u32, h as u32, h as u32, Some(mn))).unwrap();
        for n in [1usize, 2, 3, 5] {
            let mut mn = nrw_note(200);
            mn.set(BLACK_LEVEL, Value::Short(vec![400; n]));
            assert_eq!(decode(mn).black.values, vec![200.0], "{n} black values: the NRW block's level");
        }
        let mut mn = nrw_note(200);
        mn.set(BLACK_LEVEL, Value::Short(vec![400, 404, 408, 16384]));
        assert_eq!(decode(mn).black.values, vec![200.0], "one value at the limit");
        // ColorBalance `0103` (levels R, G, B, G from byte 20): 555 / 256 and 388 / 256
        let color_balance = |levels: [u16; 4]| {
            let mut b = b"0103".to_vec();
            b.resize(20, 0);
            b.extend(levels.iter().flat_map(|v| v.to_le_bytes()));
            b.resize(140, 0);
            b
        };
        let with = |rb: Option<Value>, levels: [u16; 4]| {
            let mut mn = IfdBuilder::new();
            mn.set(COLOR_BALANCE, Value::Undefined(color_balance(levels)));
            if let Some(rb) = rb {
                mn.set(WB_RB_LEVELS, rb);
            }
            decode(mn).wb_multipliers
        };
        let from_block = Some([555.0 / 256.0, 1.0, 388.0 / 256.0]);
        let good = [555, 256, 388, 256];
        assert_eq!(with(None, good), from_block);
        assert_eq!(with(Some(Value::Rational(vec![(3, 2)])), good), from_block, "one value");
        assert_eq!(with(Some(Value::Rational(vec![(3, 2), (10, 1)])), good), from_block, "blue at the limit");
        assert_eq!(with(Some(Value::Rational(vec![(1, 10), (5, 4)])), good), from_block, "red at the limit");
        assert_eq!(with(Some(Value::Rational(vec![(3, 2), (5, 4)])), good), Some([1.5, 1.0, 1.25]));
        // the ColorBalance ratios have the same window: 25 / 250 = 0.1 and 2500 / 250 = 10 are out, a step inside is in
        assert_eq!(with(None, [25, 250, 388, 250]), None);
        assert_eq!(with(None, [26, 250, 388, 250]), Some([26.0 / 250.0, 1.0, 388.0 / 250.0]));
        assert_eq!(with(None, [555, 250, 2500, 250]), None);
        assert_eq!(with(None, [555, 250, 2499, 250]), Some([555.0 / 250.0, 1.0, 2499.0 / 250.0]));
    }

    /// An E5700-style CYGM file whose maker note carries `0x003d`: its three-colour output has no use for the four
    /// mosaic sites' levels, so the black stays one value, which fits `RawImage::check` (it used to be four values
    /// for three-sample pixels, read back as the first value at some sites and its neighbours' at others).
    #[test]
    fn a_cygm_files_black_level_fits_its_three_sample_pixels() {
        let (w, h) = (16usize, 8usize);
        let words: Vec<u8> = (0..w * h).flat_map(|i| (500 + (i % 7) as u16 * 30 + (i / w) as u16 * 20).to_be_bytes()).collect();
        let mut raw = cfa_ifd(1, 12, vec![words], w as u32, h as u32, h as u32);
        raw.set(t::CFA_PATTERN_EP, Value::Byte(coolpix::CYGM_PATTERN.to_vec()));
        let mut mn = IfdBuilder::new();
        mn.set(BLACK_LEVEL, Value::Short(vec![400, 404, 408, 412]));
        let img = crate::decode(&nef_raw_in(ByteOrder::Big, "E5700", raw, Some(mn))).unwrap();
        assert_eq!((img.cpp, img.cfa.is_none()), (3, true));
        assert!(img.black.fits(img.cpp), "{:?}", img.black);
        assert_eq!(img.black.values.len(), 1);
        img.validate().unwrap();
        // and the DNG written from it reads back with the same black at every site
        let back = crate::decode(&crate::write_dng(&img, &Default::default()).unwrap()).unwrap();
        for s in 0..3 {
            assert_eq!(back.black.at(3, 5, s, 3), img.black.at(3, 5, s, 3));
        }
    }

    /// The header probe of an uncompressed NEF unpacks the first `MASK_ROWS` rows only, but the file's whole-image limits
    /// (sample count, a strip for every row) are checked either way: what the full decode refuses, the probe refuses
    /// with the same kind of error, instead of importing an editable raw that fails at the first render.
    #[test]
    fn the_probe_of_an_uncompressed_nef_applies_the_whole_images_limits() {
        let (w, rps) = (16usize, 128usize);
        let strip = |rows: usize| -> Vec<u8> { (0..w * rows).flat_map(|i| (100 + i as u16).to_be_bytes()).collect() };
        let file = |h: u32, strips: usize| nef(1, 14, (0..strips).map(|_| strip(rps)).collect(), w as u32, h, rps as u32);
        // a healthy file: both modes agree
        let good = file(256, 2);
        assert_eq!(decode(&good, Mode::Header).unwrap().info(), decode(&good, Mode::Full).unwrap().info());
        // a strip table that stops below the probe's rows: 3 strips of the 4 rows 256 .. 512 need
        let short = file(512, 3);
        assert!(matches!(decode(&short, Mode::Full), Err(RawError::Corrupt(_))));
        assert!(matches!(decode(&short, Mode::Header), Err(RawError::Corrupt(_))), "{:?}", decode(&short, Mode::Header).map(|r| r.info()));
        // a header claiming far more samples than the decoder takes
        let huge = file(1 << 28, 1);
        assert!(matches!(decode(&huge, Mode::Full), Err(RawError::Limit(_))));
        assert!(matches!(decode(&huge, Mode::Header), Err(RawError::Limit(_))));
        // the same header with a height inside the limits and every strip present is fine in both modes
        let exact = file(3 * rps as u32, 3);
        assert!(decode(&exact, Mode::Header).is_ok() && decode(&exact, Mode::Full).is_ok());
    }

    /// The file with its (first) strip copied to the end and the strip offset pointed at the copy, so cutting the
    /// file short cuts the strip and not the IFD behind it. Big-endian fixtures only.
    fn with_strip_last(mut bytes: Vec<u8>) -> Vec<u8> {
        let tiff = Tiff::parse(&bytes).unwrap();
        let c = raw_ifd(&tiff).unwrap().image().unwrap().chunks(bytes.len() as u64)[0];
        // (the inline value of the one-strip offset entry)
        let at = raw_ifd(&tiff).unwrap().get(t::STRIP_OFFSETS).unwrap().offset as usize;
        let copy = bytes[c.offset as usize..(c.offset + c.len) as usize].to_vec();
        let new = bytes.len();
        bytes[at..at + 4].copy_from_slice(&(new as u32).to_be_bytes());
        bytes.extend(copy);
        let tiff = Tiff::parse(&bytes).unwrap();
        assert_eq!(raw_ifd(&tiff).unwrap().image().unwrap().chunks(bytes.len() as u64)[0].offset, new as u64, "the offset was patched");
        bytes
    }

    /// What a strip that runs past the end of the file means, per layout (one rule each, said in the code): the High
    /// Efficiency codestream only decodes whole, so a cut-off strip is corrupt in the probe and the decode alike; a
    /// table-less packed strip decodes what is there and leaves the missing samples black.
    #[test]
    fn a_strip_cut_off_by_the_end_of_the_file_is_corrupt_for_he_and_salvaged_when_packed() {
        // High Efficiency: whole or nothing, in both modes
        let he = with_strip_last(nef_in(ByteOrder::Big, 34713, 14, vec![nefhe::tests::fixture(70, 12)], 70, 12, 12, None));
        assert!(decode(&he, Mode::Header).is_ok() && decode(&he, Mode::Full).is_ok());
        let cut = &he[..he.len() - 3];
        assert!(matches!(decode(cut, Mode::Header), Err(RawError::Corrupt(_))), "probe: {:?}", decode(cut, Mode::Header).map(|r| r.width));
        assert!(matches!(decode(cut, Mode::Full), Err(RawError::Corrupt(_))), "decode");
        // packed: 14-bit rows of 12 samples padded to 32 bytes (21 of them data), 4 rows
        let (w, h, stride) = (12usize, 4usize, 32usize);
        let samples: Vec<u16> = (0..w * h).map(|i| (i as u16 * 37 + 5) & 0x3fff).collect();
        let packed = with_strip_last(nef(t::compression::NIKON, 14, vec![pack_lsb(&samples, 14, stride, w)], w as u32, h as u32, h as u32));
        let decoded = |bytes: &[u8]| match crate::decode(bytes).unwrap().data {
            RawData::U16(d) => d,
            other => panic!("{other:?}"),
        };
        assert_eq!(decoded(&packed), samples);
        // 16 of the last row's 21 data bytes are left (the 11 bytes of its padding are cut too): its first 9 samples
        // are intact, the 10th is a fragment, and the rest are black
        let short = decoded(&packed[..packed.len() - 11 - 5]);
        assert_eq!(short.len(), w * h);
        assert_eq!(short[..w * 3 + 9], samples[..w * 3 + 9]);
        assert!(short[w * 3 + 10..].iter().all(|v| *v == 0));
        // a strip that starts at the end of the file has nothing to salvage
        assert!(matches!(crate::decode(&packed[..packed.len() - stride * h]), Err(RawError::Corrupt(_))));
    }

    /// An uncompressed raw IFD with more than one sample per pixel is no mosaic: refused by the header probe as by the
    /// full decode (the probe used to pass it, and the decode failed on the data length).
    #[test]
    fn an_uncompressed_raw_with_several_samples_per_pixel_is_refused_in_both_modes() {
        let (w, h) = (16usize, 4usize);
        let file = |spp: u16| {
            let mut raw = cfa_ifd(1, 14, vec![vec![0x10; w * h * 2 * spp as usize]], w as u32, h as u32, h as u32);
            raw.set(t::SAMPLES_PER_PIXEL, Value::Short(vec![spp]));
            raw.set(t::BITS_PER_SAMPLE, Value::Short(vec![14; spp as usize]));
            nef_raw_in(ByteOrder::Big, "NIKON TEST", raw, None)
        };
        for spp in [2u16, 3, 4] {
            for mode in [Mode::Header, Mode::Full] {
                assert!(matches!(decode(&file(spp), mode), Err(RawError::Unsupported(_))), "{spp} samples, {mode:?}");
            }
        }
        assert!(decode(&file(1), Mode::Header).is_ok() && decode(&file(1), Mode::Full).is_ok());
    }

    /// The masked-column test at its edges: the threshold is the smaller of 1% of the nominal white and a tenth of
    /// the interior's mean, a column is trimmed below it and not at it, and at most 64 columns go. The interior mean
    /// is a mean (it used to be a sum over 32 columns divided by 32 whatever their number: 3% high at 4930 wide).
    #[test]
    fn masked_column_threshold_and_cap_are_pinned_at_their_edges() {
        let rows = 4usize;
        let frame = |w: usize, interior: u16, tail: u16, tail_cols: usize| -> Vec<u16> {
            (0..w * rows).map(|i| if i % w >= w - tail_cols { tail } else { interior }).collect()
        };
        // 14-bit: 1% of 16383 is 163.83, so a tenth of an interior of 600 (60) is the threshold
        // (4930: the interior's step lands on 33 columns, not 32)
        for w in [256usize, 4930] {
            assert_eq!(trailing_masked_columns(&frame(w, 600, 59, 8), w, 14), w - 8, "w {w}: 59 < 60 is masked");
            assert_eq!(trailing_masked_columns(&frame(w, 600, 60, 8), w, 14), w, "w {w}: 60 is not below 60");
            assert_eq!(trailing_masked_columns(&frame(w, 600, 61, 8), w, 14), w, "w {w}: 61 is image");
        }
        // an interior of 10000 would put a tenth at 1000; the 1% of a 12-bit white (40.95) is lower and is the threshold
        assert_eq!(trailing_masked_columns(&frame(256, 3000, 40, 8), 256, 12), 248);
        assert_eq!(trailing_masked_columns(&frame(256, 3000, 41, 8), 256, 12), 256);
        // at most 64 columns, from the right: 64 dark ones go, 65 leave one behind (and the width stays even)
        assert_eq!(trailing_masked_columns(&frame(256, 600, 0, 64), 256, 14), 192);
        assert_eq!(trailing_masked_columns(&frame(256, 600, 0, 65), 256, 14), 192);
        assert_eq!(trailing_masked_columns(&frame(256, 600, 0, 63), 256, 14), 192, "63 dark columns: 193 rounded down to even");
        assert_eq!(trailing_masked_columns(&frame(256, 600, 0, 62), 256, 14), 194);
        // below 128 wide nothing is trimmed, at 128 it is
        assert_eq!(trailing_masked_columns(&frame(127, 600, 0, 8), 127, 14), 127);
        assert_eq!(trailing_masked_columns(&frame(128, 600, 0, 8), 128, 14), 120);
    }

    /// How many of the top rows the masked-column test averages, pinned by the share of masked rows that tips a
    /// column under a tenth of an interior of 600: the tail is dark on the first `n` rows and 600 below them, so its
    /// mean over R rows is 600 * (R - n) / R, under 60 only when `n` is over 0.9 R. 116 of 128 rows tip it, and
    /// would not tip 129 rows; 115 do not tip 128 and would tip 127.
    #[test]
    fn masked_columns_average_exactly_the_first_128_rows() {
        let (w, rows) = (256usize, 200usize);
        let tail_dark_for = |n: usize| -> Vec<u16> { (0..w * rows).map(|i| if i % w >= w - 8 && i / w < n { 0 } else { 600 }).collect() };
        assert_eq!(trailing_masked_columns(&tail_dark_for(116), w, 14), w - 8, "116 of the first 128 rows dark");
        assert_eq!(trailing_masked_columns(&tail_dark_for(115), w, 14), w, "115 of the first 128 rows dark");
        // the rows below the 128th are not looked at at all: all dark down there changes nothing
        let late_dark: Vec<u16> = (0..w * rows).map(|i| if i % w >= w - 8 && i / w >= 128 { 0 } else { 600 }).collect();
        assert_eq!(trailing_masked_columns(&late_dark, w, 14), w);
    }

    /// The nominal white the 1% threshold takes is the depth's, but never beyond 16 bits (a depth over 16 is refused
    /// elsewhere; here it must not shift out of range or raise the threshold with it).
    #[test]
    fn masked_column_white_is_capped_at_16_bits() {
        let frame = |tail: u16| -> Vec<u16> { (0..256 * 4).map(|i| if i % 256 >= 248 { tail } else { 60000 }).collect() };
        // 1% of 65535 is 655.35, a tenth of the interior 6000: 700 is image, 600 is masked
        assert_eq!(trailing_masked_columns(&frame(700), 256, 16), 256);
        assert_eq!(trailing_masked_columns(&frame(600), 256, 16), 248);
        assert_eq!(trailing_masked_columns(&frame(700), 256, 20), 256, "a depth over 16 takes the 16-bit white");
    }

    /// A measured body's crop is used when it fits the trimmed active width, at equality included: the D7000's area
    /// ends at column 4936, so 56 masked columns (active width 4936) keep it and 58 (4934) lose it.
    #[test]
    fn a_measured_crop_that_just_fits_the_trimmed_width_is_used() {
        let (w, h) = (4992usize, 3280usize);
        let decode_with_masked = |masked: usize| {
            let px: Vec<u8> = (0..w * h).flat_map(|i| (if i % w >= w - masked { 0u16 } else { 600 }).to_be_bytes()).collect();
            crate::decode(&nef_model_in(ByteOrder::Big, "NIKON D7000", 1, 14, vec![px], w as u32, h as u32, h as u32, None)).unwrap()
        };
        let fits = decode_with_masked(56);
        assert_eq!((fits.active_area.width, fits.crop), (4936, Rect::new(8, 8, 4928, 3264)));
        let loses = decode_with_masked(58);
        assert_eq!((loses.active_area.width, loses.crop), (4934, Rect::new(0, 0, 4934, h)));
    }

    /// The packed-12-bit rule for an uncompressed strip: a row of 12 to under 13 bits a sample is a byte stream, 13 and
    /// over is no layout we know (`Unsupported`), and a row of two bytes a sample is 16-bit words.
    #[test]
    fn uncompressed_12_bit_packing_is_chosen_by_row_size() {
        let (w, h) = (16usize, 4usize);
        let file = |bytes_per_row: usize| nef(1, 12, vec![vec![0; bytes_per_row * h]], w as u32, h as u32, h as u32);
        for (bytes_per_row, ok) in [(23, false), (24, true), (25, true), (26, false), (31, false), (32, true)] {
            assert_eq!(crate::decode(&file(bytes_per_row)).is_ok(), ok, "{bytes_per_row} bytes for a 16-sample row (13 bits is 26)");
        }
        assert!(matches!(crate::decode(&file(26)), Err(RawError::Unsupported(_))));
    }

    /// The NRW block's black level is taken below a quarter of the sample range and not at it (1024 of 12 bits).
    #[test]
    fn nrw_black_window_is_a_quarter_of_the_range() {
        let (w, h) = (16usize, 6usize);
        let px: Vec<u16> = (0..w * h).map(|i| (200 + i * 131 % 3800) as u16).collect();
        let strip = words32(&px, w, ByteOrder::Little);
        let black = |v: u32| {
            crate::decode(&nef_in(ByteOrder::Little, 1, 12, vec![strip.clone()], w as u32, h as u32, h as u32, Some(nrw_note(v))))
                .unwrap()
                .black
                .values
        };
        assert_eq!(black(1023), vec![1023.0]);
        assert_eq!(black(1024), vec![0.0]);
        assert_eq!(black(1025), vec![0.0]);
        assert_eq!(black(0), vec![0.0]);
        assert_eq!(black(1), vec![1.0]);
    }

    /// The four levels are colours (R, G1, G2, B); on any mosaic they land on that colour's sites, G1 being the green
    /// that shares a row with the red. A layout that isn't a Bayer cell gets their mean everywhere.
    #[test]
    fn maker_black_is_laid_out_by_colour_on_every_mosaic() {
        let (w, h) = (16usize, 4usize);
        let words: Vec<u8> = (0..w * h).flat_map(|i| (100 + i as u16).to_be_bytes()).collect();
        let black = |pattern: [u8; 4], bits: u16| {
            let mut raw = cfa_ifd(1, bits, vec![words.clone()], w as u32, h as u32, h as u32);
            raw.set(t::CFA_PATTERN_EP, Value::Byte(pattern.to_vec()));
            let mut mn = IfdBuilder::new();
            // R, G1, G2, B
            mn.set(BLACK_LEVEL, Value::Short(vec![400, 404, 408, 412]));
            let img = crate::decode(&nef_raw_in(ByteOrder::Big, "NIKON TEST", raw, Some(mn))).unwrap();
            assert_eq!((img.black.repeat_rows, img.black.repeat_cols), (2, 2));
            img.black.values
        };
        // sites in raster order
        assert_eq!(black([0, 1, 1, 2], 14), vec![400.0, 404.0, 408.0, 412.0], "RGGB");
        assert_eq!(black([2, 1, 1, 0], 14), vec![412.0, 408.0, 404.0, 400.0], "BGGR");
        assert_eq!(black([1, 0, 2, 1], 14), vec![404.0, 400.0, 412.0, 408.0], "GRBG");
        assert_eq!(black([1, 2, 0, 1], 14), vec![408.0, 412.0, 400.0, 404.0], "GBRG");
        // 12-bit files carry the same tag in 14-bit units
        assert_eq!(black([0, 1, 1, 2], 12), vec![100.0, 101.0, 102.0, 103.0]);
        // not one red, one blue and a green on each row: the mean, 406
        assert_eq!(black([0, 0, 1, 2], 14), vec![406.0; 4]);
        assert_eq!(black([0, 2, 1, 1], 14), vec![406.0; 4], "red and blue in one row");
        assert_eq!(black([1, 1, 0, 2], 14), vec![406.0; 4], "both greens in one row");
    }

    /// A missing or malformed colour-filter layout reads as RGGB (the layout of every measured body); a valid one,
    /// whatever it is, is kept. Pinned, since nothing in the file says the layout was assumed.
    #[test]
    fn an_absent_or_malformed_colour_filter_layout_is_read_as_rggb() {
        let (w, h) = (16usize, 4usize);
        let words: Vec<u8> = (0..w * h).flat_map(|i| (100 + i as u16).to_be_bytes()).collect();
        let layout = |dim: Option<Vec<u16>>, pattern: Option<Vec<u8>>| {
            let mut raw = raw_ifd_without_layout(1, 14, vec![words.clone()], w as u32, h as u32, h as u32);
            if let Some(d) = dim {
                raw.set(t::CFA_REPEAT_PATTERN_DIM, Value::Short(d));
            }
            if let Some(p) = pattern {
                raw.set(t::CFA_PATTERN_EP, Value::Byte(p));
            }
            let img = crate::decode(&nef_raw_in(ByteOrder::Big, "NIKON TEST", raw, None)).unwrap();
            img.cfa.map(|c| c.name())
        };
        let name = |s: &str| Some(s.to_string());
        assert_eq!(layout(Some(vec![2, 2]), Some(vec![0, 1, 1, 2])), name("RGGB"));
        for (dim, pattern, expected) in
            [(vec![2, 2], vec![2, 1, 1, 0], "BGGR"), (vec![2, 2], vec![1, 0, 2, 1], "GRBG"), (vec![2, 2], vec![1, 2, 0, 1], "GBRG")]
        {
            assert_eq!(layout(Some(dim), Some(pattern)), name(expected));
        }
        // each malformation, against a pattern that is not RGGB, so a silent substitute shows
        let bggr = vec![2u8, 1, 1, 0];
        assert_eq!(layout(None, None), name("RGGB"), "no tags");
        assert_eq!(layout(Some(vec![2, 2]), None), name("RGGB"), "no pattern");
        assert_eq!(layout(None, Some(bggr.clone())), name("RGGB"), "no repeat dimensions");
        assert_eq!(layout(Some(vec![2, 2]), Some(vec![2, 1, 0])), name("RGGB"), "pattern of length 3");
        assert_eq!(layout(Some(vec![2, 2]), Some(vec![2, 1, 1, 0, 1])), name("RGGB"), "pattern of length 5");
        assert_eq!(layout(Some(vec![2, 2]), Some(vec![2, 1, 1, 3])), name("RGGB"), "colour index 3");
        assert_eq!(layout(Some(vec![2, 4]), Some(bggr.clone())), name("RGGB"), "a 2 x 4 repeat");
        assert_eq!(layout(Some(vec![4, 4]), Some(bggr.clone())), name("RGGB"), "a 4 x 4 repeat");
        assert_eq!(layout(Some(vec![2]), Some(bggr)), name("RGGB"), "one repeat dimension");
    }

    #[test]
    fn uncompressed_word16_and_packed12() {
        let (w, h) = (16usize, 6usize);
        let px: Vec<u16> = (0..w * h).map(|i| (i * 131 % 4096) as u16).collect();
        let words: Vec<u8> = px.iter().flat_map(|v| v.to_be_bytes()).collect();
        let bytes = nef(1, 12, words.chunks(w * 2 * 3).map(|c| c.to_vec()).collect(), w as u32, h as u32, 3);
        assert_eq!(crate::probe(&bytes), Some(RawFormat::Nef));
        let r = crate::decode(&bytes).unwrap();
        assert_eq!(r.data, RawData::U16(px.clone()));
        assert_eq!(r.cfa.as_ref().unwrap().name(), "BGGR");
        // 12-bit MSB packed
        let mut packed = Vec::new();
        for pair in px.chunks(2) {
            let (a, b) = (pair[0] as u32, pair[1] as u32);
            let v = (a << 12) | b;
            packed.extend_from_slice(&[(v >> 16) as u8, (v >> 8) as u8, v as u8]);
        }
        let bytes = nef(1, 12, vec![packed], w as u32, h as u32, h as u32);
        assert_eq!(crate::decode(&bytes).unwrap().data, RawData::U16(px));
    }

    /// An NRW data block (`"NRW 0104"`, fields from byte 8) with `black` at byte `0x20`, as a maker note.
    fn nrw_note(black: u32) -> IfdBuilder {
        let mut block = b"NRW 0104".to_vec();
        block.resize(0x20, 0);
        block.extend_from_slice(&black.to_le_bytes());
        block.resize(0x40, 0);
        let mut mn = IfdBuilder::new();
        mn.set(NRW_DATA, Value::Undefined(block));
        mn
    }

    /// 12-bit samples as an MSB-first bit stream inside 32-bit words in `order` (rows are whole words).
    fn words32(px: &[u16], w: usize, order: ByteOrder) -> Vec<u8> {
        let mut out = Vec::new();
        for row in px.chunks(w) {
            let stream = row.iter().fold(Vec::new(), |mut bits: Vec<bool>, v| {
                bits.extend((0..12).rev().map(|b| v >> b & 1 == 1));
                bits
            });
            for word in stream.chunks(32) {
                let v = word.iter().enumerate().fold(0u32, |a, (i, b)| a | (*b as u32) << (31 - i));
                out.extend_from_slice(&match order {
                    ByteOrder::Little => v.to_le_bytes(),
                    ByteOrder::Big => v.to_be_bytes(),
                });
            }
        }
        out
    }

    #[test]
    fn nrw_padded_strip_keeps_32_bit_word_packing() {
        // 16 x 6 12-bit samples are 24 bytes a row; a strip padded past the last row must not change the packing
        let (w, h) = (16usize, 6usize);
        let px: Vec<u16> = (0..w * h).map(|i| (200 + i * 131 % 3800) as u16).collect();
        let mut packed = words32(&px, w, ByteOrder::Little);
        packed.extend_from_slice(&[0u8; 6]);
        let r = crate::decode(&nef_in(ByteOrder::Little, 1, 12, vec![packed], w as u32, h as u32, h as u32, Some(nrw_note(0)))).unwrap();
        assert_eq!(r.data, RawData::U16(px));
    }

    /// The NRW block selects 32-bit word packing only for a row whose 12-bit bytes are a whole number of words, and a strip's
    /// padding reaches 13 bits a sample (an unknown layout) at two bytes a row: pinned as the code stands, so a change to
    /// either rule shows up. 16 samples are 24 bytes a row (a multiple of 4); 10 are 15 (not); 13 bits of 16 is 26.
    #[test]
    fn nrw_word_packing_needs_whole_words_and_padding_stops_at_two_bytes_a_row() {
        let decode = |w: usize, bytes: Vec<u8>, nrw: bool| {
            crate::decode(&nef_in(ByteOrder::Little, 1, 12, vec![bytes], w as u32, 6, 6, nrw.then(|| nrw_note(0))))
        };
        // 10 samples a row = 15 bytes, not whole words: the NRW block changes nothing, it is the byte stream either way
        let stream: Vec<u8> = (0..15 * 6).map(|i| (i * 37 % 251) as u8).collect();
        let (with, without) = (decode(10, stream.clone(), true).unwrap(), decode(10, stream, false).unwrap());
        assert_eq!(with.data, without.data, "15 bytes a row is not 32-bit words even with the NRW block");
        // 16 samples a row = 24 bytes: whole words. Eleven padding bytes (25 bytes a row over six rows) still read as words;
        // twelve make 26, which is 13 bits a sample: refused as an unknown layout, with the block or without
        let px: Vec<u16> = (0..16 * 6).map(|i| (200 + i * 131 % 3800) as u16).collect();
        let padded = |pad: usize| {
            let mut b = words32(&px, 16, ByteOrder::Little);
            b.extend(std::iter::repeat_n(0u8, pad));
            b
        };
        assert_eq!(decode(16, padded(11), true).unwrap().data, RawData::U16(px.clone()));
        assert!(matches!(decode(16, padded(12), true), Err(RawError::Unsupported(_))));
        assert!(matches!(decode(16, padded(12), false), Err(RawError::Unsupported(_))));
        assert!(decode(16, padded(11), false).is_ok(), "without the block the same 25-byte rows are a byte stream");
    }

    #[test]
    fn nrw_block_selects_32_bit_word_packing_and_supplies_the_black_level() {
        let (w, h) = (16usize, 6usize);
        let px: Vec<u16> = (0..w * h).map(|i| (200 + i * 131 % 3800) as u16).collect();
        let packed = words32(&px, w, ByteOrder::Little);
        assert_eq!(packed.len(), w * h * 3 / 2);
        let decode = |note: Option<IfdBuilder>| {
            crate::decode(&nef_in(ByteOrder::Little, 1, 12, vec![packed.clone()], w as u32, h as u32, h as u32, note)).unwrap()
        };
        let r = decode(Some(nrw_note(200)));
        assert_eq!(r.data, RawData::U16(px.clone()));
        assert_eq!(r.black.values, vec![200.0]);
        assert_eq!(decode(Some(nrw_note(0))).black.values, vec![0.0]);
        // an implausible field is not a black level
        assert_eq!(decode(Some(nrw_note(60000))).black.values, vec![0.0]);
        // without the block the same bytes are an MSB-first byte stream
        let plain = decode(None);
        assert_ne!(plain.data, RawData::U16(px));
        assert_eq!(plain.black.values, vec![0.0]);
        // the maker-note black level (14-bit units) wins when present
        let mut both = nrw_note(200);
        both.set(BLACK_LEVEL, Value::Short(vec![400, 404, 408, 412]));
        // (this fixture's mosaic is BGGR, so the colour order R, G1, G2, B runs backwards over its sites)
        assert_eq!(decode(Some(both)).black.values, vec![103.0, 102.0, 101.0, 100.0]);
    }

    /// Issue #1273: the D2H (ColorBalance `0102`, RGGB from byte 10) and the D70 / D70s (`0103`, RGBG from byte 20)
    /// write no `0x000c`; their as-shot levels come from the ColorBalance block, in the maker note's byte order.
    #[test]
    fn as_shot_white_balance_from_the_color_balance_block() {
        let (w, h) = (16usize, 4usize);
        let words: Vec<u8> = (0..w * h).flat_map(|i| (100 + i as u16).to_be_bytes()).collect();
        let block = |order: ByteOrder, version: &[u8; 4], at: usize, levels: [u16; 4]| {
            let mut b = version.to_vec();
            b.resize(at, 0);
            for v in levels {
                b.extend_from_slice(&match order {
                    ByteOrder::Little => v.to_le_bytes(),
                    ByteOrder::Big => v.to_be_bytes(),
                });
            }
            b.resize(140, 0);
            b
        };
        let wb = |order: ByteOrder, cb: Option<Vec<u8>>, rb: Option<[u32; 4]>| {
            let mut mn = IfdBuilder::new();
            if let Some(cb) = cb {
                mn.set(COLOR_BALANCE, Value::Undefined(cb));
            }
            if let Some([rn, rd, bn, bd]) = rb {
                mn.set(WB_RB_LEVELS, Value::Rational(vec![(rn, rd), (bn, bd), (1, 1), (1, 1)]));
            }
            crate::decode(&nef_in(order, 1, 14, vec![words.clone()], w as u32, h as u32, h as u32, Some(mn))).unwrap().wb_multipliers
        };
        let d2h = [563, 256, 256, 373];
        let d70 = [555, 256, 388, 256];
        for order in [ByteOrder::Big, ByteOrder::Little] {
            assert_eq!(wb(order, Some(block(order, b"0102", 10, d2h)), None), Some([563.0 / 256.0, 1.0, 373.0 / 256.0]));
            assert_eq!(wb(order, Some(block(order, b"0103", 20, d70)), None), Some([555.0 / 256.0, 1.0, 388.0 / 256.0]));
        }
        // greens that differ are averaged
        assert_eq!(wb(ByteOrder::Big, Some(block(ByteOrder::Big, b"0102", 10, [520, 250, 270, 390])), None), Some([2.0, 1.0, 1.5]));
        // the D50's `0205` (and later) blocks are enciphered: not read as plain levels
        assert_eq!(wb(ByteOrder::Big, Some(block(ByteOrder::Big, b"0205", 10, d2h)), None), None);
        // implausible or truncated levels are no white balance
        assert_eq!(wb(ByteOrder::Big, Some(block(ByteOrder::Big, b"0103", 20, [555, 0, 388, 0])), None), None);
        assert_eq!(wb(ByteOrder::Big, Some(block(ByteOrder::Big, b"0102", 10, [5000, 256, 256, 373])), None), None);
        assert_eq!(wb(ByteOrder::Big, Some(b"0102\0\0\0\0\0\0\x02\x33".to_vec()), None), None);
        // WB_RBLevels wins when present
        assert_eq!(wb(ByteOrder::Big, Some(block(ByteOrder::Big, b"0102", 10, d2h)), Some([3, 2, 5, 4])), Some([1.5, 1.0, 1.25]));
    }

    /// The header probe (the import path) reports the same as-shot white balance as the full decode.
    #[test]
    fn color_balance_white_balance_survives_the_header_probe() {
        let (w, h) = (16usize, 4usize);
        let words: Vec<u8> = (0..w * h).flat_map(|i| (100 + i as u16).to_be_bytes()).collect();
        let mut block = b"0103".to_vec();
        block.resize(20, 0);
        block.extend([555u16, 256, 388, 256].iter().flat_map(|v| v.to_be_bytes()));
        block.resize(140, 0);
        let mut mn = IfdBuilder::new();
        mn.set(COLOR_BALANCE, Value::Undefined(block));
        let bytes = nef_with_note(1, 14, vec![words], w as u32, h as u32, h as u32, Some(mn));
        let full = crate::decode(&bytes).unwrap();
        assert_eq!(full.wb_multipliers, Some([555.0 / 256.0, 1.0, 388.0 / 256.0]));
        assert_eq!(crate::probe_info(&bytes).unwrap().wb_multipliers, full.wb_multipliers);
    }

    /// A Coolpix-style file: model `model`, `pattern` as the colour-filter tag, one strip of 12-bit MSB-first samples.
    fn coolpix_file(model: &str, pattern: [u8; 4], w: usize, h: usize, strip_px: &[u16]) -> Vec<u8> {
        coolpix_file_version(model, pattern, w, h, strip_px, &[0, 2, 0, 0])
    }

    fn coolpix_file_with_preview(model: &str, pattern: [u8; 4], w: usize, h: usize, strip_px: &[u16], preview_px: &[u16]) -> Vec<u8> {
        coolpix_file_with_preview_tweaked(model, pattern, w, h, strip_px, preview_px, &|_, _| {})
    }

    /// [`coolpix_file_with_preview`] with `tweak` applied to IFD0 and the raw SubIFD (in that order) before they are written.
    fn coolpix_file_with_preview_tweaked(
        model: &str,
        pattern: [u8; 4],
        w: usize,
        h: usize,
        strip_px: &[u16],
        preview_px: &[u16],
        tweak: &dyn Fn(&mut IfdBuilder, &mut IfdBuilder),
    ) -> Vec<u8> {
        let mut bytes = coolpix_file_tweaked(model, pattern, w, h, strip_px, &[0, 2, 0, 0], tweak);
        let mut rgb = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let (xx, yy) = (x & !1, y & !1);
                let light = (u32::from(preview_px[yy * w + xx])
                    + u32::from(preview_px[yy * w + xx + 1])
                    + u32::from(preview_px[(yy + 1) * w + xx])
                    + u32::from(preview_px[(yy + 1) * w + xx + 1])) as f32
                    / 4.0;
                let q = (light / 4095.0).sqrt().clamp(0.0, 1.0) * 255.0;
                rgb.extend([q as u8; 3]);
            }
        }
        let mut jpeg = Vec::new();
        jpeg_encoder::Encoder::new(&mut jpeg, 100).encode(&rgb, w as u16, h as u16, jpeg_encoder::ColorType::Rgb).unwrap();
        // A documented TIFF JPEG pointer is enough; append an extra IFD in the existing chain.
        let tiff = Tiff::parse(&bytes).unwrap();
        let ifd0 = &tiff.ifds[0];
        let next_pointer = ifd0.offset as usize + 2 + ifd0.entries.len() * 12;
        let preview_offset = bytes.len() as u32;
        // Little-endian IFD with two inline LONG entries and no next IFD.
        bytes.extend(2u16.to_le_bytes());
        for (tag, value) in [(t::JPEG_INTERCHANGE_FORMAT, preview_offset + 30), (t::JPEG_INTERCHANGE_FORMAT_LENGTH, jpeg.len() as u32)] {
            bytes.extend(tag.to_le_bytes());
            bytes.extend(4u16.to_le_bytes());
            bytes.extend(1u32.to_le_bytes());
            bytes.extend(value.to_le_bytes());
        }
        bytes.extend(0u32.to_le_bytes());
        bytes[next_pointer..next_pointer + 4].copy_from_slice(&preview_offset.to_le_bytes());
        bytes.extend(jpeg);
        bytes
    }

    fn coolpix_file_version(model: &str, pattern: [u8; 4], w: usize, h: usize, strip_px: &[u16], version: &[u8]) -> Vec<u8> {
        coolpix_file_tweaked(model, pattern, w, h, strip_px, version, &|_, _| {})
    }

    /// [`coolpix_file_version`] with `tweak` applied to IFD0 and the raw SubIFD (in that order) before they are written.
    fn coolpix_file_tweaked(
        model: &str,
        pattern: [u8; 4],
        w: usize,
        h: usize,
        strip_px: &[u16],
        version: &[u8],
        tweak: &dyn Fn(&mut IfdBuilder, &mut IfdBuilder),
    ) -> Vec<u8> {
        let mut packed = Vec::new();
        for pair in strip_px.chunks(2) {
            let v = (pair[0] as u32) << 12 | pair.get(1).copied().unwrap_or(0) as u32;
            packed.extend_from_slice(&[(v >> 16) as u8, (v >> 8) as u8, v as u8]);
        }
        let mut raw = IfdBuilder::new();
        raw.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![0]));
        raw.set(t::IMAGE_WIDTH, Value::Long(vec![w as u32]));
        raw.set(t::IMAGE_LENGTH, Value::Long(vec![h as u32]));
        raw.set(t::BITS_PER_SAMPLE, Value::Short(vec![12]));
        raw.set(t::COMPRESSION, Value::Short(vec![1]));
        raw.set(t::PHOTOMETRIC, Value::Short(vec![photometric::CFA]));
        raw.set(t::CFA_REPEAT_PATTERN_DIM, Value::Short(vec![2, 2]));
        raw.set(t::CFA_PATTERN_EP, Value::Byte(pattern.to_vec()));
        raw.set(t::ORIENTATION, Value::Short(vec![1]));
        raw.set_image(ImageData::Strips { rows_per_strip: h as u32, strips: vec![packed] });
        let mut ifd0 = IfdBuilder::new();
        ifd0.set(t::MAKE, Value::Ascii("NIKON".into()));
        ifd0.set(t::MODEL, Value::Ascii(model.into()));
        let mut note = IfdBuilder::new();
        note.set(0x0001, Value::Undefined(version.to_vec()));
        let mut maker = b"Nikon\0\x02\0\0\0".to_vec();
        maker.extend(TiffWriter::new(ByteOrder::Little, false).write(&[note]).unwrap());
        let mut exif = IfdBuilder::new();
        exif.set(t::MAKER_NOTE, Value::Undefined(maker));
        ifd0.set_child(t::EXIF_IFD, exif);
        tweak(&mut ifd0, &mut raw);
        ifd0.add_sub_ifd(raw);
        TiffWriter::new(ByteOrder::Little, false).write(&[ifd0]).unwrap()
    }

    /// The strip of a sensor image `img` with its even lines in the first (`first_even`) or the second field.
    pub(in crate::vendor) fn two_fields(img: &[u16], w: usize, h: usize, first_even: bool) -> Vec<u16> {
        let lines = |start: usize| (start..h).step_by(2).flat_map(|y| img[y * w..(y + 1) * w].to_vec()).collect::<Vec<u16>>();
        let (even, odd) = (lines(0), lines(1));
        if first_even { [even, odd].concat() } else { [odd, even].concat() }
    }

    /// A smooth scene with a little per-colour texture, sized like nothing in particular.
    pub(in crate::vendor) fn smooth_scene(w: usize, h: usize) -> Vec<u16> {
        (0..w * h)
            .map(|i| {
                let (x, y) = ((i % w) as f64 / w as f64, (i / w) as f64 / h as f64);
                (1800.0
                    + 600.0 * (y * 6.0 * std::f64::consts::PI).sin()
                    + 300.0 * (x * 4.0 * std::f64::consts::PI).cos() * (y * 4.0 * std::f64::consts::PI).sin()
                    + 1800.0 * y
                    + (i % 2) as f64 * 40.0) as u16
            })
            .collect()
    }

    #[test]
    fn stacked_fields_are_interleaved_for_every_body_that_writes_them() {
        let (w, h) = (96usize, 80usize);
        let img = smooth_scene(w, h);
        // E8400, E8800 and E5400 store the even lines first (and so does any model the table does not know)
        for model in ["E8400", "E8800", "E5400", "E99999"] {
            let stored = two_fields(&img, w, h, true);
            assert!(coolpix::fields_stacked(&stored, w, h, &[2, 1, 1, 0], true), "scene detector");
            let bytes = coolpix_file_with_preview(model, [2, 1, 1, 0], w, h, &stored, &img);
            assert!(coolpix::preview_confirms_fields(&bytes, &stored, w, h, true), "preview evidence");
            let r = crate::decode(&bytes).unwrap();
            assert_eq!((r.width, r.height, r.cpp), (w, h, 1), "{model}");
            assert_eq!(r.data, RawData::U16(img.clone()), "{model}");
            assert_eq!(r.cfa.as_ref().unwrap().name(), "BGGR", "{model}");
        }
    }

    /// The preview gate reads a file of up to 32 MiB (the bound on its work) and nothing larger: the same valid file
    /// confirms at exactly 32 MiB and not at one byte more.
    #[test]
    fn the_preview_gate_reads_files_up_to_32_mib_and_no_larger() {
        let (w, h) = (96usize, 80usize);
        let img = smooth_scene(w, h);
        let stored = two_fields(&img, w, h, true);
        let mut bytes = coolpix_file_with_preview("E8400", [2, 1, 1, 0], w, h, &stored, &img);
        assert!(coolpix::preview_confirms_fields(&bytes, &stored, w, h, true), "the file confirms before it is padded");
        bytes.resize(32 * 1024 * 1024, 0);
        assert!(coolpix::preview_confirms_fields(&bytes, &stored, w, h, true), "32 MiB exactly");
        bytes.push(0);
        assert!(!coolpix::preview_confirms_fields(&bytes, &stored, w, h, true), "32 MiB and a byte");
    }

    #[test]
    fn a_normal_frame_is_left_alone() {
        let (w, h) = (96usize, 80usize);
        let img = smooth_scene(w, h);
        let r = crate::decode(&coolpix_file("E8800", [2, 1, 1, 0], w, h, &img)).unwrap();
        assert_eq!(r.data, RawData::U16(img));
        // tiny frames are never stacked
        let (w, h) = (16usize, 8usize);
        let px: Vec<u16> = (0..w * h).map(|i| (i * 131 % 4096) as u16).collect();
        let r = crate::decode(&coolpix_file("E8400", [2, 1, 1, 0], w, h, &px)).unwrap();
        assert_eq!(r.data, RawData::U16(px));
    }

    #[test]
    fn stacked_field_header_and_full_decode_have_the_same_geometry() {
        let (w, h) = (160usize, 256usize);
        let mut img = smooth_scene(w, h);
        for row in img.chunks_mut(w) {
            row[w - 8..].fill(0);
        }
        for (model, pattern, first_even) in [("E8400", [2, 1, 1, 0], true), ("E5700", coolpix::CYGM_PATTERN, false)] {
            let bytes = coolpix_file_with_preview(model, pattern, w, h, &two_fields(&img, w, h, first_even), &img);
            let header = decode(&bytes, Mode::Header).unwrap();
            let full = decode(&bytes, Mode::Full).unwrap();
            assert_eq!(header.info(), full.info(), "{model}");
            assert!(matches!(header.data, RawData::U16(ref d) if d.is_empty()));
        }
    }

    #[test]
    fn a_neutral_horizon_in_a_normal_frame_is_not_interleaved() {
        let (w, h) = (160usize, 256usize);
        let image: Vec<u16> = (0..w * h).map(|i| (1000 + 2 * (i % w) + 2 * (i / w) + if i / w >= h / 2 { 2000 } else { 0 }) as u16).collect();
        let bytes = coolpix_file("E8800", [2, 1, 1, 0], w, h, &image);
        assert_eq!(crate::decode(&bytes).unwrap().data, RawData::U16(image));
    }

    #[test]
    fn coolpix_e5700_keeps_geometry_during_cygm_conversion() {
        let (w, h) = (128usize, 96usize);
        // ideal complementary filters over a neutral grey ramp: Y = C = M = 2 g, G = g in a cell Y C / G M
        let scene = smooth_scene(w, h);
        let img: Vec<u16> =
            (0..w * h).map(|i| scene[((i / w) & !1) * w + ((i % w) & !1)] / 2 * if (i / w) % 2 == 1 && i % 2 == 0 { 1 } else { 2 }).collect();
        // the E5700 stores the odd lines first
        let r = crate::decode(&coolpix_file_with_preview("E5700", [5, 3, 1, 4], w, h, &two_fields(&img, w, h, false), &img)).unwrap();
        assert_eq!((r.width, r.height, r.cpp), (w, h, 3));
        assert!(r.cfa.is_none());
        let (expected, _) = coolpix::cygm_to_rgb(&img, w, h, coolpix::CYGM_PATTERN).unwrap();
        assert!(r.data == RawData::U16(expected), "full decode retains the intended sensor geometry");
    }

    /// The CYGM conversion is taken for the colour-filter tag, not for a successful field de-interlace: with no
    /// preview to confirm the fields, the stored rows go through it as they are.
    #[test]
    fn cygm_conversion_runs_when_the_fields_were_not_interleaved() {
        let (w, h) = (128usize, 96usize);
        let scene = smooth_scene(w, h);
        let img: Vec<u16> =
            (0..w * h).map(|i| scene[((i / w) & !1) * w + ((i % w) & !1)] / 2 * if (i / w) % 2 == 1 && i % 2 == 0 { 1 } else { 2 }).collect();
        let stacked = two_fields(&img, w, h, false);
        let r = crate::decode(&coolpix_file("E5700", [5, 3, 1, 4], w, h, &stacked)).unwrap();
        assert_eq!((r.cpp, r.cfa.is_none()), (3, true));
        let (as_stored, _) = coolpix::cygm_to_rgb(&stacked, w, h, coolpix::CYGM_PATTERN).unwrap();
        assert!(r.data == RawData::U16(as_stored), "the stored rows, converted");
    }

    /// A maker note whose NRW block holds colour-temperature entry 0 = (kelvin, r, g1, g2, b) and, in its sixteenth entry,
    /// `mirror` (the kelvin again unless said otherwise).
    fn nrw_wb_note(kelvin: u32, r: u32, g1: u32, g2: u32, b: u32, mirror: Option<u32>) -> IfdBuilder {
        let mut block = b"NRW 0101".to_vec();
        block.resize(0x34, 0);
        for v in [kelvin, r, g1, g2, b] {
            block.extend_from_slice(&v.to_le_bytes());
        }
        block.resize(0x34 + 60, 0);
        block.extend_from_slice(&mirror.unwrap_or(kelvin).to_le_bytes());
        block.resize(0x80, 0);
        let mut mn = IfdBuilder::new();
        mn.set(NRW_DATA, Value::Undefined(block));
        mn
    }

    /// The white-balance multipliers a file with maker note `mn` (and no `0x000c`) decodes to.
    fn nrw_decoded_wb(mn: IfdBuilder) -> Option<[f32; 3]> {
        crate::decode(&nef_in(ByteOrder::Little, 1, 12, vec![vec![0; 144]], 16, 6, 6, Some(mn))).unwrap().wb_multipliers
    }

    /// Every gate of `nrw_wb` at, below and above its edge: kelvin 2000..=12000, red and blue 64..=2560, the first green
    /// exactly 512, the second within 8 of it either way. Each inclusive end is in and one past it is out.
    #[test]
    fn nrw_white_balance_gates_are_pinned_at_each_edge() {
        let ok = |kelvin, r, g1, g2, b| nrw_decoded_wb(nrw_wb_note(kelvin, r, g1, g2, b, None)).is_some();
        assert!(ok(5236, 430, 512, 510, 567), "the fixture is a white balance");
        for (kelvin, accepted) in [(1999, false), (2000, true), (2001, true), (11999, true), (12000, true), (12001, false)] {
            assert_eq!(ok(kelvin, 430, 512, 510, 567), accepted, "kelvin {kelvin}");
        }
        for (v, accepted) in [(63, false), (64, true), (65, true), (2559, true), (2560, true), (2561, false)] {
            assert_eq!(ok(5236, v, 512, 510, 567), accepted, "red {v}");
            assert_eq!(ok(5236, 430, 512, 510, v), accepted, "blue {v}");
        }
        for (g1, accepted) in [(511, false), (512, true), (513, false)] {
            assert_eq!(ok(5236, 430, g1, 510, 567), accepted, "first green {g1}");
        }
        for (g2, accepted) in [(503, false), (504, true), (505, true), (519, true), (520, true), (521, false)] {
            assert_eq!(ok(5236, 430, 512, g2, 567), accepted, "second green {g2}");
        }
        // the mirror slot must equal entry 0's kelvin exactly: one kelvin off is the P7100 layout
        assert!(nrw_decoded_wb(nrw_wb_note(5236, 430, 512, 510, 567, Some(5236))).is_some());
        assert_eq!(nrw_decoded_wb(nrw_wb_note(5236, 430, 512, 510, 567, Some(5237))), None);
        assert_eq!(nrw_decoded_wb(nrw_wb_note(5236, 430, 512, 510, 567, Some(5235))), None);
    }

    #[test]
    fn nrw_block_supplies_the_as_shot_white_balance_when_the_maker_note_has_none() {
        let note = nrw_wb_note;
        let wb = nrw_decoded_wb;
        assert_eq!(wb(note(5236, 430, 512, 510, 567, None)), Some([430.0 / 256.0, 1.0, 567.0 / 256.0]));
        // an implausible entry is not a white balance
        assert_eq!(wb(note(0, 430, 512, 510, 567, None)), None);
        assert_eq!(wb(note(5236, 430, 300, 510, 567, None)), None);
        // the P7100 layout: entry 0 is a preset, the as-shot kelvin sits in the sixteenth entry; the preset's gains are
        // not the as-shot balance, so there is none (this refused before only because the check was lost in a merge)
        assert_eq!(wb(note(3000, 278, 512, 510, 868, Some(3195))), None);
        // a block too short to hold the sixteenth entry has no balance either, rather than trusting entry 0 alone
        let mut short = note(5236, 430, 512, 510, 567, None);
        short.set(
            NRW_DATA,
            Value::Undefined({
                let mut b = b"NRW 0101".to_vec();
                b.resize(0x34, 0);
                for v in [5236u32, 430, 512, 510, 567] {
                    b.extend_from_slice(&v.to_le_bytes());
                }
                b
            }),
        );
        assert_eq!(wb(short), None);
        // 0x000c wins when both are present
        let mut both = note(5236, 430, 512, 510, 567, None);
        both.set(WB_RB_LEVELS, Value::Rational(vec![(3, 2), (5, 4), (1, 1), (1, 1)]));
        assert_eq!(wb(both), Some([1.5, 1.0, 1.25]));
    }

    #[test]
    fn compressed_without_table_is_unsupported() {
        let bytes = nef(34713, 14, vec![vec![0; 64]], 8, 8, 8);
        let Err(RawError::Unsupported(why)) = crate::decode(&bytes) else { panic!("expected unsupported") };
        assert!(why.contains("linearization table"), "{why}");
    }

    /// Issue #193: a High Efficiency NEF (Z f, Z 8: compression 34713, no `0x0096` table, a JPEG XS codestream) is
    /// named as such instead of being blamed on the missing table, and the header probe reports the same reason.
    #[test]
    fn high_efficiency_nef_is_named() {
        let mut strip = vec![0xff, 0x10, 0xff, 0x50, 0x00, 0x22];
        strip.resize(64, 0);
        let bytes = nef(34713, 14, vec![strip], 8, 8, 8);
        for result in [crate::decode(&bytes).map(|_| ()), crate::probe_info(&bytes).map(|_| ())] {
            let Err(RawError::Unsupported(why)) = result else { panic!("expected unsupported") };
            assert!(why.starts_with("Nikon High Efficiency NEF ("), "{why}");
        }
        // a strip too short to hold the markers is still the missing-table case, not a panic
        let short = nef(34713, 14, vec![vec![0xff, 0x10]], 1, 1, 1);
        assert!(matches!(crate::decode(&short), Err(RawError::Unsupported(w)) if w.contains("linearization table")));
    }

    #[test]
    fn high_efficiency_decodes_without_a_linearization_table() {
        let strip = nefhe::tests::fixture(70, 12);
        for order in [ByteOrder::Big, ByteOrder::Little] {
            let bytes = nef_in(order, 34713, 14, vec![strip.clone()], 70, 12, 12, None);
            let image = crate::decode(&bytes).unwrap();
            assert_eq!(image.black.values, vec![1008.0]);
            assert_eq!(image.white, vec![16383.0]);
            let RawData::U16(samples) = &image.data else { panic!("expected integer samples") };
            assert_eq!(&samples[..4], &[1114, 1097, 1114, 1097]);
            assert_eq!(crate::probe_info(&bytes).unwrap(), image.info());
        }
    }

    /// The header probe of an HE NEF reads only the codestream headers (#1304): it still reports the frame and the
    /// encoded black level, and accepts a strip whose entropy-coded body is garbage, which a full decode rejects.
    #[test]
    fn high_efficiency_header_probe_skips_the_codestream_body() {
        let strip = nefhe::tests::fixture(70, 12);
        let good = nef_in(ByteOrder::Big, 34713, 14, vec![strip.clone()], 70, 12, 12, None);
        let header = decode(&good, Mode::Header).unwrap();
        let full = decode(&good, Mode::Full).unwrap();
        assert_eq!((header.active_area, header.crop, header.black.values.clone()), (full.active_area, full.crop, full.black.values.clone()));
        assert!(matches!(header.data, RawData::U16(ref s) if s.is_empty()));
        // keep the headers and the end marker, scramble everything in between
        let mut scrambled = strip.clone();
        let body_start = scrambled.len() * 7 / 8;
        let body_end = scrambled.len() - 2;
        for (i, b) in scrambled[body_start..body_end].iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(37) ^ 0xa5;
        }
        let bad = nef_in(ByteOrder::Big, 34713, 14, vec![scrambled], 70, 12, 12, None);
        assert!(decode(&bad, Mode::Header).is_ok(), "{:?} len {}", decode(&bad, Mode::Header).err(), strip.len());
        assert!(crate::decode(&bad).is_err());
        // hostile headers still fail cleanly in the probe
        for cut in [0, 1, 2, 5, 20, 40] {
            let mut short = strip.clone();
            short.truncate(cut);
            let bytes = nef_in(ByteOrder::Big, 34713, 14, vec![short], 70, 12, 12, None);
            assert!(crate::probe_info(&bytes).is_err());
        }
    }

    /// A full High Efficiency decode trims trailing masked columns; only the sample-less header probe keeps the
    /// stored width (regression for the HE probe change in #1304).
    #[test]
    fn high_efficiency_full_decode_trims_masked_columns_and_the_probe_does_not() {
        let (w, rows) = (256usize, 8usize);
        let d: Vec<u16> = (0..w * rows).map(|i| if i % w >= w - 10 { 0 } else { 4000 }).collect();
        let data = RawData::U16(d);
        assert_eq!(stored_active_width(&data, true, Mode::Full, w, 14), w - 10);
        assert_eq!(stored_active_width(&data, false, Mode::Full, w, 14), w - 10);
        assert_eq!(stored_active_width(&data, false, Mode::Header, w, 14), w - 10);
        assert_eq!(stored_active_width(&RawData::U16(Vec::new()), true, Mode::Header, w, 14), w);
    }

    #[test]
    fn mild_neutral_horizon_outside_legacy_dialect_is_not_interleaved() {
        let (w, h) = (160usize, 256usize);
        let image: Vec<u16> = (0..w * h).map(|i| (1000 + 2 * (i % w) + i / w + if i / w >= h / 2 { 100 } else { 0 }) as u16).collect();
        // The scene heuristic alone cannot distinguish this ordinary raster from stacked fields.
        assert!(coolpix::fields_stacked(&image, w, h, &[2, 1, 1, 0], true));
        for version in [b"0211".as_slice(), b"unknown".as_slice()] {
            let bytes = coolpix_file_version("E8800", [2, 1, 1, 0], w, h, &image, version);
            assert_eq!(crate::decode(&bytes).unwrap().data, RawData::U16(image.clone()));
        }
    }
    #[test]
    fn same_legacy_dialect_horizons_need_independent_geometry_evidence() {
        let (w, h) = (160usize, 256usize);
        for jump in [100, 2000] {
            let image: Vec<u16> = (0..w * h).map(|i| (1000 + 2 * (i % w) + i / w + if i / w >= h / 2 { jump } else { 0 }) as u16).collect();
            for bytes in [coolpix_file("E8800", [2, 1, 1, 0], w, h, &image), coolpix_file_with_preview("E8800", [2, 1, 1, 0], w, h, &image, &image)] {
                assert_eq!(crate::decode(&bytes).unwrap().data, RawData::U16(image.clone()));
            }
        }
    }

    #[test]
    fn stacked_rows_without_a_preview_remain_untouched() {
        let (w, h) = (160usize, 256usize);
        let stored = two_fields(&smooth_scene(w, h), w, h, true);
        let bytes = coolpix_file("E8400", [2, 1, 1, 0], w, h, &stored);
        assert_eq!(crate::decode(&bytes).unwrap().data, RawData::U16(stored));
    }
    #[test]
    fn uncertain_preview_or_orientation_leaves_stored_rows_intact() {
        let (w, h) = (160usize, 256usize);
        let image = smooth_scene(w, h);
        let stored = two_fields(&image, w, h, true);
        let bytes = coolpix_file_with_preview("E8400", [2, 1, 1, 0], w, h, &stored, &image);
        let tiff = Tiff::parse(&bytes).unwrap();
        let orientation = raw_ifd(&tiff).unwrap().get(t::ORIENTATION).unwrap().offset as usize;
        for code in [2u16, 3, 6, 8] {
            let mut rotated = bytes.clone();
            rotated[orientation..orientation + 2].copy_from_slice(&code.to_le_bytes());
            assert!(crate::decode(&rotated).unwrap().data == RawData::U16(stored.clone()));
        }
        let jpeg = tiff.all_ifds().iter().find_map(|i| i.u64(t::JPEG_INTERCHANGE_FORMAT)).unwrap() as usize;
        let mut invalid = bytes.clone();
        invalid[jpeg] = 0;
        assert!(crate::decode(&invalid).unwrap().data == RawData::U16(stored.clone()));
        let mut huge = bytes;
        let sof = huge[jpeg..].windows(2).position(|b| b == [0xff, 0xc0]).unwrap() + jpeg;
        huge[sof + 5..sof + 9].copy_from_slice(&[0xea, 0x60, 0xea, 0x60]);
        assert!(crate::decode(&huge).unwrap().data == RawData::U16(stored.clone()));
        let shifted: Vec<u16> = (0..w * h).map(|i| image[((i / w + h / 4) % h) * w + (i % w + w / 4) % w]).collect();
        let mismatch = coolpix_file_with_preview("E8400", [2, 1, 1, 0], w, h, &stored, &shifted);
        assert!(crate::decode(&mismatch).unwrap().data == RawData::U16(stored));
    }

    /// The field de-interlacing is for an upright frame (orientation 1 in IFD0 as well as in the raw SubIFD) of an
    /// uncompressed strip; each of those guards, with the unguarded control in the same file.
    #[test]
    fn field_interlacing_needs_an_upright_uncompressed_frame() {
        let (w, h) = (160usize, 256usize);
        let image = smooth_scene(w, h);
        let stored = two_fields(&image, w, h, true);
        let data = |bytes: &[u8]| crate::decode(bytes).unwrap().data;
        // control: nothing tweaked, the fields are interleaved
        let plain = coolpix_file_with_preview_tweaked("E8400", [2, 1, 1, 0], w, h, &stored, &image, &|_, _| {});
        assert!(data(&plain) == RawData::U16(image.clone()));
        // IFD0 says the frame is rotated (the raw SubIFD says upright): rows stay as stored
        for code in [2u16, 3, 6, 8] {
            let rotated = coolpix_file_with_preview_tweaked("E8400", [2, 1, 1, 0], w, h, &stored, &image, &|ifd0, _| {
                ifd0.set(t::ORIENTATION, Value::Short(vec![code]));
            });
            assert!(data(&rotated) == RawData::U16(stored.clone()), "IFD0 orientation {code}");
        }
        let upright = coolpix_file_with_preview_tweaked("E8400", [2, 1, 1, 0], w, h, &stored, &image, &|ifd0, _| {
            ifd0.set(t::ORIENTATION, Value::Short(vec![1]));
        });
        assert!(data(&upright) == RawData::U16(image.clone()), "IFD0 orientation 1 is upright");
        // the same samples as a table-less "compressed" LSB-packed strip of the same size: not the measured dialect
        let lsb = coolpix_file_with_preview_tweaked("E8400", [2, 1, 1, 0], w, h, &stored, &image, &|_, raw| {
            raw.set(t::COMPRESSION, Value::Short(vec![t::compression::NIKON]));
            raw.set_image(ImageData::Strips { rows_per_strip: h as u32, strips: vec![pack_lsb(&stored, 12, w * 12 / 8, w)] });
        });
        assert!(data(&lsb) == RawData::U16(stored), "compression 34713 is left as stored");
    }

    /// A small raw strip of `[Y0 Y1 Cb Cr]` groups, rows of `3 * w` bytes, LSB-first 12-bit.
    fn small_strip(groups: &[[u16; 4]], w: usize) -> Vec<u8> {
        let flat: Vec<u16> = groups.iter().flatten().copied().collect();
        assert_eq!(flat.len() % (2 * w), 0);
        pack_lsb(&flat, 12, 3 * w, 2 * w)
    }

    fn small(strip: Vec<u8>, bits: u16, w: u32, h: u32) -> Result<RawImage> {
        crate::decode(&nef(34713, bits, vec![strip], w, h, h))
    }

    /// A small raw strip cut off by the end of the file is Corrupt in both modes, and the error says how much of it is
    /// in the file (it used to say only "incomplete").
    #[test]
    fn a_cut_off_small_raw_strip_says_how_much_is_there() {
        let (w, h) = (8usize, 3usize);
        let groups: Vec<[u16; 4]> = (0..h * w / 2).map(|i| [100 + i as u16, 200 + i as u16, 2048, 2048]).collect();
        let strip = small_strip(&groups, w);
        let whole = strip.len();
        let file = with_strip_last(nef(34713, 12, vec![strip], w as u32, h as u32, h as u32));
        for mode in [Mode::Header, Mode::Full] {
            assert!(decode(&file, mode).is_ok(), "{mode:?}");
            for cut in [1usize, 10, whole] {
                let Err(RawError::Corrupt(why)) = decode(&file[..file.len() - cut], mode) else { panic!("{mode:?}, {cut} short") };
                // the claimed and the present counts, not a bare "incomplete"
                assert!(why.contains(&whole.to_string()) && why.contains(&(whole - cut.min(whole)).to_string()), "{why}");
            }
        }
    }

    #[test]
    fn small_raw_422_round_trips() {
        let (w, h) = (8usize, 3usize);
        // flat chroma per row so the interpolation is exact; distinct luma everywhere
        let mut groups = Vec::new();
        for y in 0..h {
            for k in 0..w / 2 {
                let (cb, cr) = (2048 + 10 * y as u16, 2048 - 5 * y as u16);
                groups.push([100 + (y * w + 2 * k) as u16, 100 + (y * w + 2 * k + 1) as u16, cb, cr]);
            }
        }
        let raw = small(small_strip(&groups, w), 12, w as u32, h as u32).unwrap();
        assert_eq!((raw.width, raw.height, raw.cpp, raw.cfa.is_none()), (w, h, 3, true));
        assert_eq!(raw.wb_multipliers, Some([1.0; 3]));
        let RawData::U16(d) = &raw.data else { panic!() };
        for y in 0..h {
            for x in 0..w {
                let luma = (100 + y * w + x) as f32;
                let (u, v) = (10.0 * y as f32, -5.0 * y as f32);
                let (r, b) = (luma + SMALL_RAW_R_GAIN * v, luma + SMALL_RAW_B_GAIN * u);
                let g = (luma - 0.299 * r - 0.114 * b) / 0.587;
                for (i, want) in [r, g, b].into_iter().enumerate() {
                    let got = f32::from(d[(y * w + x) * 3 + i]) / SMALL_RAW_SCALE;
                    assert!((got - want).abs() < 0.1, "({x},{y}) channel {i}: {got} vs {want}");
                }
            }
        }
    }

    /// The sRAW colour constants were fitted on two bodies (D810, D4S) and are applied to every NEF that has the
    /// layout, the model never consulted: the same strip decodes to the same colour on any body. This pins that as the
    /// current decision (an open question: gate or flag it), so changing it is a visible choice.
    #[test]
    fn small_raw_colour_does_not_depend_on_the_model() {
        let (w, h) = (8usize, 3usize);
        let groups: Vec<[u16; 4]> =
            (0..h * w / 2).map(|i| [300 + 7 * i as u16, 310 + 7 * i as u16, 2048 + 3 * i as u16, 2048 - 5 * i as u16]).collect();
        let strip = small_strip(&groups, w);
        let decoded = |model: &str| {
            let bytes = nef_model_in(ByteOrder::Big, model, 34713, 12, vec![strip.clone()], w as u32, h as u32, h as u32, None);
            let img = crate::decode(&bytes).unwrap();
            (img.data, img.white, img.black, img.wb_multipliers)
        };
        let fitted = decoded("NIKON D810");
        for model in ["NIKON D4S", "NIKON D5", "NIKON D850", "NIKON Z 9", "", "NOT A NIKON"] {
            assert!(decoded(model) == fitted, "{model:?}");
        }
    }

    #[test]
    fn small_raw_neutral_chroma_is_grey_and_chroma_is_interpolated() {
        let w = 8usize;
        let groups: Vec<[u16; 4]> = (0..w / 2).map(|k| [200 + 40 * k as u16, 200 + 40 * k as u16, 2048, 2048]).collect();
        let raw = small(small_strip(&groups, w), 12, w as u32, 1).unwrap();
        let RawData::U16(d) = &raw.data else { panic!() };
        for x in 0..w {
            let px = &d[x * 3..x * 3 + 3];
            assert!(px.iter().all(|&v| v == px[0]), "{px:?}");
            assert_eq!(f32::from(px[0]), (200 + 40 * (x / 2)) as f32 * SMALL_RAW_SCALE);
        }
        // a step in Cb between the first two pairs is shared 3:1 by the pixels next to the boundary
        let mut groups = groups;
        groups[1][2] = 2048 + 100;
        let raw = small(small_strip(&groups, w), 12, w as u32, 1).unwrap();
        let RawData::U16(d) = &raw.data else { panic!() };
        let blue_minus_luma = |x: usize, luma: f32| f32::from(d[x * 3 + 2]) / SMALL_RAW_SCALE - luma;
        assert!((blue_minus_luma(1, 200.0) - SMALL_RAW_B_GAIN * 25.0).abs() < 0.1);
        assert!((blue_minus_luma(2, 240.0) - SMALL_RAW_B_GAIN * 75.0).abs() < 0.1);
    }

    #[test]
    fn small_raw_hostile_sizes_depths_and_truncations_are_refused() {
        let (w, h) = (8usize, 3usize);
        let good = small_strip(&vec![[100, 100, 2048, 2048]; w / 2 * h], w);
        assert!(small(good.clone(), 12, w as u32, h as u32).is_ok());
        for len in [good.len() - 1, good.len() + 1] {
            let mut s = good.clone();
            s.resize(len, 0);
            assert!(matches!(small(s, 12, w as u32, h as u32), Err(RawError::Unsupported(_))), "len {len}");
        }
        assert!(matches!(small(good.clone(), 14, w as u32, h as u32), Err(RawError::Unsupported(_))));
        // odd width: 3 bytes per pixel does not split into pixel pairs
        assert!(matches!(small(vec![0; 3 * 7 * 3], 12, 7, 3), Err(RawError::Unsupported(_))));
        // small raw short input does not panic
        {
            for len in [0, 1, 2, 3, 5, 11, 12, 13] {
                let mut out = vec![0u16; 12];
                small_raw_row(&vec![0xFF; len], 4, &mut out);
            }
            let mut bytes = nef(34713, 12, vec![vec![0x55; 3 * 8 * 3]], 8, 3, 3);
            bytes.truncate(bytes.len() - 40);
            assert!(crate::decode(&bytes).is_err(), "a truncated small-raw strip is corrupt");
        }
        // small raw rejects excessive dimensions before allocation
        {
            let bytes = nef(34713, 12, vec![vec![0; 72]], 8, 3, 3);
            let tiff = Tiff::parse(&bytes).unwrap();
            let mut info = raw_ifd(&tiff).unwrap().image().unwrap();
            let strip = info.chunks(bytes.len() as u64)[0];
            info.width = u32::MAX - 1;
            info.height = u32::MAX;
            assert!(matches!(small_raw(&bytes, &tiff, &info, strip, Mode::Header), Err(RawError::Limit(_))));
            let mut out = [0; 12];
            small_raw_row(&[], usize::MAX, &mut out);
            small_raw_row(&[], 3, &mut out);
            assert_eq!(out, [0; 12]);
        }
        // small raw rejects tail truncation with intact directories
        {
            let bytes = nef(34713, 12, vec![vec![0x55; 72]], 8, 3, 3);
            for keep in [0, 24, 71] {
                let short = truncated_tail_strip(bytes.clone(), keep);
                for mode in [Mode::Header, Mode::Full] {
                    assert!(matches!(decode(&short, mode), Err(RawError::Corrupt(_))));
                }
            }
        }
    }

    #[test]
    fn small_raw_header_has_full_geometry_without_allocating_pixels() {
        let (w, h) = (8usize, 3usize);
        let bytes = nef(34713, 12, vec![small_strip(&vec![[100, 110, 2048, 2048]; w / 2 * h], w)], w as u32, h as u32, h as u32);
        let header = decode(&bytes, Mode::Header).unwrap();
        let full = decode(&bytes, Mode::Full).unwrap();
        assert_eq!(header.info(), full.info());
        assert!(matches!(header.data, RawData::U16(ref samples) if samples.is_empty()));
        assert!(matches!(full.data, RawData::U16(ref samples) if samples.len() == 3 * w * h));
    }

    /// Keep every directory intact before a relocated tail strip, then remove its last rows.
    fn truncated_tail_strip(mut bytes: Vec<u8>, keep: usize) -> Vec<u8> {
        let tiff = Tiff::parse(&bytes).unwrap();
        let raw = raw_ifd(&tiff).unwrap();
        let info = raw.image().unwrap();
        let chunk = info.chunks(bytes.len() as u64)[0];
        let data = lcc_tiff::image::chunk_bytes(&bytes, &chunk).unwrap().to_vec();
        let offset_entry = raw.get(t::STRIP_OFFSETS).unwrap().offset as usize;
        let start = bytes.len() as u32;
        bytes[offset_entry..offset_entry + 4].copy_from_slice(&start.to_be_bytes());
        bytes.extend_from_slice(&data[..keep]);
        bytes
    }

    fn samples(n: usize, bits: u32) -> Vec<u16> {
        (0..n).map(|i| (((i * 2654435761usize) >> 7) as u32 % (1 << bits)) as u16).collect()
    }

    fn pack_lsb_row(row: &[u16], bits: u32) -> Vec<u8> {
        let (mut out, mut acc, mut n) = (Vec::new(), 0u64, 0u32);
        for &v in row {
            acc |= (v as u64) << n;
            n += bits;
            while n >= 8 {
                out.push(acc as u8);
                acc >>= 8;
                n -= 8;
            }
        }
        if n > 0 {
            out.push(acc as u8);
        }
        out
    }

    fn pack_msb12(row: &[u16]) -> Vec<u8> {
        let mut out = Vec::new();
        for pair in row.chunks(2) {
            let (a, b) = (pair[0], pair.get(1).copied().unwrap_or(0));
            out.extend([(a >> 4) as u8, ((a & 15) << 4) as u8 | (b >> 8) as u8, b as u8]);
        }
        out
    }

    /// Rows of `samples` packed by `row`, each padded with `pad` bytes of 0xA5 (never decoded).
    fn strip(data: &[u16], w: usize, pad: usize, row: impl Fn(&[u16]) -> Vec<u8>) -> Vec<u8> {
        data.chunks(w).flat_map(|r| row(r).into_iter().chain(std::iter::repeat_n(0xA5, pad))).collect()
    }

    fn decoded(strip: Vec<u8>, bits: u16, w: u32, h: u32) -> Result<Vec<u16>> {
        let bytes = nef(34713, bits, vec![strip], w, h, h);
        match crate::decode(&bytes)?.data {
            RawData::U16(d) => Ok(d),
            _ => Err(RawError::Unsupported("float".into())),
        }
    }

    #[test]
    fn packed_34713_layouts_round_trip() {
        let (w, h) = (40usize, 6usize);
        let d12 = samples(w * h, 12);
        let d14 = samples(w * h, 14);
        // group A: 12-bit, 3w/2 bytes per row
        assert_eq!(decoded(strip(&d12, w, 0, |r| pack_lsb_row(r, 12)), 12, 40, 6).unwrap(), d12);
        // group B: 12-bit, rows padded to 16 bytes (60 -> 64)
        assert_eq!(decoded(strip(&d12, w, 4, |r| pack_lsb_row(r, 12)), 12, 40, 6).unwrap(), d12);
        // group C: 14-bit, 70 bytes -> 80
        assert_eq!(decoded(strip(&d14, w, 10, |r| pack_lsb_row(r, 14)), 14, 40, 6).unwrap(), d14);
        // group E: 16-byte chunks, 15 data bytes (ten samples) + a zero byte; 16 chunks = 160 samples (at 40 wide the
        // 64-byte stride would be group B's)
        let (w, h) = (160usize, 3usize);
        let d12 = samples(w * h, 12);
        let e = strip(&d12, w, 0, |r| r.chunks(10).flat_map(|c| pack_msb12(c).into_iter().chain([0u8])).collect());
        assert_eq!(e.len(), 256 * h);
        assert_eq!(decoded(e, 12, 160, 3).unwrap(), d12);
    }

    /// Z 6II "Packed 14 bits" (maker note 0x93 = 10, issue #769): 6064x4040, 14-bit, one strip of 4040 rows of 10624
    /// bytes (6064 * 14 / 8 = 10612, padded to a multiple of 16). Four rows keep the real stride.
    #[test]
    fn packed_14_bit_z6ii_geometry_with_row_padding() {
        let (w, h) = (6064usize, 4usize);
        let d14 = samples(w * h, 14);
        let s = strip(&d14, w, 12, |r| pack_lsb_row(r, 14));
        assert_eq!(s.len(), 10624 * h);
        assert_eq!(decoded(s, 14, w as u32, h as u32).unwrap(), d14);
        assert_eq!(packed_layout(6064, 4040, 14, 42_920_960), Some(PackedLayout::Lsb { stride: 10624 }));
    }

    #[test]
    fn packed_layout_refuses_overflowing_dimensions() {
        for bits in [12, 14] {
            assert!(packed_layout(usize::MAX - 3, 1, bits, u64::MAX).is_none());
        }
        assert!(d100_layout(usize::MAX, 1, 12, u64::MAX).is_none());
    }

    /// Header probes inspect only the same top rows that the masked-column test uses. Routing
    /// still validates the complete strip's layout, so header and full decode keep the same crop.
    #[test]
    fn packed_header_probe_reads_only_the_mask_rows() {
        let (w, h) = (160usize, MASK_ROWS + 7);
        let data = samples(w * h, 12);
        for image in [strip(&data, w, 0, |r| pack_lsb_row(r, 12)), be16(&data)] {
            let bytes = nef(34713, 12, vec![image], w as u32, h as u32, h as u32);
            let tiff = Tiff::parse(&bytes).unwrap();
            let info = raw_ifd(&tiff).unwrap().image().unwrap();
            let RawData::U16(top) = packed(&bytes, &info, MASK_ROWS).unwrap() else { panic!("integer samples") };
            assert_eq!(top, data[..w * MASK_ROWS]);
            let header = decode(&bytes, Mode::Header).unwrap();
            let full = decode(&bytes, Mode::Full).unwrap();
            assert_eq!((header.active_area, header.crop), (full.active_area, full.crop));
            assert!(matches!(header.data, RawData::U16(ref samples) if samples.is_empty()));
        }
    }

    #[test]
    fn packed_d100_rows_carry_extra_columns() {
        // IFD width 154, rows hold 160 samples (16 chunks); the last 6 are dropped
        let (w, wide, h) = (154usize, 160usize, 3usize);
        let wide_data = samples(wide * h, 12);
        let e = strip(&wide_data, wide, 0, |r| r.chunks(10).flat_map(|c| pack_msb12(c).into_iter().chain([0u8])).collect());
        let got = decoded(e, 12, w as u32, h as u32).unwrap();
        let want: Vec<u16> = wide_data.chunks(wide).flat_map(|r| r[..w].iter().copied()).collect();
        assert_eq!(got, want);
    }

    #[test]
    fn packed_34713_wrong_sizes_stay_refused() {
        let d12 = samples(40 * 6, 12);
        let good = strip(&d12, 40, 0, |r| pack_lsb_row(r, 12));
        // one byte more or fewer, a stride that is neither tight nor 16-aligned, a 13-bit file
        for len in [good.len() - 1, good.len() + 1, good.len() + 6] {
            let mut s = good.clone();
            s.resize(len, 0);
            assert!(matches!(decoded(s, 12, 40, 6), Err(RawError::Unsupported(_))), "len {len}");
        }
        assert!(matches!(decoded(good.clone(), 13, 40, 6), Err(RawError::Unsupported(_))));
        // 14-bit rows may be tight (fork) or padded to 16 bytes
        let d14 = samples(40 * 6, 14);
        assert_eq!(decoded(strip(&d14, 40, 0, |r| pack_lsb_row(r, 14)), 14, 40, 6).unwrap(), d14);
        // packed 34713 short input does not panic
        {
            let (w, h) = (40usize, 6usize);
            for layout in
                [PackedLayout::Lsb { stride: 64 }, PackedLayout::Lsb { stride: 80 }, PackedLayout::Chunked16 { stride: 64 }, PackedLayout::Be16]
            {
                for len in [0, 1, 15, 16, 17, 63, 64, 65, 200] {
                    let bits = if matches!(layout, PackedLayout::Lsb { stride: 80 }) { 14 } else { 12 };
                    let stride = match layout {
                        PackedLayout::Lsb { stride } | PackedLayout::Chunked16 { stride } => stride,
                        PackedLayout::Be16 => 2 * w,
                    };
                    let out = unpack_packed(&vec![0xFF; len], w, h, bits, layout);
                    // rows that start at or past the end of the input stay zero
                    for (y, row) in out.chunks(w).enumerate().filter(|(y, _)| y * stride >= len) {
                        assert!(row.iter().all(|v| *v == 0), "{layout:?} len {len} row {y}");
                    }
                }
            }
            // a strip that claims more bytes than the file has
            let mut bytes = nef(34713, 12, vec![vec![0x55; 60 * 6]], 40, 6, 6);
            bytes.truncate(bytes.len() - 100);
            assert!(crate::decode(&bytes).is_err(), "a truncated packed strip is corrupt");
        }
    }

    /// Big-endian 16-bit words holding the 12-bit samples in their upper bits.
    fn be16(data: &[u16]) -> Vec<u8> {
        data.iter().flat_map(|v| (v << 4).to_be_bytes()).collect()
    }

    #[test]
    fn coolpix_be16_words_decode_and_wrong_sizes_are_refused() {
        let (w, h) = (40usize, 6usize);
        let d12 = samples(w * h, 12);
        let good = be16(&d12);
        assert_eq!(good.len(), 2 * w * h);
        assert_eq!(decoded(good.clone(), 12, 40, 6).unwrap(), d12);
        // a half-LSB in the low nibble does not change the sample
        let mut half = good.clone();
        for b in half.iter_mut().skip(1).step_by(2) {
            *b |= 8;
        }
        assert_eq!(decoded(half, 12, 40, 6).unwrap(), d12);
        // any other strip size, or another bit depth, is not this layout
        for len in [good.len() - 2, good.len() - 1, good.len() + 1, good.len() + 2, good.len() + 16] {
            let mut s = good.clone();
            s.resize(len, 0);
            assert!(matches!(decoded(s, 12, 40, 6), Err(RawError::Unsupported(_))), "len {len}");
        }
        assert!(matches!(decoded(good.clone(), 13, 40, 6), Err(RawError::Unsupported(_))));
        // the black level is 200, but never above the darkest sample
        let black = |data: &[u16]| crate::decode(&nef(34713, 12, vec![be16(data)], 40, 6, 6)).unwrap().black.values[0];
        let mut d = d12.clone();
        for v in &mut d {
            *v = (*v).max(300);
        }
        assert_eq!(black(&d), 200.0);
        d[5] = 150;
        assert_eq!(black(&d), 150.0);
    }

    #[test]
    fn coolpix_be16_does_not_take_other_layouts() {
        // every width where another group's stride equals 2w must still go to that group (the narrow rows where they
        // coincide are below the real-world widths; the other groups are tried first)
        for w in (2..=400usize).step_by(2) {
            let strip = 2 * w as u64 * 6;
            let other = packed_layout(w, 6, 12, strip).or_else(|| d100_layout(w, 6, 12, strip));
            if other.is_some() {
                assert_eq!(packed_layout(w, 6, 12, strip).or_else(|| d100_layout(w, 6, 12, strip)).or_else(|| be16_layout(w, 6, 12, strip)), other);
            }
        }
        assert_eq!(be16_layout(4032, 3024, 12, 24385536), Some(PackedLayout::Be16));
        assert!(packed_layout(4032, 3024, 12, 24385536).is_none() && d100_layout(4032, 3024, 12, 24385536).is_none());
        assert!(be16_layout(4032, 3024, 14, 24385536).is_none());
        assert!(be16_layout(usize::MAX, usize::MAX, 12, u64::MAX).is_none());
        // coolpix short input is an error not a panic
        {
            let (w, h) = (128usize, 96usize);
            let mut file = coolpix_file("E5700", [5, 3, 1, 4], w, h, &vec![100u16; w * h]);
            file.truncate(file.len() / 2);
            assert!(crate::decode(&file).is_err(), "half the file");
            file.truncate(200);
            assert!(crate::decode(&file).is_err());
        }
    }

    /// A table-less 34713 NEF naming 32768 x 32768 12-bit samples (a 1.6 GB strip) with a 600 KB file is refused:
    /// the strip length is the file's own claim, and the missing rows were left black, so it opened as a 2 GiB picture.
    #[test]
    fn packed_strip_claiming_gigabytes_from_a_small_file_is_refused() {
        let (w, h) = (32768u32, 32768u32);
        // 600 KB is enough for `check_image`'s 2048-samples-per-byte bound to pass 2^30 samples
        let mut bytes = nef(34713, 12, vec![vec![0x55; 600_000]], w, h, h);
        // the strip's byte count names the whole picture (12 bits a sample) though the file holds 600 KB of it
        let tiff = Tiff::parse(&bytes).unwrap();
        let raw = raw_ifd(&tiff).unwrap();
        let entry = raw.get(t::STRIP_BYTE_COUNTS).unwrap().offset as usize;
        let claimed = w as u64 * h as u64 * 12 / 8;
        bytes[entry..entry + 4].copy_from_slice(&(claimed as u32).to_be_bytes());
        for mode in [Mode::Header, Mode::Full] {
            let e = decode(&bytes, mode);
            assert!(e.is_err(), "{mode:?}: {:?}", e.map(|i| (i.width, i.height)));
        }
    }

    /// The rule's boundary: up to 256 MiB of claimed data is salvaged however little is present, above it a quarter
    /// must be.
    #[test]
    fn salvage_threshold_is_exact() {
        use crate::tiffraw::{SALVAGE_FREE_BYTES as FREE, truncated_beyond_salvage as beyond};
        assert!(!beyond(0, FREE), "256 MiB claimed, nothing present: still salvaged");
        assert!(beyond(0, FREE + 1), "one byte over");
        let need = FREE + 4;
        assert!(!beyond(need / 4, need), "exactly a quarter");
        assert!(beyond(need / 4 - 1, need), "one byte short of a quarter");
        assert!(!beyond(u64::MAX, u64::MAX));
    }

    #[test]
    fn packed_reads_a_truncated_tail_strip_with_the_missing_rows_black() {
        // the fork keeps a truncated file viewable (a card pulled mid-write): the rows the file
        // still holds decode and the rest stay black; a strip with no data left at all is corrupt
        // (`check_image`'s plausibility bound), and nothing panics
        let bytes = nef(34713, 12, vec![vec![0x55; 360]], 40, 6, 6);
        let empty = truncated_tail_strip(bytes.clone(), 0);
        for mode in [Mode::Header, Mode::Full] {
            assert!(matches!(decode(&empty, mode), Err(RawError::Corrupt(_))), "no image data at all");
        }
        for keep in [60, 359] {
            let short = truncated_tail_strip(bytes.clone(), keep);
            assert!(decode(&short, Mode::Header).is_ok(), "header, {keep} bytes kept");
            let img = decode(&short, Mode::Full).expect("a truncated strip still decodes");
            let RawData::U16(px) = &img.data else { panic!("16-bit samples") };
            if keep == 60 {
                assert_eq!(px.last(), Some(&0), "the rows past the end of the file are black");
            }
        }
    }
}
