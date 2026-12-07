//! Standard image codecs (layer L1).
//!
//! - [`sniff`] detects the container format (and flags camera raws for `lcc-raw`).
//! - [`decode`] decodes JPEG, PNG, TIFF, WebP, GIF, BMP, PSD (merged composite) and JPEG XL into
//!   **linear-light** [`Rgb32f`] in the source's own primaries, described by [`SourceSpace`]; ICC
//!   profiles (matrix/TRC exactly, LUT/CMYK via the `moxcms` CMS), 16-bit and float precision are
//!   preserved. EXIF/XMP/ICC blobs are passed through untouched; orientation is reported, never applied.
//! - [`to_working`] converts a decode result to linear Rec.2020 D65 (the pipeline working space).
//! - [`read_header`] reads a file's stored dimensions and orientation from its headers, without
//!   decoding pixels (import probes).
//! - [`decode_thumbnail`] is the fast path for grid thumbnails (EXIF thumbnail or DCT-scaled decode).
//! - [`encode`] writes JPEG, PNG, TIFF, lossless WebP and, on native targets, AVIF (feature `avif`) and
//!   JPEG XL ([`encode_jxl`], feature `jxl`), embedding
//!   ICC/EXIF/XMP. [`icc::write_matrix_trc`] builds profiles for export.
//! - [`video`] encodes AV1 video (native, feature `avif`) and writes it as MP4 or WebM.
//!
//! No decoder panics on malformed input (property-tested).
//!
//! # Non-finite samples (NaN, +/-infinity) of a float source
//!
//! Each stage that can meet one makes it finite in its own way; the rules differ because the stages read different things,
//! and the pinned ones are tested in this crate (`working_space_tests`):
//!
//! | stage | +infinity | NaN | -infinity |
//! |---|---|---|---|
//! | float TIFF / JPEG XL decode (`convert::normalize_float`, through `finish`) | 1.0 (white) | 0 | 0 |
//! | EXR decode | passed through; made finite by [`to_working`] | same | same |
//! | [`to_working`] / [`finite_sample`] (float sources) | 65504 (largest half float) | 0 | 0 |
//! | [`Decoded::to_srgb8`] (float sources; the same clean and [`after_matrix`] as `to_working`) | 65504, so 255 once encoded | 0 | 0 |
//! | the denoise model's input (`lcc_engine`'s `srgb_encoded`, through [`Decoded::finite_alpha`] and [`finite_sample`]) | 65504, so 1.0 once clipped | 0 | 0 |
//! | raw decode (`lcc_raw` `normalized`) | 0 | 0 | 0 |
//! | DNG writers (`lcc_raw`: Render to DNG, the lossy DNG's picture, half-float HDR data; [`finite_sample`], then held to the half range) | 65504 | 0 | 0 |
//! | merge DNG output (`lcc_merge` `write_linear_dng`; its frames were cleaned by [`finite_sample`] on reading) | 0 | 0 | 0 |
//! | merge half-float storage (`lcc_merge` `HalfImage`; `lcc_raster::half_range_sample`) | 65504 | 0 | 0 |
//! | video LUT grade (gpu `video_lut`, cpu `GradeLut::apply`) | not stated here | not stated here | not stated here |
//!
//! The last five rows are other crates': the raw row is read from `lcc_raw`'s `normalized`, the merge DNG row is 0 on purpose
//! (the output scale comes from the finite peak, so a 65504 would not fit it; only an overflow of the merge's own arithmetic
//! reaches it) and is pinned in `lcc_merge`'s tests, the DNG writers' row is
//! pinned in `lcc_raw`'s tests (`dngwrite`, `rendered_dng`; they take [`finite_sample`] from `lcc_raster`, where it is defined,
//! because `lcc_raw` cannot depend on this crate), and the video row is only checked there for the CPU and GPU grades
//! agreeing on a NaN (its value is not pinned anywhere); none is tested here. A
//! float file decoded to a size (`DecodeOptions::max_size`) is made finite by `normalize_float` before the resize
//! (EXR decode does not resize at all), so one +infinity cannot spread across the resize kernel. [`to_working`] also
//! cleans after the colour matrix ([`after_matrix`]): finite samples near `f32::MAX` can overflow in the multiply. A NaN alpha
//! sample is transparent and an alpha plane of another size than the picture is no alpha ([`alpha_weight`],
//! [`Decoded::finite_alpha`]), whichever of the three reads it.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

#[cfg(not(target_arch = "wasm32"))]
mod avif;
// Its only consumer (`encode_avif_gain_map`) runs where AVIF encoding does; on wasm32 nothing
// inside is reached.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
mod avif_gainmap;
mod convert;
pub mod display;
pub mod encode;
pub mod exif;
mod exr_decode;
mod exr_encode;
pub mod gainmap;
mod heif;
pub mod icc;
mod jpeg;
pub mod jpeg_par;
#[cfg(feature = "jxl")]
mod jxl;
mod jxl_encode;
mod other;
mod png_codec;
pub mod print;
pub mod printer;
pub mod proof;
mod psd;
mod sniff;
pub mod space;
mod tiff_codec;
mod tiff_exif;
pub mod video;
mod webp;

pub use avif_gainmap::encode_avif_gain_map;
pub use encode::{
    ChromaSubsampling, EncodeImage, EncodeMeta, HDR_REFERENCE_WHITE_NITS, HLG_REFERENCE_PEAK_NITS, HdrTransfer, Samples, TiffCompression,
    WEBP_LOSSLESS_MAX_SIDE, WEBP_LOSSY, WEBP_MAX_SIDE, encode_avif, encode_avif_hdr, encode_avif_pq, encode_jpeg, encode_png, encode_png_pq,
    encode_psd, encode_tiff, encode_tiff_associated, encode_webp_lossless, encode_webp_lossy, hlg_signal, webp_max_side,
};
pub use exr_encode::{ACESCG, ExrOptions, encode_exr};
#[cfg(feature = "jxl")]
pub use jxl::{SourceColourFacts as JxlSourceColour, source_colour as jxl_source_colour};
/// What a JPEG XL file's headers say about its source colour (always `None` in a build without JPEG XL).
#[cfg(not(feature = "jxl"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JxlSourceColour {
    pub bits: u8,
    pub gray: bool,
    pub icc: Option<Vec<u8>>,
}
#[cfg(not(feature = "jxl"))]
pub fn jxl_source_colour(_: &[u8]) -> Option<JxlSourceColour> {
    None
}
pub use jxl_encode::{JxlColour, JxlEffort, JxlOptions, encode_jxl, encode_jxl_gain_map};
pub use png_codec::icc_profile as png_icc_profile;
pub use sniff::{Format, sniff};
pub use space::{NamedSpace, SourceSpace, SpaceOrigin, Trc};

