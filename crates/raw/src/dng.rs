//! DNG (Adobe Digital Negative Specification 1.7): raw IFD selection, pixel data (via [`crate::tiffraw`]),
//! linearization, black/white levels, active area, default crop, CFA description, colour tags, opcode lists.

use crate::gaintable::GainTableMap;
use crate::profile::{HsvTable, ProfileLook, ToneCurve};
use crate::tiffraw::{Packing, read_image_in};
use crate::{BlackLevel, Cfa, ColorData, Mat3, Mode, RawData, RawError, RawFormat, RawImage, Rect, Result, opcodes};
use lcc_color::Xy;
use lcc_geom::Orientation;
use lcc_tiff::tags::{self as t, photometric};
use lcc_tiff::{ByteOrder, Ifd, Tiff};
use rayon::prelude::*;

/// The main raw IFD: full-resolution (NewSubfileType 0) CFA or LinearRaw image with the most pixels.
pub(crate) fn raw_ifd(tiff: &Tiff) -> Option<&Ifd> {
    tiff.all_ifds()
        .into_iter()
        .filter(|i| i.u32(t::NEW_SUBFILE_TYPE).unwrap_or(0) == 0)
        .filter(|i| matches!(i.u16(t::PHOTOMETRIC), Some(photometric::CFA) | Some(photometric::LINEAR_RAW)))
        .max_by_key(|i| i.u64(t::IMAGE_WIDTH).unwrap_or(0).saturating_mul(i.u64(t::IMAGE_LENGTH).unwrap_or(0)))
}

/// The white balance multipliers (red, 1, blue relative to green) of a DNG's `AsShotNeutral`: the reciprocals of the neutral,
/// normalised to green. `None` without a neutral, or when the ratios overflow.
fn neutral_multipliers(color: &ColorData) -> Option<[f32; 3]> {
    let n = color.as_shot_neutral?; // (`vec3` has already made it three positive finite numbers)
    Some([(n[1] / n[0]) as f32, 1.0, (n[1] / n[2]) as f32]).filter(|m| m.iter().all(|v| v.is_finite()))
}

/// The newest DNG specification (major, minor) this reader implements: 1.7, the one whose JPEG XL coding and interleave tags
/// it reads. A file whose `DNGBackwardVersion` is newer says that a reader older than that must not read it: its raw data may
/// be coded by a structure this reader has no code for, and what would come out is a wrong picture, not an error.
pub(crate) const IMPLEMENTED_DNG_VERSION: (u8, u8) = (1, 7);

/// Refuse a file whose `DNGBackwardVersion` (IFD 0) is newer than [`IMPLEMENTED_DNG_VERSION`], naming the version. The patch
/// levels do not count (a 1.7.1.0 file is a 1.7 file to this reader), and an absent or malformed tag (fewer than the four
/// bytes the specification gives) is no statement: every file this app has written or opened so far (backward version 1.3 or
/// 1.4, or none) reads as before.
fn check_backward_version(ifd0: &Ifd) -> Result<()> {
    let Some(&[major, minor, patch, build]) = ifd0.bytes(t::DNG_BACKWARD_VERSION).and_then(|v| v.get(..4)) else { return Ok(()) };
    if (major, minor) > IMPLEMENTED_DNG_VERSION {
        return Err(RawError::Unsupported(format!(
            "DNG {major}.{minor}.{patch}.{build} files (this reader implements DNG up to {}.{})",
            IMPLEMENTED_DNG_VERSION.0, IMPLEMENTED_DNG_VERSION.1
        )));
    }
    Ok(())
}

/// What a GoPro GPR's raw IFD must be for [`vc5_image`] to read it: one tile holding the whole image as a VC-5 stream, laid
/// out by the 2×2 `CFAPattern`. Returns the layout and the tile's bytes, or the error the decode gives. The header probe asks
/// the same function, so it refuses exactly the files the full decode does.
fn vc5_tile<'a>(bytes: &'a [u8], ifd: &Ifd, info: &lcc_tiff::image::ImageInfo) -> Result<(crate::vc5::Layout, &'a [u8])> {
    let (w, h) = (info.width as usize, info.height as usize);
    let pattern = ifd.bytes(t::CFA_PATTERN_EP).unwrap_or_default();
    let layout =
        crate::vc5::Layout::from_cfa(pattern).ok_or_else(|| RawError::Unsupported(format!("GoPro VC-5 raw with CFA pattern {pattern:?}")))?;
    let chunks = info.chunks(bytes.len() as u64);
    let [chunk] = chunks.as_slice() else {
        return Err(RawError::Unsupported(format!("GoPro VC-5 raw in {} tiles", chunks.len())));
    };
    if chunk.x != 0 || chunk.y != 0 || chunk.plane != 0 || (chunk.width as usize) < w || (chunk.height as usize) < h {
        return Err(RawError::Unsupported("GoPro VC-5 tile smaller than the image".into()));
    }
    let src = lcc_tiff::image::chunk_bytes(bytes, chunk).ok_or_else(|| RawError::Corrupt("VC-5 tile outside the file".into()))?;
    Ok((layout, src))
}

/// The mosaic of a GoPro GPR: the tile [`vc5_tile`] found, decoded.
fn vc5_decode((layout, src): (crate::vc5::Layout, &[u8]), info: &lcc_tiff::image::ImageInfo) -> Result<Vec<u16>> {
    crate::vc5::decode(src, info.width as usize, info.height as usize, layout)
}

/// Most fields an interleave factor may name. The spec sets no bound on the value (it is only "the number of interleaved
/// fields"); this caps the field table we build and the permutation, and rejects a hostile tag.
const MAX_INTERLEAVE_FACTOR: usize = 16;

/// Whether the interleave factors read from a file are ones [`deinterleave`] takes: both 1 (or absent, or 0 beside a 1:
/// no interleave), else both within `1..=MAX_INTERLEAVE_FACTOR`. The one rule the full decode and the header probe share.
fn check_interleave(rows: usize, cols: usize) -> Result<()> {
    if rows <= 1 && cols <= 1 {
        return Ok(());
    }
    if !(1..=MAX_INTERLEAVE_FACTOR).contains(&rows) || !(1..=MAX_INTERLEAVE_FACTOR).contains(&cols) {
        return Err(RawError::Unsupported(format!("interleave factors {rows} × {cols}")));
    }
    Ok(())
}

/// Undo the DNG 1.7 row/column interleave, which reorders the stored raster without changing its
/// size: with `RowInterleaveFactor = n` the rows are stored as `n` consecutive fields, field `g`
/// holding rows `g, g+n, g+2n, …` of the image (and likewise for columns).
///
/// The tag counts fields, not a divisor of the raster — see [`field_map`] — so a dimension the
/// factor does not divide is decoded, with the trailing fields short, rather than refused.
///
/// Left alone, a file like this decodes as `n × m` scaled-down copies of the scene, one per
/// field, with the CFA pattern then read across permuted samples — so it is not merely misplaced,
/// it is the wrong colour as well (`RowInterleaveFactor = ColumnInterleaveFactor = 2` is what DNG
/// 1.7 JPEG XL files from Adobe's converter carry).
fn deinterleave(data: &mut RawData, w: usize, h: usize, cpp: usize, rows: usize, cols: usize) -> Result<()> {
    check_interleave(rows, cols)?;
    if rows <= 1 && cols <= 1 {
        return Ok(());
    }
    let (map_r, map_c) = (field_map(h, rows)?, field_map(w, cols)?);
    match data {
        RawData::U16(v) => permute(v, w, h, cpp, &map_r, &map_c),
        RawData::F32(v) => permute(v, w, h, cpp, &map_r, &map_c),
    }
}

/// The stored-line → image-line map for one axis: a factor of `n` splits `len` lines into `n`
/// interleaved fields, field `g` holding lines `g, g+n, g+2n, …`. The fields are stored
/// consecutively, so field `g` starts at stored line `offs[g]` and its `k`-th line is image line
/// `g + n*k`. Field sizes follow from the round-robin split — field `g` has `ceil((len - g) / n)`
/// lines — so when `n` does not divide `len` the trailing fields are short, and when `n` exceeds
/// `len` the trailing fields are empty. The table is one `usize` per line, far more than the samples of a narrow image, so
/// it is allocated as a fallible request ([`alloc_samples`]): a hostile height must end in an error, not an abort.
fn field_map(len: usize, n: usize) -> Result<Vec<usize>> {
    let mut offs = Vec::with_capacity(n + 1);
    let mut acc = 0usize;
    for g in 0..=n {
        offs.push(acc);
        if g < n && g < len {
            acc += (len - 1 - g) / n + 1;
        }
    }
    let mut map = alloc_samples::<usize>(len)?;
    for g in 0..n {
        for (k, i) in (offs[g]..offs[g + 1]).enumerate() {
            map[i] = g + n * k;
        }
    }
    Ok(map)
}

/// `n` default-valued samples, or [`RawError::Limit`] when the allocator refuses: a file's own size claim must not abort the
/// process (the decoded raster is already alive, so a rearranged copy is up to twice the image).
fn alloc_samples<T: Copy + Default>(n: usize) -> Result<Vec<T>> {
    let mut v = Vec::new();
    v.try_reserve_exact(n).map_err(|_| RawError::Limit("not enough memory to rearrange an interleaved image"))?;
    v.resize(n, T::default());
    Ok(v)
}

/// Move every `cpp`-sample pixel of `v` from its stored position to the image position it belongs at: stored row `r`
/// becomes image row `map_r[r]`, stored column `c` image column `map_c[c]`. The permutation is not its own inverse, so it
/// needs a destination. The output rows are filled in parallel, each from the one stored row that maps to it.
fn permute<T: Copy + Default + Send + Sync>(v: &mut Vec<T>, w: usize, h: usize, cpp: usize, map_r: &[usize], map_c: &[usize]) -> Result<()> {
    let n = w.checked_mul(h).and_then(|n| n.checked_mul(cpp)).ok_or_else(|| RawError::Corrupt("image too large".into()))?;
    if v.len() != n || map_r.len() != h || map_c.len() != w {
        return Err(RawError::Corrupt("mosaic size does not match the image".into()));
    }
    if n == 0 {
        return Ok(());
    }
    // image row -> the stored row that holds it (a fallible allocation: one `usize` per row, beside the samples)
    let mut stored_of = alloc_samples::<usize>(h)?;
    for (stored, &image) in map_r.iter().enumerate() {
        *stored_of.get_mut(image).ok_or_else(|| RawError::Corrupt("interleave map outside the image".into()))? = stored;
    }
    let row_len = w * cpp;
    let stored = v.as_slice();
    let mut out = alloc_samples::<T>(n)?;
    out.par_chunks_exact_mut(row_len).zip(stored_of.par_iter()).for_each(|(row, &stored_row)| {
        // the stored row by position, not through a per-row table of slices (16 B a row on top of `stored_of`)
        let Some(src) = stored_row.checked_mul(row_len).and_then(|from| stored.get(from..from.checked_add(row_len)?)) else { return };
        for (pixel, &to) in src.chunks_exact(cpp).zip(map_c) {
            if let Some(dst) = row.get_mut(to * cpp..to * cpp + cpp) {
                dst.copy_from_slice(pixel);
            }
        }
    });
    *v = out;
    Ok(())
}

/// The white level of each sample from a `WhiteLevel` tag, `default_white` where the tag says nothing usable: for an absent
/// tag one level, else one per entry in the entry's own position. An entry that is not a finite positive number (zero,
/// negative, NaN, infinity, or a double beyond `f32`) takes the default *in its place* and does not shift the later entries
/// down a channel; the default is the sample range's own top, so an unusable entry reads as "no clipping point stated".
fn white_levels(entries: &[f64], default_white: f32) -> Vec<f32> {
    let level = |v: f64| Some(v as f32).filter(|v| v.is_finite() && *v > 0.0).unwrap_or(default_white);
    if entries.is_empty() { vec![default_white] } else { entries.iter().map(|&v| level(v)).collect() }
}

/// The repeat pattern and values of a `BlackLevel` from its `BlackLevelRepeatDim` (`dim`: rows, columns, each 1..=16; anything
/// else is 1 x 1) and its `values`, for `cpp`-sample pixels. The values must be exactly `rows x columns x cpp` ([`BlackLevel::fits`]
/// is what the image check holds them to): any other count (a per-site table written without a matching repeat dimension, a
/// missing tag) collapses to its first value as one level for every site, 0 when there is none, and the pattern to 1 x 1.
fn black_pattern(dim: &[u64], values: Vec<f32>, cpp: usize) -> (usize, usize, Vec<f32>) {
    let (rows, cols) = match dim {
        [r, c] if (1..=16).contains(r) && (1..=16).contains(c) => (*r as usize, *c as usize),
        _ => (1, 1),
    };
    if values.len() == rows * cols * cpp { (rows, cols, values) } else { (1, 1, vec![values.first().copied().unwrap_or(0.0)]) }
}

/// The active area from `ActiveArea` (top, left, bottom, right): the whole `full_w x full_h` frame unless the tag has four
/// values describing a non-empty rectangle inside it (touching the far edges is inside). Compared as `u64`, as stored: a
/// 32-bit target must not truncate a hostile bottom below the frame height.
fn active_area_of(tag: Option<&[u64]>, full_w: usize, full_h: usize) -> Rect {
    let whole = Rect::new(0, 0, full_w, full_h);
    let Some([top, left, bottom, right]) = tag else { return whole };
    if bottom > top && right > left && *bottom <= full_h as u64 && *right <= full_w as u64 {
        Rect::new(*left as usize, *top as usize, (*right - *left) as usize, (*bottom - *top) as usize)
    } else {
        whole
    }
}

