#![deny(clippy::indexing_slicing, clippy::arithmetic_side_effects)]
//! FITS pixels (Flexible Image Transport System, the FITS 4.0 standard of NASA / IAU): the file format of
//! astrophotography cameras, and of the images astrophotography software exports (issue #1604). The header cards are
//! read by `lcc_meta::fits`, which also takes the photo's metadata from them; this module turns the data into samples.
//!
//! Sources: the FITS standard, read as a reference (the order of the data, `BITPIX`, `BZERO` / `BSCALE`). The
//! `BAYERPAT`, `XBAYOFF` / `YBAYOFF` cards are not in the standard: they are a convention of astrophotography
//! software (MaxIm DL, Sequence Generator Pro, N.I.N.A., KStars), read as KStars' reader documents and applies them.
//! No decoder source was copied.
//!
//! - Data: big-endian samples, row after row. A colour image keeps one plane after another (all of red, then green,
//!   then blue), so its third axis is 3 long.
//! - Two dimensions are one sample a pixel: a monochrome picture, or a colour filter array when the header names its
//!   pattern in `BAYERPAT` (`RGGB`, `GBRG`, `GRBG`, `BGGR`; `XBAYOFF` / `YBAYOFF`, also spelled `XBAYROFF` /
//!   `YBAYROFF`, say which element of the pattern the first pixel is). Three planes are red, green and blue,
//!   demosaiced already.
//! - 8-bit samples and 16-bit ones are read as 16-bit samples; everything else (32-bit integers, floating-point data,
//!   any other `BSCALE` / `BZERO`) as floating-point samples.
//! - Rows are read in file order, top row first, the way camera and stacking software show them. A file that says
//!   `ROWORDER = 'BOTTOM-UP'` keeps its bottom row first, and is turned upright.
//! - Levels: black 0, white the top of the sample type's range (255; 65 535 with `BZERO` 32768; 32 767 for signed
//!   16-bit samples, whose negative ones read as black; 1.0 for floating-point data). `DATAMIN` / `DATAMAX` describe the
//!   data, not where it clips, and are not used. A file states no white balance and no colour matrix.
//! - Refused, saying why ([`RawError::Unsupported`]): 64-bit integers, any other axis count (a row, a data cube, two
//!   or four and more planes), colour filter patterns with colours other than red, green and blue, random-groups
//!   records, tile-compressed images (`ZIMAGE`). The checksum cards are not verified, and the `BLANK` card (the
//!   stored integer that marks a pixel without a value) is not read: such a pixel is read as its number.
use crate::{BlackLevel, Cfa, ColorData, Mode, OpcodeLists, RawData, RawError, RawFormat, RawImage, Rect, Result};
use lcc_geom::Orientation;
use lcc_meta::fits::Problem;

/// What `lcc_meta::fits` could not read of a file's header, as this decoder's error.
fn unreadable(problem: Problem) -> RawError {
    match problem {
        Problem::NotFits => RawError::NotRaw,
        Problem::NotStandard => RawError::Unsupported("FITS files that do not follow the standard (SIMPLE = F)".into()),
        Problem::NoEnd => RawError::Corrupt("FITS: the header ends before its END card".into()),
        Problem::TooLong => RawError::Limit("a FITS header of more than 4096 blocks"),
        Problem::TooLarge => RawError::Limit("image too large"),
        Problem::Card(what) => RawError::Corrupt(format!("FITS: {what}")),
        Problem::NoImage => RawError::Unsupported(format!("FITS files whose first {} header units hold no image", lcc_meta::fits::MAX_UNITS)),
    }
}

/// How the stored samples are read.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    /// Bytes, 0 to 255.
    U8,
    /// 16-bit words read unsigned (`BZERO` 32768): 0 to 65 535.
    U16,
    /// 16-bit signed words: a negative sample (noise, after calibration) reads as black.
    I16,
    I32,
    /// 32-bit words read unsigned (`BZERO` 2^31).
    U32,
    F32,
    F64,
    /// Any other `BSCALE` / `BZERO`: `BZERO + BSCALE × stored`.
    Scaled {
        bitpix: i64,
        bzero: f64,
        bscale: f64,
    },
}

impl Kind {
    fn of(bitpix: i64, bzero: Option<f64>, bscale: Option<f64>) -> Result<Kind> {
        let unsupported = |m: String| RawError::Unsupported(format!("FITS {m}"));
        // a missing card has the standard's default
        let (bzero, bscale) = (bzero.unwrap_or(0.0), bscale.unwrap_or(1.0));
        let kind = match bitpix {
            64 => return Err(unsupported("64-bit integer samples are not supported".into())),
            // (8-bit samples are bytes already: `BZERO` -128 on them is a signed-byte offset, read like any scaling)
            8 | 16 | 32 | -32 | -64 if bscale == 1.0 => match (bitpix, bzero) {
                (8, 0.0) => Kind::U8,
                (16, 0.0) => Kind::I16,
                (16, 32768.0) => Kind::U16,
                (32, 0.0) => Kind::I32,
                (32, 2147483648.0) => Kind::U32,
                (-32, 0.0) => Kind::F32,
                (-64, 0.0) => Kind::F64,
                _ => Kind::Scaled { bitpix, bzero, bscale },
            },
            8 | 16 | 32 | -32 | -64 => Kind::Scaled { bitpix, bzero, bscale },
            _ => return Err(unsupported(format!("samples of {bitpix} bits are not supported"))),
        };
        if kind.white().is_none() {
            return Err(unsupported(format!("scaling (BZERO {bzero}, BSCALE {bscale}) leaves no positive sample")));
        }
        Ok(kind)
    }

    /// Bytes a stored sample takes.
    fn bytes(self) -> usize {
        match self {
            Kind::U8 => 1,
            Kind::U16 | Kind::I16 => 2,
            Kind::I32 | Kind::U32 | Kind::F32 => 4,
            Kind::F64 => 8,
            Kind::Scaled { bitpix, .. } => usize::try_from(bitpix.unsigned_abs()).unwrap_or(0).div_ceil(8),
        }
    }