use lcc_raster::{Plane, Rgb32f, Rgba8};
use serde::{Deserialize, Serialize};

/// Codec errors.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("unrecognised image format")]
    UnknownFormat,
    #[error("{0:?} decoding is not supported: {1}")]
    Unsupported(Format, &'static str),
    #[error("malformed {0:?} data: {1}")]
    Malformed(Format, String),
    #[error("{}", too_large_message(*.0, *.1))]
    TooLarge(u64, u64),
    #[error("encode error: {0}")]
    Encode(String),
}

/// The text of [`Error::TooLarge`]: the size and, when that is over [`DEFAULT_MAX_PIXELS`], the
/// limit, so the message says what is wrong (issue #1477). Past the limit both are exact pixel
/// counts: the limit is Lightroom Classic's "512 megapixels", which counts 2^20 pixels to the
/// megapixel (536,870,912), so a size in decimal megapixels near it (536.9) would read the same as
/// the limit. A refusal under the limit came from a decoder's memory budget or a failed allocation.
fn too_large_message(w: u64, h: u64) -> String {
    let px = w.saturating_mul(h);
    if px > DEFAULT_MAX_PIXELS {
        format!(
            "image too large: {w}×{h} is {} pixels; the limit is {} (Lightroom Classic's 512 megapixels)",
            grouped(px),
            grouped(DEFAULT_MAX_PIXELS)
        )
    } else {
        format!("image too large: {w}×{h} ({:.1} MP) needs more memory than its decoder allows", px as f64 / 1e6)
    }
}

/// `n` with a comma between each group of three digits (536,870,912).
fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// `w × h × c` samples, or [`Error::TooLarge`] when that overflows `usize` (a 32-bit `usize` on wasm32 wraps on
/// ordinary 16-bit dimensions).
pub(crate) fn checked_samples(w: usize, h: usize, c: usize) -> Result<usize> {
    w.checked_mul(h).and_then(|n| n.checked_mul(c)).ok_or(Error::TooLarge(w as u64, h as u64))
}

pub type Result<T> = std::result::Result<T, Error>;

/// Decode options.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct DecodeOptions {
    /// Fit the result within this box (never upscales). JPEG uses DCT-domain scaling (1/2, 1/4,
    /// 1/8) before a final linear-light resample; other formats decode fully then resample. EXR is the exception: it has no
    /// fit step, so an EXR always decodes at its own size (a caller that needs it smaller fits the result, and
    /// [`decode_thumbnail_with`]'s EXR thumbnail is the full-size picture made 8-bit).
    pub max_size: Option<(u32, u32)>,
    /// Refuse images with more pixels than this (default [`DEFAULT_MAX_PIXELS`], 512 × 2^20 pixels).
    pub max_pixels: u64,
    /// Refuse images whose decode storage needs more bytes than this (default [`DEFAULT_MAX_BYTES`], 4 GiB): the buffer
    /// a format decoder allocates from the header alone, which a few-KB compressed file can make huge (issues #2116,
    /// #2125). Most formats are counted in the file's own sample layout; an EXR is counted as what its decode holds,
    /// 16 bytes a pixel (`f32` colour and alpha), whatever its half or float samples take in the file, so the default
    /// refuses an EXR above about 268 MP (2^28 pixels).
    #[serde(default = "default_max_bytes")]
    pub max_bytes: u64,
}

/// Default [`DecodeOptions::max_pixels`]: 512 × 2^20 pixels, the largest image Lightroom Classic opens, so every
/// file it reads is in range. Adobe's "512 megapixels" counts a megapixel as 2^20 pixels: Lightroom Classic 16.0
/// imported grey TIFFs of 524,400,000 and 536,848,900 pixels and refused 536,895,241 and 538,240,000 ("The file sizes
/// exceed supported file dimensions (512 megapixels or 65k pixel long edge)"; issue #1477). It does not limit the long
/// edge here: Lightroom refuses one over 65,000 px (65,000 imported, 65,001 did not), a decode of a long, thin file is
/// not a memory risk, and such files are read.
pub const DEFAULT_MAX_PIXELS: u64 = 512 * 1024 * 1024;

/// Default [`DecodeOptions::max_bytes`]: 4 GiB, a 512 × 2^20 pixel image at 8 bytes a pixel (RGBA, 16 bits).
pub const DEFAULT_MAX_BYTES: u64 = 4 << 30;

fn default_max_bytes() -> u64 {
    DEFAULT_MAX_BYTES
}

impl Default for DecodeOptions {
    fn default() -> Self {
        DecodeOptions { max_size: None, max_pixels: DEFAULT_MAX_PIXELS, max_bytes: DEFAULT_MAX_BYTES }
    }
}

impl DecodeOptions {
    pub fn fit(w: u32, h: u32) -> Self {
        DecodeOptions { max_size: Some((w, h)), ..Default::default() }
    }
}

/// A decoded image.
#[derive(Clone, Debug)]
pub struct Decoded {
    pub format: Format,
    /// Linear light, in the primaries described by [`Decoded::space`].
    pub image: Rgb32f,
    /// Straight (unassociated) alpha 0..1, when the source has transparency. Invariant: the picture's own size (every decoder
    /// here makes it so); a plane of another size is read as no alpha at all ([`Decoded::finite_alpha`]: opaque), while
    /// `has_alpha` stays true, so a `Decoded` built elsewhere with a mismatch is not an error but is not transparent either.
    pub alpha: Option<Plane>,
    /// A film scanner's infrared pass (a VueScan or SilverFast "RGBI" TIFF: four 16-bit samples
    /// a pixel, the fourth lit by the scanner's infrared lamp), 0..1 at `image`'s size: bright
    /// where the film is clear, dark under dust, hairs and scratches, which block infrared while
    /// the dyes pass it. Not transparency: such a file decodes as an opaque RGB image.
    pub infrared: Option<Plane>,
    pub space: SourceSpace,
    /// Bits per sample in the file (8, 16, 32, …).
    pub bit_depth: u8,
    /// Sample format in the file was floating point.
    pub float: bool,
    pub has_alpha: bool,
    /// The source is grayscale (expanded to RGB in `image`).
    pub grayscale: bool,
    /// The source was CMYK (converted).
    pub cmyk: bool,
    /// EXIF orientation value 1..=8 (1 when absent). **Not applied** to `image`.
    pub orientation: u16,
    /// TIFF-structured EXIF bytes (starting at the `II`/`MM` byte-order mark), if embedded.
    /// For TIFF files the file itself is the TIFF structure and this is `None`.
    pub exif: Option<Vec<u8>>,
    pub xmp: Option<String>,
    pub icc: Option<Vec<u8>>,
    /// Dimensions of `image`.
    pub width: u32,
    pub height: u32,
    /// Full-resolution dimensions of the source (differs from `width`/`height` when scaled).
    pub source_width: u32,
    pub source_height: u32,
}