/// The default crop from `DefaultCropOrigin` and `DefaultCropSize` (both, two values each), inside `area`: rounded to whole
/// pixels and clipped to the area. The whole area when either tag is missing or the wrong length, when the size is under
/// one pixel or the origin negative or NaN, and when the clip leaves nothing (an origin on or past the area's far edge,
/// which would otherwise be a zero-size crop that develops as the whole area while the file's metadata reported 0).
fn default_crop(origin: Option<&[f64]>, size: Option<&[f64]>, area: Rect) -> Rect {
    let whole = Rect::new(0, 0, area.width, area.height);
    let (Some([x, y]), Some([cw, ch])) = (origin, size) else { return whole };
    if !(*cw >= 1.0 && *ch >= 1.0 && *x >= 0.0 && *y >= 0.0) {
        return whole;
    }
    let crop = Rect::new(x.round() as usize, y.round() as usize, cw.round() as usize, ch.round() as usize).clipped(area.width, area.height);
    if crop.width == 0 || crop.height == 0 { whole } else { crop }
}

fn mat3(v: Option<Vec<f64>>) -> Option<Mat3> {
    let v = v?;
    if v.len() != 9 || v.iter().any(|x| !x.is_finite()) {
        return None;
    }
    let m = Mat3([[v[0], v[1], v[2]], [v[3], v[4], v[5]], [v[6], v[7], v[8]]]);
    (m.determinant().abs() > 1e-12).then_some(m)
}

fn vec3(v: Option<Vec<f64>>) -> Option<[f64; 3]> {
    let v = v?;
    (v.len() == 3 && v.iter().all(|x| x.is_finite() && *x > 0.0)).then(|| [v[0], v[1], v[2]])
}

/// The first value of a numeric tag if it is a finite number (a FLOAT / DOUBLE tag can hold NaN or infinity).
fn first_finite(values: Vec<f64>) -> Option<f64> {
    values.first().copied().filter(|v| v.is_finite())
}

/// Largest `BaselineSharpness` taken as stated; above it the tag is a stray value and the pipeline's own default stands.
const MAX_BASELINE_SHARPNESS: f64 = 16.0;

/// A `BaselineSharpness` value if it is finite, above 0 and at most [`MAX_BASELINE_SHARPNESS`].
fn usable_baseline_sharpness(v: f64) -> Option<f64> {
    (v.is_finite() && v > 0.0 && v <= MAX_BASELINE_SHARPNESS).then_some(v)
}

/// DNG tags kept as the file states them for a DNG export to write back ([`ColorData::passthrough`]): the noise model, the
/// demosaic hint and the default user crop of the camera (or phone), and the render hints of the profile. Nothing in this app
/// reads them; without this a DNG converted to a DNG lost them. An allow-list: the writer writes no other tag from there.
pub(crate) const PASSTHROUGH_TAGS: [u16; 8] = [
    t::BEST_QUALITY_SCALE,
    t::SHADOW_SCALE,
    t::ANTI_ALIAS_STRENGTH,
    t::BAYER_GREEN_SPLIT,
    t::COLORIMETRIC_REFERENCE,
    t::NOISE_PROFILE,
    t::DEFAULT_BLACK_RENDER,
    t::DEFAULT_USER_CROP,
];

/// Our private tag for [`ColorData::white_extension_ev`] (beside the `.dcp` ones, 65101 and 65102): ASCII, the
/// prefix and the number, so another writer's use of the same number is not taken for it.
pub(crate) const WHITE_EXTENSION_TAG: u16 = 65103;
const WHITE_EXTENSION_PREFIX: &str = "white-extension-ev:";
/// The largest white extension written or read, in stops; a real one is under 1.
const MAX_WHITE_EXTENSION_EV: f64 = 8.0;

fn plausible_extension(ev: &f64) -> bool {
    *ev > 0.0 && *ev <= MAX_WHITE_EXTENSION_EV
}

/// The tag's value for a white extension of `ev` stops, if it is one.
pub(crate) fn white_extension_value(ev: f64) -> Option<lcc_tiff::Value> {
    plausible_extension(&ev).then(|| lcc_tiff::Value::Ascii(format!("{WHITE_EXTENSION_PREFIX}{ev}")))
}

fn white_extension(ifd0: &Ifd, raw: &Ifd) -> f64 {
    let text = raw.string(WHITE_EXTENSION_TAG).or_else(|| ifd0.string(WHITE_EXTENSION_TAG));
    text.and_then(|t| t.strip_prefix(WHITE_EXTENSION_PREFIX)?.parse::<f64>().ok()).filter(plausible_extension).unwrap_or(0.0)
}

/// Colour tags: DNG puts them in IFD0, but some writers use the raw IFD; prefer the raw IFD.
/// `order` is the file's byte order (for the binary gain-table-map tags).
pub(crate) fn color_data(ifd0: &Ifd, raw: &Ifd, order: ByteOrder) -> ColorData {
    let get = |tag: u16| raw.f64s(tag).or_else(|| ifd0.f64s(tag));
    let geti = |tag: u16| raw.u16(tag).or_else(|| ifd0.u16(tag));
    ColorData {
        illuminant: [geti(t::CALIBRATION_ILLUMINANT_1).unwrap_or(0), geti(t::CALIBRATION_ILLUMINANT_2).unwrap_or(0)],
        color_matrix: [mat3(get(t::COLOR_MATRIX_1)), mat3(get(t::COLOR_MATRIX_2))],
        forward_matrix: [mat3(get(t::FORWARD_MATRIX_1)), mat3(get(t::FORWARD_MATRIX_2))],
        camera_calibration: [mat3(get(t::CAMERA_CALIBRATION_1)), mat3(get(t::CAMERA_CALIBRATION_2))],
        analog_balance: vec3(get(t::ANALOG_BALANCE)),
        as_shot_neutral: vec3(get(t::AS_SHOT_NEUTRAL)),
        as_shot_white_xy: get(t::AS_SHOT_WHITE_XY).filter(|v| v.len() == 2 && v[0] > 0.0 && v[1] > 0.0).map(|v| Xy::new(v[0], v[1])),
        baseline_exposure: get(t::BASELINE_EXPOSURE).and_then(first_finite).unwrap_or(0.0)
            + get(t::BASELINE_EXPOSURE_OFFSET).and_then(first_finite).unwrap_or(0.0),
        white_extension_ev: white_extension(ifd0, raw),
        raw_baseline_exposure: 0.0,
        dng_baseline_exposure: None,
        passthrough: {
            let mut kept: Vec<(u16, lcc_tiff::Value)> =
                PASSTHROUGH_TAGS.iter().filter_map(|&tag| raw.get(tag).or_else(|| ifd0.get(tag)).map(|e| (tag, e.value.clone()))).collect();
            kept.sort_by_key(|(tag, _)| *tag);
            kept
        },
        // DNG 1.7 BaselineSharpness (IFD 0 or the enhanced IFD); implausible values are ignored
        baseline_sharpness: get(t::BASELINE_SHARPNESS).and_then(first_finite).and_then(usable_baseline_sharpness),
        profile: profile_look(ifd0, raw, order),
        kelvin_presets: None,
        balanced_as_shot: None,
    }
}

/// The profile look tags (`ProfileHueSatMap*`, `ProfileLookTable*`, `ProfileToneCurve`,
/// `ProfileGainTableMap*`); malformed ones are ignored. Like the colour tags, read from the raw IFD
/// first, else IFD 0.
pub(crate) fn profile_look(ifd0: &Ifd, raw: &Ifd, order: ByteOrder) -> ProfileLook {
    let pick = |tag: u16| if raw.contains(tag) { raw } else { ifd0 };
    let table = |dims: u16, data: u16, enc: u16| {
        let ifd = pick(dims);
        let dims = ifd.u64s(dims)?;
        let data = ifd.f64s(data)?;
        HsvTable::from_tags(&dims, &data, ifd.u64s(enc).and_then(|v| v.first().copied()).unwrap_or(0))
    };
    ProfileLook {
        hue_sat_map: [
            table(t::PROFILE_HUE_SAT_MAP_DIMS, t::PROFILE_HUE_SAT_MAP_DATA_1, t::PROFILE_HUE_SAT_MAP_ENCODING),
            table(t::PROFILE_HUE_SAT_MAP_DIMS, t::PROFILE_HUE_SAT_MAP_DATA_2, t::PROFILE_HUE_SAT_MAP_ENCODING),
        ],
        look_table: table(t::PROFILE_LOOK_TABLE_DIMS, t::PROFILE_LOOK_TABLE_DATA, t::PROFILE_LOOK_TABLE_ENCODING),
        tone_curve: pick(t::PROFILE_TONE_CURVE).f64s(t::PROFILE_TONE_CURVE).and_then(|v| ToneCurve::from_tag(&v)),
        gain_table_map: gain_table_map(ifd0, raw, order),
    }
}

/// The gain table map (DNG 1.7 precedence): `ProfileGainTableMap2` from IFD 0 (the embedded
/// camera profile), else from the raw IFD; else `ProfileGainTableMap` from the raw IFD (where DNG
/// 1.6 put it, and where Apple writes it), else from IFD 0 (where DNG 1.7 says it was meant to be).
/// A malformed tag falls through to the next one.
fn gain_table_map(ifd0: &Ifd, raw: &Ifd, order: ByteOrder) -> Option<GainTableMap> {
    let parse = |ifd: &Ifd, tag: u16| ifd.bytes(tag).and_then(|b| GainTableMap::parse(b, order, tag == t::PROFILE_GAIN_TABLE_MAP_2));
    parse(ifd0, t::PROFILE_GAIN_TABLE_MAP_2)
        .or_else(|| parse(raw, t::PROFILE_GAIN_TABLE_MAP_2))
        .or_else(|| parse(raw, t::PROFILE_GAIN_TABLE_MAP))
        .or_else(|| parse(ifd0, t::PROFILE_GAIN_TABLE_MAP))
}

pub(crate) fn decode(bytes: &[u8], mode: Mode) -> Result<RawImage> {
    decode_as(bytes, mode, RawFormat::Dng)
}

/// Whether a TIFF that is not a DNG describes a raw image the way DNG does: a full-resolution CFA IFD
/// and DNG's own statement of the white balance (`AsShotNeutral`, in IFD0 or the raw IFD), in a coding
/// [`decode_as`] reads: uncompressed, or lossless JPEG whose scan header the lossless decoder accepts.
/// Such files (Hasselblad 3FR and FFF) carry no DNG version tag, so they are not DNGs, but nothing else
/// in them needs a maker-specific reader. Without the white-balance tag nothing in the file says how
/// to read its colour, and the file stays an undecodable raw.
pub(crate) fn is_plain_cfa_tiff(tiff: &Tiff, bytes: &[u8]) -> bool {
    let Some(raw) = raw_ifd(tiff) else { return false };
    if !raw.contains(t::AS_SHOT_NEUTRAL) && !tiff.ifds.first().is_some_and(|i| i.contains(t::AS_SHOT_NEUTRAL)) {
        return false;
    }
    let Ok(info) = raw.image() else { return false };
    if info.samples_per_pixel != 1 || !(1..=16).contains(&info.bits()) || info.sample_format == 3 {
        return false;
    }
    match info.compression {
        t::compression::NONE => true,
        t::compression::JPEG => info
            .chunks(bytes.len() as u64)
            .first()
            .and_then(|c| lcc_tiff::image::chunk_bytes(bytes, c))
            .is_some_and(|src| crate::tiffraw::check_jpeg_frame(src).is_ok()),
        _ => false,
    }
}

/// [`decode`] for the TIFF-based raws that follow the DNG layout without being DNGs (`format` says
/// which). They differ in one respect: when the raw IFD states no `CFAPattern`, the layout is RGGB
/// anchored at the sensor origin.
pub(crate) fn decode_as(bytes: &[u8], mode: Mode, format: RawFormat) -> Result<RawImage> {
    let tiff = Tiff::parse(bytes)?;
    let raw = raw_ifd(&tiff).ok_or_else(|| RawError::Corrupt("DNG without a raw image IFD".into()))?;
    decode_ifd(bytes, &tiff, raw, raw, mode, format)
}