    /// White: the top of the sample type's range, 1.0 for floating-point data. `None` when scaling leaves no
    /// positive value.
    fn white(self) -> Option<f32> {
        let top = match self {
            Kind::U8 => 255.0,
            Kind::U16 => 65535.0,
            Kind::I16 => 32767.0,
            // one past the largest sample: exactly representable, where 2^31 - 1 is not
            Kind::I32 => 2147483648.0,
            Kind::U32 => 4294967296.0,
            Kind::F32 | Kind::F64 => 1.0,
            Kind::Scaled { bitpix, bzero, bscale } => {
                // the ends of what a stored sample can hold (white is 1.0 before scaling for a floating-point one);
                // a negative `BSCALE` puts the largest value at the low end
                let (low, high) = match bitpix {
                    8 => (0.0, 255.0),
                    16 => (-32768.0, 32767.0),
                    32 => (-2147483648.0, 2147483647.0),
                    -32 | -64 => (0.0, 1.0),
                    _ => return None,
                };
                let top = bscale.mul_add(high, bzero).max(bscale.mul_add(low, bzero));
                return (top.is_finite() && top > 0.0).then_some(top as f32);
            }
        };
        Some(top)
    }

    /// Read as 16-bit samples ([`RawData::U16`]).
    fn is_u16(self) -> bool {
        matches!(self, Kind::U8 | Kind::U16 | Kind::I16)
    }

    /// Significant bits of the samples (informational).
    fn bits(self) -> u32 {
        match self {
            Kind::U8 => 8,
            Kind::U16 | Kind::I16 => 16,
            Kind::I32 | Kind::U32 | Kind::F32 => 32,
            Kind::F64 => 64,
            Kind::Scaled { bitpix, .. } => u32::try_from(bitpix.unsigned_abs()).unwrap_or(32),
        }
    }
}

/// The image a FITS file holds, as its header describes it.
#[derive(Debug, PartialEq)]
struct Header {
    width: usize,
    height: usize,
    /// 1 (one sample a pixel) or 3 (red, green and blue planes).
    planes: usize,
    kind: Kind,
    /// Offset of the data.
    data: usize,
    /// `BAYERPAT` as written.
    bayer: Option<String>,
    /// `XBAYOFF` / `YBAYOFF`: which element of the pattern the first pixel is (0 or 1).
    xoff: usize,
    yoff: usize,
}

/// `XBAYOFF` / `YBAYOFF` (also spelled `XBAYROFF` / `YBAYROFF`): 0 or 1.
fn bayoff(cards: &lcc_meta::fits::Cards, spelling: &str, other: &str) -> usize {
    cards.int(spelling).or_else(|| cards.int(other)).and_then(|v| usize::try_from(v.rem_euclid(2)).ok()).unwrap_or(0)
}

/// The image's header, read as this decoder needs it: the primary header's image, or the first `IMAGE` extension's
/// when the primary has no data (`lcc_meta::fits::image_header`).
fn header(bytes: &[u8]) -> Result<Header> {
    let image = lcc_meta::fits::image_header(bytes).map_err(unreadable)?;
    let cards = &image.cards;
    if image.compressed {
        return Err(RawError::Unsupported("tile-compressed FITS images (ZIMAGE) are not supported".into()));
    }
    if cards.flag("GROUPS") == Some(true) {
        return Err(RawError::Unsupported("FITS random-groups records are not images".into()));
    }
    let corrupt = |m: &str| RawError::Corrupt(format!("FITS: {m}"));
    let unsupported = |m: String| RawError::Unsupported(m);
    let (width, height, planes) = match image.axes.as_slice() {
        [w, h] => (*w, *h, 1),
        [w, h, p] => (*w, *h, *p),
        [_] => return Err(unsupported("FITS images with one axis (a row of values) are not pictures".into())),
        _ => return Err(unsupported(format!("FITS images with {} axes are not supported", image.axes.len()))),
    };
    if width == 0 || height == 0 {
        return Err(corrupt("the image is empty"));
    }
    if planes != 1 && planes != 3 {
        return Err(unsupported(format!("FITS images with {planes} planes are not supported (one, or red, green and blue)")));
    }
    Ok(Header {
        width,
        height,
        planes,
        kind: Kind::of(image.bitpix, cards.real("BZERO"), cards.real("BSCALE"))?,
        data: image.data,
        bayer: cards.text("BAYERPAT"),
        xoff: bayoff(cards, "XBAYOFF", "XBAYROFF"),
        yoff: bayoff(cards, "YBAYOFF", "YBAYROFF"),
    })
}

/// A stored sample as a 16-bit one, for the kinds that fit.
fn stored_u16(kind: Kind, c: &[u8]) -> Option<u16> {
    match kind {
        Kind::U8 => c.first().map(|&b| u16::from(b)),
        Kind::I16 => Some(u16::try_from(i16::from_be_bytes(*c.as_array::<2>()?)).unwrap_or(0)),
        // `BZERO` + a signed word: the unsigned value is the stored bits with their top bit turned over
        // (0 is stored as -32768, 65 535 as 32 767)
        Kind::U16 => Some(u16::from_be_bytes(*c.as_array::<2>()?) ^ 0x8000),
        _ => None,
    }
}

/// A stored sample as a real number, before `BSCALE` / `BZERO`.
fn stored_f64(kind: Kind, c: &[u8]) -> Option<f64> {
    match kind {
        Kind::I32 => Some(f64::from(i32::from_be_bytes(*c.as_array::<4>()?))),
        // as the 16-bit words above, with 2^31 for `BZERO`
        Kind::U32 => Some(f64::from(u32::from_be_bytes(*c.as_array::<4>()?) ^ 0x8000_0000)),
        Kind::F32 => Some(f64::from(f32::from_be_bytes(*c.as_array::<4>()?))),
        Kind::F64 => Some(f64::from_be_bytes(*c.as_array::<8>()?)),
        Kind::Scaled { bitpix, .. } => match bitpix {
            8 => Some(f64::from(c.first().copied()?)),
            16 => Some(f64::from(i16::from_be_bytes(*c.as_array::<2>()?))),
            32 => Some(f64::from(i32::from_be_bytes(*c.as_array::<4>()?))),
            -32 => Some(f64::from(f32::from_be_bytes(*c.as_array::<4>()?))),
            -64 => Some(f64::from_be_bytes(*c.as_array::<8>()?)),
            _ => None,
        },
        _ => None,
    }
}