impl Decoded {
    /// Pixels converted to linear Rec.2020 D65.
    pub fn to_working(&self) -> Rgb32f {
        to_working(self)
    }

    /// The alpha plane as every reader of the picture takes it (the one rule, so [`to_working`], [`Decoded::to_srgb8`] and
    /// the denoise model's input cannot drift apart): only when it is the picture's own size (a plane of another size is
    /// no alpha: opaque). Read each alpha sample through [`alpha_weight`]. The colour samples are cleaned by each reader
    /// in its own single pass over the picture, never in a copy made for the purpose: a float source's NaN and infinity
    /// through [`finite_sample`] (see the table in the crate docs), and what a colour matrix produces through
    /// [`after_matrix`] (every source: a float source's finite samples near `f32::MAX` overflow in the multiply, and any
    /// other source's samples are bounded, but a profile's unclamped parametric curve can hand the matrix an infinity).
    pub fn finite_alpha(&self) -> Option<&Plane> {
        self.alpha.as_ref().filter(|a| a.width == self.image.width && a.height == self.image.height)
    }

    /// Display-encoded 8-bit sRGB (gamut clipped), with alpha.
    pub fn to_srgb8(&self) -> Rgba8 {
        let m = self.space.to_space(&lcc_color::SRGB);
        let ident = m == lcc_color::Mat3::IDENTITY;
        let m = m.to_f32();
        let mut out = Rgba8::new(self.image.width, self.image.height);
        let alpha = self.finite_alpha();
        // (the cases are chosen once, here, so no pixel tests them)
        match (self.float, ident) {
            (false, true) => encode_rows(&mut out, self, alpha, |p| p),
            (false, false) => encode_rows(&mut out, self, alpha, |p| after_matrix(mat_apply(&m, p))),
            (true, true) => encode_rows(&mut out, self, alpha, |p| p.map(finite_sample)),
            (true, false) => encode_rows(&mut out, self, alpha, |p| after_matrix(mat_apply(&m, p.map(finite_sample)))),
        }
        out
    }
}

/// `d`'s samples, each through `to_srgb` (linear, already in sRGB's space), encoded to 8 bits with `alpha`'s bytes.
fn encode_rows(out: &mut Rgba8, d: &Decoded, alpha: Option<&Plane>, to_srgb: impl Fn([f32; 3]) -> [f32; 3] + Sync) {
    let enc = lcc_color::transfer::encode_srgb8;
    lcc_raster::par_rows(&mut out.data, d.image.width, |y, row| {
        let src = d.image.row(y);
        let a = alpha.and_then(|a| a.data.get(y * a.width..(y + 1) * a.width));
        for (x, (o, p)) in row.iter_mut().zip(src).enumerate() {
            let q = to_srgb(*p);
            let al = a.and_then(|a| a.get(x)).map(|a| (alpha_weight(*a) * 255.0 + 0.5) as u8).unwrap_or(255);
            *o = [enc(q[0]), enc(q[1]), enc(q[2]), al];
        }
    });
}

/// How much of a pixel an alpha sample keeps: 0..1, and a NaN sample is transparent (0).
pub fn alpha_weight(a: f32) -> f32 {
    if a.is_nan() { 0.0 } else { a.clamp(0.0, 1.0) }
}

/// A colour that came out of a colour matrix, made finite: finite samples near `f32::MAX` overflow in the multiply
/// (a coefficient over 1, or terms of both signs: infinity, or NaN from infinity - infinity), and [`finite_sample`] reads
/// that as it reads a float file's own (NaN 0, -infinity 0, +infinity 65504).
pub fn after_matrix(p: [f32; 3]) -> [f32; 3] {
    p.map(finite_sample)
}

/// Flattens `img` onto white by `alpha` (the picture's own, [`Decoded::finite_alpha`]), in place and through
/// [`alpha_weight`]: `c·a + (1 − a)`. White is (1, 1, 1) in every space, so it can be done before the colour matrix as
/// after it.
pub fn flatten_onto_white(img: &mut Rgb32f, alpha: &Plane) {
    for (p, &av) in img.data.iter_mut().zip(&alpha.data) {
        let av = alpha_weight(av);
        *p = p.map(|c| c * av + (1.0 - av));
    }
}

#[inline]
pub(crate) fn mat_apply(m: &[[f32; 3]; 3], p: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * p[0] + m[0][1] * p[1] + m[0][2] * p[2],
        m[1][0] * p[0] + m[1][1] * p[1] + m[1][2] * p[2],
        m[2][0] * p[0] + m[2][1] * p[1] + m[2][2] * p[2],
    ]
}

/// Decode any supported format (see [`Format::can_decode`]).
///
/// Malformed input yields an error, never a panic: on unwinding targets a panic inside a third-party
/// decoder is caught and reported as [`Error::Malformed`].
pub fn decode(bytes: &[u8], opts: DecodeOptions) -> Result<Decoded> {
    let format = sniff(bytes).ok_or(Error::UnknownFormat)?;
    std::panic::catch_unwind(|| decode_unguarded(bytes, format, &opts)).unwrap_or_else(|_| Err(Error::Malformed(format, "decoder panicked".into())))
}

/// What a file's headers say about its image: enough to catalogue it without decoding pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub format: Format,
    /// Full-resolution stored dimensions, orientation **not** applied ([`Decoded::source_width`]).
    pub width: u32,
    pub height: u32,
    /// EXIF/TIFF orientation 1..=8, 1 when absent ([`Decoded::orientation`]).
    pub orientation: u16,
}