/// The smallest reduced-resolution copy of a DNG's LinearRaw image whose default crop still has a long edge of
/// `min_long` px: Lightroom keeps 256, 512 and 2048 px copies beside the full image of its HDR and panorama
/// merges, so a thumbnail decodes a 512 px copy instead of a 24k × 7k image (about 19 s). Only a copy that the main
/// image's tags describe as well: same samples per pixel and aspect ratio (within 1 %), and a main image without
/// opcode lists, a linearization table or black-level deltas (all in full-size pixel coordinates).
fn reduced_ifd<'a>(tiff: &'a Tiff, main: &Ifd, min_long: usize) -> Option<&'a Ifd> {
    if main.u16(t::PHOTOMETRIC) != Some(photometric::LINEAR_RAW) {
        return None;
    }
    let full_size_tags =
        [t::OPCODE_LIST_1, t::OPCODE_LIST_2, t::OPCODE_LIST_3, t::LINEARIZATION_TABLE, t::BLACK_LEVEL_DELTA_H, t::BLACK_LEVEL_DELTA_V];
    if full_size_tags.iter().any(|&tag| main.contains(tag)) {
        return None;
    }
    let (mw, mh) = (main.u64(t::IMAGE_WIDTH)?, main.u64(t::IMAGE_LENGTH)?);
    if mw == 0 || mh == 0 {
        return None;
    }
    let crop_long = match main.f64s(t::DEFAULT_CROP_SIZE).as_deref() {
        Some([w, h]) if w.is_finite() && h.is_finite() && *w >= 1.0 && *h >= 1.0 => w.max(*h).min(mw.max(mh) as f64),
        _ => mw.max(mh) as f64,
    };
    let cpp = main.u16(t::SAMPLES_PER_PIXEL).unwrap_or(1);
    tiff.all_ifds()
        .into_iter()
        .filter(|i| i.u32(t::NEW_SUBFILE_TYPE) == Some(1) && i.u16(t::PHOTOMETRIC) == Some(photometric::LINEAR_RAW))
        .filter(|i| i.u16(t::SAMPLES_PER_PIXEL).unwrap_or(1) == cpp)
        .filter_map(|i| {
            let (w, h) = (i.u64(t::IMAGE_WIDTH)?, i.u64(t::IMAGE_LENGTH)?);
            let (a, b) = (w.checked_mul(mh)?, h.checked_mul(mw)?);
            let same_aspect = w > 0 && h > 0 && a.abs_diff(b).saturating_mul(100) <= a;
            let covers = crop_long * w as f64 / mw as f64 >= min_long as f64;
            (same_aspect && covers && w < mw && h < mh).then_some((i, w))
        })
        .min_by_key(|&(_, w)| w)
        .map(|(i, _)| i)
}

/// [`decode`] from the smallest reduced-resolution copy of the raw image that covers `min_long` ([`reduced_ifd`]):
/// the main image's levels, colour and metadata, its active area and default crop scaled to the copy. `None` when the
/// file keeps no such copy.
pub(crate) fn decode_reduced(bytes: &[u8], min_long: usize) -> Result<Option<RawImage>> {
    let tiff = Tiff::parse(bytes)?;
    let Some(main) = raw_ifd(&tiff) else { return Ok(None) };
    let Some(small) = reduced_ifd(&tiff, main, min_long) else { return Ok(None) };
    decode_ifd(bytes, &tiff, small, main, Mode::Full, RawFormat::Dng).map(Some)
}

/// [`decode_as`] of the samples in `pixels`, described by the raw IFD `main`: the same IFD, or (see
/// [`decode_reduced`]) a reduced-resolution copy of it, whose own level tags win and whose geometry is `main`'s
/// scaled to its size.
fn decode_ifd(bytes: &[u8], tiff: &Tiff, pixels: &Ifd, main: &Ifd, mode: Mode, format: RawFormat) -> Result<RawImage> {
    let ifd0 = &tiff.ifds[0];
    check_backward_version(ifd0)?;
    let raw = main;
    let info = if std::ptr::eq(pixels, raw) { raw_image_info(bytes, raw)? } else { pixels.image()? };
    let (w, h, cpp) = (info.width as usize, info.height as usize, info.samples_per_pixel as usize);
    // one sample (CFA or monochrome), RGB or four colours; two are neither and can't be developed (issue #1511)
    if !matches!(cpp, 1 | 3 | 4) {
        return Err(RawError::Unsupported(format!("{cpp} samples per pixel")));
    }
    // DNG 1.7 interleave factors: refused before any sample is read, by the rule the full decode and the header probe share
    let (rows, cols) = interleave_factors(pixels);
    check_interleave(rows, cols)?;
    // GoPro's GPR: the raw image is one VC-5 coded tile (`crate::vc5`). Both modes apply the image and tile checks first (the
    // chunk table against the file, the sample count against the bytes, the tile layout); the full decode then reads the tile
    let mut data = if info.compression == t::compression::VC5 {
        crate::tiffraw::check_image(bytes, &info)?;
        let tile = vc5_tile(bytes, pixels, &info)?;
        match mode {
            Mode::Full => RawData::U16(vc5_decode(tile, &info)?),
            Mode::Header => RawData::U16(Vec::new()),
        }
    } else {
        read_image_in(mode, bytes, &info, tiff.order, Packing::Msb)?
    };
    let bits = info.bits() as u32;

    // DNG 1.7 interleaved storage: the raster is a permutation of the mosaic, so undo it before
    // anything reads a sample as a pixel.
    if mode == Mode::Full {
        deinterleave(&mut data, w, h, cpp, rows, cols)?;
    }

    // a reduced copy's own levels, where it states them
    let levels = |tag| if pixels.contains(tag) { pixels } else { raw };
    let float = matches!(data, RawData::F32(_));
    let default_white = if float { 1.0 } else { ((1u64 << bits.min(16)) - 1) as f32 };
    let white = white_levels(&levels(t::WHITE_LEVEL).f64s(t::WHITE_LEVEL).unwrap_or_default(), default_white);
    // No sensor records NaN or infinity, so such a float sample is damage. Left in, it turns into NaN in demosaic
    // arithmetic and spreads; NaN and −∞ read as black (0), +∞ as the white level (a clipped highlight). Finite
    // samples, negative or above white included, are kept as stored.
    if let RawData::F32(v) = &mut data {
        for (i, s) in v.iter_mut().enumerate() {
            if !s.is_finite() {
                *s = if *s > 0.0 { white.get(i % cpp).or(white.first()).copied().unwrap_or(default_white) } else { 0.0 };
            }
        }
    }

    // (a FLOAT / DOUBLE tag can hold NaN or infinity: such a level reads as 0, in its place)
    let level = |v: f64| Some(v as f32).filter(|v| v.is_finite()).unwrap_or(0.0);
    let (br, bc, values) = black_pattern(
        &levels(t::BLACK_LEVEL).u64s(t::BLACK_LEVEL_REPEAT_DIM).unwrap_or_default(),
        levels(t::BLACK_LEVEL).f64s(t::BLACK_LEVEL).unwrap_or_default().into_iter().map(level).collect(),
        cpp,
    );
    let floats = |tag| raw.f64s(tag).unwrap_or_default().into_iter().map(level).collect::<Vec<f32>>();
    let black =
        BlackLevel { repeat_rows: br, repeat_cols: bc, values, delta_h: floats(t::BLACK_LEVEL_DELTA_H), delta_v: floats(t::BLACK_LEVEL_DELTA_V) };

    // geometry in the main image's pixels (a reduced copy's is scaled below)
    let (full_w, full_h) = if std::ptr::eq(pixels, raw) {
        (w, h)
    } else {
        (raw.u64(t::IMAGE_WIDTH).unwrap_or(0) as usize, raw.u64(t::IMAGE_LENGTH).unwrap_or(0) as usize)
    };
    if full_w == 0 || full_h == 0 {
        return Err(RawError::Corrupt("raw image IFD without a size".into()));
    }
    let active_area = active_area_of(raw.u64s(t::ACTIVE_AREA).as_deref(), full_w, full_h);
    let crop = default_crop(raw.f64s(t::DEFAULT_CROP_ORIGIN).as_deref(), raw.f64s(t::DEFAULT_CROP_SIZE).as_deref(), active_area);
    // the developed size, which the metadata reports whatever copy the samples come from: the one rule `RawInfo::developed_size`
    // applies (the crop, else the area, rows stretched by a tall pixel), in the main image's pixels
    let pixel_aspect = default_scale_aspect(raw.f64s(t::DEFAULT_SCALE).as_deref());
    let developed = crate::developed_size_of(crop, active_area, pixel_aspect);
    let (active_area, crop) = if (full_w, full_h) == (w, h) {
        (active_area, crop)
    } else {
        let (sx, sy) = (w as f64 / full_w as f64, h as f64 / full_h as f64);
        let scale = |r: Rect| {
            let (x, y) = ((r.x as f64 * sx).round() as usize, (r.y as f64 * sy).round() as usize);
            let (x1, y1) = (((r.x + r.width) as f64 * sx).round() as usize, ((r.y + r.height) as f64 * sy).round() as usize);
            Rect::new(x, y, x1.saturating_sub(x).max(1), y1.saturating_sub(y).max(1))
        };
        let area = scale(active_area).clipped(w, h);
        (area, scale(crop).clipped(area.width, area.height))
    };

    let cfa = if info.photometric == photometric::CFA {
        if raw.u16(t::CFA_LAYOUT).unwrap_or(1) != 1 {
            return Err(RawError::Unsupported("non-rectangular CFA layout".into()));
        }
        let dim = raw.u64s(t::CFA_REPEAT_PATTERN_DIM).unwrap_or_else(|| vec![2, 2]);
        let (rows, cols) = match dim.as_slice() {
            [r, c] if (1..=16).contains(r) && (1..=16).contains(c) => (*r as usize, *c as usize),
            _ => return Err(RawError::Corrupt("bad CFARepeatPatternDim".into())),
        };
        // a TIFF that is not a DNG may leave the layout out: RGGB from the sensor origin
        let assumed = [0u8, 1, 1, 2];
        let stated = raw.bytes(t::CFA_PATTERN_EP);
        let pat = match stated {
            Some(p) => p,
            None if format != RawFormat::Dng && (rows, cols) == (2, 2) => &assumed,
            None => return Err(RawError::Corrupt("missing CFAPattern".into())),
        };
        if pat.len() != rows * cols {
            return Err(RawError::Corrupt("CFAPattern size mismatch".into()));
        }
        let planes = raw.bytes(t::CFA_PLANE_COLOR).map(|b| b.to_vec()).unwrap_or_else(|| vec![0, 1, 2]);
        let pattern: Vec<u8> = pat
            .iter()
            .map(|c| planes.iter().position(|p| p == c).map(|i| i as u8).filter(|&i| i < 3))
            .collect::<Option<_>>()
            .ok_or_else(|| RawError::Unsupported("CFA with more than three colours".into()))?;
        if cpp != 1 {
            return Err(RawError::Unsupported("CFA data with several samples per pixel".into()));
        }
        // a stated tag is anchored at the top-left of the ActiveArea (DNG spec); `RawImage::cfa`, like the assumed layout
        // above, is anchored at the sensor origin (the crop to the active area shifts it back), so move a stated
        // pattern's anchor out by the area's offset
        // (the app's own DNGs from before the writer followed the spec carry the sensor-origin pattern; they are marked by
        // a bare app-name Software tag ([`crate::dngwrite::is_legacy_software`]), the writer now says
        // [`crate::dngwrite::software`], and keep their original reading)
        let at_origin = Cfa { width: cols, height: rows, pattern };
        let legacy_writer = [raw, ifd0].iter().any(|i| i.string(t::SOFTWARE).as_deref().is_some_and(crate::dngwrite::is_legacy_software));
        let from_origin = legacy_writer || stated.is_none();
        Some(if from_origin { at_origin } else { at_origin.shifted(cols - active_area.x % cols, rows - active_area.y % rows) })
    } else {
        None
    };

    let opcode_list = |tag| raw.bytes(tag).map(opcodes::parse_list_report).unwrap_or_default();
    let ((list1, u1), (list2, u2), (list3, u3)) = (opcode_list(t::OPCODE_LIST_1), opcode_list(t::OPCODE_LIST_2), opcode_list(t::OPCODE_LIST_3));
    let mut opcodes = crate::OpcodeLists { list1, list2, list3, unread: u1 + u2 + u3, list1_left: None };

    // the linearization table (integer data only), after OpcodeList1: the DNG order is the stored samples, list 1, then the
    // table (the module doc of `crate::opcodes` states the same). Only here does a file's samples pass through both.
    let mut linearized = false;
    if let (RawData::U16(v), Some(table)) = (&mut data, pixels.u64s(t::LINEARIZATION_TABLE).filter(|t| !t.is_empty())) {
        let table: Vec<u16> = table.iter().map(|&x| x.min(65535) as u16).collect();
        // (what ran is decided once, by `list_runs`, and recorded: the rest of the list stays pending for the picture and for
        // a rewrite. A header probe runs nothing and records nothing: the description of a file is the same read either way)
        let runs = opcodes::list_runs(&opcodes.list1, w, h, cpp);
        if mode == Mode::Full && runs.contains(&true) {
            apply_list1_to_stored(v, (w, h, cpp), cfa.as_ref(), &opcodes.list1, &runs)?;
            opcodes.mark_list1_run(&runs);
        }
        linearize(v, &table);
        linearized = true;
    }

    let mut metadata = lcc_meta::from_tiff(tiff);
    let mut color = color_data(ifd0, raw, tiff.order);
    let (mut format, mut wb_multipliers) = (format, None);
    // a pixel-shift merge made by this app is recognised by a usable provenance block in its XMP (well formed and within
    // the limits): any other block is no block, and the file reads as the DNG it is
    if ifd0.bytes(t::XMP).and_then(crate::merge_provenance::Provenance::from_bytes).is_some() {
        metadata.software = Some(crate::merge_provenance::software());
        // Its colour is the camera's: the same raw data as the NEFX of the same series, so it is read like one (the white
        // balance multipliers, no colour matrices: the starting look is fitted to its preview, the camera profile and
        // the white balance scale are as for the camera's raw). The colour tags (and the baseline exposure) stay in the
        // file for other converters; this reader ignores them.
        // (The white balance has to be there as `AsShotNeutral`: a merge whose source had only `AsShotWhiteXY` (the writer then
        // writes only that) would read as a raw with no white balance at all, so it stays the DNG it is, colour tags
        // included.)
        if format == RawFormat::Dng
            && cpp == 3
            && cfa.is_none()
            && let Some(multipliers) = neutral_multipliers(&color)
        {
            wb_multipliers = Some(multipliers);
            color = ColorData {
                kelvin_presets: metadata.model.as_deref().and_then(|model| crate::kelvin_builtin::find(metadata.make.as_deref(), model)),
                ..Default::default()
            };
            format = RawFormat::Nef;
        }
    }
    metadata.width = Some(developed.0 as u32);
    metadata.height = Some(developed.1 as u32);
    // the library's own reading (`lcc_meta::from_tiff`: IFD 0's Orientation when it is 1 to 8, else the XMP packet's
    // `tiff:Orientation`), the one the embedded-preview path and Update DNG turn the preview by; upright when neither says
    let orientation = metadata.orientation.unwrap_or(Orientation::Normal);
    let img = RawImage {
        format,
        width: w,
        height: h,
        cpp,
        data,
        cfa,
        bits,
        black,
        white,
        active_area,
        crop,
        orientation,
        color,
        wb_multipliers,
        linearized,
        pixel_aspect,
        opcodes,
        metadata,
        lens_metadata: Default::default(),
    };
    img.validate_for(mode)?;
    Ok(img)
}