/// A sample's value: a real number, with `BSCALE` / `BZERO` applied.
fn value_f32(kind: Kind, c: &[u8]) -> Option<f32> {
    let stored = stored_f64(kind, c)?;
    Some(match kind {
        Kind::Scaled { bzero, bscale, .. } => bscale.mul_add(stored, bzero) as f32,
        _ => stored as f32,
    })
}

/// The image's samples from `src` (the data of every plane, row-major within a plane), interleaved per pixel.
fn samples<T: Copy + Default>(src: &[u8], h: &Header, value: impl Fn(&[u8]) -> Option<T>) -> Result<Vec<T>> {
    let corrupt = || RawError::Corrupt("FITS: the data is shorter than its header says".into());
    let too_big = || RawError::Limit("image too large");
    let plane = crate::checked_samples(&[h.width, h.height])?;
    let size = h.kind.bytes();
    if size == 0 {
        return Err(RawError::Corrupt("FITS: the sample type is not one the file can hold".into()));
    }
    let mut out = vec![T::default(); crate::checked_samples(&[h.width, h.height, h.planes])?];
    for p in 0..h.planes {
        let from = p.checked_mul(plane).and_then(|n| n.checked_mul(size)).ok_or_else(too_big)?;
        let to = from.checked_add(plane.checked_mul(size).ok_or_else(too_big)?).ok_or_else(too_big)?;
        let rows = src.get(from..to).ok_or_else(corrupt)?;
        // the first slot is this plane's at the first pixel; every `planes`-th one after it is too
        for (slot, c) in out.iter_mut().skip(p).step_by(h.planes).zip(rows.chunks_exact(size)) {
            *slot = value(c).ok_or_else(corrupt)?;
        }
    }
    Ok(out)
}

pub(crate) fn decode(bytes: &[u8], mode: Mode) -> Result<RawImage> {
    let h = header(bytes)?;
    let corrupt = |m: &str| RawError::Corrupt(format!("FITS: {m}"));
    let need = u64::try_from(crate::checked_samples(&[h.width, h.height, h.planes])?)
        .unwrap_or(u64::MAX)
        .checked_mul(h.kind.bytes() as u64)
        .ok_or(RawError::Limit("image too large"))?;
    let need = usize::try_from(need).map_err(|_| corrupt("the data is larger than this build reads"))?;
    let src = bytes.get(h.data..).and_then(|s| s.get(..need)).ok_or_else(|| corrupt("the data is truncated"))?;
    // a colour filter array belongs to one sample a pixel; three planes are demosaiced already
    let pattern = (h.planes == 1).then_some(h.bayer.as_deref()).flatten().map(|p| p.trim().to_ascii_uppercase());
    let cfa = match pattern.as_deref() {
        None => None,
        Some(p) => {
            let c = Cfa::bayer(p)
                .filter(|c| c.is_bayer())
                .ok_or_else(|| RawError::Unsupported(format!("FITS colour filter pattern '{p}' is not supported (RGGB, GBRG, GRBG, BGGR)")))?;
            Some(c.shifted(h.xoff, h.yoff))
        }
    };
    let data = if mode == Mode::Header {
        RawData::U16(Vec::new())
    } else if h.kind.is_u16() {
        RawData::U16(samples(src, &h, |c| stored_u16(h.kind, c))?)
    } else {
        RawData::F32(samples(src, &h, |c| value_f32(h.kind, c))?)
    };
    let metadata = lcc_meta::fits::metadata(bytes).unwrap_or_default();
    let img = RawImage {
        format: RawFormat::Fits,
        width: h.width,
        height: h.height,
        cpp: h.planes,
        data,
        cfa,
        bits: h.kind.bits(),
        black: BlackLevel::uniform(0.0),
        white: vec![h.kind.white().unwrap_or(1.0)],
        active_area: Rect::new(0, 0, h.width, h.height),
        crop: Rect::new(0, 0, h.width, h.height),
        // a file that keeps its bottom row first is turned upright
        orientation: if metadata.orientation == Some(Orientation::FlipV) { Orientation::FlipV } else { Orientation::Normal },
        color: ColorData::default(),
        wb_multipliers: None,
        linearized: false,
        opcodes: OpcodeLists::default(),
        metadata,
        lens_metadata: Default::default(),
        pixel_aspect: 1.0,
    };
    img.validate_for(mode)?;
    Ok(img)
}

#[cfg(test)]
mod tests {
    // the inputs are small literals; it is the decoder above that must not overflow
    #![allow(clippy::arithmetic_side_effects)]

    use super::*;
    use lcc_meta::fits::{BLOCK, CARD, MAX_UNITS};

    /// A header and more cards.
    fn plus(mut cards: Vec<String>, extra: &[String]) -> Vec<String> {
        cards.extend_from_slice(extra);
        cards
    }

    /// One 80-column card.
    fn card(text: &str) -> String {
        format!("{text:<80}")
    }

    /// A numeric card, its value right-justified the way writers lay them out.
    fn kw(name: &str, value: impl std::fmt::Display) -> String {
        card(&format!("{name:<8}= {value:>20}"))
    }

    /// A string card (at least eight characters, as the standard asks).
    fn text(name: &str, value: &str) -> String {
        card(&format!("{name:<8}= '{value:<8}'"))
    }

    /// A header unit: its cards and `END`, in whole blocks.
    fn unit(cards: &[String]) -> Vec<u8> {
        let mut out: Vec<u8> = cards.iter().flat_map(|c| c.as_bytes().iter().copied()).collect();
        out.extend_from_slice(card("END").as_bytes());
        out.resize(out.len().div_ceil(BLOCK) * BLOCK, b' ');
        out
    }