/// Read the stored dimensions and orientation of any format [`decode`] supports, agreeing with
/// what a decode reports, without decoding pixels: JPEG, PNG, TIFF, WebP, PSD, HEIF and AVIF are read
/// from their headers (markers, chunks, IFD, resources, boxes); GIF and BMP from theirs (a small one
/// also has its pixel data checked); JPEG XL from its codestream, with its frames parsed but never
/// rendered (upstream #2182).
///
/// The header readers also refuse what a decode would refuse before reaching the pixels (an
/// unsupported layout, compression or frame type) and files whose image data is cut short
/// (truncated: the data runs past the end of the file, or a JPEG's markers don't reach its
/// end-of-image marker). Damage *inside* compressed data that is all present is only found by a
/// decode. Malformed input yields an error, never a panic (as for [`decode`], a panic inside a
/// third-party parser is caught on unwinding targets).
pub fn read_header(bytes: &[u8]) -> Result<Header> {
    let format = sniff(bytes).ok_or(Error::UnknownFormat)?;
    std::panic::catch_unwind(|| read_header_unguarded(bytes, format))
        .unwrap_or_else(|_| Err(Error::Malformed(format, "header reader panicked".into())))
}

/// [`read_header`] without the panic guard (for fuzzing our own code paths).
#[doc(hidden)]
pub fn read_header_unguarded(bytes: &[u8], format: Format) -> Result<Header> {
    let (width, height, orientation) = match format {
        Format::Jpeg => jpeg::header(bytes)?,
        Format::Png => png_codec::header(bytes)?,
        Format::Tiff => tiff_codec::header(bytes)?,
        Format::WebP => webp::header(bytes)?,
        Format::Psd => psd::header(bytes)?,
        Format::Exr => exr_decode::header(bytes)?,
        Format::Heif => heif::header(bytes)?,
        #[cfg(not(target_arch = "wasm32"))]
        Format::Avif => avif::header(bytes)?,
        Format::Gif | Format::Bmp => other::header(bytes, format)?,
        #[cfg(feature = "jxl")]
        Format::Jxl => jxl::header(bytes)?,
        // what a decode refuses outright (not decodable in this build)
        _ => {
            let d = decode_unguarded(bytes, format, &DecodeOptions::fit(64, 64))?;
            (d.source_width, d.source_height, d.orientation)
        }
    };
    Ok(Header { format, width, height, orientation })
}

/// GIF and BMP images up to this many pixels have their pixel data read by [`read_header`] (a 16 MB
/// scratch buffer at most).
pub const HEADER_CHECK_PIXELS: u64 = 1 << 22;

/// Decode a JPEG preview with its enclosing container's colour space as a fallback.
/// A JPEG carrying ICC or EXIF metadata keeps its own interpretation. The fallback is applied
/// before transfer decoding and linear-light resizing, never to already-resampled pixels.
pub fn decode_jpeg_with_fallback(bytes: &[u8], opts: DecodeOptions, fallback: NamedSpace) -> Result<Decoded> {
    std::panic::catch_unwind(|| jpeg::decode_with_fallback(bytes, &opts, Some(fallback)))
        .unwrap_or_else(|_| Err(Error::Malformed(Format::Jpeg, "decoder panicked".into())))
}

/// [`decode`] without the panic guard (for fuzzing our own code paths).
#[doc(hidden)]
pub fn decode_unguarded(bytes: &[u8], format: Format, opts: &DecodeOptions) -> Result<Decoded> {
    let opts = *opts;
    // The reason a format can't be decoded lives in one place, `Format::not_decodable`.
    let unsupported = || Err(Error::Unsupported(format, format.not_decodable().unwrap_or("not decodable in this build")));
    let d = match format {
        Format::Jpeg => jpeg::decode(bytes, &opts),
        Format::Png => png_codec::decode(bytes, &opts),
        Format::Tiff => tiff_codec::decode(bytes, &opts),
        Format::WebP => webp::decode(bytes, &opts),
        Format::Gif | Format::Bmp => other::decode(bytes, format, &opts),
        Format::Psd => psd::decode(bytes, &opts),
        Format::Exr => exr_decode::decode(bytes, &opts),
        #[cfg(feature = "jxl")]
        Format::Jxl => jxl::decode(bytes, &opts),
        #[cfg(not(feature = "jxl"))]
        Format::Jxl => unsupported(),
        Format::Heif => heif::decode(bytes, &opts),
        #[cfg(not(target_arch = "wasm32"))]
        Format::Avif => avif::decode(bytes, &opts),
        #[cfg(target_arch = "wasm32")]
        Format::Avif => unsupported(),
        Format::RawTiffLike | Format::RawOther => unsupported(),
    }?;
    check_has_pixels(format, &d.image)?;
    Ok(d)
}

/// An image with no pixels (a malformed header claiming zero width or height, a `w × h` that
/// overflows, or a buffer shorter than its size) is refused, so nothing downstream sees an empty
/// image.
fn check_has_pixels(format: Format, image: &Rgb32f) -> Result<()> {
    let (w, h) = (image.width, image.height);
    if w == 0 || h == 0 || w.checked_mul(h).is_none_or(|n| image.data.len() < n) {
        return Err(Error::Malformed(format, "image has no pixels".into()));
    }
    Ok(())
}

#[cfg(test)]
mod too_large_tests {
    use super::*;

    /// The refusal says how big the image is and, past the limit, what the limit is (issue #1477).
    /// 23171 × 23171 is the smallest square over 512 × 2^20 pixels; 17070 × 30092 (513.7 MP, the
    /// scan of #1477) is now under it, so a refusal of it can only be a decoder budget or memory.
    #[test]
    fn the_message_names_the_size_and_the_limit() {
        let over = Error::TooLarge(23171, 23171).to_string();
        assert!(over.contains("23171×23171") && over.contains("536,895,241 pixels") && over.contains("the limit is 536,870,912"), "{over}");
        let under = Error::TooLarge(17070, 30092).to_string();
        assert!(under.contains("17070×30092") && under.contains("513.7 MP") && !under.contains("limit"), "{under}");
        let budget = Error::TooLarge(64, 64).to_string();
        assert!(budget.contains("64×64") && !budget.contains("limit"), "{budget}");
        // at the limit exactly is a budget refusal, one pixel over names the limit
        assert!(!Error::TooLarge(16384, 32768).to_string().contains("limit"));
        assert!(Error::TooLarge(DEFAULT_MAX_PIXELS + 1, 1).to_string().contains("the limit is"));
        assert_eq!(
            (grouped(0), grouped(999), grouped(1000), grouped(u64::MAX)),
            ("0".into(), "999".into(), "1,000".into(), "18,446,744,073,709,551,615".into())
        );
        // hostile sizes neither overflow nor panic
        for (w, h) in [(u64::MAX, u64::MAX), (u64::MAX, 0), (0, 0)] {
            assert!(Error::TooLarge(w, h).to_string().starts_with("image too large"));
        }
    }
}

#[cfg(test)]
mod has_pixels_tests {
    use super::*;