/// Map stored samples through a `LinearizationTable`: a sample past the table's end reads as its last entry.
fn linearize(samples: &mut [u16], table: &[u16]) {
    let Some(last) = table.len().checked_sub(1) else { return };
    samples.iter_mut().for_each(|s| *s = table.get((*s as usize).min(last)).copied().unwrap_or(*s));
}

/// Run the opcodes of `OpcodeList1` that `runs` marks ([`opcodes::list_runs`]) on the stored samples of a `w × h × cpp`
/// image (`size`), in place: the samples are held as floats at the list's scale ([`opcodes::LIST1_INTEGER_SCALE`]), and
/// come back rounded to whole counts and held to the 16 bits a table is indexed by. Nothing but the table follows, so no
/// value leaves that range. (The rounding is the one difference from a file with no table, whose list 1 runs in
/// `normalized` and stays float: a count the list leaves at 100.6 is 101 here, before the table, and 100.6 there.)
fn apply_list1_to_stored(
    samples: &mut [u16],
    size: (usize, usize, usize),
    cfa: Option<&Cfa>,
    list1: &[opcodes::Opcode],
    runs: &[bool],
) -> Result<()> {
    let (w, h, cpp) = size;
    let mut buf = crate::normalized_buffer(samples.len(), w, h)?;
    buf.iter_mut().zip(samples.iter()).for_each(|(o, &s)| *o = f32::from(s));
    opcodes::apply_list_planned(list1, runs, &mut buf, w, h, cpp, cfa, opcodes::LIST1_INTEGER_SCALE);
    // (`as` saturates and reads NaN as 0; the list leaves every sample finite)
    samples.iter_mut().zip(&buf).for_each(|(s, &v)| *s = v.round().clamp(0.0, 65535.0) as u16);
    Ok(())
}

/// The layout of the main raw IFD's image as the decoder reads it: the IFD's own description with the understated-strip
/// repair ([`extend_understated_strip`]) applied. Everything that reads the main raw samples (the decode and the DNG digest
/// check, which hashes them) starts here, so both read one strip the same way.
pub(crate) fn raw_image_info(bytes: &[u8], raw: &Ifd) -> Result<lcc_tiff::image::ImageInfo> {
    let mut info = raw.image()?;
    extend_understated_strip(bytes, &mut info, raw);
    Ok(info)
}

/// The DNG 1.7 `RowInterleaveFactor` and `ColumnInterleaveFactor` of an IFD (1 when absent): the one place the tags are read
/// ([`deinterleave`] consumes them, and the DNG digest check treats a file that has any as not comparable).
pub(crate) fn interleave_factors(ifd: &Ifd) -> (usize, usize) {
    let factor = |tag| ifd.u16(tag).map(usize::from).unwrap_or(1);
    (factor(t::ROW_INTERLEAVE_FACTOR), factor(t::COLUMN_INTERLEAVE_FACTOR))
}

/// Trust the file over `StripByteCounts` for an uncompressed single-strip integer image whose byte count is exactly
/// `ActiveArea` columns by `ImageLength` rows while the file holds the whole `ImageWidth` by `ImageLength` raster from
/// the strip's offset on. DJI Mavic 3 DNGs count the active columns (5280) for a strip of full 5376-wide rows that ends
/// at the end of the file; reading only the counted bytes left the bottom rows black. The strip is lengthened only then
/// (never past the end of the file), and the active area has to start at column 0 and stay inside the image.
/// Adapted from craft-libs #2042 (issue craft-libs #2040).
fn extend_understated_strip(bytes: &[u8], info: &mut lcc_tiff::image::ImageInfo, raw: &Ifd) {
    let bits = u64::from(info.bits());
    if !matches!(info.layout, lcc_tiff::image::Layout::Strips { .. })
        || info.compression != t::compression::NONE
        || info.samples_per_pixel != 1
        || info.planar == 2
        || !matches!(info.sample_format, 1 | 2)
        || !matches!(bits, 8 | 16)
    {
        return;
    }
    let ([offset], [count]) = (&info.offsets[..], &info.byte_counts[..]) else { return };
    let Some([top, left, bottom, right]) = raw.u64s(t::ACTIVE_AREA).and_then(|a| <[u64; 4]>::try_from(a).ok()) else { return };
    if left != 0 || bottom <= top || bottom > u64::from(info.height) || right == 0 || right >= u64::from(info.width) {
        return;
    }
    let raster_bytes = |width: u64| width.checked_mul(u64::from(info.height))?.checked_mul(bits / 8);
    let (Some(counted), Some(needed)) = (raster_bytes(right), raster_bytes(u64::from(info.width))) else { return };
    let fits = offset.checked_add(needed).is_some_and(|end| end <= bytes.len() as u64);
    if *count == counted && fits {
        info.byte_counts = vec![needed];
    }
}