    /// A header unit and its data, in whole blocks.
    fn with_data(mut out: Vec<u8>, data: &[u8]) -> Vec<u8> {
        out.extend_from_slice(data);
        out.resize(out.len().div_ceil(BLOCK) * BLOCK, 0);
        out
    }

    /// The primary header of a `w × h` image with `bitpix`-bit samples.
    fn image(w: u32, h: u32, bitpix: i32) -> Vec<String> {
        vec![card("SIMPLE  =                    T"), kw("BITPIX", bitpix), kw("NAXIS", 2), kw("NAXIS1", w), kw("NAXIS2", h)]
    }

    /// 16-bit unsigned samples (`BZERO` 32768) as a file stores them: signed words, the value less 32 768.
    fn u16s(values: &[u16]) -> Vec<u8> {
        values.iter().flat_map(|v| ((*v as i32 - 32768) as i16).to_be_bytes()).collect()
    }

    fn be32s(values: &[i32]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_be_bytes()).collect()
    }

    fn f32s(values: &[f32]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_be_bytes()).collect()
    }

    fn f64s(values: &[f64]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_be_bytes()).collect()
    }

    fn samples_of(img: &RawImage) -> Vec<f32> {
        (0..img.data.len()).map(|i| img.data.get(i)).collect()
    }

    /// A 2×2 file of 16-bit unsigned samples, four of them: a base to corrupt.
    fn small() -> Vec<u8> {
        let mut cards = image(2, 2, 16);
        cards.push(kw("BZERO", 32768));
        with_data(unit(&cards), &u16s(&[0, 1000, 40000, 65535]))
    }

    #[test]
    fn unsigned_16_bit_colour_filter_array() {
        let mut cards = image(4, 3, 16);
        cards.push(kw("BZERO", 32768));
        cards.push(text("BAYERPAT", "RGGB"));
        let values: Vec<u16> = (0..12).map(|i| [0u16, 32768, 1000, 60000][i % 4] + (i as u16 % 3)).collect();
        let f = with_data(unit(&cards), &u16s(&values));
        assert_eq!(crate::probe(&f), Some(RawFormat::Fits));
        assert!(RawFormat::Fits.is_supported());
        let img = crate::decode(&f).unwrap();
        assert_eq!((img.format, img.width, img.height, img.cpp), (RawFormat::Fits, 4, 3, 1));
        assert_eq!(img.data, RawData::U16(values));
        assert_eq!((img.bits, img.black.mean()), (16, 0.0));
        assert_eq!(img.white, vec![65535.0]);
        assert_eq!(img.active_area, Rect::new(0, 0, 4, 3));
        assert_eq!(img.crop, Rect::new(0, 0, 4, 3));
        assert_eq!(img.cfa.as_ref().map(|c| c.name()).as_deref(), Some("RGGB"));
        assert_eq!(img.orientation, Orientation::Normal);
        assert!(img.wb_multipliers.is_none());
        assert_eq!(crate::probe_info(&f).unwrap(), img.info());
        let rgb = img.develop(crate::Method::Ahd).unwrap();
        assert_eq!((rgb.width, rgb.height), (4, 3));
    }

    #[test]
    fn signed_16_bit_monochrome_image() {
        // negative samples (noise after calibration) read as black
        let f = with_data(unit(&image(2, 2, 16)), &[-5i16, 0, 1000, 32767].iter().flat_map(|v| v.to_be_bytes()).collect::<Vec<_>>());
        let img = crate::decode(&f).unwrap();
        assert_eq!(img.data, RawData::U16(vec![0, 0, 1000, 32767]));
        assert_eq!(img.white, vec![32767.0]);
        assert!(img.cfa.is_none());
        assert_eq!(crate::probe_info(&f).unwrap(), img.info());
        // developed to grey
        let rgb = img.develop(crate::Method::Ahd).unwrap();
        let last = rgb.data.last().unwrap();
        assert_eq!(last, &[1.0, 1.0, 1.0]);
    }

    /// Unsigned words are signed words plus `BZERO`: the file's bytes are not the value's own. (Read as unsigned
    /// directly, 0 came out as 32 768 and every star of a camera frame as a dark dot.)
    #[test]
    fn unsigned_words_are_the_stored_signed_words_plus_bzero() {
        // values 0, 32 768 and 65 535 are stored as -32 768, 0 and 32 767
        let mut cards = image(3, 1, 16);
        cards.push(kw("BZERO", 32768));
        let f = with_data(unit(&cards), &[-32768i16, 0, 32767].iter().flat_map(|v| v.to_be_bytes()).collect::<Vec<_>>());
        assert_eq!(crate::decode(&f).unwrap().data, RawData::U16(vec![0, 32768, 65535]));
        // and 32-bit ones the same way, with 2^31
        let mut cards = image(3, 1, 32);
        cards.push(kw("BZERO", 2147483648u32));
        let stored = [0i64, 1, 3_000_000_000].map(|v| (v - (1i64 << 31)) as i32);
        let f = with_data(unit(&cards), &be32s(&stored));
        assert_eq!(crate::decode(&f).unwrap().data, RawData::F32(vec![0.0, 1.0, 3_000_000_000.0]));
    }

    #[test]
    fn eight_bit_and_wide_integer_samples() {
        // bytes are 0 to 255 as they are
        let f = with_data(unit(&image(4, 1, 8)), &[0, 1, 200, 255]);
        let img = crate::decode(&f).unwrap();
        assert_eq!(img.data, RawData::U16(vec![0, 1, 200, 255]));
        assert_eq!((img.bits, img.white.clone()), (8, vec![255.0]));
        assert_eq!(crate::probe_info(&f).unwrap(), img.info());
        // `BZERO` -128 on bytes is a signed-byte offset (-128 to 127), read like any other scaling
        let mut cards = image(4, 1, 8);
        cards.push(kw("BZERO", -128));
        let f = with_data(unit(&cards), &[0, 1, 200, 255]);
        let img = crate::decode(&f).unwrap();
        assert_eq!(samples_of(&img), vec![-128.0, -127.0, 72.0, 127.0]);
        assert_eq!(img.white, vec![127.0]);
        let f = with_data(unit(&image(3, 1, 32)), &be32s(&[-1, 0, 2_000_000_000]));
        let img = crate::decode(&f).unwrap();
        assert_eq!(img.data, RawData::F32(vec![-1.0, 0.0, 2_000_000_000.0]));
        assert_eq!(img.white, vec![2147483648.0]);
        // unsigned 32-bit (`BZERO` 2^31): 0 is stored as i32::MIN
        let mut cards = image(2, 1, 32);
        cards.push(kw("BZERO", 2147483648u32));
        let f = with_data(unit(&cards), &be32s(&[i32::MIN, i32::MAX]));
        let img = crate::decode(&f).unwrap();
        assert_eq!(img.data, RawData::F32(vec![0.0, 4294967295.0]));
        assert_eq!(img.white, vec![4294967296.0]);
        assert_eq!(img.bits, 32);
    }

    #[test]
    fn floating_point_and_scaled_samples() {
        let f = with_data(unit(&image(4, 1, -32)), &f32s(&[0.25, 1.0, 2.5, -0.5]));
        let img = crate::decode(&f).unwrap();
        assert_eq!(img.data, RawData::F32(vec![0.25, 1.0, 2.5, -0.5]));
        assert_eq!((img.white.as_slice(), img.bits), ([1.0].as_slice(), 32));
        assert_eq!(crate::probe_info(&f).unwrap(), img.info());

        let f = with_data(unit(&image(2, 1, -64)), &f64s(&[0.125, 3.0]));
        let img = crate::decode(&f).unwrap();
        assert_eq!(img.data, RawData::F32(vec![0.125, 3.0]));
        assert_eq!((img.white.as_slice(), img.bits), ([1.0].as_slice(), 64));

        // `BZERO + BSCALE × stored`, white the top of the stored range
        let mut cards = image(3, 1, 16);
        cards.extend([kw("BZERO", 100), kw("BSCALE", "0.5D0")]);
        let f = with_data(unit(&cards), &[-100i16, 0, 32767].iter().flat_map(|v| v.to_be_bytes()).collect::<Vec<_>>());
        let img = crate::decode(&f).unwrap();
        assert_eq!(samples_of(&img), vec![50.0, 100.0, 16483.5]);
        assert_eq!(img.white, vec![16483.5]);
        assert_eq!(img.bits, 16);
        assert_eq!(crate::probe_info(&f).unwrap(), img.info());

        // a negative `BSCALE` turns the range over: white is what the lowest stored sample means
        let mut cards = image(3, 1, 16);
        cards.extend([kw("BZERO", 32768), kw("BSCALE", -1)]);
        let f = with_data(unit(&cards), &[32767i16, 0, -32768].iter().flat_map(|v| v.to_be_bytes()).collect::<Vec<_>>());
        let img = crate::decode(&f).unwrap();
        assert_eq!(samples_of(&img), vec![1.0, 32768.0, 65536.0]);
        assert_eq!(img.white, vec![65536.0]);

        // floating-point data with a scale
        let mut cards = image(2, 1, -32);
        cards.extend([kw("BZERO", 1), kw("BSCALE", 2)]);
        let f = with_data(unit(&cards), &f32s(&[0.5, -0.25]));
        assert_eq!(samples_of(&crate::decode(&f).unwrap()), vec![2.0, 0.5]);
    }

    #[test]
    fn colour_planes_are_interleaved() {
        let mut cards = vec![
            card("SIMPLE  =                    T"),
            kw("BITPIX", 16),
            kw("NAXIS", 3),
            kw("NAXIS1", 2),
            kw("NAXIS2", 1),
            kw("NAXIS3", 3),
            kw("BZERO", 32768),
        ];
        // the red plane, then green, then blue
        let f = with_data(unit(&cards), &u16s(&[10, 20, 30, 40, 50, 60]));
        let img = crate::decode(&f).unwrap();
        assert_eq!((img.cpp, img.cfa.is_none()), (3, true));
        assert_eq!(img.data, RawData::U16(vec![10, 30, 50, 20, 40, 60]));
        assert_eq!(crate::probe_info(&f).unwrap(), img.info());

        // three planes in floating point
        cards[1] = kw("BITPIX", -32);
        cards.pop();
        let f = with_data(unit(&cards), &f32s(&[0.1, 0.2, 0.3, 0.4, 0.5, 0.6]));
        let img = crate::decode(&f).unwrap();
        assert_eq!(img.data, RawData::F32(vec![0.1, 0.3, 0.5, 0.2, 0.4, 0.6]));

        // two rows of three planes: every sample lands in its pixel
        let cards = [card("SIMPLE  =                    T"), kw("BITPIX", 16), kw("NAXIS", 3), kw("NAXIS1", 2), kw("NAXIS2", 2), kw("NAXIS3", 3)];
        let stored: Vec<i16> = (0..12).map(|i| i * 1000).collect();
        let f = with_data(unit(&cards), &stored.iter().flat_map(|v| v.to_be_bytes()).collect::<Vec<_>>());
        let img = crate::decode(&f).unwrap();
        assert_eq!(samples_of(&img), vec![0.0, 4000.0, 8000.0, 1000.0, 5000.0, 9000.0, 2000.0, 6000.0, 10000.0, 3000.0, 7000.0, 11000.0]);

        // a single plane behind a third axis is a two-dimensional image
        let cards = [
            card("SIMPLE  =                    T"),
            kw("BITPIX", 16),
            kw("NAXIS", 3),
            kw("NAXIS1", 2),
            kw("NAXIS2", 2),
            kw("NAXIS3", 1),
            kw("BZERO", 32768),
        ];
        let f = with_data(unit(&cards), &u16s(&[1, 2, 3, 4]));
        let img = crate::decode(&f).unwrap();
        assert_eq!((img.cpp, img.width, img.height), (1, 2, 2));
        assert_eq!(img.data, RawData::U16(vec![1, 2, 3, 4]));
    }

    #[test]
    fn bayer_offsets_and_row_order() {
        // The colour filter array of a 2×2 file with the extra cards `extra`.
        let cfa = |extra: &[String]| {
            let mut cards = image(2, 2, 16);
            cards.push(text("BAYERPAT", "RGGB"));
            cards.extend_from_slice(extra);
            crate::decode(&with_data(unit(&cards), &u16s(&[0; 4]))).map(|i| i.cfa.map(|c| c.name()))
        };
        let name = |extra: &[String]| cfa(extra).unwrap();
        assert_eq!(name(&[]).as_deref(), Some("RGGB"));
        // the offsets say which element of the pattern the first pixel is
        assert_eq!(name(&[kw("XBAYOFF", 1)]).as_deref(), Some("GRBG"));
        assert_eq!(name(&[kw("YBAYOFF", 1)]).as_deref(), Some("GBRG"));
        assert_eq!(name(&[kw("XBAYOFF", 1), kw("YBAYOFF", 1)]).as_deref(), Some("BGGR"));
        // the other spelling, and offsets outside 0 and 1
        assert_eq!(name(&[kw("XBAYROFF", 1)]).as_deref(), Some("GRBG"));
        assert_eq!(name(&[kw("XBAYROFF", 3), kw("YBAYROFF", 7)]).as_deref(), Some("BGGR"));
        assert_eq!(name(&[kw("XBAYOFF", -1)]).as_deref(), Some("GRBG"));
        assert_eq!(name(&[kw("XBAYOFF", i64::MIN)]).as_deref(), Some("RGGB"));
        // written in lower case, with a comment, or three planes (demosaiced already: no array)
        let mut cards = image(2, 2, 16);
        cards.push(card("BAYERPAT= 'rggb    '          / the sensor's pattern"));
        let img = crate::decode(&with_data(unit(&cards), &u16s(&[0; 4]))).unwrap();
        assert_eq!(img.cfa.map(|c| c.name()).as_deref(), Some("RGGB"));
        let cards = [
            card("SIMPLE  =                    T"),
            kw("BITPIX", 16),
            kw("NAXIS", 3),
            kw("NAXIS1", 2),
            kw("NAXIS2", 2),
            kw("NAXIS3", 3),
            text("BAYERPAT", "RGGB"),
        ];
        let img = crate::decode(&with_data(unit(&cards), &u16s(&[0; 12]))).unwrap();
        assert!(img.cfa.is_none());
        // patterns with other colours, or none
        for pattern in ["CMYG", "GYCM", "RRGG", "RGB", "", "RGGBGRBG"] {
            let mut cards = image(2, 2, 16);
            cards.push(text("BAYERPAT", pattern));
            let err = crate::decode(&with_data(unit(&cards), &u16s(&[0; 4]))).unwrap_err();
            assert!(matches!(&err, RawError::Unsupported(m) if m.contains("colour filter pattern")), "{pattern}: {err}");
        }

        // row order: a file that keeps its bottom row first is turned upright
        let orientation = |order: &str| {
            let mut cards = image(2, 2, 16);
            cards.push(text("ROWORDER", order));
            crate::decode(&with_data(unit(&cards), &u16s(&[0; 4]))).map(|i| (i.orientation, i.metadata.orientation))
        };
        assert_eq!(orientation("BOTTOM-UP").unwrap(), (Orientation::FlipV, Some(Orientation::FlipV)));
        assert_eq!(orientation("bottom-up").unwrap(), (Orientation::FlipV, Some(Orientation::FlipV)));
        assert_eq!(orientation("TOP-DOWN").unwrap(), (Orientation::Normal, None));
        assert_eq!(orientation("SIDEWAYS").unwrap(), (Orientation::Normal, None));
        let plain = crate::decode(&with_data(unit(&image(2, 2, 16)), &u16s(&[0; 4]))).unwrap();
        assert_eq!((plain.orientation, plain.metadata.orientation), (Orientation::Normal, None));
        assert_eq!(crate::probe_info(&plain_bytes()).unwrap().orientation, Orientation::FlipV);
    }

    fn plain_bytes() -> Vec<u8> {
        let mut cards = image(2, 2, 16);
        cards.push(text("ROWORDER", "BOTTOM-UP"));
        with_data(unit(&cards), &u16s(&[0; 4]))
    }

    /// The decoded image carries what the header says about the shot (`lcc_meta::fits` reads the cards).
    #[test]
    fn the_image_carries_the_header_metadata() {
        let cards = plus(
            image(2, 2, 16),
            &[
                text("DATE-OBS", "2026-11-28 12:34:56"),
                kw("EXPTIME", "120.5"),
                text("INSTRUME", "ZWO ASI2600MC"),
                text("OBJECT", "M 31 / Andromeda"),
                kw("FOCALLEN", 530),
            ],
        );
        let f = with_data(unit(&cards), &u16s(&[0; 4]));
        let img = crate::decode(&f).unwrap();
        assert_eq!(img.metadata, lcc_meta::extract(&f));
        assert_eq!((img.metadata.width, img.metadata.height), (Some(2), Some(2)));
        assert_eq!(img.metadata.capture_time, crate::probe_info(&f).unwrap().metadata.capture_time);
        assert!(img.metadata.capture_time.is_some_and(|t| (t.year, t.month, t.day, t.hour, t.minute, t.second) == (2026, 11, 28, 12, 34, 56)));
        assert_eq!(img.metadata.exposure_time, Some(120.5));
        assert_eq!(img.metadata.model.as_deref(), Some("ZWO ASI2600MC"));
        assert_eq!(img.metadata.title.as_deref(), Some("M 31 / Andromeda"));
        assert_eq!(img.metadata.focal_length, Some(530.0));
        // a header that states nothing
        let img = crate::decode(&small()).unwrap();
        assert_eq!((img.metadata.width, img.metadata.height), (Some(2), Some(2)));
        assert!(img.metadata.capture_time.is_none() && img.metadata.exposure_time.is_none() && img.metadata.model.is_none());
    }

    /// A primary header without data, then `IMAGE` and table extensions: the first image is read.
    #[test]
    fn the_first_image_extension_when_the_primary_has_no_data() {
        let empty = unit(&[card("SIMPLE  =                    T"), kw("BITPIX", 8), kw("NAXIS", 0), kw("EXTEND", "T")]);
        let table = |cards: &[String], rows: usize| {
            let mut all = vec![text("XTENSION", "BINTABLE"), kw("BITPIX", 8), kw("NAXIS", 2), kw("NAXIS1", 8), kw("NAXIS2", rows)];
            all.extend_from_slice(cards);
            with_data(unit(&all), &vec![0x5a; 8 * rows])
        };
        let mut picture = vec![text("XTENSION", "IMAGE"), kw("BITPIX", 16), kw("NAXIS", 2), kw("NAXIS1", 2), kw("NAXIS2", 2), kw("BZERO", 32768)];
        picture.push(text("OBJECT", "M 31"));
        let image_unit = with_data(unit(&picture), &u16s(&[1, 2, 3, 4]));
        // with the table's heap (PCOUNT bytes) after its rows
        let mut all = table(&[kw("PCOUNT", 16), kw("GCOUNT", 1), kw("TFIELDS", 0)], 3);
        all.truncate(all.len() - BLOCK);
        all.extend_from_slice(&[0xee; 16]);
        all.resize(all.len().div_ceil(BLOCK) * BLOCK, 0);

        let mut f = empty.clone();
        f.extend_from_slice(&all);
        f.extend_from_slice(&image_unit);
        // a second image after the first one is not read
        f.extend_from_slice(&image_unit);
        let img = crate::decode(&f).unwrap();
        assert_eq!((img.width, img.height), (2, 2));
        assert_eq!(img.data, RawData::U16(vec![1, 2, 3, 4]));
        assert_eq!(img.metadata.title.as_deref(), Some("M 31"));
        assert_eq!(crate::probe_info(&f).unwrap(), img.info());
        // the image straight after the primary header
        let mut f = empty.clone();
        f.extend_from_slice(&image_unit);
        assert_eq!(crate::decode(&f).unwrap().data, RawData::U16(vec![1, 2, 3, 4]));
        // the header alone says whether there is an image: a table is skipped to find one
        let mut f = empty.clone();
        f.extend_from_slice(&table(&[kw("PCOUNT", 0)], 3));
        f.extend_from_slice(&image_unit);
        assert!(crate::probe_info(&f).is_ok());
        // only tables: nothing to show
        let mut f = empty.clone();
        f.extend_from_slice(&table(&[kw("PCOUNT", 0)], 3));
        let err = crate::probe_info(&f).unwrap_err();
        assert!(matches!(&err, RawError::Unsupported(m) if m.contains("hold no image")), "{err}");
        // tile-compressed images are named
        let mut f = empty.clone();
        f.extend_from_slice(&table(&[kw("PCOUNT", 0), kw("ZIMAGE", "T"), text("ZCMPTYPE", "RICE_1")], 3));
        let err = crate::probe_info(&f).unwrap_err();
        assert!(matches!(&err, RawError::Unsupported(m) if m.contains("tile-compressed")), "{err}");
        // an empty primary alone
        let err = crate::probe_info(&empty).unwrap_err();
        assert!(matches!(&err, RawError::Unsupported(m) if m.contains("hold no image")), "{err}");
    }

    #[test]
    fn variants_we_refuse_say_why() {
        let refused = |cards: &[String], data: &[u8], why: &str| {
            let err = crate::decode(&with_data(unit(cards), data)).unwrap_err();
            assert!(matches!(&err, RawError::Unsupported(m) if m.contains(why)), "{why}: {err}");
            let err = crate::probe_info(&with_data(unit(cards), data)).unwrap_err();
            assert!(matches!(&err, RawError::Unsupported(m) if m.contains(why)), "{why}: {err}");
        };
        let axes = |naxis: i64, lengths: &[u32]| {
            let mut cards = vec![card("SIMPLE  =                    T"), kw("BITPIX", 16), kw("NAXIS", naxis)];
            cards.extend(lengths.iter().enumerate().map(|(i, l)| kw(&format!("NAXIS{}", i + 1), l)));
            cards
        };
        refused(&axes(1, &[4]), &[0; 4], "one axis");
        refused(&axes(4, &[2, 2, 1, 1]), &[0; 4], "4 axes");
        refused(&axes(3, &[2, 2, 2]), &[0; 8], "2 planes");
        refused(&axes(3, &[2, 2, 4]), &[0; 16], "4 planes");
        refused(&axes(3, &[2, 2, 1000]), &[0; 4000], "1000 planes");
        for (bitpix, why) in [(64, "64-bit"), (12, "12 bits"), (0, "0 bits"), (-16, "-16 bits"), (1, "1 bits")] {
            let mut cards = image(2, 2, bitpix);
            cards.push(kw("BZERO", 0));
            refused(&cards, &[0; 16], why);
        }
        refused(&[card("SIMPLE  =                    F"), kw("BITPIX", 8), kw("NAXIS", 0)], &[], "SIMPLE = F");
        refused(&plus(image(2, 2, 16), &[kw("GROUPS", "T")]), &[0; 8], "random-groups");
        // scaling that leaves nothing above black
        for scale in [kw("BZERO", -32768), kw("BSCALE", 0)] {
            refused(&plus(image(2, 2, 16), &[scale]), &[0; 8], "no positive sample");
        }
        // (bytes are unsigned, so turning their range over leaves nothing above black either)
        refused(&plus(image(2, 2, 8), &[kw("BSCALE", -1)]), &[0; 4], "no positive sample");
        // a NaN scaling card is one the file does not state: the default applies
        let scaled = plus(image(2, 2, 16), &[kw("BZERO", "NaN")]);
        assert!(crate::decode(&with_data(unit(&scaled), &u16s(&[0; 4]))).is_ok());
        // a corrupt header
        let corrupt = |cards: &[String], data: &[u8]| {
            let err = crate::decode(&with_data(unit(cards), data)).unwrap_err();
            assert!(matches!(&err, RawError::Corrupt(m) if m.starts_with("FITS: ")), "{err}");
        };
        corrupt(&axes(2, &[0, 3]), &[0; 8]);
        corrupt(&axes(2, &[2, 0]), &[0; 8]);
        corrupt(&axes(999, &[2, 2]), &[0; 8]);
        corrupt(&axes(-1, &[]), &[0; 8]);
        corrupt(&[card("SIMPLE  =                    T"), kw("BITPIX", 16), card("NAXIS   =                    2.0")], &[0; 8]);
        corrupt(&[card("SIMPLE  =                    T"), kw("NAXIS", 2), kw("NAXIS1", 2), kw("NAXIS2", 2)], &[0; 8]);
        corrupt(&[card("SIMPLE  =                    T"), kw("BITPIX", 16), kw("NAXIS", 2), kw("NAXIS1", 2)], &[0; 8]);
        corrupt(&[card("SIMPLE  =                    T"), kw("BITPIX", 16), kw("NAXIS", "TWO")], &[0; 8]);
        corrupt(&[card("SIMPLE  =                    T"), kw("BITPIX", 16), kw("NAXIS", 1000)], &[0; 8]);
        corrupt(&[card("SIMPLE  =                    T"), kw("BITPIX", 16), kw("NAXIS", 2), kw("NAXIS1", -2), kw("NAXIS2", 2)], &[0; 8]);
        // an extension whose data size cannot be walked
        let mut f = unit(&[card("SIMPLE  =                    T"), kw("BITPIX", 8), kw("NAXIS", 0), kw("EXTEND", "T")]);
        f.extend_from_slice(&unit(&[text("XTENSION", "BINTABLE"), kw("BITPIX", 8), kw("NAXIS", 1), kw("NAXIS1", 2), kw("PCOUNT", -1)]));
        assert!(matches!(crate::decode(&f).unwrap_err(), RawError::Corrupt(_)));
        // the data shorter than the header says (not padded to whole blocks here, as the builder does)
        let mut short = unit(&image(2, 2, 16));
        short.extend_from_slice(&[0; 7]);
        assert!(matches!(crate::decode(&short).unwrap_err(), RawError::Corrupt(_)));
        // a file that is not FITS
        assert_eq!(header(b"Not a FITS file at all").unwrap_err(), RawError::NotRaw);
    }

    #[test]
    fn hostile_files_are_errors() {
        let good = small();
        assert!(crate::decode(&good).is_ok());
        // every truncation
        for cut in 0..good.len() {
            let _ = crate::decode(&good[..cut]);
            let _ = crate::probe_info(&good[..cut]);
        }
        // the data without its block padding, or a byte short
        let bare = good.len() - BLOCK + 8;
        assert!(crate::decode(&good[..bare]).is_ok(), "the padding may be missing");
        assert!(crate::decode(&good[..bare - 1]).is_err());
        // every byte of the header, set to a few hostile values
        for i in 0..BLOCK {
            for v in [0u8, 0xff, 0x80, b'/', b'\'', b'=', b'-'] {
                let mut f = good.clone();
                f[i] = v;
                let _ = crate::decode(&f);
                let _ = crate::probe_info(&f);
            }
        }
        // dimensions that would need more memory than there is
        for (w, h) in [(2_000_000_000u32, 2_000_000_000u32), (65_536, 65_536), (u32::MAX, 1), (1, u32::MAX), (0, 0)] {
            let f = with_data(unit(&image(w, h, 16)), &[0; 64]);
            let err = crate::decode(&f).unwrap_err();
            assert!(matches!(err, RawError::Corrupt(_) | RawError::Limit(_)), "{w} x {h}: {err}");
        }
        // a header that never ends
        let simple = card("SIMPLE  =                    T");
        let comments = card("COMMENT no end in sight");
        let endless = [simple.as_str(), &comments.repeat(BLOCK / CARD * 2 - 1)].concat();
        assert!(matches!(crate::decode(endless.as_bytes()), Err(RawError::Corrupt(_))));
        let endless = [simple.as_str(), &comments.repeat(BLOCK / CARD * (4096 + 1))].concat();
        assert!(matches!(crate::decode(endless.as_bytes()), Err(RawError::Limit(_))));
        // more header units without an image than are walked
        let empty = unit(&[card("SIMPLE  =                    T"), kw("BITPIX", 8), kw("NAXIS", 0), kw("EXTEND", "T")]);
        let mut f = empty.clone();
        let table = unit(&[text("XTENSION", "BINTABLE"), kw("BITPIX", 8), kw("NAXIS", 0)]);
        for _ in 0..MAX_UNITS {
            f.extend_from_slice(&table);
        }
        let err = crate::decode(&f).unwrap_err();
        assert!(matches!(&err, RawError::Unsupported(m) if m.contains("hold no image")), "{err}");
        // a unit whose data runs past the end of the file, then a unit header after it
        let mut f = empty.clone();
        f.extend_from_slice(&unit(&[text("XTENSION", "IMAGE"), kw("BITPIX", 32), kw("NAXIS", 2), kw("NAXIS1", u32::MAX), kw("NAXIS2", 2)]));
        assert!(crate::decode(&f).is_err());
        let mut f = empty;
        f.extend_from_slice(&unit(&[text("XTENSION", "BINTABLE"), kw("BITPIX", 32), kw("NAXIS", 2), kw("NAXIS1", u32::MAX), kw("NAXIS2", u32::MAX)]));
        f.resize(f.len() + BLOCK, 0);
        assert!(crate::decode(&f).is_err());
        // a card that is not text is skipped, not read
        let mut f = small();
        let at = BLOCK - CARD * 2;
        f[at] = 0xff;
        assert!(crate::decode(&f).is_ok());
        // repeated keywords: the first one counts
        let mut cards = image(2, 2, 16);
        cards.extend([kw("BZERO", 32768), kw("NAXIS1", 1), kw("BZERO", 0)]);
        let img = crate::decode(&with_data(unit(&cards), &u16s(&[0; 4]))).unwrap();
        assert_eq!((img.width, img.white.as_slice()), (2, [65535.0].as_slice()));
    }
}