    fn image(width: usize, height: usize, len: usize) -> Rgb32f {
        Rgb32f { width, height, data: vec![[0.0; 3]; len] }
    }

    #[test]
    fn decoded_image_without_pixels_is_refused() {
        for (w, h, len) in [(0, 4, 0), (4, 0, 0), (usize::MAX, 2, 1), (4, 4, 15)] {
            let r = check_has_pixels(Format::Png, &image(w, h, len));
            assert!(matches!(r, Err(Error::Malformed(Format::Png, _))), "{w}x{h} with {len} pixels");
        }
        // decoded image with all pixels is accepted
        {
            assert!(check_has_pixels(Format::Png, &image(4, 4, 16)).is_ok());
            assert!(check_has_pixels(Format::Png, &image(1, 1, 1)).is_ok());
        }
    }
}

/// Convert a decode result to linear Rec.2020 D65 (Bradford-adapted), the develop working space.
///
/// The working space has no alpha: transparency is flattened onto white, in linear light like the rest
/// of the pipeline (issue #1212).
pub fn to_working(d: &Decoded) -> Rgb32f {
    // a float file (EXR, float TIFF) may hold NaN and infinity: they are made finite first, since one +inf sample turns
    // the running sums of every blur after it to NaN (inf - inf), which blacks out the rest of its row and column. The
    // clean is part of the one pass over the picture (the identity on a finite sample), not a copy made beforehand, and
    // the cases are chosen once, here
    let mut img = if d.space.is_working() {
        if d.float { d.image.map(|p| p.map(finite_sample)) } else { d.image.clone() }
    } else {
        let m = d.space.to_working().to_f32();
        if d.float {
            // (cleaned after the matrix as well: finite samples near f32::MAX overflow in the multiply)
            d.image.map(|p| after_matrix(mat_apply(&m, p.map(finite_sample))))
        } else {
            // a source that is not float has no NaN or infinity of its own, but the matrix can still hand one over: a
            // profile's parametric curve is not bounded (`(a·x + b)^g` with a large exponent is +infinity for an 8- or
            // 16-bit sample), so what comes out of the matrix is cleaned for every source
            d.image.map(|p| after_matrix(mat_apply(&m, p)))
        }
    };
    // white is (1, 1, 1) in the working space too: the conversion is white-preserving
    if let Some(a) = d.finite_alpha() {
        flatten_onto_white(&mut img, a);
    }
    img
}

/// A float sample the working space can hold: NaN and negative infinity are 0 (as the 8-bit path reads them), positive
/// infinity is the largest finite half float, 65504 (as bright as an EXR can say). Defined in `lcc_raster`, where the DNG writers
/// (`lcc_raw`, which cannot depend on this crate) take the same rule, so there is one.
pub use lcc_raster::finite_sample;

/// Undo [`to_working`]'s flatten onto white for an output that keeps transparency (issue #2976):
/// the straight colour `c` from the flattened `f = c·a + (1 − a)` and the alpha `a` it was flattened
/// with. Exact in linear light, and after any linear resample of both (fitting, orienting), where it
/// gives the alpha-weighted colour. Pixels with almost no alpha keep the white: their colour is not
/// recoverable, and white is what edits around them saw before. `None` when `alpha` does not match
/// `img`.
pub fn unflatten(img: &Rgb32f, alpha: &Plane) -> Option<Rgb32f> {
    if (alpha.width, alpha.height) != (img.width, img.height) || alpha.data.len() != img.data.len() {
        return None;
    }
    const VISIBLE: f32 = convert::VISIBLE_ALPHA;
    let mut out = img.clone();
    for (p, &av) in out.data.iter_mut().zip(&alpha.data) {
        if av.is_finite() && av >= VISIBLE {
            let av = av.min(1.0);
            // (clamped at 0: a prefilter's negative lobe next to an edge, divided by a small alpha, undershoots)
            *p = p.map(|f| ((f - (1.0 - av)) / av).max(0.0));
        }
    }
    Some(out)
}

/// Where a thumbnail came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThumbnailSource {
    /// The JPEG thumbnail embedded in EXIF (IFD1).
    ExifThumbnail,
    /// An MPF (CIPA DC-007) preview image embedded in a JPEG.
    MpfPreview,
    /// A (DCT-)scaled decode of the main image.
    Scaled,
}

/// A small display-ready image.
#[derive(Clone, Debug)]
pub struct Thumbnail {
    /// 8-bit sRGB with alpha, fitted within `max_edge` (orientation **not** applied).
    pub image: Rgba8,
    pub orientation: u16,
    pub source: ThumbnailSource,
    pub source_width: u32,
    pub source_height: u32,
}

/// Thumbnail request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThumbnailOptions {
    /// Fit the result within `max_edge × max_edge`.
    pub max_edge: u32,
    /// Accept an embedded preview whose long edge is at least this (it is then returned at its own,
    /// smaller size). Defaults to `max_edge`, i.e. only previews that need no upscaling. Lower it
    /// (e.g. 160 for typical EXIF thumbnails) for an instant placeholder.
    pub min_embedded_edge: u32,
    /// Maximum source pixels for fallback decoding (default 64 MP). Non-JPEG formats
    /// decode at source resolution before resizing, so output size does not bound memory.
    #[serde(default = "thumbnail_max_pixels")]
    pub max_pixels: u64,
}

fn thumbnail_max_pixels() -> u64 {
    64_000_000
}

impl ThumbnailOptions {
    pub fn new(max_edge: u32) -> Self {
        ThumbnailOptions { max_edge, min_embedded_edge: max_edge, max_pixels: thumbnail_max_pixels() }
    }
}

/// Fast thumbnail: an embedded JPEG preview (EXIF IFD1 thumbnail or MPF preview) at least `max_edge`
/// on its long side if one exists, else a scaled decode. The result fits within `max_edge × max_edge`, except for an EXR,
/// which has no scaled decode ([`DecodeOptions::max_size`]): its thumbnail is the whole picture, made 8-bit.
pub fn decode_thumbnail(bytes: &[u8], max_edge: u32) -> Result<Thumbnail> {
    decode_thumbnail_with(bytes, &ThumbnailOptions::new(max_edge))
}