/// Pixel height over width from `DefaultScale` (horizontal, vertical): only a tall pixel ([`crate::tall_pixel_ratio`]) counts
/// (the rows stretch; a wider-than-tall pixel is left alone). The ratio is kept as stated, not rounded: `DefaultScale` is exact.
fn default_scale_aspect(scale: Option<&[f64]>) -> f32 {
    match scale {
        Some([h, v]) if *h > 0.0 && *v > 0.0 => crate::tall_pixel_ratio(v / h).map_or(1.0, |r| r as f32),
        _ => 1.0,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn default_scale_makes_tall_pixels() {
        assert_eq!(default_scale_aspect(Some(&[1.0, 2.0])), 2.0);
        assert_eq!(default_scale_aspect(Some(&[1.0, 1.0])), 1.0);
        assert_eq!(default_scale_aspect(Some(&[2.0, 1.0])), 1.0);
        assert_eq!(default_scale_aspect(Some(&[1.0, 1.2])), 1.0);
        assert_eq!(default_scale_aspect(None), 1.0);
    }

    /// The tall-pixel range edges, inclusive at both ends, and a stated ratio kept exactly (no rounding).
    #[test]
    fn default_scale_tall_pixel_edges_are_inclusive_and_unrounded() {
        let aspect = |h: f64, v: f64| default_scale_aspect(Some(&[h, v]));
        assert_eq!(aspect(1.0, 1.4), 1.0, "below 1.5");
        assert_eq!(aspect(2.0, 2.9), 1.0, "1.45");
        assert_eq!(aspect(1.0, 1.5), 1.5, "1.5 counts, and is not rounded to 2");
        assert_eq!(aspect(2.0, 3.0), 1.5);
        assert_eq!(aspect(1.0, 1.6), 1.6);
        assert_eq!(aspect(1.0, 3.9), 3.9);
        assert_eq!(aspect(1.0, 4.0), 4.0, "4 counts");
        assert_eq!(aspect(2.0, 8.0), 4.0);
        assert_eq!(aspect(1.0, 4.1), 1.0, "above 4");
        assert_eq!(aspect(1.0, 8.0), 1.0);
        assert_eq!(aspect(0.0, 2.0), 1.0, "a zero horizontal scale is no ratio");
        assert_eq!(aspect(1.0, 0.0), 1.0);
        assert_eq!(aspect(1.0, f64::NAN), 1.0);
        assert_eq!(default_scale_aspect(Some(&[1.0])), 1.0, "not a pair");
    }

    use super::*;

    /// A 16-bit CFA DNG of `width` x `height` whose strip holds every row in full but whose `StripByteCounts` says
    /// `counted` bytes, with `extra` tags on the raw IFD.
    fn understated_strip_dng(width: u32, height: u32, counted: u32, active_area: Option<[u32; 4]>, extra: &[(u16, lcc_tiff::Value)]) -> Vec<u8> {
        use lcc_tiff::{IfdBuilder, ImageData, TiffWriter, Value};
        let mut raw = IfdBuilder::new();
        for (tag, value) in extra {
            raw.set(*tag, value.clone());
        }
        for (tag, value) in [
            (t::IMAGE_WIDTH, Value::Long(vec![width])),
            (t::IMAGE_LENGTH, Value::Long(vec![height])),
            (t::BITS_PER_SAMPLE, Value::Short(vec![16])),
            (t::SAMPLES_PER_PIXEL, Value::Short(vec![1])),
            (t::PHOTOMETRIC, Value::Short(vec![photometric::CFA])),
            (t::COMPRESSION, Value::Short(vec![1])),
            (t::CFA_REPEAT_PATTERN_DIM, Value::Short(vec![2, 2])),
            (t::CFA_PATTERN_EP, Value::Byte(vec![0, 1, 1, 2])),
        ] {
            raw.set(tag, value);
        }
        if let Some(area) = active_area {
            raw.set(t::ACTIVE_AREA, Value::Long(area.to_vec()));
        }
        let samples = (width * height) as u16;
        raw.set_image(ImageData::Strips { rows_per_strip: height, strips: vec![(1..=samples).flat_map(u16::to_le_bytes).collect()] });
        let mut bytes = TiffWriter::new(ByteOrder::Little, false).write(&[raw]).unwrap();
        // the writer counts the real bytes: understate that one count, a LONG in the IFD
        let count = (width * height * 2).to_le_bytes();
        let at = bytes.windows(4).position(|w| w == count).unwrap();
        bytes[at..at + 4].copy_from_slice(&counted.to_le_bytes());
        bytes
    }

    /// craft-libs #2042 / #2040: the DJI Mavic 3 counts 5280 x 3956 x 2 bytes for a strip that holds 5376-wide rows to
    /// the end of the file. The whole strip is read, not the counted part with zeros after it.
    #[test]
    fn a_strip_counted_only_active_area_wide_is_read_in_full() {
        let bytes = understated_strip_dng(8, 4, 6 * 4 * 2, Some([0, 0, 4, 6]), &[]);
        for mode in [Mode::Full, Mode::Header] {
            let img = decode_as(&bytes, mode, RawFormat::Dng).unwrap();
            assert_eq!((img.width, img.height), (8, 4));
        }
        let img = decode_as(&bytes, Mode::Full, RawFormat::Dng).unwrap();
        let RawData::U16(v) = &img.data else { panic!("integer samples") };
        assert_eq!(v, &(1..=32).collect::<Vec<u16>>());
    }

    /// Every other short strip keeps its counted bytes (zeros after them) or is refused: never lengthened.
    #[test]
    fn other_short_strips_are_not_lengthened() {
        let full: Vec<u16> = (1..=32).collect();
        let lengthened =
            |bytes: Vec<u8>| matches!(decode_as(&bytes, Mode::Full, RawFormat::Dng), Ok(RawImage { data: RawData::U16(ref v), .. }) if *v == full);
        let short = |counted, area, extra: &[(u16, lcc_tiff::Value)]| understated_strip_dng(8, 4, counted, area, extra);
        // no ActiveArea to explain the count
        assert!(!lengthened(short(6 * 4 * 2, None, &[])));
        // the count is not exactly the area's bytes
        assert!(!lengthened(short(5 * 4 * 2, Some([0, 0, 4, 6]), &[])));
        // samples that are not integers (SampleFormat 4 is undefined)
        assert!(!lengthened(short(6 * 4 * 2, Some([0, 0, 4, 6]), &[(t::SAMPLE_FORMAT, lcc_tiff::Value::Short(vec![4]))])));
        // the area reaches below the image
        assert!(!lengthened(short(6 * 4 * 2, Some([4, 0, 5, 6]), &[])));
        // the area does not start at column 0
        assert!(!lengthened(short(6 * 4 * 2, Some([0, 2, 4, 8]), &[])));
        // a hostile area far larger than the image
        assert!(!lengthened(short(6 * 4 * 2, Some([0, 0, u32::MAX, u32::MAX]), &[])));
        // the file does not hold the whole raster
        let mut cut = short(6 * 4 * 2, Some([0, 0, 4, 6]), &[]);
        cut.truncate(cut.len() - 8);
        assert!(!lengthened(cut));
    }

    /// Store `image` the way DNG 1.7 interleaves it: row `r` of the image is written to stored row
    /// `(r % rows) * (h / rows) + r / rows`, and columns likewise. This is the inverse of
    /// [`deinterleave`]'s destination map for a raster the factor divides, i.e. what a writer
    /// produces (the short-trailing-field case is covered by the hand-written fixtures below).
    fn interleave(image: &[u16], w: usize, h: usize, rows: usize, cols: usize) -> Vec<u16> {
        let (gh, gw) = (h / rows, w / cols);
        let mut out = vec![0u16; w * h];
        for r in 0..h {
            for c in 0..w {
                out[((r % rows) * gh + r / rows) * w + (c % cols) * gw + c / cols] = image[r * w + c];
            }
        }
        out
    }

    fn samples(d: &RawData) -> Vec<u16> {
        match d {
            RawData::U16(v) => v.clone(),
            RawData::F32(_) => Vec::new(),
        }
    }

    /// The image `image` laid out in stored order, given the image line each stored row and column
    /// holds. Written out by hand from the tag's plain reading, so it does not share a formula with
    /// the code under test.
    fn store(image: &[u16], w: usize, rows_img: &[usize], cols_img: &[usize]) -> Vec<u16> {
        let mut out = vec![0u16; image.len()];
        for (sr, &ir) in rows_img.iter().enumerate() {
            for (sc, &ic) in cols_img.iter().enumerate() {
                out[sr * w + sc] = image[ir * w + ic];
            }
        }
        out
    }

    #[test]
    fn deinterleaves_an_interleaved_raster() {
        // 3×3 rather than 2×2 on purpose: the 2×2 permutation is its own inverse, so a 2×2 fixture
        // would pass even with the direction of the permutation reversed. This is the shape a DNG
        // 1.7 file caught in the wild carried (JPEG XL, `RowInterleaveFactor`/`ColumnInterleaveFactor`
        // both 2) — its real-file ground truth is that it renders bit-identical to its
        // non-interleaved twin.
        let (w, h, rows, cols) = (12, 9, 3, 3);
        let image: Vec<u16> = (0..w * h).map(|i| i as u16).collect();
        let mut data = RawData::U16(interleave(&image, w, h, rows, cols));
        assert_ne!(samples(&data), image, "the fixture has to actually be permuted");
        deinterleave(&mut data, w, h, 1, rows, cols).unwrap();
        assert_eq!(samples(&data), image);

        // 2×2 as well, the shape Adobe's converter writes.
        let (w2, h2) = (12, 8);
        let image2: Vec<u16> = (0..w2 * h2).map(|i| i as u16).collect();
        let mut two = RawData::U16(interleave(&image2, w2, h2, 2, 2));
        deinterleave(&mut two, w2, h2, 1, 2, 2).unwrap();
        assert_eq!(samples(&two), image2);
    }

    #[test]
    fn deinterleave_pins_the_field_direction() {
        // Hand-computed ground truth for the tag's plain reading ("field g holds lines g, g+n,
        // g+2n, …"). The 3×3 test above round-trips against a helper written from the same reading
        // of the tag, so it fixes consistency but not the direction; and a 2×2 fixture cannot tell
        // the two directions apart, being its own inverse. These maps are written out literally so
        // a reversed permutation fails here. 3 row fields of h = 9 start at stored rows 0, 3, 6 and
        // hold image rows [0,3,6,1,4,7,2,5,8]; 2 column fields of w = 4 give [0,2,1,3].
        let (w, h) = (4, 9);
        let image: Vec<u16> = (0..(w * h) as u16).collect();
        let mut data = RawData::U16(store(&image, w, &[0, 3, 6, 1, 4, 7, 2, 5, 8], &[0, 2, 1, 3]));
        assert_ne!(samples(&data), image, "the fixture has to actually be permuted");
        deinterleave(&mut data, w, h, 1, 3, 2).unwrap();
        assert_eq!(samples(&data), image);
    }

    #[test]
    fn deinterleaves_a_raster_the_factor_does_not_divide() {
        // The spec fixes the number of fields, not that the size is a multiple of it: h = 7 over 3
        // row fields is 3 + 2 + 2 (the round-robin split), so field 0 starts at stored row 0 holding
        // image rows 0, 3, 6; field 1 at stored row 3 holding 1, 4; field 2 at stored row 5 holding
        // 2, 5. Columns: w = 5 over 2 fields is 3 + 2 → image columns [0,2,4,1,3].
        let (w, h) = (5, 7);
        let image: Vec<u16> = (0..(w * h) as u16).collect();
        let mut data = RawData::U16(store(&image, w, &[0, 3, 6, 1, 4, 2, 5], &[0, 2, 4, 1, 3]));
        assert_ne!(samples(&data), image, "the fixture has to actually be permuted");
        deinterleave(&mut data, w, h, 1, 3, 2).unwrap();
        assert_eq!(samples(&data), image);
    }

    #[test]
    fn deinterleave_is_a_no_op_at_one_and_refuses_a_hostile_factor() {
        let image: Vec<u16> = (0..48).collect();
        let mut plain = RawData::U16(image.clone());
        deinterleave(&mut plain, 8, 6, 1, 1, 1).unwrap();
        assert_eq!(samples(&plain), image);

        // A hostile factor is an error, not a scrambled image.
        let mut hostile = RawData::U16(image);
        assert!(deinterleave(&mut hostile, 8, 6, 1, 1 << 20, 1).is_err());
    }

    /// The factor bound is 1..=16 on each axis, inclusive at both ends: 0 and 17 are refused (beside a real interleave on
    /// the other axis), 1 and 16 are taken, and every case is judged from the picture, not from the tag.
    #[test]
    fn the_interleave_factor_bound_is_one_to_sixteen_on_each_axis() {
        let (w, h) = (32usize, 32usize);
        let image: Vec<u16> = (0..(w * h) as u16).collect();
        // the stored order the plain reading of the tag gives for `n` fields over 32 lines, written out literally:
        // field g holds lines g, g+n, ...
        let order = |n: usize| -> Vec<usize> { (0..n).flat_map(|g| (g..32).step_by(n)).collect() };
        for (rows, cols, ok) in [
            (2, 0, false),
            (2, 1, true),
            (2, 16, true),
            (2, 17, false),
            (0, 2, false),
            (1, 2, true),
            (16, 2, true),
            (17, 2, false),
            (16, 16, true),
            (17, 17, false),
        ] {
            let mut data = RawData::U16(store(&image, w, &order(rows.max(1)), &order(cols.max(1))));
            let result = deinterleave(&mut data, w, h, 1, rows, cols);
            assert_eq!(result.is_ok(), ok, "factors {rows} × {cols}");
            if ok {
                assert_eq!(samples(&data), image, "factors {rows} × {cols} undo the interleave");
            } else {
                assert!(matches!(result, Err(RawError::Unsupported(_))), "{rows} × {cols}: a refusal is `Unsupported`");
                assert_ne!(samples(&data), image, "a refused raster is left as stored");
            }
        }
    }

    /// 0 and 1 mean "no interleave" in any combination: the raster is left as stored, and that is not an error.
    #[test]
    fn factors_of_zero_and_one_alone_leave_the_raster_as_stored() {
        let image: Vec<u16> = (0..48).collect();
        for (rows, cols) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
            let mut data = RawData::U16(image.clone());
            deinterleave(&mut data, 8, 6, 1, rows, cols).unwrap();
            assert_eq!(samples(&data), image, "{rows} × {cols}");
        }
    }

    /// A factor larger than the dimension names empty trailing fields: the lines keep their order, and nothing indexes past
    /// the field table (the never-crash guard of `field_map`; without it the offsets subtract below zero).
    #[test]
    fn a_factor_larger_than_the_dimension_is_the_identity_and_never_panics() {
        for (w, h, rows, cols) in [(3usize, 5usize, 1usize, 8usize), (5, 3, 16, 1), (3, 2, 16, 8), (1, 1, 2, 2), (2, 1, 16, 16)] {
            let image: Vec<u16> = (0..(w * h) as u16).collect();
            let mut data = RawData::U16(image.clone());
            deinterleave(&mut data, w, h, 1, rows, cols).unwrap();
            assert_eq!(samples(&data), image, "{w} × {h} with factors {rows} × {cols}");
        }
        // the field maps themselves: one line per field then empty ones
        assert_eq!(field_map(3, 8).unwrap(), vec![0, 1, 2]);
        assert_eq!(field_map(1, 16).unwrap(), vec![0]);
    }

    /// Whole pixels move, whatever their sample count, and floating-point rasters take the same permutation.
    #[test]
    fn pixels_of_several_samples_and_float_rasters_are_rearranged_whole() {
        let (w, h, cpp) = (4usize, 6usize, 3usize);
        let rows_img = [0, 2, 4, 1, 3, 5];
        let cols_img = [0, 2, 1, 3];
        let image: Vec<u16> = (0..(w * h * cpp) as u16).collect();
        let mut stored = vec![0u16; image.len()];
        for (sr, &ir) in rows_img.iter().enumerate() {
            for (sc, &ic) in cols_img.iter().enumerate() {
                stored[(sr * w + sc) * cpp..][..cpp].copy_from_slice(&image[(ir * w + ic) * cpp..][..cpp]);
            }
        }
        let mut data = RawData::U16(stored.clone());
        deinterleave(&mut data, w, h, cpp, 2, 2).unwrap();
        assert_eq!(samples(&data), image);
        let mut float = RawData::F32(stored.iter().map(|&v| f32::from(v)).collect());
        deinterleave(&mut float, w, h, cpp, 2, 2).unwrap();
        assert_eq!(float, RawData::F32(image.iter().map(|&v| f32::from(v)).collect()));
    }

    /// A raster whose length is not the image's is refused, not read past; and a refused allocation is a limit error
    /// rather than an abort.
    #[test]
    fn a_raster_that_is_not_the_image_is_refused_and_an_impossible_allocation_is_a_limit() {
        let mut short = RawData::U16(vec![0; 10]);
        assert!(matches!(deinterleave(&mut short, 8, 6, 1, 2, 2), Err(RawError::Corrupt(_))));
        assert!(matches!(alloc_samples::<u16>(usize::MAX), Err(RawError::Limit(_))));
        assert_eq!(alloc_samples::<u16>(3).unwrap(), vec![0, 0, 0]);
        // the per-row tables are as fallible as the raster: a line count no allocator can serve (a hostile height) ends in a
        // limit error, where `vec![0usize; len]` aborted the process
        assert!(matches!(field_map(usize::MAX, 2), Err(RawError::Limit(_))));
        assert!(matches!(field_map(usize::MAX / 8, 2), Err(RawError::Limit(_))));
    }

    /// A 16-bit RGGB CFA DNG of `w` x `h` whose strip holds `stored`, with `extra` tags on the raw IFD.
    fn cfa_dng(w: u32, h: u32, stored: &[u16], extra: &[(u16, lcc_tiff::Value)]) -> Vec<u8> {
        use lcc_tiff::{IfdBuilder, ImageData, TiffWriter, Value};
        let mut raw = IfdBuilder::new();
        for (tag, value) in [
            (t::IMAGE_WIDTH, Value::Long(vec![w])),
            (t::IMAGE_LENGTH, Value::Long(vec![h])),
            (t::BITS_PER_SAMPLE, Value::Short(vec![16])),
            (t::SAMPLES_PER_PIXEL, Value::Short(vec![1])),
            (t::PHOTOMETRIC, Value::Short(vec![photometric::CFA])),
            (t::COMPRESSION, Value::Short(vec![1])),
            (t::CFA_REPEAT_PATTERN_DIM, Value::Short(vec![2, 2])),
            (t::CFA_PATTERN_EP, Value::Byte(vec![0, 1, 1, 2])),
        ] {
            raw.set(tag, value);
        }
        // (the extra tags last: they may replace a stated one)
        for (tag, value) in extra {
            raw.set(*tag, value.clone());
        }
        raw.set_image(ImageData::Strips { rows_per_strip: h, strips: vec![stored.iter().flat_map(|s| s.to_le_bytes()).collect()] });
        TiffWriter::new(ByteOrder::Little, false).write(&[raw]).unwrap()
    }

    /// The interleave tags reach the decoder, each on its own axis: a DNG written with `RowInterleaveFactor` and
    /// `ColumnInterleaveFactor` decodes to the picture it stores, with the CFA pattern as stated. With different factors
    /// per axis, a decoder that read the row tag for the columns (or ignored either) shows a different raster.
    #[test]
    fn a_dng_with_interleave_tags_decodes_to_the_image_it_stores() {
        use lcc_tiff::Value;
        let (w, h) = (8usize, 6usize);
        let image: Vec<u16> = (0..h).flat_map(|r| (0..w).map(move |c| (r * 100 + c) as u16)).collect();
        // stored row order for 3 row fields over 6 rows: [0,3,1,4,2,5]; 2 column fields over 8: [0,2,4,6,1,3,5,7]
        let rows3 = [0, 3, 1, 4, 2, 5];
        let cols2 = [0, 2, 4, 6, 1, 3, 5, 7];
        let ident_r: Vec<usize> = (0..h).collect();
        let ident_c: Vec<usize> = (0..w).collect();
        let decode_samples = |stored: &[u16], row: Option<u16>, col: Option<u16>| {
            let mut tags = Vec::new();
            tags.extend(row.map(|f| (t::ROW_INTERLEAVE_FACTOR, Value::Short(vec![f]))));
            tags.extend(col.map(|f| (t::COLUMN_INTERLEAVE_FACTOR, Value::Short(vec![f]))));
            let img = decode_as(&cfa_dng(w as u32, h as u32, stored, &tags), Mode::Full, RawFormat::Dng).unwrap();
            assert_eq!(img.cfa.as_ref().map(|c| c.name()).as_deref(), Some("RGGB"), "the CFA is read as stated");
            samples(&img.data)
        };
        // both axes, factors 3 and 2
        assert_eq!(decode_samples(&store(&image, w, &rows3, &cols2), Some(3), Some(2)), image, "rows 3 × columns 2");
        // either axis alone
        assert_eq!(decode_samples(&store(&image, w, &rows3, &ident_c), Some(3), None), image, "rows only");
        assert_eq!(decode_samples(&store(&image, w, &ident_r, &cols2), None, Some(2)), image, "columns only");
        // the same stored raster with the factors the other way round is another picture: the tags are not interchangeable
        let swapped = decode_samples(&store(&image, w, &rows3, &cols2), Some(2), Some(3));
        assert_ne!(swapped, image);
        // a raster stored without the tags is returned as stored (no interleave is assumed)
        let stored = store(&image, w, &rows3, &cols2);
        assert_eq!(decode_samples(&stored, None, None), stored);
        // a factor the bound refuses fails the decode with its own error, not a scrambled image
        let hostile = cfa_dng(w as u32, h as u32, &stored, &[(t::ROW_INTERLEAVE_FACTOR, Value::Short(vec![17]))]);
        assert!(matches!(decode_as(&hostile, Mode::Full, RawFormat::Dng), Err(RawError::Unsupported(_))));
    }

    /// `WhiteLevel` entries keep their channel positions, an unusable one reads as the default, and the edge of "usable" is
    /// pinned: positive and finite in `f32`.
    #[test]
    fn white_levels_keep_their_channel_positions_and_fall_back_one_entry_at_a_time() {
        const D: f32 = 16383.0;
        assert_eq!(white_levels(&[], D), vec![D], "no tag");
        assert_eq!(white_levels(&[4000.0], D), vec![4000.0]);
        assert_eq!(white_levels(&[4000.0, 5000.0, 6000.0], D), vec![4000.0, 5000.0, 6000.0]);
        // a bad entry does not move the ones after it down a channel
        assert_eq!(white_levels(&[4000.0, 0.0, 6000.0], D), vec![4000.0, D, 6000.0], "zero in the middle");
        assert_eq!(white_levels(&[0.0, 5000.0, 6000.0], D), vec![D, 5000.0, 6000.0], "zero first");
        assert_eq!(white_levels(&[4000.0, 5000.0, -1.0], D), vec![4000.0, 5000.0, D], "negative last");
        assert_eq!(white_levels(&[f64::NAN, 5000.0], D), vec![D, 5000.0], "NaN");
        // every entry bad: still one default per entry, not an empty list
        assert_eq!(white_levels(&[0.0, 0.0, 0.0], D), vec![D, D, D]);
        // the edges of "positive": zero is refused, the smallest positive f32 is kept
        assert_eq!(white_levels(&[0.0], D), vec![D], "zero is not a white level");
        assert_eq!(white_levels(&[f64::from(f32::MIN_POSITIVE)], D), vec![f32::MIN_POSITIVE]);
        assert_eq!(white_levels(&[1.0], D), vec![1.0]);
        // the edges of "finite": the largest f32 is kept, infinity and a double that rounds to it are not
        assert_eq!(white_levels(&[f64::from(f32::MAX)], D), vec![f32::MAX]);
        assert_eq!(white_levels(&[f64::INFINITY], D), vec![D], "+inf");
        assert_eq!(white_levels(&[f64::NEG_INFINITY], D), vec![D], "-inf");
        assert_eq!(white_levels(&[f64::MAX], D), vec![D], "a double above f32::MAX");
        // a float image's default is 1.0
        assert_eq!(white_levels(&[], 1.0), vec![1.0]);
        assert_eq!(white_levels(&[f64::INFINITY, 0.5], 1.0), vec![1.0, 0.5]);
    }

    /// A float DNG with an infinite `WhiteLevel` develops with the default white, not as black (1 / inf = 0), and an
    /// infinite sample is restored to that white.
    #[test]
    fn a_float_dng_with_an_infinite_white_level_keeps_a_usable_white() {
        use lcc_tiff::{IfdBuilder, ImageData, TiffWriter, Value};
        let mut raw = IfdBuilder::new();
        for (tag, value) in [
            (t::IMAGE_WIDTH, Value::Long(vec![2])),
            (t::IMAGE_LENGTH, Value::Long(vec![2])),
            (t::BITS_PER_SAMPLE, Value::Short(vec![32])),
            (t::SAMPLE_FORMAT, Value::Short(vec![3])),
            (t::SAMPLES_PER_PIXEL, Value::Short(vec![1])),
            (t::PHOTOMETRIC, Value::Short(vec![photometric::CFA])),
            (t::COMPRESSION, Value::Short(vec![1])),
            (t::CFA_REPEAT_PATTERN_DIM, Value::Short(vec![2, 2])),
            (t::CFA_PATTERN_EP, Value::Byte(vec![0, 1, 1, 2])),
            (t::WHITE_LEVEL, Value::Double(vec![f64::INFINITY])),
        ] {
            raw.set(tag, value);
        }
        let px = [0.25f32, f32::INFINITY, 0.5, 0.75];
        raw.set_image(ImageData::Strips { rows_per_strip: 2, strips: vec![px.iter().flat_map(|v| v.to_le_bytes()).collect()] });
        let bytes = TiffWriter::new(ByteOrder::Little, false).write(&[raw]).unwrap();
        let img = decode_as(&bytes, Mode::Full, RawFormat::Dng).unwrap();
        assert_eq!(img.white, vec![1.0]);
        assert_eq!(img.data, RawData::F32(vec![0.25, 1.0, 0.5, 0.75]), "the infinite sample is the white, finite ones are kept");
    }

    /// The default crop at the edges of every test it makes: a 100 x 80 area.
    #[test]
    fn the_default_crop_is_validated_at_its_edges_and_never_collapses() {
        let area = Rect::new(10, 20, 100, 80);
        let whole = Rect::new(0, 0, 100, 80);
        let crop = |o: &[f64], s: &[f64]| default_crop(Some(o), Some(s), area);
        // a plain crop, and its edges: it may touch the area's far edge exactly
        assert_eq!(crop(&[4.0, 6.0], &[50.0, 40.0]), Rect::new(4, 6, 50, 40));
        assert_eq!(crop(&[0.0, 0.0], &[100.0, 80.0]), whole, "the whole area, stated");
        assert_eq!(crop(&[50.0, 40.0], &[50.0, 40.0]), Rect::new(50, 40, 50, 40), "ends exactly at the edge");
        // larger than the area: clipped, not refused
        assert_eq!(crop(&[50.0, 40.0], &[60.0, 50.0]), Rect::new(50, 40, 50, 40));
        // a size of exactly one pixel counts; under one does not
        assert_eq!(crop(&[3.0, 3.0], &[1.0, 1.0]), Rect::new(3, 3, 1, 1));
        assert_eq!(crop(&[3.0, 3.0], &[0.999, 5.0]), whole);
        assert_eq!(crop(&[3.0, 3.0], &[5.0, 0.999]), whole);
        assert_eq!(crop(&[3.0, 3.0], &[0.0, 0.0]), whole);
        // an origin of zero counts; a negative one does not
        assert_eq!(crop(&[0.0, 7.0], &[10.0, 10.0]), Rect::new(0, 7, 10, 10));
        assert_eq!(crop(&[-0.5, 7.0], &[10.0, 10.0]), whole);
        assert_eq!(crop(&[7.0, -0.5], &[10.0, 10.0]), whole);
        // fractions round to the nearest pixel
        assert_eq!(crop(&[4.4, 6.6], &[10.4, 10.6]), Rect::new(4, 7, 10, 11));
        // an origin on or past the far edge leaves nothing: the whole area, never a zero-size crop
        assert_eq!(crop(&[100.0, 0.0], &[10.0, 10.0]), whole, "x at the width");
        assert_eq!(crop(&[0.0, 80.0], &[10.0, 10.0]), whole, "y at the height");
        assert_eq!(crop(&[500.0, 500.0], &[10.0, 10.0]), whole, "far past");
        assert_eq!(crop(&[99.0, 0.0], &[10.0, 10.0]), Rect::new(99, 0, 1, 10), "one pixel inside is a one-pixel-wide crop");
        assert_eq!(crop(&[f64::INFINITY, 0.0], &[10.0, 10.0]), whole);
        // NaN anywhere, a missing tag, a tag of the wrong length
        assert_eq!(crop(&[f64::NAN, 0.0], &[10.0, 10.0]), whole);
        assert_eq!(crop(&[0.0, 0.0], &[f64::NAN, 10.0]), whole);
        assert_eq!(default_crop(None, Some(&[10.0, 10.0]), area), whole);
        assert_eq!(default_crop(Some(&[1.0, 1.0]), None, area), whole);
        assert_eq!(default_crop(Some(&[1.0]), Some(&[10.0, 10.0]), area), whole);
        assert_eq!(default_crop(Some(&[1.0, 1.0, 1.0]), Some(&[10.0, 10.0]), area), whole);
    }

    /// An origin past the active area makes the file's metadata size the whole area, as the developed size is, rather than
    /// 0 x 0.
    #[test]
    fn a_crop_origin_past_the_area_does_not_report_a_zero_size() {
        use lcc_tiff::Value;
        let stored: Vec<u16> = (0..48).collect();
        let tags = |x: f64| [(t::DEFAULT_CROP_ORIGIN, Value::Double(vec![x, 0.0])), (t::DEFAULT_CROP_SIZE, Value::Double(vec![4.0, 4.0]))];
        for x in [8.0, 9.0, 1000.0] {
            let img = decode_as(&cfa_dng(8, 6, &stored, &tags(x)), Mode::Full, RawFormat::Dng).unwrap();
            assert_eq!(img.crop, Rect::new(0, 0, 8, 6), "origin {x}");
            assert_eq!((img.metadata.width, img.metadata.height), (Some(8), Some(6)), "origin {x}");
        }
        let img = decode_as(&cfa_dng(8, 6, &stored, &tags(7.0)), Mode::Full, RawFormat::Dng).unwrap();
        assert_eq!(img.crop, Rect::new(7, 0, 1, 4), "one pixel inside");
    }

    /// What the file's metadata calls its size is the developed size ([`RawInfo::developed_size`]): the crop (or the area when
    /// the crop is a pixel or less), the rows stretched by a tall pixel (`DefaultScale`), exactly as the NEF reader reports it.
    #[test]
    fn the_metadata_size_is_the_developed_size_tall_pixels_included() {
        use lcc_tiff::Value;
        let stored: Vec<u16> = (0..8 * 6).collect();
        let crop = |x: f64, y: f64, cw: f64, ch: f64| {
            vec![(t::DEFAULT_CROP_ORIGIN, Value::Double(vec![x, y])), (t::DEFAULT_CROP_SIZE, Value::Double(vec![cw, ch]))]
        };
        let scale = |h: f64, v: f64| (t::DEFAULT_SCALE, Value::Double(vec![h, v]));
        let cases: Vec<(&str, Vec<(u16, Value)>, (u32, u32), f32)> = vec![
            ("square pixels, no crop", vec![], (8, 6), 1.0),
            ("a 1:2 tall pixel: the rows are doubled", vec![scale(1.0, 2.0)], (8, 12), 2.0),
            ("a 2:3 pixel (1.5)", vec![scale(2.0, 3.0)], (8, 9), 1.5),
            ("a 1:1.4 pixel is not a tall pixel", vec![scale(1.0, 1.4)], (8, 6), 1.0),
            ("a crop and a tall pixel", [crop(1.0, 1.0, 4.0, 3.0), vec![scale(1.0, 2.0)]].concat(), (4, 6), 2.0),
            ("a crop one pixel wide is no crop (as the developed size has it)", crop(2.0, 0.0, 1.0, 4.0), (8, 6), 1.0),
            ("a crop one pixel high is no crop", crop(0.0, 2.0, 4.0, 1.0), (8, 6), 1.0),
            ("a crop two pixels each way is a crop", crop(0.0, 0.0, 2.0, 2.0), (2, 2), 1.0),
        ];
        for (what, tags, want, aspect) in cases {
            let img = decode_as(&cfa_dng(8, 6, &stored, &tags), Mode::Full, RawFormat::Dng).unwrap();
            assert_eq!((img.metadata.width, img.metadata.height), (Some(want.0), Some(want.1)), "{what}");
            assert_eq!(img.pixel_aspect, aspect, "{what}");
            let (w, h) = img.into_info().developed_size();
            assert_eq!((w as u32, h as u32), want, "{what}: the metadata and the developed size agree");
        }
    }

    /// An assumed layout (a non-DNG file without `CFAPattern`) is RGGB from the sensor origin whatever the active area's
    /// offset is; a stated one counts from the active area's top-left corner. Odd and even offsets on each axis.
    #[test]
    fn an_assumed_cfa_counts_from_the_sensor_origin_and_a_stated_one_from_the_active_area() {
        use lcc_tiff::Value;
        let (w, h) = (8u32, 6u32);
        let stored = vec![100u16; (w * h) as usize];
        for (top, left, shifted) in [(0u32, 0u32, "RGGB"), (0, 1, "GRBG"), (1, 0, "GBRG"), (1, 1, "BGGR"), (2, 2, "RGGB")] {
            let area = (t::ACTIVE_AREA, Value::Long(vec![top, left, h, w]));
            let name = |bytes: &[u8]| {
                let img = decode_as(bytes, Mode::Full, RawFormat::CfaTiff).unwrap();
                img.cfa.as_ref().map(Cfa::name)
            };
            let stated = cfa_dng(w, h, &stored, std::slice::from_ref(&area));
            assert_eq!(name(&stated).as_deref(), Some(shifted), "stated, {top} {left}");
            let assumed = without_tag(&stated, t::CFA_PATTERN_EP);
            assert_eq!(name(&assumed).as_deref(), Some("RGGB"), "assumed, {top} {left}");
            // a DNG may not leave the layout out
            assert!(decode_as(&assumed, Mode::Full, RawFormat::Dng).is_err());
        }
    }

    /// `file` (little-endian, one directory) with `tag`'s entry renamed to a private one, so that no reader finds it.
    fn without_tag(file: &[u8], tag: u16) -> Vec<u8> {
        let mut out = file.to_vec();
        let at = ByteOrder::Little.read_u32(file, 4).unwrap() as usize;
        let n = usize::from(ByteOrder::Little.read_u16(file, at).unwrap());
        let entry = (0..n).map(|i| at + 2 + 12 * i).find(|&e| ByteOrder::Little.read_u16(file, e) == Some(tag)).unwrap();
        out[entry..entry + 2].copy_from_slice(&0xfde8u16.to_le_bytes());
        out
    }

    /// `ActiveArea` falls back to the whole frame unless it is four values describing a non-empty rectangle inside it, and
    /// every edge of that is pinned: touching the far edges is inside (the common case), one past is not, an empty
    /// rectangle is not, a one-pixel one is.
    #[test]
    fn the_active_area_is_the_whole_frame_unless_it_is_a_non_empty_rectangle_inside_it() {
        let whole = Rect::new(0, 0, 100, 80);
        let area = |a: &[u64]| active_area_of(Some(a), 100, 80);
        assert_eq!(active_area_of(None, 100, 80), whole, "no tag");
        assert_eq!(area(&[4, 6, 76, 94]), Rect::new(6, 4, 88, 72), "inside");
        assert_eq!(area(&[0, 0, 80, 100]), whole, "stated as the whole frame");
        assert_eq!(area(&[4, 6, 80, 100]), Rect::new(6, 4, 94, 76), "bottom and right equal to the frame size are inside");
        assert_eq!(area(&[4, 6, 81, 94]), whole, "bottom one past the height");
        assert_eq!(area(&[4, 6, 76, 101]), whole, "right one past the width");
        assert_eq!(area(&[4, 6, 5, 94]), Rect::new(6, 4, 88, 1), "one row high");
        assert_eq!(area(&[4, 6, 76, 7]), Rect::new(6, 4, 1, 72), "one column wide");
        assert_eq!(area(&[4, 6, 4, 94]), whole, "bottom = top is empty");
        assert_eq!(area(&[4, 6, 76, 6]), whole, "right = left is empty");
        assert_eq!(area(&[76, 6, 4, 94]), whole, "top below bottom");
        assert_eq!(area(&[4, 94, 76, 6]), whole, "left right of right");
        assert_eq!(area(&[0, 0, u64::MAX, 100]), whole, "a bottom beyond usize on a 32-bit target");
        assert_eq!(area(&[0, 0, (1 << 32) + 5, 100]), whole, "a bottom that truncates to 5 in 32 bits");
        assert_eq!(area(&[0, 0, 80, (1 << 32) + 5]), whole, "a right that truncates to 5 in 32 bits");
        assert_eq!(area(&[4, 6, 76]), whole, "three values");
        assert_eq!(area(&[4, 6, 76, 94, 0]), whole, "five values");
        assert_eq!(area(&[]), whole, "none");
    }

    /// `BlackLevel` values must be `rows x cols x cpp` to be kept as a pattern; anything else is one level (the first), and a
    /// bad or absent repeat dimension is 1 x 1. Pinned as deliberate: no known writer does it, and the first value is the
    /// only consistent reading.
    #[test]
    fn black_levels_keep_a_matching_pattern_and_collapse_any_other_count_to_the_first() {
        let v = |n: usize| (1..=n).map(|i| i as f32 * 10.0).collect::<Vec<f32>>();
        // a 2 x 2 pattern of one sample: kept
        assert_eq!(black_pattern(&[2, 2], v(4), 1), (2, 2, v(4)));
        // 2 x 2 of three samples: 12 values
        assert_eq!(black_pattern(&[2, 2], v(12), 3), (2, 2, v(12)));
        // a count one short or one over: the first value alone
        assert_eq!(black_pattern(&[2, 2], v(3), 1), (1, 1, vec![10.0]));
        assert_eq!(black_pattern(&[2, 2], v(5), 1), (1, 1, vec![10.0]));
        // four values with no repeat dimension: the dimension is 1 x 1 and 4 != 1
        assert_eq!(black_pattern(&[], v(4), 1), (1, 1, vec![10.0]));
        // a per-sample table (3 values for 3 samples) with no dimension is a 1 x 1 pattern of three samples
        assert_eq!(black_pattern(&[], v(3), 3), (1, 1, v(3)));
        assert_eq!(black_pattern(&[1, 1], v(3), 3), (1, 1, v(3)));
        // one value: one level
        assert_eq!(black_pattern(&[2, 2], v(1), 1), (1, 1, vec![10.0]));
        assert_eq!(black_pattern(&[], v(1), 1), (1, 1, vec![10.0]));
        // none: 0
        assert_eq!(black_pattern(&[2, 2], vec![], 1), (1, 1, vec![0.0]));
        // the repeat dimension bound is 1..=16 on each axis, inclusive
        assert_eq!(black_pattern(&[16, 16], v(256), 1), (16, 16, v(256)));
        assert_eq!(black_pattern(&[1, 16], v(16), 1), (1, 16, v(16)));
        assert_eq!(black_pattern(&[16, 1], v(16), 1), (16, 1, v(16)));
        assert_eq!(black_pattern(&[17, 1], v(17), 1), (1, 1, vec![10.0]), "17 rows is out of range");
        assert_eq!(black_pattern(&[1, 17], v(17), 1), (1, 1, vec![10.0]), "17 columns is out of range");
        assert_eq!(black_pattern(&[0, 2], v(0), 1), (1, 1, vec![0.0]), "0 rows is out of range");
        assert_eq!(black_pattern(&[2, 0], v(2), 1), (1, 1, vec![10.0]), "0 columns is out of range");
        assert_eq!(black_pattern(&[2], v(2), 1), (1, 1, vec![10.0]), "a dimension of one value");
        assert_eq!(black_pattern(&[2, 2, 2], v(8), 1), (1, 1, vec![10.0]), "a dimension of three values");
        // the result always satisfies what the image check demands of a black level
        for (dim, n, cpp) in [(&[2u64, 2][..], 3usize, 1usize), (&[2, 2], 4, 1), (&[], 4, 1), (&[17, 1], 17, 1), (&[2, 2], 0, 3)] {
            let (r, c, values) = black_pattern(dim, v(n), cpp);
            assert!(BlackLevel { repeat_rows: r, repeat_cols: c, values, delta_h: vec![], delta_v: vec![] }.fits(cpp), "{dim:?} {n} {cpp}");
        }
    }

    /// `BaselineSharpness` is taken when it is finite, above 0 and at most 16: both ends of that pinned.
    #[test]
    fn baseline_sharpness_is_usable_above_zero_up_to_sixteen_inclusive() {
        assert_eq!(usable_baseline_sharpness(1.0), Some(1.0));
        assert_eq!(usable_baseline_sharpness(16.0), Some(16.0), "16 is the top");
        assert_eq!(usable_baseline_sharpness(16.0001), None);
        assert_eq!(usable_baseline_sharpness(0.0001), Some(0.0001));
        assert_eq!(usable_baseline_sharpness(0.0), None, "0 is no sharpness");
        assert_eq!(usable_baseline_sharpness(-1.0), None);
        assert_eq!(usable_baseline_sharpness(f64::NAN), None);
        assert_eq!(usable_baseline_sharpness(f64::INFINITY), None);
    }

    /// The header probe judges the layout as the full decode does: a compression no chunk decoder reads and an interleave
    /// factor outside the bound fail both, with the same kind of error (before, the probe described them as an editable raw).
    #[test]
    fn the_header_probe_refuses_what_the_full_decode_refuses() {
        use lcc_tiff::Value;
        let stored: Vec<u16> = (0..48).collect();
        let kind = |r: Result<RawImage>| r.err().map(|e| std::mem::discriminant(&e));
        let both = |tags: &[(u16, Value)]| {
            let bytes = cfa_dng(8, 6, &stored, tags);
            (kind(decode_as(&bytes, Mode::Full, RawFormat::Dng)), kind(decode_as(&bytes, Mode::Header, RawFormat::Dng)))
        };
        let unsupported = Some(std::mem::discriminant(&RawError::Unsupported(String::new())));
        // control: a plain file passes both
        assert_eq!(both(&[]), (None, None));
        // LZW, PackBits, old-style JPEG, an unknown code: no decoder reads them
        for c in [5u16, 6, 32773, 12345] {
            assert_eq!(both(&[(t::COMPRESSION, Value::Short(vec![c]))]), (unsupported, unsupported), "compression {c}");
        }
        // an interleave factor outside 1..=16 on either axis; a factor within it passes both
        for tag in [t::ROW_INTERLEAVE_FACTOR, t::COLUMN_INTERLEAVE_FACTOR] {
            assert_eq!(both(&[(tag, Value::Short(vec![17]))]), (unsupported, unsupported), "factor 17 on {tag}");
            assert_eq!(both(&[(tag, Value::Short(vec![16]))]), (None, None), "factor 16 on {tag}");
            assert_eq!(both(&[(tag, Value::Short(vec![2]))]), (None, None), "factor 2 on {tag}");
        }
    }

    /// A file that needs a newer DNG reader than 1.7 is refused, in both modes, with its version in the error; every
    /// version this reader (or the writer's 1.3 / 1.4 stamps) can read passes, and only the major and minor count.
    #[test]
    fn a_dng_that_needs_a_newer_reader_is_refused_with_its_version() {
        use lcc_tiff::Value;
        let stored: Vec<u16> = (0..48).collect();
        let result = |backward: &[u8], mode: Mode| {
            let tags = [(t::DNG_VERSION, Value::Byte(vec![1, 7, 0, 0])), (t::DNG_BACKWARD_VERSION, Value::Byte(backward.to_vec()))];
            decode_as(&cfa_dng(8, 6, &stored, &tags), mode, RawFormat::Dng)
        };
        for mode in [Mode::Full, Mode::Header] {
            for ok in [[1u8, 3, 0, 0], [1, 4, 0, 0], [1, 6, 0, 0], [1, 7, 0, 0], [1, 7, 1, 0], [1, 7, 255, 255], [0, 9, 0, 0], [1, 0, 0, 0]] {
                assert!(result(&ok, mode).is_ok(), "{ok:?} {mode:?}: {:?}", result(&ok, mode).err());
            }
            for (bad, shown) in [([1u8, 8, 0, 0], "1.8.0.0"), ([1, 8, 2, 3], "1.8.2.3"), ([2, 0, 0, 0], "2.0.0.0"), ([1, 255, 0, 0], "1.255.0.0")] {
                let Err(RawError::Unsupported(why)) = result(&bad, mode) else { panic!("{bad:?} {mode:?} should be refused") };
                assert!(why.contains(shown), "the error names the version: {why}");
            }
            // a tag that is not four bytes states nothing
            for short in [&[][..], &[1], &[1, 9], &[1, 9, 0]] {
                assert!(result(short, mode).is_ok(), "{short:?} {mode:?}");
            }
        }
        // no tag at all (what a plain TIFF raw has)
        assert!(decode_as(&cfa_dng(8, 6, &stored, &[]), Mode::Full, RawFormat::Dng).is_ok());
    }

    /// A DNG's orientation is the library's own reading of it: IFD 0's `Orientation` (1 to 8) first, the XMP packet's
    /// `tiff:Orientation` when IFD 0 has none, upright when neither does. Checked against `lcc_meta::extract`, which the
    /// embedded-preview path and Update DNG use, for every combination.
    #[test]
    fn the_raw_is_turned_as_the_library_reads_the_files_orientation() {
        use lcc_tiff::Value;
        let stored: Vec<u16> = (0..48).collect();
        let xmp = |o: &str| {
            format!(
                "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
                 <rdf:Description rdf:about=\"\" xmlns:tiff=\"http://ns.adobe.com/tiff/1.0/\" tiff:Orientation=\"{o}\"/></rdf:RDF></x:xmpmeta>"
            )
            .into_bytes()
        };
        let cases: Vec<(&str, Option<u16>, Option<Vec<u8>>, Orientation)> = vec![
            ("neither", None, None, Orientation::Normal),
            ("IFD 0 only", Some(6), None, Orientation::Rotate90),
            ("XMP only (no IFD 0 tag)", None, Some(xmp("8")), Orientation::Rotate270),
            ("both: IFD 0 wins", Some(3), Some(xmp("8")), Orientation::Rotate180),
            ("IFD 0 out of range: the XMP stands", Some(9), Some(xmp("6")), Orientation::Rotate90),
            ("IFD 0 zero: the XMP stands", Some(0), Some(xmp("6")), Orientation::Rotate90),
            ("XMP out of range", None, Some(xmp("9")), Orientation::Normal),
            ("XMP not a packet", None, Some(b"not xml at all".to_vec()), Orientation::Normal),
            ("XMP mirrored", None, Some(xmp("2")), Orientation::FlipH),
        ];
        for (what, ifd0, packet, want) in cases {
            let mut tags = Vec::new();
            tags.extend(ifd0.map(|o| (t::ORIENTATION, Value::Short(vec![o]))));
            tags.extend(packet.map(|p| (t::XMP, Value::Byte(p))));
            let bytes = cfa_dng(8, 6, &stored, &tags);
            let img = decode_as(&bytes, Mode::Full, RawFormat::Dng).unwrap();
            assert_eq!(img.orientation, want, "{what}");
            assert_eq!(
                Some(img.orientation),
                Some(lcc_meta::extract(&bytes).orientation.unwrap_or(Orientation::Normal)),
                "{what}: the library's reading"
            );
        }
    }

    /// `BaselineExposure` and its DNG 1.7 offset add up; an entry that is not a finite number reads as 0 in its place.
    #[test]
    fn the_baseline_exposure_is_the_sum_of_the_finite_entries() {
        use lcc_tiff::Value;
        let stored: Vec<u16> = (0..48).collect();
        let exposure = |base: Option<Vec<f64>>, offset: Option<Vec<f64>>| {
            let mut tags = Vec::new();
            tags.extend(base.map(|v| (t::BASELINE_EXPOSURE, Value::Double(v))));
            tags.extend(offset.map(|v| (t::BASELINE_EXPOSURE_OFFSET, Value::Double(v))));
            decode_as(&cfa_dng(8, 6, &stored, &tags), Mode::Full, RawFormat::Dng).unwrap().color.baseline_exposure
        };
        assert_eq!(exposure(None, None), 0.0);
        assert_eq!(exposure(Some(vec![0.5]), None), 0.5);
        assert_eq!(exposure(None, Some(vec![0.25])), 0.25);
        assert_eq!(exposure(Some(vec![0.5]), Some(vec![0.25])), 0.75);
        assert_eq!(exposure(Some(vec![-1.5]), Some(vec![0.25])), -1.25);
        assert_eq!(exposure(Some(vec![f64::NAN]), Some(vec![0.25])), 0.25, "NaN reads as 0");
        assert_eq!(exposure(Some(vec![0.5]), Some(vec![f64::INFINITY])), 0.5, "infinity reads as 0");
        assert_eq!(exposure(Some(vec![f64::NEG_INFINITY]), None), 0.0);
        assert_eq!(exposure(Some(vec![0.5, 9.0]), None), 0.5, "only the first value counts");
        assert_eq!(first_finite(vec![]), None);
    }

    /// `LinearizationTable` maps each stored sample to its table entry; a sample beyond the table's end reads the last entry
    /// and an entry above 16 bits clamps to 65535 (pinned as deliberate, as the DNG reference reader does for a short table).
    #[test]
    fn the_linearization_table_clamps_a_short_table_and_a_wide_entry() {
        use lcc_tiff::Value;
        let stored: Vec<u16> = (0..48).map(|i| (i % 8) as u16).collect();
        let decode = |table: Value| {
            let img = decode_as(&cfa_dng(8, 6, &stored, &[(t::LINEARIZATION_TABLE, table)]), Mode::Full, RawFormat::Dng).unwrap();
            (samples(&img.data), img.linearized)
        };
        // a table of 4 entries: samples 0..=3 are looked up, 4..=7 read the last entry
        let (out, linearized) = decode(Value::Short(vec![0, 100, 200, 300]));
        assert!(linearized);
        let want = |f: fn(u16) -> u16| (0..48).map(|i| f((i % 8) as u16)).collect::<Vec<u16>>();
        assert_eq!(out, want(|s| [0, 100, 200, 300][s.min(3) as usize]));
        // a LONG-typed table with an entry above 16 bits: clamped
        let (out, _) = decode(Value::Long(vec![0, 70_000, 65_536, 65_535, 1, 2, 3, 4]));
        assert_eq!(out, want(|s| [0, 65_535, 65_535, 65_535, 1, 2, 3, 4][s as usize]));
        // a one-entry table maps everything to it; an empty one is no table
        assert_eq!(decode(Value::Short(vec![7])).0, vec![7; 48]);
    }

    /// A CFA with a fourth colour (an RGBE or CMYG sensor) is refused as such, not read as three-colour with a wrong plane.
    #[test]
    fn a_four_colour_cfa_is_refused_by_name() {
        use lcc_tiff::Value;
        let stored: Vec<u16> = (0..48).collect();
        let tags = [(t::CFA_PLANE_COLOR, Value::Byte(vec![0, 1, 2, 3])), (t::CFA_PATTERN_EP, Value::Byte(vec![0, 1, 2, 3]))];
        for mode in [Mode::Full, Mode::Header] {
            let Err(RawError::Unsupported(why)) = decode_as(&cfa_dng(8, 6, &stored, &tags), mode, RawFormat::Dng) else {
                panic!("a four-colour CFA must be refused as unsupported ({mode:?})")
            };
            assert!(why.contains("three colours"), "{why}");
        }
        // the same pattern over only three of the planes is fine
        let three = [(t::CFA_PLANE_COLOR, Value::Byte(vec![0, 1, 2, 3])), (t::CFA_PATTERN_EP, Value::Byte(vec![0, 1, 1, 2]))];
        assert!(decode_as(&cfa_dng(8, 6, &stored, &three), Mode::Full, RawFormat::Dng).is_ok());
    }

    /// The reduced copy `reduced_ifd` picks (its width) for a LinearRaw main of `main_w` x `main_h` with `main_tags` and the
    /// copies `copies` (width, height), asked for a crop long edge of `min_long`. Only tags: the pick never reads pixels.
    fn reduced_pick(main_size: (u32, u32), main_tags: &[(u16, lcc_tiff::Value)], copies: &[(u32, u32)], min_long: usize) -> Option<u64> {
        use lcc_tiff::{IfdBuilder, TiffWriter, Value};
        let linear = |subfile: u32, (w, h): (u32, u32)| {
            let mut ifd = IfdBuilder::new();
            for (tag, v) in [
                (t::NEW_SUBFILE_TYPE, Value::Long(vec![subfile])),
                (t::IMAGE_WIDTH, Value::Long(vec![w])),
                (t::IMAGE_LENGTH, Value::Long(vec![h])),
                (t::PHOTOMETRIC, Value::Short(vec![photometric::LINEAR_RAW])),
                (t::SAMPLES_PER_PIXEL, Value::Short(vec![3])),
            ] {
                ifd.set(tag, v);
            }
            ifd
        };
        let mut main_ifd = linear(0, main_size);
        for (tag, v) in main_tags {
            main_ifd.set(*tag, v.clone());
        }
        let mut ifd0 = linear(1, (4, 2));
        ifd0.set(t::PHOTOMETRIC, Value::Short(vec![photometric::RGB]));
        ifd0.add_sub_ifd(main_ifd);
        for &c in copies {
            ifd0.add_sub_ifd(linear(1, c));
        }
        let bytes = TiffWriter::new(ByteOrder::Little, false).write(&[ifd0]).unwrap();
        let tiff = Tiff::parse(&bytes).unwrap();
        let main = raw_ifd(&tiff).unwrap();
        assert_eq!(main.u64(t::IMAGE_WIDTH), Some(u64::from(main_size.0)), "the main image is the biggest");
        reduced_ifd(&tiff, main, min_long).and_then(|i| i.u64(t::IMAGE_WIDTH))
    }

    /// Which reduced copy a thumbnail decodes, at the edges of each condition: the copy must be smaller than the main in both
    /// sides, within 1 % of its aspect ratio (inclusive), and still give the asked long edge of the default crop (inclusive);
    /// the smallest such copy wins.
    #[test]
    fn the_reduced_copy_is_the_smallest_one_that_covers_the_crop_within_one_percent_of_the_aspect() {
        use lcc_tiff::Value;
        let sq = (1000, 1000);
        // the aspect tolerance is 1 %: a 500-wide copy may be 495 high (|500 - 495| * 100 = 500 = the width), not 494
        assert_eq!(reduced_pick(sq, &[], &[(500, 495)], 500), Some(500), "exactly 1 %");
        assert_eq!(reduced_pick(sq, &[], &[(500, 494)], 500), None, "just over 1 %");
        assert_eq!(reduced_pick(sq, &[], &[(500, 505)], 500), Some(500), "exactly 1 % the other way");
        assert_eq!(reduced_pick(sq, &[], &[(500, 506)], 500), None);
        // the copy covers the asked long edge of the crop: 500 px copy of a 1000 px image gives 500 of the crop's 1000
        assert_eq!(reduced_pick(sq, &[], &[(500, 500)], 500), Some(500), "covers exactly");
        assert_eq!(reduced_pick(sq, &[], &[(500, 500)], 501), None, "one short");
        // it is the crop's long edge that counts: a main with a 500 px default crop is covered by a 500 px copy for 250
        let crop = [(t::DEFAULT_CROP_SIZE, Value::Long(vec![500, 500]))];
        assert_eq!(reduced_pick(sq, &crop, &[(500, 500)], 250), Some(500));
        assert_eq!(reduced_pick(sq, &crop, &[(500, 500)], 251), None);
        // a crop larger than the main image counts as the image's own long edge
        let huge = [(t::DEFAULT_CROP_SIZE, Value::Long(vec![3000, 3000]))];
        assert_eq!(reduced_pick(sq, &huge, &[(500, 500)], 500), Some(500));
        assert_eq!(reduced_pick(sq, &huge, &[(500, 500)], 501), None);
        // a copy must be smaller than the main, on both sides
        assert_eq!(reduced_pick(sq, &[], &[(999, 999)], 1), Some(999));
        assert_eq!(reduced_pick(sq, &[], &[(1000, 999)], 1), None, "as wide as the main");
        assert_eq!(reduced_pick(sq, &[], &[(999, 1000)], 1), None, "as high as the main");
        // the smallest copy that covers wins
        let copies = [(800, 800), (256, 256), (512, 512)];
        assert_eq!(reduced_pick(sq, &[], &copies, 100), Some(256));
        assert_eq!(reduced_pick(sq, &[], &copies, 257), Some(512));
        assert_eq!(reduced_pick(sq, &[], &copies, 513), Some(800));
        assert_eq!(reduced_pick(sq, &[], &copies, 801), None);
        // a main with anything in full-size pixel coordinates has no usable copy
        for tag in [t::OPCODE_LIST_1, t::OPCODE_LIST_2, t::OPCODE_LIST_3, t::LINEARIZATION_TABLE, t::BLACK_LEVEL_DELTA_H, t::BLACK_LEVEL_DELTA_V] {
            assert_eq!(reduced_pick(sq, &[(tag, Value::Short(vec![1]))], &[(500, 500)], 100), None, "tag {tag}");
        }
    }

    /// A plain (non-DNG) CFA TIFF is taken as DNG-like only for integer samples of 1 to 16 bits with a stated white balance.
    #[test]
    fn a_plain_cfa_tiff_is_dng_like_only_for_integer_samples_with_a_white_balance() {
        use lcc_tiff::Value;
        let stored: Vec<u16> = (0..48).collect();
        let neutral = (t::AS_SHOT_NEUTRAL, Value::Double(vec![0.5, 1.0, 0.7]));
        let plain = |tags: &[(u16, Value)]| {
            let bytes = cfa_dng(8, 6, &stored, tags);
            is_plain_cfa_tiff(&Tiff::parse(&bytes).unwrap(), &bytes)
        };
        assert!(plain(std::slice::from_ref(&neutral)), "integer, 16 bits, a neutral");
        assert!(!plain(&[]), "no white balance");
        assert!(!plain(&[neutral.clone(), (t::SAMPLE_FORMAT, Value::Short(vec![3])), (t::BITS_PER_SAMPLE, Value::Short(vec![32]))]), "float");
        assert!(!plain(&[neutral.clone(), (t::SAMPLE_FORMAT, Value::Short(vec![3]))]), "half-precision float, 16 bits");
        assert!(plain(&[neutral.clone(), (t::BITS_PER_SAMPLE, Value::Short(vec![1]))]), "1 bit");
        assert!(!plain(&[neutral.clone(), (t::BITS_PER_SAMPLE, Value::Short(vec![17]))]), "17 bits");
        assert!(!plain(&[neutral.clone(), (t::SAMPLES_PER_PIXEL, Value::Short(vec![3]))]), "three samples a pixel");
        assert!(!plain(&[neutral, (t::COMPRESSION, Value::Short(vec![5]))]), "a compression nothing here reads");
    }
}