/// [`decode_thumbnail`] with options.
pub fn decode_thumbnail_with(bytes: &[u8], opts: &ThumbnailOptions) -> Result<Thumbnail> {
    let max_edge = opts.max_edge.max(1);
    let min_edge = opts.min_embedded_edge.clamp(1, max_edge);
    if sniff(bytes) == Some(Format::Jpeg)
        && let Ok(Some(t)) = std::panic::catch_unwind(|| jpeg::embedded_thumbnail(bytes, max_edge, min_edge))
    {
        return Ok(t);
    }
    let d = decode(bytes, DecodeOptions { max_size: Some((max_edge, max_edge)), max_pixels: opts.max_pixels, ..Default::default() })?;
    Ok(Thumbnail {
        image: d.to_srgb8(),
        orientation: d.orientation,
        source: ThumbnailSource::Scaled,
        source_width: d.source_width,
        source_height: d.source_height,
    })
}

#[cfg(test)]
mod checked_samples_tests {
    /// Sizes whose sample count overflows `usize` (on wasm32, any 65535×65535×3 picture) are an error, not a wrap.
    #[test]
    fn overflowing_sample_counts_are_errors() {
        assert_eq!(super::checked_samples(4, 3, 3).ok(), Some(36));
        assert!(super::checked_samples(usize::MAX, 2, 1).is_err());
        assert!(super::checked_samples(usize::MAX / 2, 1, 3).is_err());
    }
}

#[cfg(test)]
mod working_space_tests {
    use super::*;

    /// A decoded 3 x 2 float EXR (so every other field is what the decoder sets), with `samples` as its first pixels.
    fn float_image(samples: &[[f32; 3]]) -> Decoded {
        let data: Vec<f32> = (0..3 * 2 * 3).map(|i| 0.25 + (i % 5) as f32 / 10.0).collect();
        let exr = exr_encode::encode_exr(3, 2, 3, &data, &exr_encode::ExrOptions { half: false, primaries: lcc_color::REC2020 }).unwrap();
        let mut d = decode(&exr, DecodeOptions::default()).unwrap();
        assert!(d.float, "an EXR is a float source");
        d.image.data[..samples.len()].copy_from_slice(samples);
        d
    }

    /// NaN and infinity in a float file reach the pipeline as numbers: one +inf sample used to poison the running sums
    /// of every blur after it (inf - inf is NaN), blacking out the rest of its row and column.
    #[test]
    fn a_float_files_non_finite_samples_become_finite_in_the_working_space() {
        let d = float_image(&[[f32::INFINITY, 0.5, 0.5], [f32::NAN, f32::NEG_INFINITY, 0.5], [0.5, 0.5, 0.5]]);
        let w = d.to_working();
        assert!(w.data.iter().all(|p| p.iter().all(|c| c.is_finite())), "{:?}", &w.data[..3]);
        assert!(w.data[0][0] > 1000.0, "+inf is as bright as a half float can say: {:?}", w.data[0]);
        assert!(w.data[1][0] == 0.0 && w.data[1][1] == 0.0, "NaN and -inf are black: {:?}", w.data[1]);
        // finite samples are untouched, however bright
        let bright = float_image(&[[1.0e4, 0.5, 0.5]]).to_working();
        assert!(bright.data[0][0].is_finite() && bright.data[0][0] > 100.0);
    }

    /// The clean is the identity on a finite sample, whichever of the four paths (float or not, matrix or not) reads it: a
    /// float source whose samples are all finite reads exactly as the same samples declared not float, in the working space
    /// and 8-bit sRGB, in the working space, sRGB and a space with negative coefficients, with and without alpha.
    #[test]
    fn a_finite_float_source_reads_as_the_same_samples_declared_not_float() {
        let pixels = [[0.1, 0.5, 0.9], [50.0, 0.0, 1.0], [-0.2, 0.3, 0.4], [0.25; 3], [1.0e4, 0.5, 0.5], [0.7, 0.6, 0.5]];
        for named in [None, Some(NamedSpace::Srgb), Some(NamedSpace::ProPhoto)] {
            for with_alpha in [false, true] {
                let mut f = float_image(&pixels);
                if let Some(n) = named {
                    f.space = SourceSpace::named(n, space::SpaceOrigin::Container);
                }
                if with_alpha {
                    f.alpha = Some(Plane { width: 3, height: 2, data: vec![1.0, 0.5, 0.0, 0.25, 0.75, 1.0] });
                }
                let mut n = f.clone();
                n.float = false;
                assert_eq!(f.to_working().data, n.to_working().data, "{named:?} alpha {with_alpha}: working");
                assert_eq!(f.to_srgb8().data, n.to_srgb8().data, "{named:?} alpha {with_alpha}: 8-bit");
            }
        }
    }

    /// The 8-bit copy of a float source cleans each sample before the matrix and after it (the table in the crate docs): +infinity
    /// encodes to 255, NaN and -infinity to 0, in sRGB (no matrix) and in a space that needs one (negative coefficients), and a
    /// finite sample at `f32::MAX` is a number there too, never a black from infinity - infinity.
    #[test]
    fn the_8_bit_copy_of_a_float_source_cleans_its_samples() {
        for named in [None, Some(NamedSpace::Srgb), Some(NamedSpace::ProPhoto)] {
            let mut d = float_image(&[[f32::INFINITY; 3], [f32::NAN; 3], [f32::NEG_INFINITY; 3], [f32::MAX; 3]]);
            if let Some(n) = named {
                d.space = SourceSpace::named(n, space::SpaceOrigin::Container);
            }
            let out = d.to_srgb8();
            if named.is_none() {
                // (the working space is Rec.2020: the matrix to sRGB runs, and an infinite grey is white again)
                assert_eq!(out.data[0][..3], [255, 255, 255], "+inf");
            }
            assert_eq!(out.data[1][..3], [0, 0, 0], "{named:?}: NaN");
            assert_eq!(out.data[2][..3], [0, 0, 0], "{named:?}: -inf");
            assert_eq!(out.data[3][..3], [255, 255, 255], "{named:?}: f32::MAX is white");
            if named == Some(NamedSpace::ProPhoto) {
                assert_eq!(out.data[0][3], 255, "opaque");
            }
        }
    }

    /// The alpha helper is the picture's own plane, borrowed, and only when it is the picture's size.
    #[test]
    fn the_alpha_helper_borrows_the_plane_and_refuses_another_size() {
        let mut d = float_image(&[[0.5; 3]; 6]);
        assert!(d.finite_alpha().is_none(), "no alpha");
        d.alpha = Some(Plane { width: 3, height: 2, data: vec![0.5; 6] });
        let got = d.finite_alpha().unwrap();
        assert!(std::ptr::eq(got, d.alpha.as_ref().unwrap()), "the picture's own plane, not a copy");
        d.alpha = Some(Plane { width: 2, height: 3, data: vec![0.5; 6] });
        assert!(d.finite_alpha().is_none(), "another shape is no alpha");
    }

    /// A source whose primaries are not the working space's, so `to_working` runs the colour matrix.
    fn srgb_float_image(samples: &[[f32; 3]]) -> Decoded {
        let mut d = float_image(samples);
        d.space = SourceSpace::named(NamedSpace::Srgb, space::SpaceOrigin::Container);
        assert!(!d.space.is_working());
        d
    }

    /// What each stage of this crate does to +infinity, NaN and -infinity (the table in the crate docs): `to_working`'s
    /// exact values in both of its branches (the matrix one is white preserving, so an infinite grey is 65504 again),
    /// and float TIFF / JPEG XL decode's `normalize_float`.
    #[test]
    fn each_stage_pins_its_value_for_infinity_and_nan() {
        // to_working, source already in the working space: exactly the half float maximum, and black
        let w = float_image(&[[f32::INFINITY; 3], [f32::NAN; 3], [f32::NEG_INFINITY; 3]]).to_working();
        assert_eq!(w.data[0], [65504.0; 3]);
        assert_eq!(w.data[1], [0.0; 3]);
        assert_eq!(w.data[2], [0.0; 3]);
        // to_working, source needing the matrix (the `mat_apply(&m, clean(p))` branch): the same
        let w = srgb_float_image(&[[f32::INFINITY; 3], [f32::NAN; 3], [f32::NEG_INFINITY; 3]]).to_working();
        for c in w.data[0] {
            assert!((c - 65504.0).abs() < 0.5, "an infinite grey stays 65504 through the matrix: {:?}", w.data[0]);
        }
        assert_eq!(w.data[1], [0.0; 3]);
        assert_eq!(w.data[2], [0.0; 3]);
        // a single infinite channel through the matrix is finite, and large
        let one = srgb_float_image(&[[f32::INFINITY, 0.2, 0.2]]).to_working();
        assert!(one.data[0].iter().all(|c| c.is_finite()) && one.data[0].iter().any(|c| *c > 1000.0), "{:?}", one.data[0]);
        // the stage before it, a float TIFF's decode (`normalize_float`): +inf is white, NaN and -inf black
        assert_eq!(convert::normalize_float(f32::INFINITY), 1.0);
        assert_eq!(convert::normalize_float(f32::NAN), 0.0);
        assert_eq!(convert::normalize_float(f32::NEG_INFINITY), 0.0);
        assert_eq!(convert::normalize_float(0.25), 0.25);
        assert_eq!(finite_sample(f32::INFINITY), 65504.0);
        assert_eq!(finite_sample(f32::NAN), 0.0);
        assert_eq!(finite_sample(f32::NEG_INFINITY), 0.0);
        assert_eq!(finite_sample(f32::MAX), f32::MAX, "a finite sample is untouched");
    }

    /// A float source in a space whose matrix has negative coefficients (ProPhoto, Display P3) is cleaned BEFORE the
    /// matrix as well as after it: an infinite sample times a zero or a negative coefficient would otherwise add up to NaN
    /// (infinity - infinity) or to the wrong infinity, where the cleaned sample (65504, or 0) goes through the matrix to a number. Exact
    /// values: what the matrix makes of the cleaned samples.
    #[test]
    fn non_finite_samples_are_cleaned_before_a_matrix_with_negative_coefficients() {
        let pixels: [[f32; 3]; 6] = [
            [f32::INFINITY; 3],
            [f32::INFINITY, 0.2, 0.2],
            [f32::NEG_INFINITY, 0.2, 0.2],
            [f32::NAN, 0.2, 0.2],
            [0.2, f32::INFINITY, f32::NAN],
            [f32::INFINITY, f32::NEG_INFINITY, f32::INFINITY],
        ];
        for named in [NamedSpace::ProPhoto, NamedSpace::DisplayP3] {
            let mut d = float_image(&pixels);
            d.space = SourceSpace::named(named, space::SpaceOrigin::Container);
            let m = d.space.to_working().to_f32();
            assert!(m.iter().flatten().any(|c| *c < 0.0), "{named:?}: the matrix has a negative coefficient");
            let w = d.to_working();
            for (got, p) in w.data.iter().zip(pixels) {
                let expected = after_matrix(mat_apply(&m, p.map(finite_sample)));
                assert_eq!(*got, expected, "{named:?}: {p:?}");
                assert!(got.iter().all(|c| c.is_finite()), "{named:?}: {p:?} -> {got:?}");
            }
            // an infinite grey is the cleaned grey (white preserving): each channel 65504, not NaN, not 0
            for c in w.data[0] {
                assert!((c - 65504.0).abs() < 1.0, "{named:?}: {:?}", w.data[0]);
            }
        }
    }

    /// What a colour matrix's overflow is made into ([`after_matrix`]): NaN and -infinity are 0, +infinity the half float maximum,
    /// a finite sample (a large negative one too) is left alone.
    #[test]
    fn after_matrix_reads_an_overflow_as_a_float_files_own_samples() {
        assert_eq!(after_matrix([f32::NAN, f32::INFINITY, f32::NEG_INFINITY]), [0.0, 65504.0, 0.0]);
        assert_eq!(after_matrix([-13000.0, f32::MAX, 0.5]), [-13000.0, f32::MAX, 0.5]);
        assert_eq!((alpha_weight(f32::NAN), alpha_weight(-0.5), alpha_weight(0.25), alpha_weight(1.5)), (0.0, 0.0, 0.25, 1.0));
        assert_eq!((alpha_weight(f32::INFINITY), alpha_weight(f32::NEG_INFINITY)), (1.0, 0.0));
    }

    /// Finite samples near f32::MAX overflow in the colour matrix (a coefficient over 1, or terms of both signs, reach
    /// inf, or NaN from inf - inf): the output is finite all the same, for every source space and sign pattern.
    #[test]
    fn finite_samples_near_the_float_maximum_stay_finite_through_the_matrix() {
        let m = f32::MAX;
        let patterns =
            [[m, m, m], [m, -m, m], [-m, m, -m], [m, 0.0, 0.0], [0.0, m, 0.0], [0.0, 0.0, m], [-m, 0.0, 0.0], [0.0, -m, 0.0], [0.0, 0.0, -m]];
        let mut overflowed_without_the_clean = false;
        for named in [NamedSpace::Srgb, NamedSpace::DisplayP3, NamedSpace::AdobeRgb, NamedSpace::ProPhoto] {
            // (the picture holds six pixels)
            for chunk in patterns.chunks(6) {
                let mut d = float_image(chunk);
                d.space = SourceSpace::named(named, space::SpaceOrigin::Container);
                let w = d.to_working();
                assert!(w.data.iter().all(|p| p.iter().all(|c| c.is_finite())), "{named:?}: {:?}", &w.data[..chunk.len()]);
            }
            // (the matrix alone, as it was before the clean after it)
            let mat = SourceSpace::named(named, space::SpaceOrigin::Container).to_working().to_f32();
            overflowed_without_the_clean |= patterns.iter().any(|p| mat_apply(&mat, *p).iter().any(|c| !c.is_finite()));
        }
        assert!(overflowed_without_the_clean, "the fixture reaches the overflow it is about");
    }

    /// A source that is not float is not safe from an infinity: a profile's parametric curve (`valid_trc` asks only that its
    /// parameters are finite) gives +infinity for a bounded sample (`(a·x + b)^g` with a large exponent), and the colour
    /// matrix then makes NaN of infinity - infinity. What the matrix gives is cleaned for every source: a NaN reaching the
    /// working space blacks out the rest of its row and column in every blur after it.
    #[test]
    fn a_source_that_is_not_float_is_cleaned_after_the_matrix_too() {
        // the premise: a bounded sample through a finite-parameter curve is infinite
        let hostile = space::Trc::Parametric(vec![300.0, 1.0, 1.0]);
        assert!(hostile.to_linear(1.0).is_infinite(), "the curve is not bounded: {}", hostile.to_linear(1.0));
        // (and on a sample below 1 as well as at it: the exponent decides)
        let inf = hostile.to_linear(0.9);
        for named in [NamedSpace::DisplayP3, NamedSpace::AdobeRgb, NamedSpace::ProPhoto] {
            for pixel in [[inf, inf, inf], [inf, 0.0, 0.0], [inf, -inf, inf], [0.0, inf, 0.5], [0.2, 0.4, 0.6]] {
                let mut d = float_image(&[pixel]);
                d.float = false;
                d.space = SourceSpace::named(named, space::SpaceOrigin::Container);
                let w = d.to_working();
                assert!(w.data[0].iter().all(|c| c.is_finite()), "{named:?} {pixel:?}: working {:?}", w.data[0]);
                // (the 8-bit copy reads the same samples without a panic and keeps its alpha)
                assert_eq!(d.to_srgb8().data[0][3], 255, "{named:?} {pixel:?}");
            }
        }
    }

    /// A float file decoded to a size has no non-finite sample spread by the resize: `normalize_float` makes each finite
    /// before `fit` (the float TIFF / JPEG XL path, `finish`), so a +infinity does not reach the kernel. Pins that order.
    #[test]
    fn a_float_file_resized_at_decode_has_no_infinity_spread_over_the_kernel() {
        let (w, h) = (64usize, 48usize);
        let mut data: Vec<f32> = (0..w * h * 3).map(|i| 0.2 + (i % 7) as f32 / 20.0).collect();
        // one infinite sample, a NaN one, and a -inf one, well inside the picture
        data[(20 * w + 30) * 3] = f32::INFINITY;
        data[(10 * w + 12) * 3 + 1] = f32::NAN;
        data[(30 * w + 50) * 3 + 2] = f32::NEG_INFINITY;
        let raw = convert::Raw {
            width: w,
            height: h,
            model: convert::Model::Rgb,
            alpha: false,
            premultiplied: false,
            buf: convert::Buf::F32(data),
            bit_depth: 32,
        };
        let meta =
            convert::Meta { already_linear: Some(SourceSpace::named(NamedSpace::Rec2020, space::SpaceOrigin::Container)), ..Default::default() };
        let opts = DecodeOptions { max_size: Some((16, 12)), ..DecodeOptions::default() };
        let d = convert::finish(Format::Tiff, raw, meta, (w as u32, h as u32), &opts).unwrap();
        assert_eq!((d.width, d.height), (16, 12), "it was resized");
        assert!(d.image.data.iter().all(|p| p.iter().all(|c| c.is_finite())), "no NaN or infinity spread by the resize");
    }

    /// The 8-bit sRGB copy reads an alpha plane only when it is the picture's size (a mismatched one used to be indexed
    /// past its end: a panic in a thumbnail), and a short data buffer is no panic either; a matching one is used.
    #[test]
    fn the_8_bit_copy_ignores_an_alpha_plane_of_another_size() {
        let mut d = float_image(&[]);
        let opaque = d.to_srgb8();
        assert!(opaque.data.iter().all(|p| p[3] == 255));
        // a matching plane is used (a half-transparent pixel, a transparent one)
        d.alpha = Some(Plane { width: 3, height: 2, data: vec![0.0, 0.5, 1.0, 1.0, 1.0, 1.0] });
        let used = d.to_srgb8();
        assert_eq!((used.data[0][3], used.data[1][3], used.data[2][3]), (0, 128, 255));
        // smaller, larger, and a different shape with the same count: no panic, and opaque
        for (w, h, n) in [(2, 2, 4), (4, 3, 12), (2, 3, 6)] {
            d.alpha = Some(Plane { width: w, height: h, data: vec![0.0; n] });
            let got = d.to_srgb8();
            assert!(got.data.iter().all(|p| p[3] == 255), "{w}x{h} with {n} samples");
        }
        // the right size with a short buffer: what is there is read (the first row), the rest is opaque, and nothing panics
        d.alpha = Some(Plane { width: 3, height: 2, data: vec![0.0; 4] });
        let got = d.to_srgb8();
        assert_eq!((got.data[0][3], got.data[2][3], got.data[3][3], got.data[5][3]), (0, 0, 255, 255));
        d.alpha = Some(Plane { width: 3, height: 2, data: Vec::new() });
        assert!(d.to_srgb8().data.iter().all(|p| p[3] == 255));
        // a not-a-number alpha reads as transparent here, as it does in to_working (never a panic or a wrapped value)
        d.alpha = Some(Plane { width: 3, height: 2, data: vec![f32::NAN, 1.0, 1.0, 1.0, 1.0, f32::INFINITY] });
        let got = d.to_srgb8();
        assert_eq!((got.data[0][3], got.data[5][3]), (0, 255));
    }

    #[test]
    fn a_not_a_number_alpha_is_transparent_not_poison() {
        let mut d = float_image(&[]);
        d.alpha = Some(Plane { width: 3, height: 2, data: vec![f32::NAN, 1.0, 0.0, f32::INFINITY, 0.5, 1.0] });
        let w = d.to_working();
        assert!(w.data.iter().all(|p| p.iter().all(|c| c.is_finite())));
    }
}
