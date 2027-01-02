//! RAW decoding.
//!
//! - [`probe`] recognises raw containers; [`decode`] turns a file into a [`RawImage`] (sensor data + everything
//!   needed to render it: CFA, black/white levels, active area, default crop, orientation, DNG colour tags,
//!   opcode lists, [`Metadata`]); [`embedded_preview`] returns the largest embedded JPEG (or DNG 1.7 JPEG XL) preview;
//!   [`semantic_masks`] reads a DNG's semantic masks (segmentation mattes, e.g. iPhone ProRAW's sky matte).
//! - [`RawImage::normalized`] subtracts black, scales white to 1.0 and crops to the active area (applying DNG
//!   `OpcodeList1`/`OpcodeList2`); [`demosaic`] turns CFA data into camera-RGB [`Rgb32f`];
//!   [`RawImage::develop`] does all of it plus `OpcodeList3` and the default crop; [`RawImage::develop_binned`]
//!   produces the same at 1/k of the size straight from the mosaic (previews, thumbnails;
//!   [`RawImage::develop_binned_masked`] with the mask of blocks holding clipped samples, for [`highlight`]).
//! - [`color`] implements the DNG colour model (dual-illuminant interpolation, forward matrices, white balance)
//!   and produces camera → linear Rec.2020 D65 matrices; [`profile`] reads and applies a DNG's own profile
//!   look tables and tone curve, and [`gaintable`] its gain table map (Apple ProRAW's local tone mapping).
//!
//! Formats: DNG (uncompressed, lossless JPEG, lossy JPEG (Smart Previews), Deflate incl. floating point, JPEG XL (DNG 1.7,
//! `jxl` feature, on by default), tiled/stripped, CFA and LinearRaw),
//! Canon CR2 / CR3 (lossless CRX Bayer and version 0x100/0x200 C-RAW), Nikon NEF/NRW (uncompressed, Huffman lossless / lossy compressed), Sony ARW (uncompressed, ARW2, lossless), Fujifilm RAF (uncompressed Bayer
//! and X-Trans, lossless and lossy compressed), Panasonic RW2 / Leica RWL / Panasonic RAW (every raw format: compressed 4 and 6, the prefix-coded strips of 8,
//! packed 2/5/7, the 16-bit words of the oldest bodies), Pentax PEF (uncompressed, Huffman), Olympus ORF (uncompressed: 16-bit words, 12-bit XZ-2 words, 12-bit 16-byte blocks of the E-300/E-330/E-500),
//! Minolta MRW, Canon CRW, Epson ERF, Mamiya MEF, Kodak DCS, and FITS (astrophotography: integer and floating-point
//! monochrome, colour-filter-array and red / green / blue images, [`vendor::fits`]).
//! [`embedded_preview`] covers these containers' JPEG previews. Variants we can't decode yet (compressed ORF, CR3 unverified marker families / C-RAW configurations) return [`RawError::Unsupported`]; each vendor module documents its sources
//! (public specifications, tag-name documentation, black-box analysis of CC0 samples) and gaps. Non-DNG files carry no
//! colour matrix: [`spectral`] has matrices fitted to measured spectral sensitivities for 52 models, and
//! otherwise [`color`] falls back to a documented neutral model. The decoders never panic on malformed input.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod binned;
pub use binned::MAX_BIN_FACTOR;
mod cfa_offsets;
pub mod color;
pub mod darkframe;
pub mod dcp;
pub mod dctjpeg;
pub mod defects;
pub mod demosaic;
mod dng;
pub mod dngdigest;
pub mod dngupdate;
pub mod dngwrite;
pub mod flatfield;
pub mod gaintable;
mod grid_stats;
pub mod highlight;
mod hotpixel;
#[cfg(feature = "jxl")]
mod jxl;
pub mod kelvin_builtin;
pub mod kelvin_presets;
pub mod lens_metadata;
pub mod linear_source;
pub mod ljpeg;
pub(crate) mod llvc;
pub mod merge_provenance;
pub mod opcodes;
pub mod pixel_shift;
mod preview;
pub mod profile;
mod robust;
mod saturation;
pub mod semantic;
pub mod sensor_window;
pub mod software;
pub mod sparse;
pub mod spectral;
mod tiffraw;
mod unpack;
mod vc5;
pub mod vignetting_calibration;
pub mod vignetting_plausibility;

/// Synthetic inputs for other crates' tests.
#[cfg(feature = "testdata")]
pub mod testdata {
    pub use crate::vc5::synthetic_stream as vc5_stream;
}
mod vendor;
mod wb_estimate;

pub use demosaic::{Method, demosaic};
pub use dngwrite::{DngCompression, DngPreview, DngWriteOptions, write_dng, write_dng_anonymous, write_rendered_dng, write_rendered_dng_with};
pub use lcc_color::Mat3;
pub use lcc_geom::Orientation;
pub use lcc_meta::Metadata;
pub use lcc_raster::Rgb32f;
pub use lens_metadata::LensMetadata;
pub use opcodes::{Opcode, OpcodeHeader, OpcodeLists};
pub use preview::{
    PREVIEW_PREFIX, PreviewColorSpace, PreviewRange, bounded_preview, embedded_preview, embedded_preview_color_space, embedded_preview_covering,
    embedded_preview_dynamic_range_optimized, embedded_preview_from_range,
};
pub use semantic::{SemanticMask, semantic_masks};
pub use sensor_window::{SensorWindow, WindowRead, read_sensor_window, sensor_window};
pub use vendor::corrects_in_camera as nikon_corrects_lens;

/// The sensor's clip level on normalised samples (black subtracted, white = 1): a sample at or above it counts as
/// clipped. The one number the preview's look fit (`sensor_clip`), the loupe and export's binned development, the
/// denoiser's clip handling and the merge frames' binned development all use, so a clipped highlight is the same
/// clipped highlight in each. (The preview scales it by a CR3's white extension, as a function of this level.)
/// [`RawImage::develop_binned`] and [`RawImage::develop_binned_masked`] take it as their `clip` argument.
pub const SENSOR_CLIP_LEVEL: f32 = 0.99;

use lcc_color::Xy;
use lcc_tiff::{Tiff, TiffError};
use serde::{Deserialize, Serialize};

/// The cap [`MAX_SAMPLES`] has on a target whose pointers are `pointer_bits` wide (a function of the width so that both
/// arms are testable on any host). On a 32-bit target (the web build) 2^30 samples of `u16` already pass `isize::MAX`
/// bytes (2^31 - 1), where Rust panics with "capacity overflow" instead of returning an allocation error, and a float
/// copy fails above 2^29: 2^27 (134 M, over a 100 MP sensor) keeps every buffer holding that many samples a legal
/// allocation (512 MiB as `f32`), and so the largest buffer a decode builds from a one-sample-per-pixel mosaic's pixel
/// count: three `f32` a pixel (12 bytes: 1.5 GiB). A buffer of four `f32` a pixel at the cap would be 2 GiB, which no
/// decode builds from a count that has not first multiplied the samples in.
pub const fn max_samples_for(pointer_bits: u32) -> usize {
    if pointer_bits >= 64 { 1 << 30 } else { 1 << 27 }
}

/// Upper bound on the samples of a decoded picture (guards allocations driven by header values), counted in samples:
/// a decoder of a one-sample-per-pixel mosaic compares its width × height (which is its sample count), and every
/// decoder whose pixels carry more samples compares the whole product, width × height × samples per pixel
/// ([`checked_samples`] with the planes among its dimensions, the generic TIFF path's `check_image` and
/// `decode_chunk`, FITS planes, NEFX and Coolpix RGB at three). So a 4-sample image is refused at a quarter of the
/// pixels a mosaic may have, and a sample buffer is never more than this many elements. The cap is what bounds the
/// decoders, not a recoverable failure: they build their `u16` sample buffers with plain `vec![0u16; n]` (an over-allocation
/// aborts), and only the develop path (`RawImage::normalized`, the demosaiced picture) allocates fallibly, through
/// `lcc_raster::try_vec` / `Rgb32f::try_new`. So do not raise the cap on the assumption that an allocation failure is
/// survivable. See [`max_samples_for`].
pub const MAX_SAMPLES: usize = max_samples_for(usize::BITS);

/// `dims` multiplied together (width × height × samples …), or a `Limit` error when the product overflows `usize`
/// (a 32-bit `usize` on wasm32 wraps on ordinary 16-bit header dimensions) or passes [`MAX_SAMPLES`].
pub(crate) fn checked_samples(dims: &[usize]) -> Result<usize> {
    dims.iter().try_fold(1usize, |a, &d| a.checked_mul(d)).filter(|&n| n <= MAX_SAMPLES).ok_or(RawError::Limit("image too large"))
}

/// [`checked_samples`] for an image that has to have samples: a product of zero is [`no_samples`], not a picture.
pub(crate) fn checked_nonzero_samples(dims: &[usize]) -> Result<usize> {
    match checked_samples(dims)? {
        0 => Err(no_samples()),
        n => Ok(n),
    }
}

/// The error for an image with no samples (a zero width, height or samples per pixel), worded once.
pub(crate) fn no_samples() -> RawError {
    RawError::Corrupt("image with no samples (a zero width, height or samples per pixel)".into())
}

/// Checked product of input-derived dimensions, in u64 so it cannot wrap
/// on either 32-bit (wasm32) or 64-bit targets. The arguments are u64 too, so callers can feed
/// unchecked products of header values (row bytes, sample counts) without truncating on 32-bit.
///
/// Returns `None` on overflow, zero, or when the product exceeds [`MAX_SAMPLES`].
pub(crate) fn checked_pixel_count(width: u64, height: u64) -> Option<u64> {
    width.checked_mul(height).filter(|&n| n > 0 && n <= MAX_SAMPLES as u64)
}

/// Whether `samples` cannot come out of `bytes` of coded data: more than `bytes * per_byte + free` of them. The one
/// form of every "a header may not claim more samples than its data could hold" bound (ARW6, CRX, SRW, and the
/// generic TIFF path): each codec names its own `per_byte`, a limit far above what its coder reaches on a real
/// picture, and its own `free` allowance for tiny or flat files, and documents why. Saturating, so a hostile count
/// cannot wrap the comparison.
pub(crate) fn implausible_for_bytes(samples: u64, bytes: u64, per_byte: u64, free: u64) -> bool {
    samples > bytes.saturating_mul(per_byte).saturating_add(free)
}

/// [`implausible_for_bytes`] as a `Result`: `Err(err())` (a `Corrupt` the codec words itself) when `samples` cannot
/// come out of `bytes`.
pub(crate) fn check_samples_fit_bytes(samples: u64, bytes: u64, per_byte: u64, free: u64, err: impl FnOnce() -> RawError) -> Result<()> {
    if implausible_for_bytes(samples, bytes, per_byte, free) { Err(err()) } else { Ok(()) }
}

/// [`implausible_for_bytes`] for a coder whose rate is a fraction of a sample a byte: `samples` that cannot come out of
/// `bytes` of data when every sample codes at least `bits_per_sample` bits, i.e. more than `8 * bytes / bits_per_sample`
/// of them (exact: `samples * bits_per_sample > 8 * bytes`, no rounding of the rate, no free allowance). The per-byte
/// form needs a whole number of samples a byte; this one states 8 / 6 (ORF) as it is. Saturating on both sides, so a
/// hostile count cannot wrap the comparison.
pub(crate) fn implausible_for_bits(samples: u64, bytes: u64, bits_per_sample: u64) -> bool {
    samples.saturating_mul(bits_per_sample) > bytes.saturating_mul(8)
}

/// [`implausible_for_bits`] as a `Result`, as [`check_samples_fit_bytes`] is of [`implausible_for_bytes`].
pub(crate) fn check_samples_fit_bits(samples: u64, bytes: u64, bits_per_sample: u64, err: impl FnOnce() -> RawError) -> Result<()> {
    if implausible_for_bits(samples, bytes, bits_per_sample) { Err(err()) } else { Ok(()) }
}

/// Errors from raw decoding.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RawError {
    #[error("not a recognised raw file")]
    NotRaw,
    #[error("unsupported raw variant: {0}")]
    Unsupported(String),
    #[error("corrupt raw data: {0}")]
    Corrupt(String),
    #[error("limit exceeded: {0}")]
    Limit(&'static str),
    /// A DNG cannot be written from a file whose opcode lists were not read whole ([`OpcodeLists::unread`]): the opcodes that
    /// were not read cannot be carried over, so the copy would silently lose them. Carries how many.
    #[error("{}", opcodes::unread_message(*.unread))]
    OpcodesUnread { unread: usize },
    #[error(transparent)]
    Tiff(#[from] TiffError),
}

pub type Result<T> = std::result::Result<T, RawError>;

/// Raw container formats recognised by [`probe`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RawFormat {
    Dng,
    Cr2,
    Cr3,
    Nef,
    Nrw,
    Arw,
    Raf,
    Orf,
    Rw2,
    Pef,
    Srw,
    /// Canon CRW (CIFF heap), the bodies before the CR2 era.
    Crw,
    /// Minolta MRW (`\0MRM` block container, `vendor::mrw`).
    Mrw,
    /// Sigma / Foveon X3F (`FOVb`).
    X3f,
    /// A TIFF-based raw that has no DNG version tag but describes itself the way DNG does (a
    /// full-resolution CFA image with black/white levels, a default crop and `AsShotNeutral`):
    /// Hasselblad 3FR and FFF. Read by `vendor::hasselblad` (the DNG reader plus what Hasselblad adds).
    CfaTiff,
    /// Kodak DCS520C TIFF: a two-component lossless JPEG CFA sub-IFD with a response curve (`vendor::kodak`).
    KodakDcs,
    /// Epson ERF: a CFA sub-IFD of 12-bit samples in 16-byte blocks (`vendor::erf`).
    Erf,
    /// Mamiya MEF: an uncompressed 12-bit packed CFA sub-IFD (`vendor::mef`).
    Mef,
    /// FITS, the format of astrophotography cameras and software: 2880-byte blocks of ASCII cards, then big-endian
    /// samples (`vendor::fits`).
    Fits,
    /// Another TIFF-based raw (3FR, IIQ, ERF, KDC, DCR, MOS, …).
    OtherTiff,
}

impl RawFormat {
    /// Whether [`decode`] supports this container (possibly not every compression inside it).
    pub fn is_supported(self) -> bool {
        matches!(
            self,
            RawFormat::Dng
                | RawFormat::Cr2
                | RawFormat::Cr3
                | RawFormat::Nef
                | RawFormat::Nrw
                | RawFormat::Arw
                | RawFormat::Raf
                | RawFormat::Rw2
                | RawFormat::Pef
                | RawFormat::CfaTiff
                | RawFormat::Srw
                | RawFormat::KodakDcs
                | RawFormat::Mrw
                | RawFormat::Erf
                | RawFormat::Mef
                | RawFormat::Crw
                | RawFormat::Fits
        )
    }
}

pub fn probe(bytes: &[u8]) -> Option<RawFormat> {
    if bytes.len() >= 12 && &bytes[4..12] == b"ftypcrx " {
        return Some(RawFormat::Cr3);
    }
    if bytes.starts_with(b"FUJIFILMCCD-RAW") {
        return Some(RawFormat::Raf);
    }
    if bytes.starts_with(b"IIRO") || bytes.starts_with(b"IIRS") || bytes.starts_with(b"MMOR") {
        return Some(RawFormat::Orf);
    }
    if bytes.starts_with(b"IIU\0") {
        return Some(RawFormat::Rw2);
    }
    if bytes.starts_with(b"\0MRM") {
        return Some(RawFormat::Mrw);
    }
    if bytes.starts_with(b"FOVb") {
        return Some(RawFormat::X3f);
    }
    // a FITS file's first card (even `SIMPLE = F`: the decoder says why it can't be read)
    if lcc_meta::fits::is_fits(bytes) {
        return Some(RawFormat::Fits);
    }
    if bytes.len() >= 14 && bytes.starts_with(b"II") && &bytes[6..14] == b"HEAPCCDR" {
        return Some(RawFormat::Crw);
    }
    if bytes.len() >= 10 && bytes.starts_with(b"II*\0") && &bytes[8..10] == b"CR" {
        return Some(RawFormat::Cr2);
    }
    let (_, _) = Tiff::sniff(bytes)?;
    let opts = lcc_tiff::ParseOptions { max_ifds: 256, ..Default::default() };
    let t = Tiff::parse_with(bytes, &opts).ok()?;
    let ifd0 = t.ifds.first()?;
    if ifd0.contains(lcc_tiff::tags::DNG_VERSION) {
        return Some(RawFormat::Dng);
    }
    let make = t.find(lcc_tiff::tags::MAKE).and_then(|e| e.value.as_str()).unwrap_or_default().to_ascii_uppercase();
    let has_cfa = has_raw_ifd(&t);
    // Pentax's reader takes the layout from the Exif `CFAPattern` when no IFD has a CFA photometric (uncompressed
    // and PackBits PEFs), so for the Pentax family that tag counts as raw evidence too
    let pentax_raw = has_cfa || t.exif().is_some_and(|e| e.contains(vendor::EXIF_CFA_PATTERN));
    // Samsung's raw IFD uses private compressions 32769..=32773 (`vendor::srw`), 32773 being PackBits elsewhere
    let samsung_raw = has_cfa || t.all_ifds().iter().any(|i| i.u16(lcc_tiff::tags::COMPRESSION).is_some_and(|c| (32769..=32773).contains(&c)));
    // Sony raws without a CFA IFD (#702): SRF (DSC-F828), whose IFD0 looks like RGB but holds 14-bit samples (12 or
    // 14 count: raw sensor depths; the raw is in Sony's SRF blocks), and the DSLR-A100, whose IFD0 is an old-style
    // JPEG thumbnail (compression 6, which today's TIFF writers don't produce) and whose `SubIFDs` tag addresses its
    // raw data. A camera-authored or exported TIFF has 8- or 16-bit samples, and its SubIFDs hold ordinary images
    let model = t.find(lcc_tiff::tags::MODEL).and_then(|e| e.value.as_str()).unwrap_or_default().trim().to_ascii_uppercase();
    let sony_raw = has_cfa
        || ifd0.u64s(lcc_tiff::tags::BITS_PER_SAMPLE).is_some_and(|b| b.iter().any(|v| matches!(v, 12 | 14)))
        || (model == "DSLR-A100" && ifd0.u16(lcc_tiff::tags::COMPRESSION) == Some(6) && ifd0.contains(lcc_tiff::tags::SUB_IFDS));
    if make.starts_with("CANON") && t.ifds.len() >= 4 && t.ifds[3].u16(lcc_tiff::tags::COMPRESSION) == Some(6) {
        return Some(RawFormat::Cr2);
    }
    if make.starts_with("NIKON") && has_cfa {
        return Some(if t.all_ifds().len() > 1 { RawFormat::Nef } else { RawFormat::Nrw });
    }
    // Hasselblad's Sony-built bodies (the Lunar is a NEX-7 inside) write a Sony ARW under their own Make. Sony's
    // raw coding gives them away: compression 32767 or the raw IFD's tone-curve tag 0x7010, which no 3FR / FFF has
    let sony_coded = || t.all_ifds().iter().any(|i| i.u16(lcc_tiff::tags::COMPRESSION) == Some(32767) || i.contains(0x7010));
    if (make.starts_with("SONY") && sony_raw) || (make.starts_with("HASSELBLAD") && sony_coded()) {
        return Some(RawFormat::Arw);
    }
    if (make.starts_with("PENTAX") || make.starts_with("RICOH")) && pentax_raw {
        return Some(RawFormat::Pef);
    }
    // a Samsung-branded body built on a Pentax design writes a Pentax-style maker note (the note's own magic)
    if make.starts_with("SAMSUNG") && pentax_raw && has_pentax_maker_note(&t, bytes) {
        return Some(RawFormat::Pef);
    }
    if make.starts_with("SAMSUNG") && samsung_raw {
        return Some(RawFormat::Srw);
    }
    if vendor::erf::raw_ifd(&t, bytes.len()).is_some() {
        return Some(RawFormat::Erf);
    }
    if vendor::mef::raw_ifd(&t, bytes.len()).is_some() {
        return Some(RawFormat::Mef);
    }
    if vendor::kodak::raw_ifd(&t, bytes).is_some() {
        return Some(RawFormat::KodakDcs);
    }
    if dng::is_plain_cfa_tiff(&t, bytes) {
        return Some(RawFormat::CfaTiff);
    }
    if has_cfa || thumbnail_shell(&t, bytes.len()).is_some() || is_preview_container(ifd0) || is_leaf_mosaic(ifd0) {
        return Some(RawFormat::OtherTiff);
    }
    None
}

/// Leaf's private data block in IFD0, tag `0x8606` (`LeafData` in the ExifTool EXIF tag-name documentation, which
/// says the Leaf tags "are found in .MOS images from Leaf digital camera backs").
const LEAF_DATA: u16 = 0x8606;

/// An uncompressed Leaf MOS: IFD0 is the 16-bit mosaic itself (compression 1, BlackIsZero, one sample per pixel),
/// with no Make tag and no CFA photometric, so only Leaf's data block marks it as a raw (issue #1275). A rendered
/// RGB image that kept the block stays an ordinary image.
fn is_leaf_mosaic(ifd0: &lcc_tiff::Ifd) -> bool {
    ifd0.contains(LEAF_DATA) && ifd0.u16(lcc_tiff::tags::SAMPLES_PER_PIXEL).unwrap_or(1) == 1
}

/// Whether the Exif maker note starts with the signature of the Pentax layouts (`AOC\0` or `PENTAX \0`).
fn has_pentax_maker_note(t: &Tiff, bytes: &[u8]) -> bool {
    let Some(e) = t.exif().and_then(|e| e.get(lcc_tiff::tags::MAKER_NOTE)) else { return false };
    bytes.get(e.offset as usize..).is_some_and(|n| n.starts_with(b"AOC\0") || n.starts_with(b"PENTAX \0"))
}

/// Whether some IFD is marked as raw: CFA photometric, or a raw-only compression value (99 is not a
/// registered TIFF compression; Leaf MOS files use it for their tiled 16-bit lossless-JPEG raw),
/// or vendor-specific raw tags (Sony tone curve, CFA pattern, or Pentax compression 65535).
fn has_raw_ifd(t: &Tiff) -> bool {
    t.all_ifds().iter().any(|i| {
        i.u16(lcc_tiff::tags::PHOTOMETRIC) == Some(lcc_tiff::tags::photometric::CFA)
            || i.u16(lcc_tiff::tags::COMPRESSION).is_some_and(|c| matches!(c, 34713 | 32767 | 32769 | 32770 | 99 | 65535))
            || i.contains(0x7010)
            || i.contains(lcc_tiff::tags::CFA_PATTERN_EP)
            || i.contains(lcc_tiff::tags::CFA_REPEAT_PATTERN_DIM)
    })
}

/// IFD0 that is not an image at all: no `ImageWidth` / `ImageLength`, but a JPEG preview pointer or
/// `SubIFDs` (the layout of Kodak KDC files, whose pictures sit in private tags). A plain TIFF reader
/// rejects such a file as malformed even though it carries a preview.
fn is_preview_container(ifd0: &lcc_tiff::Ifd) -> bool {
    use lcc_tiff::tags::{IMAGE_LENGTH, IMAGE_WIDTH, JPEG_INTERCHANGE_FORMAT, SUB_IFDS};
    !ifd0.contains(IMAGE_WIDTH) && !ifd0.contains(IMAGE_LENGTH) && (ifd0.contains(JPEG_INTERCHANGE_FORMAT) || ifd0.contains(SUB_IFDS))
}

/// A TIFF whose first image is only a reduced copy of a picture stored somewhere else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ThumbnailShell {
    /// Size of the first image (IFD0).
    pub thumb: (u32, u32),
    /// Size of the picture it stands in for.
    pub full: (u32, u32),
}

/// Some raw files are a TIFF "shell" around a private block: IFD0 holds a small RGB preview and nothing
/// in the TIFF structure marks the real image as raw (no CFA photometric, no raw compression). The
/// structure still gives them away, with a generic rule that names no maker or model: the file
/// declares a picture at least 4x larger than IFD0 in both directions, and either
/// - a `SubIFDs` child of IFD0 is that bigger image (an 8-bit grey mosaic in one such file), or
/// - the Exif `PixelXDimension` / `PixelYDimension` say so *and* the file holds enough bytes outside
///   every IFD's strips and tiles to carry that many pixels at one bit each (a downsized copy that kept
///   its old Exif size has no such block).
///
/// A multi-page TIFF is not caught (its pages are the IFD chain, not `SubIFDs`), nor a pyramid whose
/// IFD0 is the full image.
fn thumbnail_shell(t: &Tiff, len: usize) -> Option<ThumbnailShell> {
    use lcc_tiff::tags::{IMAGE_LENGTH, IMAGE_WIDTH, PIXEL_X_DIMENSION, PIXEL_Y_DIMENSION};
    let ifd0 = t.ifds.first()?;
    let (w0, h0) = (ifd0.u32(IMAGE_WIDTH)?, ifd0.u32(IMAGE_LENGTH)?);
    if w0 == 0 || h0 == 0 {
        return None;
    }
    let much_bigger = |(w, h): (u32, u32)| u64::from(w) >= 4 * u64::from(w0) && u64::from(h) >= 4 * u64::from(h0);
    let shell = |full| Some(ThumbnailShell { thumb: (w0, h0), full });
    let mut best: Option<(u32, u32)> = None;
    for s in &ifd0.sub_ifds {
        if s.image().is_ok()
            && let (Some(w), Some(h)) = (s.u32(IMAGE_WIDTH), s.u32(IMAGE_LENGTH))
            && much_bigger((w, h))
            && best.is_none_or(|(bw, bh)| u64::from(w) * u64::from(h) > u64::from(bw) * u64::from(bh))
        {
            best = Some((w, h));
        }
    }
    if let Some(full) = best {
        return shell(full);
    }
    let exif = t.exif()?;
    let full = (exif.u32(PIXEL_X_DIMENSION)?, exif.u32(PIXEL_Y_DIMENSION)?);
    if !much_bigger(full) {
        return None;
    }
    // bytes covered by image data (strips and tiles shared between IFDs, e.g. IFD0 and its thumbnail, count once)
    let mut seen = std::collections::BTreeMap::new();
    for ifd in t.all_ifds() {
        if let Ok(info) = ifd.image() {
            for c in info.chunks(len as u64) {
                seen.insert(c.offset, c.len);
            }
        }
    }
    let covered = seen.values().fold(0u64, |a, &l| a.saturating_add(l));
    let spare = (len as u64).saturating_sub(covered);
    (spare.saturating_mul(8) >= u64::from(full.0) * u64::from(full.1)).then_some(())?;
    shell(full)
}

/// Why [`decode`] gives up on a file [`probe`] called [`RawFormat::OtherTiff`].
fn other_tiff_reason(bytes: &[u8]) -> String {
    let t = Tiff::parse_with(bytes, &lcc_tiff::ParseOptions { max_ifds: 256, ..Default::default() }).ok();
    // a DNG-style CFA IFD whose lossless JPEG the lossless decoder rejects: say why
    if let Some(t) = &t
        && let Some(info) = dng::raw_ifd(t).and_then(|i| i.image().ok())
        && info.compression == lcc_tiff::tags::compression::JPEG
        && let Some(src) = info.chunks(bytes.len() as u64).first().and_then(|c| lcc_tiff::image::chunk_bytes(bytes, c))
        && let Err(e) = tiffraw::check_jpeg_frame(src)
    {
        return format!("raw image coded as lossless JPEG that is not decoded yet ({e})");
    }
    match t.as_ref().filter(|t| !has_raw_ifd(t)).and_then(|t| thumbnail_shell(t, bytes.len())) {
        Some(s) => format!(
            "{}x{} raw image in a private block, not decoded yet (the file's first image is a {}x{} reduced copy)",
            s.full.0, s.full.1, s.thumb.0, s.thumb.1
        ),
        None => "OtherTiff files are not decoded yet".to_string(),
    }
}

pub fn decode(bytes: &[u8]) -> Result<RawImage> {
    decode_with(bytes, Mode::Full)
}

/// [`decode`] as processes V1 to V14 read a file: a Sony "12-bit uncompressed" ARW takes its black and white levels
/// from its brightest sample (upstream #3429 reads them from the word layout, process V17), so a photo edited under
/// those processes keeps its pixels. Every other file decodes as [`decode`] does.
pub fn decode_v8_levels(bytes: &[u8]) -> Result<RawImage> {
    match probe(bytes).ok_or(RawError::NotRaw)? {
        RawFormat::Arw => vendor::arw::decode_levels(bytes, Mode::Full, true),
        _ => decode(bytes),
    }
}

/// [`decode`] with the samples exactly as stored: a DNG (or CFA TIFF) is not given the saturation lift that [`decode`] applies
/// ([`RawImage::lift_clipped_samples`], which raises a colour piled up below the stated white to the white). For checking
/// what a writer stored against the samples it was given (Convert to DNG compares them): `decode` of a file written from a raw
/// with an early-clipping channel is not that raw, by design.
pub fn decode_unlifted(bytes: &[u8]) -> Result<RawImage> {
    decode_with_lift(bytes, Mode::Full, false)
}

/// [`decode`] at a smaller size, for a picture whose default crop needs a long edge of only `min_long` px: a DNG
/// that keeps reduced-resolution copies of its LinearRaw image (Lightroom's HDR and panorama merges keep 256 to 2048
/// px ones) decodes the smallest that covers it. The image has the full one's levels, colour and metadata; its
/// active area and crop are scaled to its size. `Ok(None)` when the file keeps no such copy: decode it whole.
///
/// A Canon C-RAW CR3 (wavelet coded) decodes only the coarsest wavelet levels that cover `min_long`: a 1/4-size
/// mosaic from 1/16 of its samples for a thumbnail, a 1/2-size one for a picture up to about 2000 px
/// (`vendor::cr3::decode_reduced`). Its colour and levels are the full decode's; lossless CR3s decode whole.
pub fn decode_reduced(bytes: &[u8], min_long: usize) -> Result<Option<RawImage>> {
    match probe(bytes) {
        Some(RawFormat::Dng) => Ok(dng::decode_reduced(bytes, min_long)?.map(lift_clipped)),
        Some(RawFormat::Cr3) => vendor::cr3::decode_reduced(bytes, min_long),
        _ => Ok(None),
    }
}

/// Whether [`decode_reduced`] decodes this file at a reduced size for `min_long` px, from its headers alone: a
/// C-RAW CR3 with a wavelet level to skip. DNGs with reduced copies, lossless CR3s and other formats answer `false`.
pub fn reduces_for(bytes: &[u8], min_long: usize) -> bool {
    probe(bytes) == Some(RawFormat::Cr3) && vendor::cr3::reduces_for(bytes, min_long)
}

/// Everything [`decode`] learns about a raw file except its samples: geometry, orientation, CFA,
/// colour data, as-shot white balance, opcode lists (embedded lens corrections), metadata — read
/// from the headers without decompressing the pixel data, for imports. Equal to
/// [`RawImage::info`] of the decoded image. Black and white levels are not included (some formats
/// measure them from the samples).
///
/// A few vendor formats derive part of this from the samples themselves (Nikon NEF: optically
/// masked trailing columns; Olympus ORF: the bit depth of 16-bit files, and the CFA phase of files
/// without an Exif `CFAPattern`; Pentax PEF without crop tags: dark borders; compressed Samsung SRW: the CFA
/// phase and bit depth). Those read the samples they need and drop them: ORF and PEF unpack their uncompressed
/// data, compressed SRW decodes its strip; NEF reads only the first 128 rows (`vendor::nef::MASK_ROWS`), which both the probe and the full decode judge the masked
/// columns from, so a compressed NEF probes in a few milliseconds instead of decoding its whole
/// Huffman stream (issue #708).
///
/// One exception to "equal to [`RawImage::info`]": a Nikon High Efficiency NEF (HE / HE★). Its wavelet codestream only
/// decodes whole, so the probe reads the headers and no samples, and reports the stored width; the full decode
/// trims any optically masked trailing columns. For an HE file that has such columns the probe's `active_area`,
/// `crop`, lens-correction opcodes and `developed_size()` are the stored frame's and the decode's are narrower; a file
/// without masked columns (the usual case) agrees (`vendor::nef::stored_active_width`).
pub fn probe_info(bytes: &[u8]) -> Result<RawInfo> {
    decode_with(bytes, Mode::Header).map(RawImage::into_info)
}

/// How much of a file a decoder reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Headers and samples.
    Full,
    /// Headers only: the returned image has no samples, and black/white levels measured from
    /// the samples are placeholders. Only [`RawImage::into_info`] may look at it.
    Header,
}

fn decode_with(bytes: &[u8], mode: Mode) -> Result<RawImage> {
    decode_with_lift(bytes, mode, true)
}

/// [`decode_with`]; `lift` says whether the DNG and CFA TIFF readers apply [`lift_clipped`] (the vendor decoders never do).
fn decode_with_lift(bytes: &[u8], mode: Mode, lift: bool) -> Result<RawImage> {
    let lift_clipped = |r: RawImage| if lift { lift_clipped(r) } else { r };
    match probe(bytes).ok_or(RawError::NotRaw)? {
        RawFormat::Dng => dng::decode(bytes, mode).map(lift_clipped),
        RawFormat::Cr2 => vendor::cr2::decode(bytes, mode),
        RawFormat::Cr3 => vendor::cr3::decode(bytes, mode),
        RawFormat::Nef | RawFormat::Nrw => vendor::nef::decode(bytes, mode),
        RawFormat::Arw => vendor::arw::decode(bytes, mode),
        RawFormat::Raf => vendor::raf::decode(bytes, mode),
        RawFormat::Rw2 => vendor::rw2::decode(bytes, mode),
        RawFormat::Pef => vendor::pef::decode(bytes, mode),
        RawFormat::Orf => vendor::orf::decode(bytes, mode),
        RawFormat::CfaTiff => vendor::hasselblad::decode(bytes, mode).map(lift_clipped),
        RawFormat::Srw => vendor::srw::decode(bytes, mode),
        RawFormat::KodakDcs => vendor::kodak::decode(bytes, mode),
        RawFormat::Mrw => vendor::mrw::decode(bytes, mode),
        RawFormat::Erf => vendor::erf::decode(bytes, mode),
        RawFormat::Mef => vendor::mef::decode(bytes, mode),
        RawFormat::Fits => vendor::fits::decode(bytes, mode),
        RawFormat::Crw => vendor::crw::decode(bytes, mode),
        RawFormat::OtherTiff => Err(RawError::Unsupported(other_tiff_reason(bytes))),
        other => Err(RawError::Unsupported(format!("{other:?} files are not decoded yet"))),
    }
}

/// DNG writers state a white level the sensor may never reach; samples stuck at the real saturation point are
/// raised to the white level so they count as clipped (see [`RawImage::lift_clipped_samples`]).
fn lift_clipped(mut r: RawImage) -> RawImage {
    r.lift_clipped_samples();
    r
}

/// A raw file's description without its samples (see [`probe_info`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RawInfo {
    pub format: RawFormat,
    /// Full sensor data dimensions (including masked borders).
    pub width: usize,
    pub height: usize,
    pub cpp: usize,
    pub cfa: Option<Cfa>,
    pub bits: u32,
    pub active_area: Rect,
    /// Default crop relative to the active area.
    pub crop: Rect,
    pub orientation: Orientation,
    pub color: ColorData,
    pub wb_multipliers: Option<[f32; 3]>,
    pub opcodes: OpcodeLists,
    pub metadata: Metadata,
    /// Lens-correction tables the file records, decoded but not necessarily applied (see [`crate::lens_metadata`]).
    #[serde(default)]
    pub lens_metadata: LensMetadata,
    /// See [`RawImage::pixel_aspect`].
    #[serde(default = "square_pixels")]
    pub pixel_aspect: f32,
}

fn square_pixels() -> f32 {
    1.0
}

/// Smallest pixel height-over-width ratio that counts as a tall pixel ([`tall_pixel_ratio`]), inclusive.
pub(crate) const TALL_PIXEL_MIN: f64 = 1.5;
/// Largest ratio that counts as a tall pixel, inclusive.
pub(crate) const TALL_PIXEL_MAX: f64 = 4.0;

/// The one definition of a "tall pixel": a pixel height over width from [`TALL_PIXEL_MIN`] to [`TALL_PIXEL_MAX`], both
/// ends included (a frame squashed 3:1 or 2:1, as the D1X and D1H write). `Some(ratio)` unchanged inside the range, `None`
/// outside it (square or wide pixels, a ratio too large to be a camera's, NaN): the rest is rounding or a stray tag.
/// The NEF reader ([`vendor::nef`]) takes its ratio from resolution tags and a measured frame shape, both estimates of
/// a whole number, so it rounds the result; the DNG reader takes `DefaultScale`, which states the ratio exactly, and
/// keeps it as is.
pub(crate) fn tall_pixel_ratio(ratio: f64) -> Option<f64> {
    (TALL_PIXEL_MIN..=TALL_PIXEL_MAX).contains(&ratio).then_some(ratio)
}

/// Whether a pixel height over width of `aspect` is square for the purposes of the stretch: within 1 % of 1, the edge itself
/// not square (as `f32` computes it: `1.0099` is square, `1.0101` and `0.9899` are not). What [`stretched_height`] (and so the
/// developed size) does with the aspect. The DNG writer does not use it: it writes `DefaultScale` only for what the reader
/// keeps, a [`tall_pixel_ratio`].
pub(crate) fn is_square_pixel(aspect: f32) -> bool {
    (aspect - 1.0).abs() < 0.01
}

/// Rows of a picture `height` rows tall once its pixels (taller than wide by `aspect`) are made square.
pub fn stretched_height(height: usize, aspect: f32) -> usize {
    if is_square_pixel(aspect) { height } else { ((height as f32 * aspect).round() as usize).max(1) }
}

/// Size of the developed image before orientation, from a default `crop`, the `active_area` and the pixel aspect: the crop
/// (clipped to the area), else the whole area when the crop is a pixel or less on either side ([`Rect::default_crop`], as
/// [`RawImage::develop`] keeps it), with the rows stretched for non-square pixels. The one rule [`RawInfo::developed_size`] and the readers that put the developed size in their metadata
/// ([`RawImage::metadata`]'s `width`/`height`) share.
pub(crate) fn developed_size_of(crop: Rect, active_area: Rect, pixel_aspect: f32) -> (usize, usize) {
    let c = crop.default_crop(active_area.width, active_area.height, 1);
    (c.width, stretched_height(c.height, pixel_aspect))
}

impl RawInfo {
    /// Size of the developed image before orientation: the default crop, else the active area, with the rows
    /// stretched for non-square pixels.
    pub fn developed_size(&self) -> (usize, usize) {
        developed_size_of(self.crop, self.active_area, self.pixel_aspect)
    }

    /// The part of the active area (at the origin: `width × height` of it) that a develop keeps: the default crop, or all
    /// of it when there is none ([`Rect::default_crop`], the rule of [`RawImage::develop_crop`]).
    pub fn default_crop(&self) -> Rect {
        self.crop.default_crop(self.active_area.width, self.active_area.height, 1)
    }
}

/// Sensor samples.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum RawData {
    U16(Vec<u16>),
    /// Floating-point DNGs (already linear, typically white = 1.0).
    F32(Vec<f32>),
}

impl RawData {
    pub fn len(&self) -> usize {
        match self {
            RawData::U16(v) => v.len(),
            RawData::F32(v) => v.len(),
        }
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// The value `OpcodeList1` treats as 1.0 on this data ([`opcodes::apply_list`]'s `scale`): 65535 for integer samples
    /// ([`opcodes::LIST1_INTEGER_SCALE`], whatever their bit depth: a 12-bit sample is held at its stored count, not
    /// rescaled to 16 bits) and 1 for float samples, which are already 0 to 1. The one place `normalized` asks.
    pub fn opcode_scale(&self) -> f32 {
        match self {
            RawData::U16(_) => opcodes::LIST1_INTEGER_SCALE,
            RawData::F32(_) => 1.0,
        }
    }
    #[inline]
    pub fn get(&self, i: usize) -> f32 {
        match self {
            RawData::U16(v) => v[i] as f32,
            RawData::F32(v) => v[i],
        }
    }
}

/// Colour filter array pattern. Colour indices: 0 = red, 1 = green, 2 = blue.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Cfa {
    pub width: usize,
    pub height: usize,
    /// `width × height` colour indices, row-major, anchored at image pixel (0, 0).
    pub pattern: Vec<u8>,
}

impl Cfa {
    /// A 2×2 Bayer pattern from a string such as `"RGGB"`.
    pub fn bayer(s: &str) -> Option<Cfa> {
        let p: Vec<u8> = s
            .chars()
            .map(|c| {
                Some(match c {
                    'R' => 0,
                    'G' => 1,
                    'B' => 2,
                    _ => return None,
                })
            })
            .collect::<Option<_>>()?;
        (p.len() == 4).then_some(Cfa { width: 2, height: 2, pattern: p })
    }
    /// A 2×2 Bayer layout named in code (`"RGGB"`, `"BGGR"`, `"GRBG"`, `"GBRG"`). Only for literal
    /// names (tested below); anything else falls back to RGGB instead of failing.
    pub(crate) fn bayer_static(s: &'static str) -> Cfa {
        Cfa::bayer(s).unwrap_or(Cfa { width: 2, height: 2, pattern: vec![0, 1, 1, 2] })
    }
    /// The Fujifilm X-Trans 6×6 layout (as commonly documented), anchored at (0, 0).
    pub fn xtrans() -> Cfa {
        let rows = ["GGRGGB", "GGBGGR", "BRGRBG", "GGBGGR", "GGRGGB", "RBGBRG"];
        let pattern = rows
            .iter()
            .flat_map(|r| {
                r.chars().map(|c| match c {
                    'R' => 0,
                    'G' => 1,
                    _ => 2,
                })
            })
            .collect();
        Cfa { width: 6, height: 6, pattern }
    }
    #[inline]
    pub fn color_at(&self, x: usize, y: usize) -> u8 {
        self.pattern[(y % self.height) * self.width + (x % self.width)]
    }
    /// The colour at a position that may lie left of or above the pattern's anchor (negative coordinates), or any
    /// distance outside it: the pattern repeats in every direction, so the answer is the one at the coordinates'
    /// Euclidean remainders. Equal to [`Cfa::color_at`] wherever that is defined. Callers that look at neighbours of
    /// a photosite use this instead of padding the coordinates by a few periods before casting to `usize`, a pad that is
    /// right only while the neighbourhood stays smaller than it. Like `color_at` it needs a valid pattern (non-empty,
    /// `width × height` entries), which every decoded raw has.
    #[inline]
    pub fn color_at_signed(&self, x: isize, y: isize) -> u8 {
        let (w, h) = (self.width as isize, self.height as isize);
        self.color_at(x.rem_euclid(w) as usize, y.rem_euclid(h) as usize)
    }
    /// The same pattern anchored at `(dx, dy)` of the current anchor (e.g. after cropping to an active area).
    pub fn shifted(&self, dx: usize, dy: usize) -> Cfa {
        let pattern = (0..self.height).flat_map(|y| (0..self.width).map(move |x| (x, y))).map(|(x, y)| self.color_at(x + dx, y + dy)).collect();
        Cfa { width: self.width, height: self.height, pattern }
    }
    /// A Bayer mosaic: a 2×2 cell of one red, one blue and two greens, the greens on a diagonal (a checkerboard,
    /// which every Bayer demosaic reads). A 2×2 cell with its greens in one row or column (`RGBG`, `RBGG`, ...) is
    /// not Bayer: it is a stripe pattern, demosaiced like any other non-Bayer one.
    pub fn is_bayer(&self) -> bool {
        if self.width != 2 || self.height != 2 {
            return false;
        }
        let mut c = [0; 3];
        for &p in &self.pattern {
            if p > 2 {
                return false;
            }
            c[p as usize] += 1;
        }
        let green = |i: usize| self.pattern.get(i) == Some(&1);
        c == [1, 2, 1] && ((green(0) && green(3)) || (green(1) && green(2)))
    }
    /// Pattern name like `"RGGB"` for 2×2 patterns.
    pub fn name(&self) -> String {
        self.pattern.iter().map(|&c| ['R', 'G', 'B', '?'][c.min(3) as usize]).collect()
    }
    fn valid(&self) -> bool {
        self.width > 0 && self.height > 0 && self.width <= 16 && self.height <= 16 && self.pattern.len() == self.width * self.height
    }
}

/// The fewest pixels a default crop may have in a direction and still be one ([`Rect::default_crop`]).
pub const MIN_CROP_SIDE: usize = 2;

/// Integer rectangle (pixels).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Rect {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

impl Rect {
    pub fn new(x: usize, y: usize, width: usize, height: usize) -> Rect {
        Rect { x, y, width, height }
    }
    /// Clip to a `w × h` area.
    pub fn clipped(self, w: usize, h: usize) -> Rect {
        let x = self.x.min(w);
        let y = self.y.min(h);
        Rect { x, y, width: self.width.min(w - x), height: self.height.min(h - y) }
    }

    /// The one rule for "the default crop within a `w × h` area (a raw's active area), or the whole area when there is
    /// none": this rectangle clipped to the area, and the whole area when the clipped one is under [`MIN_CROP_SIDE`] (2)
    /// pixels wide or high, or under `block` when the develop bins blocks. Everything that needs the picture a raw
    /// develops reads it through here ([`RawImage::develop_crop`], [`RawInfo::default_crop`], the developed size, the
    /// binned develop's frame, the engine's lens frame and sensor placement, the merges' crop), so they cannot disagree
    /// at the margin.
    ///
    /// A crop one pixel wide or high is no crop: it is not a picture a lens frame, a block or a warp can be placed in
    /// (the same floor as [`OpticalFrame::within`](crate::opcodes::OpticalFrame::within) and [`RawImage::can_bin`]), and
    /// the whole area is the better answer to a stray tag. (Before this one rule `RawImage::develop` kept a 1-pixel
    /// crop while `developed_size` and the bin factors took the whole area, and the lens and the placement took the
    /// crop.) `block` is 1 for a full-size develop and the block size `k` for one that bins `k × k` blocks: a crop that does
    /// not hold one block is not binned, the whole area is. A caller that only has the block size to *predict* what a
    /// binned develop gives (the bin factors) passes the same `k`.
    pub fn default_crop(self, w: usize, h: usize, block: usize) -> Rect {
        let c = self.clipped(w, h);
        let min = block.max(MIN_CROP_SIDE);
        if c.width < min || c.height < min { Rect::new(0, 0, w, h) } else { c }
    }
}

/// Black level model (DNG `BlackLevelRepeatDim`, `BlackLevel`, `BlackLevelDeltaH/V`). The repeat pattern and
/// the deltas are anchored at the active area's top-left corner.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BlackLevel {
    pub repeat_rows: usize,
    pub repeat_cols: usize,
    /// `repeat_rows × repeat_cols × cpp` values.
    pub values: Vec<f32>,
    /// Per active-area column.
    pub delta_h: Vec<f32>,
    /// Per active-area row.
    pub delta_v: Vec<f32>,
}

impl Default for BlackLevel {
    fn default() -> Self {
        BlackLevel { repeat_rows: 1, repeat_cols: 1, values: vec![0.0], delta_h: vec![], delta_v: vec![] }
    }
}

/// How one sample site is normalised: black-subtract, then scale so the site's own white level is 1.0. The one rule of
/// [`RawImage::normalized`], the three-sample develop and the binned develop (`binned.rs`), so a block mean and a
/// full-size pixel of the same samples agree and cannot drift apart. The range is taken against the site's own black
/// (not the mean of the sites'), so a clipped site reads exactly 1.0 even when black differs per colour site: a
/// multiplication by `1 / range` alone is not exact (for about one range in seven `range × (1 / range)` rounds to
/// just under 1), so a sample at the white level is mapped to 1.0 itself. A NaN or infinite result (a float DNG's
/// sample, or a black level a file got wrong) reads as black, so the demosaic and every stage after it see numbers.
/// Nothing branches per sample: each `if` below is a select.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SiteNorm {
    black: f32,
    /// `white - black` when positive, else NaN (nothing equals it: a site without a range has no sample "at white").
    range: f32,
    /// `1 / range`, or 1 without a range.
    scale: f32,
}

impl SiteNorm {
    #[inline(always)]
    pub(crate) fn new(white: f32, black: f32) -> SiteNorm {
        let range = white - black;
        if range > 0.0 { SiteNorm { black, range, scale: 1.0 / range } } else { SiteNorm { black, range: f32::NAN, scale: 1.0 } }
    }

    /// The normalised value of raw sample `v` (1.0 at the white level, 0.0 for a non-finite result).
    #[inline(always)]
    pub(crate) fn apply(self, v: f32) -> f32 {
        let n = self.scaled(v);
        if n.is_finite() { n } else { 0.0 }
    }

    /// [`SiteNorm::apply`] without the guard on the result: 1.0 at the white level, a non-finite value stays one. For the
    /// defect detectors, which judge an overflowing sample as such (`defects::View::judge` refuses a non-finite excess)
    /// rather than reading it as black.
    #[inline(always)]
    pub(crate) fn scaled(self, v: f32) -> f32 {
        let d = v - self.black;
        if d == self.range { 1.0 } else { d * self.scale }
    }

    /// The raw sample a normalised value `n` stands for at this site: the inverse of [`SiteNorm::scaled`] (up to rounding).
    #[inline(always)]
    pub(crate) fn raw_of(self, n: f32) -> f32 {
        n / self.scale + self.black
    }
}

impl BlackLevel {
    pub fn uniform(v: f32) -> BlackLevel {
        BlackLevel { values: vec![v], ..Default::default() }
    }
    /// Black level at active-area coordinates (x, y) for sample `s` of `cpp`.
    #[inline]
    pub fn at(&self, x: usize, y: usize, s: usize, cpp: usize) -> f32 {
        let (r, c) = (self.repeat_rows.max(1), self.repeat_cols.max(1));
        let idx = ((y % r) * c + (x % c)) * cpp + s;
        let base = self.values.get(idx).or_else(|| self.values.first()).copied().unwrap_or(0.0);
        base + self.delta_h.get(x).copied().unwrap_or(0.0) + self.delta_v.get(y).copied().unwrap_or(0.0)
    }
    /// Whether `values` fit the declared repeat pattern of `cpp`-sample pixels: none (reads as 0), one (a level for
    /// every site, which [`BlackLevel::at`] falls back to), or `repeat_rows × repeat_cols × cpp`. Any other count
    /// would be read with some sites at the first value and the rest at a neighbour's, silently.
    pub fn fits(&self, cpp: usize) -> bool {
        let full = self.repeat_rows.checked_mul(self.repeat_cols).and_then(|n| n.checked_mul(cpp));
        self.values.len() <= 1 || full == Some(self.values.len())
    }
    /// Mean of the repeat-pattern values (for display / heuristics).
    pub fn mean(&self) -> f32 {
        if self.values.is_empty() { 0.0 } else { self.values.iter().sum::<f32>() / self.values.len() as f32 }
    }
}

/// DNG colour tags (DNG 1.7 chapter 6). Matrices are 3×3 (three-colour cameras).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ColorData {
    /// `CalibrationIlluminant1/2` (Exif LightSource codes; 0 = unknown).
    pub illuminant: [u16; 2],
    /// `ColorMatrix1/2`: XYZ → reference camera.
    pub color_matrix: [Option<Mat3>; 2],
    /// `ForwardMatrix1/2`: white-balanced camera → XYZ D50.
    pub forward_matrix: [Option<Mat3>; 2],
    /// `CameraCalibration1/2`.
    pub camera_calibration: [Option<Mat3>; 2],
    pub analog_balance: Option<[f64; 3]>,
    pub as_shot_neutral: Option<[f64; 3]>,
    pub as_shot_white_xy: Option<Xy>,
    /// EV to add for a "normal" rendering (`BaselineExposure` + `BaselineExposureOffset`).
    pub baseline_exposure: f64,
    /// The part of `baseline_exposure` that comes from raising the white level above the one the file states
    /// ([`RawImage::extend_white_to_saturation`], CR3): normalised samples at `2^-white_extension_ev` and up are what
    /// the file calls clipped. 0 otherwise. Not a DNG tag.
    #[serde(default)]
    pub white_extension_ev: f64,
    /// On a camera profile only (a calibration's [`dcp::Dcp`]): EV a raw without colour tags of its own (CR2, NEF,
    /// ARW…) gets as its `BaselineExposure`, which a converted DNG of the same camera carries in the file
    /// ([`dcp::Dcp::apply`], issue #1485). 0 on a decoded file. Not a DNG or DCP tag.
    #[serde(default)]
    pub raw_baseline_exposure: f64,
    /// On a camera profile only: the EV a converted DNG (a file with colour tags of its own) gets in place of its own
    /// `BaselineExposure`. `Some(0.0)` on a calibration fitted on raws alone, whose tone curve already holds the
    /// camera's baseline, so the DNG's own would count it twice ([`dcp::Dcp::apply`], issue #1485). `None`: the
    /// file's own stands. Not a DNG tag.
    #[serde(default)]
    pub dng_baseline_exposure: Option<f64>,
    /// `BaselineSharpness`: sharpening relative to a reference camera (`None`: the DNG default,
    /// 1). Read and written back by DNG export; rendering doesn't use it yet.
    #[serde(default)]
    pub baseline_sharpness: Option<f64>,
    /// The file's own camera-profile look (`ProfileHueSatMap*`, `ProfileLookTable*`,
    /// `ProfileToneCurve`), applied by [`color`]'s users at render time, and its
    /// `ProfileGainTableMap*`, kept (a DNG export writes it back) and rendered only when a photo's
    /// "Camera local tone mapping" option asks for it (`lcc_pipeline::local_tone`).
    #[serde(default)]
    pub profile: profile::ProfileLook,
    /// The camera's white-balance presets at stated temperatures (Sony ARW, Canon CR2), which give a raw without colour
    /// matrices a Kelvin scale ([`kelvin_presets`]). Not a DNG tag: nothing else reads it.
    #[serde(default)]
    pub kelvin_presets: Option<kelvin_presets::KelvinPresets>,
    /// The camera's as-shot white-balance multipliers when the data come already balanced by them and
    /// [`RawImage::wb_multipliers`] is unit (Sony's downsized lossless ARW, linear YCbCr): what a Kelvin scale reads
    /// as As Shot. Not a DNG tag; the render never applies it.
    #[serde(default)]
    pub balanced_as_shot: Option<[f32; 3]>,
    /// DNG tags this app does not use itself but keeps so a DNG export writes them back (`dng::PASSTHROUGH_TAGS`: the
    /// camera's `NoiseProfile`, `BayerGreenSplit`, `DefaultUserCrop` and the render hints `BestQualityScale`,
    /// `DefaultBlackRender`, `ColorimetricReference`, `ShadowScale`, `AntiAliasStrength`), as the file states them, in tag
    /// order. Empty for every other format.
    #[serde(default)]
    pub passthrough: Vec<(u16, lcc_tiff::Value)>,
}

/// A decoded raw image.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RawImage {
    pub format: RawFormat,
    /// Full sensor data dimensions (including masked borders).
    pub width: usize,
    pub height: usize,
    /// Samples per pixel: 1 = CFA or monochrome, 3 = linear RGB (LinearRaw / demosaiced DNG).
    pub cpp: usize,
    pub data: RawData,
    /// CFA pattern anchored at pixel (0, 0) of the full data; `None` for linear / monochrome data.
    pub cfa: Option<Cfa>,
    /// Significant bits of the stored samples (informational).
    pub bits: u32,
    pub black: BlackLevel,
    /// White (clip) level per sample (after linearization).
    pub white: Vec<f32>,
    /// Area of valid image data within the full data.
    pub active_area: Rect,
    /// Default crop relative to the active area.
    pub crop: Rect,
    pub orientation: Orientation,
    pub color: ColorData,
    /// As-shot white-balance multipliers from vendor maker notes (green = 1), when known (non-DNG).
    pub wb_multipliers: Option<[f32; 3]>,
    /// Whether a `LinearizationTable` was applied to `data`.
    pub linearized: bool,
    /// Height of a sensor pixel over its width (1.0 for square pixels). The D1X and D1H write 2.0: their frame is
    /// 4028 x 1324 and the picture is 3:2 only once the rows are doubled. [`Self::develop`] stretches the rows by
    /// this factor.
    pub pixel_aspect: f32,
    pub opcodes: OpcodeLists,
    pub metadata: Metadata,
    /// Lens-correction tables the file records, decoded but not necessarily applied (see [`crate::lens_metadata`]); only
    /// validated components are in `opcodes`.
    #[serde(default)]
    pub lens_metadata: LensMetadata,
}

/// Black-subtracted, white-normalised data covering the active area.
#[derive(Clone, Debug, PartialEq)]
pub struct Normalized {
    pub width: usize,
    pub height: usize,
    pub cpp: usize,
    /// Nominal range [0, 1] (values may exceed 1 above white or be negative from noise).
    pub data: Vec<f32>,
    /// CFA anchored at (0, 0) of this buffer.
    pub cfa: Option<Cfa>,
}

/// The linear RGB samples a raw stores ([`RawImage::linear_view`]).
pub struct LinearView<'a> {
    raw: &'a RawImage,
    /// Of the view in the full data.
    origin: (usize, usize),
    pub width: usize,
    pub height: usize,
    norms: [SiteNorm; 3],
}

impl LinearView<'_> {
    /// Camera RGB at `(x, y)`, black 0, white 1; 0 outside the view.
    pub fn at(&self, x: usize, y: usize) -> [f32; 3] {
        if x >= self.width || y >= self.height {
            return [0.0; 3];
        }
        let i = ((self.origin.1 + y) * self.raw.width + self.origin.0 + x) * 3;
        let mut p = [0.0; 3];
        for (s, (v, norm)) in p.iter_mut().zip(self.norms).enumerate() {
            *v = norm.apply(self.raw.data.get(i + s));
        }
        p
    }

    /// What a stored 0 reads as in each channel, the lowest a sample can be: an empty part of a merge's canvas.
    pub fn floor(&self) -> [f32; 3] {
        self.norms.map(|n| n.apply(0.0))
    }
}

/// `color` as the file's headers state it: without the white extension a full decode adds
/// ([`RawImage::extend_white_to_saturation`] needs the samples, which a header probe doesn't read), so a decode's
/// [`RawInfo`] is its [`probe_info`]. Exact for CR3, whose decoder starts the baseline exposure at 0.
fn stated_color(mut color: ColorData) -> ColorData {
    color.baseline_exposure -= color.white_extension_ev;
    color.white_extension_ev = 0.0;
    color
}

/// The colour tags of a DNG that holds linear (demosaiced) RGB: three samples per pixel, no mosaic.
fn linear_dng_color<'a>(format: RawFormat, cfa: Option<&Cfa>, cpp: usize, color: &'a ColorData) -> Option<&'a ColorData> {
    (format == RawFormat::Dng && cfa.is_none() && cpp == 3).then_some(color)
}

impl RawInfo {
    /// [`RawImage::linear_dng_color`] of the file this describes.
    pub fn linear_dng_color(&self) -> Option<&ColorData> {
        linear_dng_color(self.format, self.cfa.as_ref(), self.cpp, &self.color)
    }
}

impl RawImage {
    /// The colour tags when this is a DNG of linear (demosaiced) RGB: three samples per pixel without a mosaic. `None`
    /// for any other file, the app's own pixel-shift merge included (it is read as the camera's raw).
    pub fn linear_dng_color(&self) -> Option<&ColorData> {
        linear_dng_color(self.format, self.cfa.as_ref(), self.cpp, &self.color)
    }

    /// The description without the samples (what [`probe_info`] returns for the same file).
    pub fn info(&self) -> RawInfo {
        RawInfo {
            format: self.format,
            width: self.width,
            height: self.height,
            cpp: self.cpp,
            cfa: self.cfa.clone(),
            bits: self.bits,
            active_area: self.active_area,
            crop: self.crop,
            orientation: self.orientation,
            color: stated_color(self.color.clone()),
            wb_multipliers: self.wb_multipliers,
            opcodes: self.opcodes.clone().declared(),
            metadata: self.metadata.clone(),
            lens_metadata: self.lens_metadata.clone(),
            pixel_aspect: self.pixel_aspect,
        }
    }

    /// [`Self::info`], dropping the samples.
    pub fn into_info(self) -> RawInfo {
        RawInfo {
            format: self.format,
            width: self.width,
            height: self.height,
            cpp: self.cpp,
            cfa: self.cfa,
            bits: self.bits,
            active_area: self.active_area,
            crop: self.crop,
            orientation: self.orientation,
            color: stated_color(self.color),
            wb_multipliers: self.wb_multipliers,
            opcodes: self.opcodes.declared(),
            metadata: self.metadata,
            lens_metadata: self.lens_metadata,
            pixel_aspect: self.pixel_aspect,
        }
    }

    /// Validate what a decoder read in `mode` ([`Mode::Header`]: everything but the samples).
    pub(crate) fn validate_for(&self, mode: Mode) -> Result<()> {
        self.check(mode == Mode::Full)
    }

    /// Validate internal consistency (dimensions vs data length, CFA shape, rectangles).
    pub fn validate(&self) -> Result<()> {
        self.check(true)
    }

    fn check(&self, samples: bool) -> Result<()> {
        if self.width == 0 || self.height == 0 || !(1..=4).contains(&self.cpp) {
            return Err(RawError::Corrupt("bad dimensions".into()));
        }
        // two samples a pixel are neither one colour nor RGB: nothing downstream can develop them (issue #1511)
        if self.cpp == 2 {
            return Err(RawError::Unsupported("2 samples per pixel".into()));
        }
        if samples {
            let expected = crate::checked_pixel_count(self.width as u64, self.height as u64)
                .and_then(|n| n.checked_mul(self.cpp as u64))
                .ok_or_else(|| RawError::Corrupt("data length mismatch".into()))?;
            let actual = u64::try_from(self.data.len()).map_err(|_| RawError::Corrupt("data length mismatch".into()))?;
            if actual != expected {
                return Err(RawError::Corrupt("data length mismatch".into()));
            }
        }
        if let Some(c) = &self.cfa
            && (!c.valid() || c.pattern.iter().any(|&p| p > 2))
        {
            return Err(RawError::Unsupported(format!("CFA pattern {}", c.name())));
        }
        // the black level's values must fit its repeat pattern (a decoder that sets `cpp` after the black must set both)
        if !self.black.fits(self.cpp) {
            return Err(RawError::Corrupt(format!(
                "black level of {} values for a {} x {} repeat of {} samples per pixel",
                self.black.values.len(),
                self.black.repeat_rows,
                self.black.repeat_cols,
                self.cpp
            )));
        }
        let a = self.active_area;
        // checked: a crop origin from a maker note can be `u64::MAX`, and `x + width` would wrap
        // back inside the image here and again in `normalized`'s index arithmetic.
        let fits = |x: usize, len: usize, limit: usize| x.checked_add(len).is_some_and(|end| end <= limit);
        if a.width == 0 || a.height == 0 || !fits(a.x, a.width, self.width) || !fits(a.y, a.height, self.height) {
            return Err(RawError::Corrupt("active area outside image".into()));
        }
        Ok(())
    }

    /// White level for sample `s`.
    pub fn white_at(&self, s: usize) -> f32 {
        self.white.get(s).or_else(|| self.white.first()).copied().unwrap_or(65535.0)
    }

    /// Black-subtract, white-scale and crop to the active area, applying `OpcodeList1` (on the samples as held, at
    /// [`RawData::opcode_scale`]; skipped when the DNG reader already ran it before a linearization table, see
    /// [`OpcodeLists::pending_list1`]) first and `OpcodeList2` (on normalised values) after. 1.0 = white level.
    pub fn normalized(&self) -> Result<Normalized> {
        self.validate()?;
        let (w, cpp) = (self.width, self.cpp);
        let a = self.active_area;
        // stage 1 (full image) opcodes need a mutable float copy only when present
        let list1 = self.opcodes.pending_list1();
        let stage1: Option<Vec<f32>> = if list1.is_empty() {
            None
        } else {
            let mut v = normalized_buffer(self.data.len(), self.width, self.height)?;
            v.iter_mut().enumerate().for_each(|(i, o)| *o = self.data.get(i));
            opcodes::apply_list(list1, &mut v, self.width, self.height, cpp, self.cfa.as_ref(), self.data.opcode_scale());
            Some(v)
        };
        let src = |i: usize| match &stage1 {
            Some(v) => v[i],
            None => self.data.get(i),
        };
        // white level per sample; the range is taken against each site's own black (not the mean), so a
        // clipped site reads exactly 1.0 even when black differs per colour site
        let whites: Vec<f32> = (0..cpp).map(|s| self.white_at(s)).collect();
        // reserved fallibly: a header naming a picture the machine cannot hold (an image near MAX_SAMPLES that decoded
        // from a small file) is an error, not an abort in the allocator
        let samples = a.width.checked_mul(a.height).and_then(|n| n.checked_mul(cpp)).ok_or(RawError::Limit("image too large"))?;
        let mut out = normalized_buffer(samples, a.width, a.height)?;
        let row_len = a.width * cpp;
        use rayon::prelude::*;
        out.par_chunks_mut(row_len).enumerate().for_each(|(y, row)| {
            let base = ((a.y + y) * w + a.x) * cpp;
            for x in 0..a.width {
                for s in 0..cpp {
                    let v = src(base + x * cpp + s);
                    let b = self.black.at(x, y, s, cpp);
                    row[x * cpp + s] = SiteNorm::new(whites.get(s).copied().unwrap_or(65535.0), b).apply(v);
                }
            }
        });
        let cfa = self.cfa.as_ref().map(|c| c.shifted(a.x, a.y));
        opcodes::apply_list(&self.opcodes.list2, &mut out, a.width, a.height, cpp, cfa.as_ref(), 1.0);
        Ok(Normalized { width: a.width, height: a.height, cpp, data: out, cfa })
    }

    /// [`Self::normalized`]'s sample at `(x, y)` of the active area (its size: `active_area`), read straight from the
    /// samples as needed, for a reader that must not hold a float copy of the whole mosaic (the colour NR's noise
    /// measurement during a decode). Only for one sample per pixel and no opcode list on the raw or normalised values
    /// (those need the whole copy); `None` then, and for a raw [`Self::validate`] refuses. A position outside the active
    /// area reads 0.
    pub fn normalized_sampler(&self) -> Option<impl Fn(usize, usize) -> f32 + Sync + '_> {
        if self.cpp != 1 || !self.opcodes.pending_list1().is_empty() || !self.opcodes.list2.is_empty() || self.validate().is_err() {
            return None;
        }
        let (w, a, white) = (self.width, self.active_area, self.white_at(0));
        Some(move |x: usize, y: usize| {
            if x >= a.width || y >= a.height {
                return 0.0;
            }
            // (the same per-site rule as `normalized`)
            SiteNorm::new(white, self.black.at(x, y, 0, 1)).apply(self.data.get((a.y + y) * w + a.x + x))
        })
    }

    /// The stored samples of a raw of linear RGB (three samples per pixel, no mosaic) as the camera RGB [`Self::develop`]
    /// makes of them before `OpcodeList3`: no lens correction, no reduced size, whatever size the picture is developed
    /// at. The part the default crop keeps. `None` for any other raw, one with an opcode list on its raw or normalised
    /// values or a black level that varies over the picture, and one [`Self::validate`] refuses.
    pub fn linear_view(&self) -> Option<LinearView<'_>> {
        let varies = !self.black.delta_h.is_empty() || !self.black.delta_v.is_empty() || self.black.repeat_rows > 1 || self.black.repeat_cols > 1;
        if self.cpp != 3 || self.cfa.is_some() || varies || !self.opcodes.pending_list1().is_empty() || !self.opcodes.list2.is_empty() {
            return None;
        }
        self.validate().ok()?;
        let (a, crop) = (self.active_area, self.develop_crop(self.active_area.width, self.active_area.height));
        let norms: [SiteNorm; 3] = std::array::from_fn(|s| SiteNorm::new(self.white_at(s), self.black.at(0, 0, s, 3)));
        Some(LinearView { raw: self, origin: (a.x + crop.x, a.y + crop.y), width: crop.width, height: crop.height, norms })
    }

    /// Full "raw → camera RGB" path: normalise, demosaic with `method`, apply `OpcodeList3`, then the default crop.
    /// The result is camera RGB (not white balanced), white level = 1.0, not oriented.
    pub fn develop(&self, method: Method) -> Result<Rgb32f> {
        if let Some(rgb) = self.develop_three_samples()? {
            return self.finish_demosaiced(rgb);
        }
        let n = self.normalized()?;
        // the demosaiced picture is the biggest buffer: refuse it with an error rather than abort on allocation
        drop(lcc_raster::Rgb32f::try_new(n.width, n.height).map_err(develop_alloc_error)?);
        // (X-Trans interpolates the white-balanced mosaic; Bayer methods ignore the gains)
        let rgb = demosaic::demosaic_with(&n, method, demosaic::Options { balance: self.wb_multipliers });
        drop(n);
        self.finish_demosaiced(rgb)
    }

    /// [`Self::develop`] with [`Method::Ahd`], the Bayer demosaic handed to `accel` first (a GPU: issue #1377). It gets
    /// the normalised mosaic's width, height, samples and the colour of each `(y & 1) * 2 + (x & 1)` (0 red, 1 green,
    /// 2 blue), and returns the camera RGB at that size, or `None` to have the CPU do it (as do other patterns,
    /// three-sample data and a result of the wrong size).
    pub fn develop_ahd_with(&self, accel: impl FnOnce(usize, usize, &[f32], [u8; 4]) -> Option<Rgb32f>) -> Result<Rgb32f> {
        if let Some(rgb) = self.develop_three_samples()? {
            return self.finish_demosaiced(rgb);
        }
        let n = self.normalized()?;
        drop(lcc_raster::Rgb32f::try_new(n.width, n.height).map_err(develop_alloc_error)?);
        let accelerated = match &n.cfa {
            Some(cfa) if n.cpp == 1 && cfa.is_bayer() && n.width >= 4 && n.height >= 4 => {
                let pattern = [cfa.color_at(0, 0), cfa.color_at(1, 0), cfa.color_at(0, 1), cfa.color_at(1, 1)];
                accel(n.width, n.height, &n.data, pattern).filter(|rgb| rgb.width == n.width && rgb.height == n.height)
            }
            _ => None,
        };
        let rgb = match accelerated {
            Some(rgb) => rgb,
            None => demosaic::demosaic_with(&n, Method::Ahd, demosaic::Options { balance: self.wb_multipliers }),
        };
        drop(n);
        self.finish_demosaiced(rgb)
    }

    /// [`Self::normalized`] and the pass-through "demosaic" of three-sample data in one step: the camera RGB of the
    /// active area, written straight from the samples. The result is the same numbers, but the normalised copy
    /// (as large as the picture: 2.2 GB for a 181 MP merge) never exists next to it. `None` for data with opcode
    /// lists on the raw or normalised values (those need the whole copy) or with other than three samples.
    fn develop_three_samples(&self) -> Result<Option<Rgb32f>> {
        if self.cpp != 3 || !self.opcodes.pending_list1().is_empty() || !self.opcodes.list2.is_empty() {
            return Ok(None);
        }
        self.validate()?;
        let (w, a) = (self.width, self.active_area);
        let mut out = Rgb32f::try_new(a.width, a.height).map_err(develop_alloc_error)?;
        let whites: [f32; 3] = std::array::from_fn(|s| self.white_at(s));
        use rayon::prelude::*;
        if a.width > 0 {
            out.data.par_chunks_mut(a.width).enumerate().for_each(|(y, row)| {
                let base = ((a.y + y) * w + a.x) * 3;
                for (x, px) in row.iter_mut().enumerate() {
                    for (s, v) in px.iter_mut().enumerate() {
                        // (the same per-site rule as `normalized`)
                        *v = SiteNorm::new(whites[s], self.black.at(x, y, s, 3)).apply(self.data.get(base + x * 3 + s));
                    }
                }
            });
        }
        Ok(Some(out))
    }

    /// The last steps of [`Self::develop`] for camera RGB made some other way (a denoiser that demosaics too) from
    /// [`Self::normalized`]'s mosaic: apply `OpcodeList3`, then the default crop. An error when a warp of that list
    /// cannot get the second picture-sized buffer it needs ([`opcodes::apply_list3`]).
    pub fn finish_demosaiced(&self, mut rgb: Rgb32f) -> Result<Rgb32f> {
        opcodes::apply_list3(&self.opcodes.list3, &mut rgb).map_err(develop_alloc_error)?;
        let c = self.develop_crop(rgb.width, rgb.height);
        let rgb =
            if c.x == 0 && c.y == 0 && c.width == rgb.width && c.height == rgb.height { rgb } else { rgb.into_crop(c.x, c.y, c.width, c.height) };
        Ok(self.stretch_pixel_aspect(rgb))
    }

    /// The last step of [`Self::develop`]: a sensor with pixels that are not square ([`Self::pixel_aspect`]) has its
    /// picture stretched to [`stretched_height`]. For a caller that has the demosaiced, cropped picture from elsewhere.
    pub fn stretch_pixel_aspect(&self, rgb: Rgb32f) -> Rgb32f {
        let h = stretched_height(rgb.height, self.pixel_aspect);
        if h == rgb.height {
            return rgb;
        }
        lcc_raster::resample::resize(&rgb, rgb.width, h, lcc_raster::resample::Filter::Mitchell)
    }

    /// The part of a `width × height` demosaiced picture (the active area) that [`Self::develop`] keeps: the default
    /// crop, or all of it when there is none ([`Rect::default_crop`]: an empty crop or one a pixel wide or high is none).
    pub fn develop_crop(&self, width: usize, height: usize) -> Rect {
        self.crop.default_crop(width, height, 1)
    }
}

/// A zeroed `Vec<f32>` of `samples` for [`RawImage::normalized`] (the active area `width` × `height`), or `Limit` when
/// the machine cannot give that much (and not an abort in the allocator, which `vec![0.0; len]` is). The one place
/// `normalized` allocates, so a test can make it fail (see `test_support::FAIL_OVER`).
fn normalized_buffer(samples: usize, width: usize, height: usize) -> Result<Vec<f32>> {
    #[cfg(test)]
    if test_support::FAIL_OVER.with(|f| f.get()).is_some_and(|max| samples > max) {
        return Err(RawError::Limit(NORMALIZED_MEMORY));
    }
    lcc_raster::try_vec(samples, 0.0, width, height).map_err(develop_alloc_error)
}

/// The `RawError` for a buffer of a develop that [`lcc_raster`] could not give: a size that overflows or passes its cap
/// is "too large" (a fact about the picture), only a refusal by the allocator is "not enough memory" (a fact about the
/// machine). Read from the error's own kind, so it follows `try_vec`'s rule instead of copying it. Every allocation of
/// the develop path (`normalized`, the demosaiced picture, the three-sample copy) is worded through here.
fn develop_alloc_error(e: lcc_raster::AllocError) -> RawError {
    RawError::Limit(if e.is_size() { NORMALIZED_TOO_LARGE } else { NORMALIZED_MEMORY })
}

const NORMALIZED_MEMORY: &str = "not enough memory to develop this raw";
const NORMALIZED_TOO_LARGE: &str = "this raw is too large to develop";

#[cfg(test)]
mod test_support {
    use std::cell::Cell;
    thread_local! {
        /// While set, [`super::normalized_buffer`] fails for more samples than this on the calling thread.
        pub(super) static FAIL_OVER: Cell<Option<usize>> = const { Cell::new(None) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every buffer a decode builds from the pixel cap (u16, f32 and three-channel f32 copies) stays a legal Rust
    /// allocation on the platform's pointer width, whichever: both arms of the cap are checked here on any host.
    #[test]
    fn the_sample_cap_keeps_its_buffers_legal_allocations() {
        for (bits, max_alloc) in [(32u32, i32::MAX as u64), (64, i64::MAX as u64)] {
            let cap = max_samples_for(bits) as u64;
            assert!(cap * 12 <= max_alloc, "{bits}-bit: 3 x f32 per pixel is {} bytes", cap * 12);
            assert!(cap * 4 <= max_alloc && cap * 2 <= max_alloc);
            assert!(cap >= 100_000_000, "{bits}-bit: a 100 MP sensor still decodes");
        }
        // the claim's edge: a 16-byte pixel at the 32-bit cap is exactly 2 GiB, one byte more than a 32-bit allocation
        // may be, so the cap does not promise RGBA f32 buffers (nothing a decode builds is that big a pixel)
        assert_eq!(max_samples_for(32) as u64 * 16, 1 << 31);
        assert!(max_samples_for(32) as u64 * 16 > i32::MAX as u64);
        // the cap the build has is the arm for its own pointer width
        assert_eq!(MAX_SAMPLES, max_samples_for(usize::BITS));
    }

    /// The two arms of the cap: 2^30 where pointers are 64 bits wide (and wider), 2^27 on 32 and 16.
    #[test]
    fn the_sample_cap_has_both_arms() {
        assert_eq!(max_samples_for(64), 1 << 30);
        assert_eq!(max_samples_for(128), 1 << 30);
        assert_eq!(max_samples_for(32), 1 << 27);
        assert_eq!(max_samples_for(16), 1 << 27);
    }

    /// The cap counts samples, not pixels: `checked_samples` refuses a product over it however it splits into width,
    /// height and samples per pixel, and accepts exactly the cap. A 4-sample picture whose pixel count is within the
    /// cap but whose sample count is not (the case the doc once got wrong) is refused.
    #[test]
    fn the_sample_cap_counts_samples_not_pixels() {
        let cap = MAX_SAMPLES;
        let pixels = cap / 2;
        assert!(checked_samples(&[pixels, 1]).is_ok(), "a mosaic of half the cap in pixels");
        assert!(checked_samples(&[pixels, 1, 2]).is_ok_and(|n| n == cap), "2 samples a pixel: exactly the cap is accepted");
        assert!(matches!(checked_samples(&[pixels, 1, 4]), Err(RawError::Limit(_))), "4 samples a pixel over half the cap");
        assert!(matches!(checked_samples(&[pixels + 1, 1, 2]), Err(RawError::Limit(_))), "one pixel over at 2 samples");
        assert!(checked_samples(&[cap / 4, 1, 4]).is_ok_and(|n| n == cap), "a quarter of the pixels at 4 samples: exactly the cap");
        assert!(matches!(checked_samples(&[cap / 4 + 1, 1, 4]), Err(RawError::Limit(_))), "one pixel over at 4 samples");
        assert!(checked_samples(&[cap, 1]).is_ok_and(|n| n == cap) && matches!(checked_samples(&[cap + 1, 1]), Err(RawError::Limit(_))));
        assert!(matches!(checked_samples(&[usize::MAX, 2]), Err(RawError::Limit(_))), "a product that wraps is no picture");
    }

    /// The sample cap for an image that has to have samples: exactly the cap passes, one over is `Limit`, and a zero
    /// dimension is the one "no samples" error (what `check_image` says), not "image too large".
    #[test]
    fn checked_nonzero_samples_is_the_cap_and_the_one_no_samples_error() {
        let cap = MAX_SAMPLES;
        assert_eq!(checked_nonzero_samples(&[cap, 1]), Ok(cap));
        assert_eq!(checked_nonzero_samples(&[cap / 3, 3]), Ok(cap / 3 * 3));
        assert_eq!(checked_nonzero_samples(&[cap + 1, 1]), Err(RawError::Limit("image too large")));
        assert_eq!(checked_nonzero_samples(&[usize::MAX, 2]), Err(RawError::Limit("image too large")));
        for dims in [[0, 4, 3], [4, 0, 3], [4, 4, 0]] {
            assert_eq!(checked_nonzero_samples(&dims), Err(no_samples()), "{dims:?}");
        }
        assert_eq!(checked_nonzero_samples(&[1]), Ok(1));
    }

    /// A sample count no allocator can satisfy is a `Limit`, not an abort: the buffer helper fails on an impossible size...
    #[test]
    fn a_normalized_buffer_too_big_to_reserve_is_an_error() {
        assert!(matches!(normalized_buffer(usize::MAX / 2, 1, 1), Err(RawError::Limit(_))));
        assert!(matches!(normalized_buffer(isize::MAX as usize, 1, 1), Err(RawError::Limit(_))));
        // over lcc_raster's cap on one buffer, by one sample (the arithmetic in the cap's own units: no width-dependent
        // product), is a size, not a shortage; one sample under it is a request the allocator may decide
        let over = lcc_raster::MAX_IMAGE_BYTES / std::mem::size_of::<f32>() + 1;
        assert_eq!(normalized_buffer(over, 1, 1), Err(RawError::Limit(NORMALIZED_TOO_LARGE)));
        // the mapping, on constructed errors of each kind (an at-cap request needs no 64 GiB allocation to test it)
        use lcc_raster::{AllocError, AllocErrorKind::*};
        for (kind, want) in [(Overflow, NORMALIZED_TOO_LARGE), (TooLarge, NORMALIZED_TOO_LARGE), (OutOfMemory, NORMALIZED_MEMORY)] {
            assert_eq!(develop_alloc_error(AllocError { width: 3, height: 4, kind }), RawError::Limit(want), "{kind:?}");
        }
        // the demosaic and three-sample sites ask `Rgb32f::try_new` and map with the same function: a picture whose pixel
        // count wraps and one past the byte cap are each "too large" there (neither allocates anything)
        for (w, h) in [(usize::MAX / 2, 4), (1usize << 20, 1 << 20)] {
            let e = lcc_raster::Rgb32f::try_new(w, h).unwrap_err();
            assert_eq!(develop_alloc_error(e), RawError::Limit(NORMALIZED_TOO_LARGE), "{w} x {h}");
        }
        assert_eq!(normalized_buffer(usize::MAX, 1, 1), Err(RawError::Limit(NORMALIZED_TOO_LARGE)), "a size that wraps");
        // a reservation the allocator refuses reads as a shortage (see `normalized_reports_a_buffer_it_cannot_reserve`)
        test_support::FAIL_OVER.with(|f| f.set(Some(8)));
        assert_eq!(normalized_buffer(9, 1, 1), Err(RawError::Limit(NORMALIZED_MEMORY)));
        assert_eq!(normalized_buffer(8, 2, 4).map(|v| v.len()), Ok(8));
        test_support::FAIL_OVER.with(|f| f.set(None));
        assert_eq!(normalized_buffer(16, 4, 4).unwrap(), vec![0.0; 16]);
        assert!(normalized_buffer(0, 0, 0).unwrap().is_empty());
    }

    /// ...and `normalized` (the output buffer and, with OpcodeList1, the float copy) allocates only through it: a
    /// failing reservation makes it return the error. (An image too big to reserve cannot be built to test it: its data
    /// must be as big.) Reverting `normalized` to `vec![0f32; n]` makes the first two assertions fail.
    #[test]
    fn normalized_reports_a_buffer_it_cannot_reserve() {
        let (w, h) = (6usize, 4usize);
        let mut raw = RawImage {
            format: RawFormat::Dng,
            width: w,
            height: h,
            cpp: 1,
            data: RawData::U16(vec![500; w * h]),
            cfa: Cfa::bayer("RGGB"),
            bits: 12,
            black: BlackLevel::uniform(64.0),
            white: vec![1023.0],
            active_area: Rect::new(0, 0, w, h),
            crop: Rect::new(0, 0, w, h),
            orientation: Orientation::Normal,
            color: ColorData::default(),
            wb_multipliers: None,
            linearized: false,
            pixel_aspect: 1.0,
            opcodes: OpcodeLists::default(),
            metadata: Metadata::default(),
            lens_metadata: Default::default(),
        };
        // an active area smaller than the sensor: the output (12 samples) is smaller than the raw-value copy (24)
        raw.active_area = Rect::new(1, 1, 4, 3);
        let limit = |max: Option<usize>| test_support::FAIL_OVER.with(|f| f.set(max));
        assert!(raw.normalized().is_ok(), "the premise: this image normalises");
        // the output buffer: one sample over the limit
        limit(Some(11));
        let out = raw.normalized();
        limit(None);
        assert!(matches!(out, Err(RawError::Limit(_))), "output buffer: {:?}", out.map(|n| n.data.len()));
        // the float copy for a raw-value opcode list is a buffer of its own: the output fits, the copy does not
        raw.opcodes.list1.push(Opcode::Unknown { id: 0x7fff, params: Vec::new(), header: OpcodeHeader::OPTIONAL });
        limit(Some(23));
        let copy = raw.normalized();
        limit(None);
        assert!(matches!(copy, Err(RawError::Limit(_))), "opcode copy: {:?}", copy.map(|n| n.data.len()));
        // with both exactly at the limit it goes through
        limit(Some(24));
        let at = raw.normalized();
        limit(None);
        assert!(at.is_ok(), "{:?}", at.map(|n| n.data.len()));
    }

    /// Three-sample data (a LinearRaw DNG, a merged NEFX) is developed straight from the samples, without the
    /// normalised copy; the numbers are the ones `normalized` and the pass-through demosaic always gave.
    #[test]
    fn three_sample_data_develops_exactly_as_through_the_normalised_copy() {
        let (w, h) = (14usize, 11usize);
        let u16s = RawData::U16((0..w * h * 3).map(|i| (900 + (i * 211) % 15000) as u16).collect());
        let mut floats: Vec<f32> = (0..w * h * 3).map(|i| ((i * 37) % 997) as f32 / 996.0).collect();
        floats[5] = f32::NAN;
        floats[40] = f32::INFINITY;
        floats[41] = f32::NEG_INFINITY;
        for (data, format, bits, white) in [
            (u16s, RawFormat::Dng, 14, 16383.0),
            (RawData::F32(floats), RawFormat::Dng, 32, 1.0),
            (RawData::U16(vec![0; w * h * 3]), RawFormat::Nef, 14, 16383.0),
        ] {
            let mut raw = RawImage {
                format,
                width: w,
                height: h,
                cpp: 3,
                data,
                cfa: None,
                bits,
                black: BlackLevel { repeat_rows: 1, repeat_cols: 1, values: vec![1008.0, 990.0, 1030.0], ..Default::default() },
                white: vec![white],
                active_area: Rect::new(1, 2, 12, 8),
                crop: Rect::new(2, 1, 9, 6),
                orientation: Orientation::Normal,
                color: ColorData::default(),
                wb_multipliers: Some([2.0, 1.0, 1.5]),
                linearized: false,
                pixel_aspect: 1.0,
                opcodes: OpcodeLists::default(),
                metadata: Metadata::default(),
                lens_metadata: Default::default(),
            };
            if bits == 32 {
                raw.black = BlackLevel::uniform(0.0);
            }
            // a per-column black correction and a per-channel white level go through the same arithmetic
            let variants = [
                raw.clone(),
                RawImage { black: BlackLevel { delta_h: (0..w).map(|x| x as f32).collect(), ..raw.black.clone() }, ..raw.clone() },
                RawImage { white: vec![white, white * 0.9, white * 0.8], ..raw.clone() },
            ];
            for raw in variants {
                let by_hand = raw.finish_demosaiced(demosaic(&raw.normalized().unwrap(), Method::Ahd)).unwrap();
                assert_eq!(raw.develop(Method::Ahd).unwrap(), by_hand);
                assert_eq!(raw.develop(Method::Bilinear).unwrap(), by_hand, "the method doesn't matter without a mosaic");
            }
        }
    }

    /// Issue #1377: a demosaic handed elsewhere (the GPU) gets the active area's mosaic and its colours, and its
    /// picture is finished as `develop`'s; declining, or a picture of the wrong size, leaves it to the CPU.
    #[test]
    fn an_accelerated_ahd_is_finished_like_develop_and_falls_back_to_the_cpu() {
        let (w, h) = (12usize, 10usize);
        let raw = RawImage {
            format: RawFormat::Dng,
            width: w,
            height: h,
            cpp: 1,
            data: RawData::U16((0..w * h).map(|i| (100 + (i * 37) % 900) as u16).collect()),
            cfa: Cfa::bayer("RGGB"),
            bits: 12,
            black: BlackLevel::uniform(64.0),
            white: vec![1023.0],
            // an odd origin: the active area starts on a green
            active_area: Rect::new(1, 2, 9, 7),
            crop: Rect::new(1, 1, 6, 5),
            orientation: Orientation::Normal,
            color: ColorData::default(),
            wb_multipliers: None,
            linearized: false,
            pixel_aspect: 1.0,
            opcodes: OpcodeLists::default(),
            metadata: Metadata::default(),
            lens_metadata: Default::default(),
        };
        let cpu = raw.develop(Method::Ahd).unwrap();
        assert_eq!(raw.develop_ahd_with(|_, _, _, _| None).unwrap(), cpu);
        assert_eq!(raw.develop_ahd_with(|_, _, _, _| Some(Rgb32f::new(3, 3))).unwrap(), cpu);
        let mut seen = None;
        let grey = raw
            .develop_ahd_with(|w, h, data, pattern| {
                seen = Some((w, h, data.len(), pattern));
                Some(Rgb32f::from_fn(w, h, |_, _| [0.5; 3]))
            })
            .unwrap();
        // (RGGB moved by one column: G R / B G)
        assert_eq!(seen, Some((9, 7, 63, [1, 0, 2, 1])));
        assert_eq!((grey.width, grey.height), (cpu.width, cpu.height));
        assert!(grey.data.iter().all(|p| *p == [0.5; 3]));
    }

    /// F38: the accelerator is offered a Bayer mosaic only from 4 × 4 up (the Bayer methods, and so its kernel, start there):
    /// at 3, 4 and 5 on each axis it is asked exactly when both are 4 or more, and a refusal (or no ask) is the CPU's picture.
    #[test]
    fn the_accelerator_is_offered_a_mosaic_from_four_by_four_up() {
        let (w, h) = (12usize, 10usize);
        for aw in 3usize..=5 {
            for ah in 3usize..=5 {
                let raw = RawImage {
                    format: RawFormat::Dng,
                    width: w,
                    height: h,
                    cpp: 1,
                    data: RawData::U16((0..w * h).map(|i| (100 + (i * 37) % 900) as u16).collect()),
                    cfa: Cfa::bayer("RGGB"),
                    bits: 12,
                    black: BlackLevel::uniform(64.0),
                    white: vec![1023.0],
                    active_area: Rect::new(2, 2, aw, ah),
                    crop: Rect::new(0, 0, aw, ah),
                    orientation: Orientation::Normal,
                    color: ColorData::default(),
                    wb_multipliers: None,
                    linearized: false,
                    pixel_aspect: 1.0,
                    opcodes: OpcodeLists::default(),
                    metadata: Metadata::default(),
                    lens_metadata: Default::default(),
                };
                let mut asked = None;
                let out = raw
                    .develop_ahd_with(|w, h, _, _| {
                        asked = Some((w, h));
                        Some(Rgb32f::from_fn(w, h, |_, _| [0.25; 3]))
                    })
                    .unwrap();
                let offered = aw >= 4 && ah >= 4;
                assert_eq!(asked, offered.then_some((aw, ah)), "{aw} x {ah}");
                assert_eq!(out.data.iter().all(|p| *p == [0.25; 3]), offered, "{aw} x {ah}: the accelerator's picture exactly when it was asked");
                if !offered {
                    assert_eq!(out, raw.develop(Method::Ahd).unwrap(), "{aw} x {ah}");
                }
            }
        }
    }

    #[test]
    fn a_picture_made_elsewhere_is_finished_like_develop_does() {
        let (w, h) = (12usize, 10usize);
        let raw = RawImage {
            format: RawFormat::Dng,
            width: w,
            height: h,
            cpp: 1,
            data: RawData::U16((0..w * h).map(|i| (100 + (i * 37) % 900) as u16).collect()),
            cfa: Cfa::bayer("RGGB"),
            bits: 12,
            black: BlackLevel::uniform(64.0),
            white: vec![1023.0],
            active_area: Rect::new(2, 2, 8, 6),
            crop: Rect::new(1, 1, 5, 4),
            orientation: Orientation::Normal,
            color: ColorData::default(),
            wb_multipliers: None,
            linearized: false,
            pixel_aspect: 1.0,
            opcodes: OpcodeLists::default(),
            metadata: Metadata::default(),
            lens_metadata: Default::default(),
        };
        let direct = raw.develop(Method::Bilinear).unwrap();
        let by_hand = raw.finish_demosaiced(demosaic(&raw.normalized().unwrap(), Method::Bilinear)).unwrap();
        assert_eq!((direct.width, direct.height), (5, 4));
        assert_eq!(direct, by_hand);
        // the crop is what develop keeps; no usable crop keeps everything
        assert_eq!(raw.develop_crop(8, 6), Rect::new(1, 1, 5, 4));
        let mut whole = raw.clone();
        whole.crop = Rect::default();
        assert_eq!(whole.develop_crop(8, 6), Rect::new(0, 0, 8, 6));
        assert_eq!(whole.develop(Method::Bilinear).unwrap().width, 8);
        // a crop that pokes out is clipped to the picture
        whole.crop = Rect::new(6, 4, 10, 10);
        assert_eq!(whole.develop_crop(8, 6), Rect::new(6, 4, 2, 2));
        // a crop one pixel wide or high is none (the develop, the developed size and the info's crop all say so), two is a crop
        for (crop, want) in [
            (Rect::new(1, 1, 1, 4), Rect::new(0, 0, 8, 6)),
            (Rect::new(1, 1, 5, 1), Rect::new(0, 0, 8, 6)),
            (Rect::new(1, 1, 2, 2), Rect::new(1, 1, 2, 2)),
            (Rect::new(7, 1, 5, 4), Rect::new(0, 0, 8, 6)),
        ] {
            whole.crop = crop;
            assert_eq!(whole.develop_crop(8, 6), want, "{crop:?}");
            assert_eq!(whole.crop.default_crop(8, 6, 1), want, "{crop:?}");
            let d = whole.develop(Method::Bilinear).unwrap();
            assert_eq!((d.width, d.height), (want.width, want.height), "{crop:?}");
            assert_eq!(whole.info().developed_size(), (want.width, want.height), "{crop:?}");
            assert_eq!(whole.info().default_crop(), want, "{crop:?}");
        }

        // tall pixels (D1X: 2.0) are stretched to square ones: the rows double, `developed_size` says so
        let mut tall = raw.clone();
        tall.pixel_aspect = 2.0;
        let d = tall.develop(Method::Bilinear).unwrap();
        assert_eq!((d.width, d.height), (5, 8));
        assert_eq!(tall.info().developed_size(), (5, 8));
        assert_eq!(raw.info().developed_size(), (5, 4));
        assert!(!tall.can_bin(2));
        assert_eq!(stretched_height(1324, 2.0), 2648);
        assert_eq!(stretched_height(1324, 1.0), 1324);
    }

    /// The tall-pixel rule at both of its edges: 1.5 and 4 are in, anything beyond them (by a hair or a lot) is out.
    #[test]
    fn tall_pixel_ratio_is_inclusive_at_both_ends() {
        assert_eq!(tall_pixel_ratio(1.5), Some(1.5));
        assert_eq!(tall_pixel_ratio(1.5 - 1e-9), None);
        assert_eq!(tall_pixel_ratio(1.5 + 1e-9), Some(1.5 + 1e-9));
        assert_eq!(tall_pixel_ratio(4.0), Some(4.0));
        assert_eq!(tall_pixel_ratio(4.0 + 1e-9), None);
        assert_eq!(tall_pixel_ratio(4.0 - 1e-9), Some(4.0 - 1e-9));
        for r in [1.0, 1.2, 0.5, 0.0, -2.0, 8.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(tall_pixel_ratio(r), None, "{r}");
        }
        assert_eq!(tall_pixel_ratio(2.0), Some(2.0));
    }

    /// The square-pixel rule is strict at 1 % either side of 1, and the stretch follows it: just inside leaves the height
    /// alone, just outside stretches it (also by a wide pixel's ratio below 1), a NaN is not square. The exact edges
    /// (1.01, 0.99) are not pinned: `f32` cannot hold them, and which side they fall on is the float's, not a decision.
    #[test]
    fn the_square_pixel_rule_is_strict_one_percent_either_side() {
        for (aspect, square) in [(1.0f32, true), (1.0099, true), (0.9901, true), (1.0101, false), (0.9899, false), (1.5, false), (0.5, false)] {
            assert_eq!(is_square_pixel(aspect), square, "aspect {aspect}");
            let expected = if square { 1000 } else { (1000.0 * aspect).round() as usize };
            assert_eq!(stretched_height(1000, aspect), expected, "aspect {aspect}");
        }
        assert!(!is_square_pixel(f32::NAN), "a NaN aspect is not square");
        assert!(!is_square_pixel(f32::INFINITY));
        // the result is never empty, even for a tiny ratio on a short picture
        assert_eq!(stretched_height(1, 0.2), 1);
        assert_eq!(stretched_height(0, 2.0), 1, "an empty picture stretches to the one-row floor, as before");
    }

    /// A maker-note crop (`PEF` AOC / `ORF` ImageProcessing) with an origin of `u64::MAX` used to
    /// pass the bounds check (`x + width` wraps to 0) and then index out of bounds in
    /// `normalized`. It must be a `Corrupt` error at validate time instead.
    #[test]
    fn an_active_area_that_wraps_past_the_image_is_corrupt() {
        let (w, h) = (12usize, 10usize);
        let mut raw = RawImage {
            format: RawFormat::Dng,
            width: w,
            height: h,
            cpp: 1,
            data: RawData::U16(vec![100; w * h]),
            cfa: Cfa::bayer("RGGB"),
            bits: 12,
            black: BlackLevel::uniform(64.0),
            white: vec![1023.0],
            active_area: Rect::new(usize::MAX, 0, 1, 1),
            crop: Rect::default(),
            orientation: Orientation::Normal,
            color: ColorData::default(),
            wb_multipliers: None,
            linearized: false,
            opcodes: OpcodeLists::default(),
            metadata: Metadata::default(),
            lens_metadata: Default::default(),
            pixel_aspect: 1.0,
        };
        assert!(raw.validate().is_err(), "`x + width` wrapped: the area is outside the image");
        assert!(raw.normalized().is_err());
        raw.active_area = Rect::new(0, 0, w + 1, h);
        assert!(raw.validate().is_err(), "one past the last column is outside too");
    }

    #[test]
    fn black_levels() {
        let b = BlackLevel { repeat_rows: 2, repeat_cols: 2, values: vec![1.0, 2.0, 3.0, 4.0], delta_h: vec![0.5, 0.0], delta_v: vec![0.0, 10.0] };
        assert_eq!(b.at(0, 0, 0, 1), 1.5);
        assert_eq!(b.at(1, 1, 0, 1), 14.0);
        assert_eq!(b.at(3, 2, 0, 1), 2.0);
        assert_eq!(b.mean(), 2.5);
        assert_eq!(BlackLevel::uniform(7.0).at(9, 9, 0, 3), 7.0);
    }

    /// The count of black-level values against the repeat pattern and `cpp`, at each side of the match: none, one
    /// and the full `rows × cols × cpp` fit; one fewer or one more does not, and `RawImage::check` says so.
    #[test]
    fn black_level_values_must_fit_the_repeat_pattern() {
        let levels =
            |rows: usize, cols: usize, n: usize| BlackLevel { repeat_rows: rows, repeat_cols: cols, values: vec![64.0; n], ..Default::default() };
        for (cpp, n, fits) in
            [(1, 0, true), (1, 1, true), (1, 4, true), (1, 3, false), (1, 5, false), (3, 12, true), (3, 4, false), (3, 11, false), (3, 13, false)]
        {
            assert_eq!(levels(2, 2, n).fits(cpp), fits, "2 x 2 repeat, cpp {cpp}, {n} values");
        }
        // a single value is a level for every site, even under a larger pattern or more samples
        assert!(levels(2, 2, 1).fits(3) && levels(1, 1, 3).fits(3) && !levels(1, 1, 2).fits(3));
        // a repeat that overflows the product has no fitting count
        assert!(!levels(usize::MAX, 2, 4).fits(1));
        let raw = |cpp: usize, black: BlackLevel| RawImage {
            format: RawFormat::Dng,
            width: 4,
            height: 4,
            cpp,
            data: RawData::U16(vec![100; 16 * cpp]),
            cfa: if cpp == 1 { Cfa::bayer("RGGB") } else { None },
            bits: 12,
            black,
            white: vec![1023.0],
            active_area: Rect::new(0, 0, 4, 4),
            crop: Rect::default(),
            orientation: Orientation::Normal,
            color: ColorData::default(),
            wb_multipliers: None,
            linearized: false,
            opcodes: OpcodeLists::default(),
            metadata: Metadata::default(),
            lens_metadata: Default::default(),
            pixel_aspect: 1.0,
        };
        assert!(raw(1, levels(2, 2, 4)).validate().is_ok());
        assert!(raw(3, levels(1, 1, 3)).validate().is_ok());
        // the four values of a 2 x 2 repeat of one-sample pixels, left on three-sample pixels: refused, not read wrongly
        assert!(matches!(raw(3, levels(2, 2, 4)).validate(), Err(RawError::Corrupt(_))));
        assert!(matches!(raw(1, levels(2, 2, 3)).validate(), Err(RawError::Corrupt(_))));
        // and the header probe's check says the same
        assert!(raw(3, levels(2, 2, 4)).validate_for(Mode::Header).is_err());
    }

    /// `normalized_sampler` reads every sample as `normalized` writes it (per-site black, an active area inside the
    /// image), and refuses what needs the whole copy.
    #[test]
    fn the_sampler_reads_what_normalized_writes() {
        let (w, h) = (10usize, 8usize);
        let data: Vec<u16> = (0..w * h).map(|i| (i * 37 % 4000) as u16).collect();
        let raw = RawImage {
            format: RawFormat::Dng,
            width: w,
            height: h,
            cpp: 1,
            data: RawData::U16(data),
            cfa: Cfa::bayer("RGGB"),
            bits: 12,
            black: BlackLevel { repeat_rows: 2, repeat_cols: 2, values: vec![100.0, 200.0, 300.0, 400.0], delta_h: vec![], delta_v: vec![] },
            white: vec![4000.0],
            active_area: Rect::new(1, 2, 8, 5),
            crop: Rect::default(),
            orientation: Orientation::Normal,
            color: ColorData::default(),
            wb_multipliers: None,
            linearized: false,
            opcodes: OpcodeLists::default(),
            metadata: Metadata::default(),
            lens_metadata: Default::default(),
            pixel_aspect: 1.0,
        };
        let n = raw.normalized().unwrap();
        let at = raw.normalized_sampler().unwrap();
        for y in 0..n.height {
            for x in 0..n.width {
                assert_eq!(at(x, y).to_bits(), n.data[y * n.width + x].to_bits(), "({x}, {y})");
            }
        }
        assert_eq!(at(n.width, 0), 0.0);
        drop(at);
        let three = RawImage { cpp: 3, cfa: None, data: RawData::U16(vec![0; 3 * w * h]), black: BlackLevel::default(), ..raw };
        assert!(three.normalized_sampler().is_none());
    }

    /// Per-site black (R/G/G/B = 100/200/300/400): a sample at the white level must normalise to exactly
    /// 1.0 at every site; subtracting the mean black's range used to tint clipped highlights.
    #[test]
    fn clipped_highlights_are_white_with_per_site_black() {
        let (w, h) = (4usize, 4usize);
        let raw = RawImage {
            format: RawFormat::Dng,
            width: w,
            height: h,
            cpp: 1,
            data: RawData::U16(vec![4000; w * h]),
            cfa: Cfa::bayer("RGGB"),
            bits: 12,
            black: BlackLevel { repeat_rows: 2, repeat_cols: 2, values: vec![100.0, 200.0, 300.0, 400.0], delta_h: vec![], delta_v: vec![] },
            white: vec![4000.0],
            active_area: Rect::new(0, 0, w, h),
            crop: Rect::default(),
            orientation: Orientation::Normal,
            color: ColorData::default(),
            wb_multipliers: None,
            linearized: false,
            opcodes: OpcodeLists::default(),
            metadata: Metadata::default(),
            lens_metadata: Default::default(),
            pixel_aspect: 1.0,
        };
        let n = raw.normalized().unwrap();
        for v in &n.data {
            assert!((v - 1.0).abs() < 1e-6, "clipped site normalised to {v}");
        }
    }

    use lcc_tiff::{IfdBuilder, ImageData, TiffWriter, Value, tags as t};

    /// An uncompressed 8-bit RGB image IFD.
    fn rgb_ifd(w: u32, h: u32) -> IfdBuilder {
        let mut ifd = IfdBuilder::new();
        ifd.set(t::IMAGE_WIDTH, Value::Long(vec![w]));
        ifd.set(t::IMAGE_LENGTH, Value::Long(vec![h]));
        ifd.set(t::BITS_PER_SAMPLE, Value::Short(vec![8, 8, 8]));
        ifd.set(t::SAMPLES_PER_PIXEL, Value::Short(vec![3]));
        ifd.set(t::PHOTOMETRIC, Value::Short(vec![2]));
        ifd.set(t::COMPRESSION, Value::Short(vec![1]));
        ifd.set_image(ImageData::Strips { rows_per_strip: h, strips: vec![vec![90u8; (w * h * 3) as usize]] });
        ifd
    }

    fn exif_size(w: u32, h: u32) -> IfdBuilder {
        IfdBuilder::new().with(t::PIXEL_X_DIMENSION, Value::Long(vec![w])).with(t::PIXEL_Y_DIMENSION, Value::Long(vec![h]))
    }

    fn write(chain: &[IfdBuilder]) -> Vec<u8> {
        TiffWriter::default().write(chain).unwrap()
    }

    const SHELL_REASON: &str = "raw image in a private block";

    /// A bigger image in a `SubIFDs` child of a small IFD0 (the layout of an 8-bit-mosaic TIFF raw).
    #[test]
    fn thumbnail_with_a_bigger_sub_ifd_is_an_undecodable_raw() {
        let mut ifd0 = rgb_ifd(16, 12);
        ifd0.add_sub_ifd(rgb_ifd(64, 48));
        let bytes = write(&[ifd0]);
        assert_eq!(probe(&bytes), Some(RawFormat::OtherTiff));
        let Err(RawError::Unsupported(why)) = decode(&bytes) else { panic!("expected Unsupported") };
        assert!(why.contains("64x48") && why.contains("16x12") && why.contains(SHELL_REASON), "{why}");
        // a sub-IFD that is not much bigger (a pyramid level) does not count
        let mut ifd0 = rgb_ifd(16, 12);
        ifd0.add_sub_ifd(rgb_ifd(32, 24));
        assert_eq!(probe(&write(&[ifd0])), None);
    }

    /// Exif says the picture is far bigger than IFD0 and the file holds a block that could carry it.
    #[test]
    fn thumbnail_with_a_private_block_behind_the_exif_size_is_an_undecodable_raw() {
        let mut ifd0 = rgb_ifd(16, 12);
        ifd0.set_child(t::EXIF_IFD, exif_size(400, 300));
        let mut bytes = write(&[ifd0.clone()]);
        // no private block: a downsized copy that kept its old Exif size is an ordinary image
        assert_eq!(probe(&bytes), None);
        // 400 x 300 pixels at one bit each is 15000 bytes: 14000 is not enough, 16000 is
        bytes.extend(std::iter::repeat_n(7u8, 14_000));
        assert_eq!(probe(&bytes), None);
        bytes.extend(std::iter::repeat_n(7u8, 2_000));
        assert_eq!(probe(&bytes), Some(RawFormat::OtherTiff));
        let Err(RawError::Unsupported(why)) = decode(&bytes) else { panic!("expected Unsupported") };
        assert!(why.contains("400x300") && why.contains("16x12") && why.contains(SHELL_REASON), "{why}");
        // truncating it never panics
        for n in (0..bytes.len()).step_by(37) {
            let _ = probe(&bytes[..n]);
            let _ = decode(&bytes[..n]);
        }
    }

    /// Ordinary TIFFs stay images: the full picture first, equal Exif size, or later pages that are bigger.
    #[test]
    fn ordinary_tiffs_are_not_shells() {
        let padded = |chain: &[IfdBuilder]| {
            let mut b = write(chain);
            b.extend(std::iter::repeat_n(0u8, 100_000));
            b
        };
        let mut full = rgb_ifd(400, 300);
        full.set_child(t::EXIF_IFD, exif_size(400, 300));
        assert_eq!(probe(&padded(&[full])), None);
        // the Exif size is much bigger than IFD0, with spare bytes, but IFD0 is not tiny next to it
        let mut near = rgb_ifd(120, 90);
        near.set_child(t::EXIF_IFD, exif_size(400, 300));
        assert_eq!(probe(&padded(&[near])), None);
        // a multi-page TIFF whose first page is small
        assert_eq!(probe(&padded(&[rgb_ifd(16, 12), rgb_ifd(400, 300)])), None);
        // no dimensions at all
        assert_eq!(probe(&padded(&[IfdBuilder::new().with(t::MAKE, Value::Ascii("X".into()))])), None);
        // raw evidence without a CFA photometric: Pentax's Exif `CFAPattern` (uncompressed / PackBits PEFs) and
        // Samsung's private compressions (here 32773, PackBits elsewhere: NX1, NX500)
        let mut pef = rgb_ifd(400, 300);
        pef.set(t::MAKE, Value::Ascii("PENTAX Corporation".into()));
        let mut exif = exif_size(400, 300);
        exif.set(vendor::EXIF_CFA_PATTERN, Value::Undefined(vec![0, 2, 0, 2, 0, 1, 1, 2]));
        pef.set_child(t::EXIF_IFD, exif);
        assert_eq!(probe(&padded(&[pef])), Some(RawFormat::Pef));
        let mut srw = rgb_ifd(400, 300);
        srw.set(t::MAKE, Value::Ascii("SAMSUNG".into()));
        srw.set(t::COMPRESSION, Value::Short(vec![32773]));
        assert_eq!(probe(&padded(&[srw])), Some(RawFormat::Srw));
        // camera-authored or exported TIFFs preserving camera Make tags remain ordinary images
        for make in ["SONY", "NIKON CORPORATION", "PENTAX", "RICOH", "SAMSUNG"] {
            let mut cam = rgb_ifd(400, 300);
            cam.set(t::MAKE, Value::Ascii(make.into()));
            cam.set_child(t::EXIF_IFD, exif_size(400, 300));
            assert_eq!(probe(&padded(&[cam])), None, "{make} TIFF should not be probed as raw");
        }
    }

    /// #702: two Sony layouts carry no CFA IFD, so the raw evidence #281 asks of Sony files has to
    /// include them: SRF (an RGB-looking IFD0 of 14-bit samples) and the DSLR-A100 (raw data addressed
    /// by `SubIFDs`). An 8-bit TIFF from the same bodies, or a SubIFDs TIFF from another Sony model,
    /// stays an ordinary image.
    #[test]
    fn sony_raws_without_a_cfa_ifd_are_still_raws() {
        let sony = |model: &str, bits: u16, compression: u16, sub_ifd: Option<IfdBuilder>| {
            let mut ifd = rgb_ifd(400, 300);
            ifd.set(t::MAKE, Value::Ascii("SONY".into()));
            ifd.set(t::MODEL, Value::Ascii(model.into()));
            ifd.set(t::BITS_PER_SAMPLE, Value::Short(vec![bits; 3]));
            ifd.set(t::COMPRESSION, Value::Short(vec![compression]));
            if let Some(child) = sub_ifd {
                ifd.set_child(t::SUB_IFDS, child);
            }
            probe(&write(&[ifd]))
        };
        let raw_block = || Some(rgb_ifd(64, 48)); // stands in for the A100's raw-data pointer
        assert_eq!(sony("DSC-F828", 14, 1, None), Some(RawFormat::Arw), "SRF");
        assert_eq!(sony("DSC-F828", 12, 1, None), Some(RawFormat::Arw), "12-bit samples count too");
        assert_eq!(sony("DSLR-A100", 8, 6, raw_block()), Some(RawFormat::Arw), "A100: old-JPEG IFD0 and SubIFDs");
        assert_eq!(sony("DSC-F828", 8, 1, None), None, "an 8-bit TIFF");
        assert_eq!(sony("DSC-F828", 16, 1, None), None, "a 16-bit TIFF");
        // TIFFs exported from A100 photos, with a thumbnail in SubIFDs (Codex review of #702)
        assert_eq!(sony("DSLR-A100", 8, 1, Some(rgb_ifd(64, 48))), None, "an 8-bit A100 TIFF with a SubIFDs thumbnail");
        assert_eq!(sony("DSLR-A100", 16, 8, Some(rgb_ifd(64, 48))), None, "a 16-bit A100 TIFF with a SubIFDs thumbnail");
        assert_eq!(sony("ILCE-7M4", 8, 6, raw_block()), None, "the A100's layout under another model");
    }

    #[test]
    fn private_containers_are_recognised_by_their_magic() {
        assert_eq!(probe(b"II\x1a\0\0\0HEAPCCDR\0\0"), Some(RawFormat::Crw));
        assert_eq!(probe(b"\0MRM\0\x01\0\0"), Some(RawFormat::Mrw));
        assert_eq!(probe(b"FOVb\x02\0\x02\0"), Some(RawFormat::X3f));
        // FITS: the `SIMPLE` card, recognised before any TIFF structure is looked for
        assert_eq!(probe(b"SIMPLE  =                    T"), Some(RawFormat::Fits));
        assert!(RawFormat::Fits.is_supported());
        assert!(matches!(decode(b"SIMPLE  =                    T"), Err(RawError::Corrupt(_))));
        assert!(!RawFormat::X3f.is_supported());
        assert!(RawFormat::Crw.is_supported());
        assert!(RawFormat::Mrw.is_supported());
        assert!(matches!(decode(b"\0MRM\0\x01\0\0"), Err(RawError::Corrupt(_))));
        // too short for the CIFF signature
        assert_eq!(probe(b"II\x1a\0\0\0HEAP"), None);
    }

    /// An IFD0 with a JPEG pointer but no `ImageWidth` / `ImageLength` (the Kodak KDC layout) is a raw
    /// container with a preview; a TIFF reader would call it malformed.
    #[test]
    fn ifd0_without_dimensions_but_with_a_jpeg_is_a_preview_container() {
        let jpeg: Vec<u8> = [&[0xffu8, 0xd8, 0xff, 0xc0, 0, 0x0b, 8, 0, 1, 0, 1, 1, 1, 0x11, 0][..], &[0x55; 40], &[0xff, 0xd9]].concat();
        let off = 8 + 2 + 24 + 4;
        let mut f = b"II*\0\x08\0\0\0\x02\0".to_vec();
        for (tag, v) in [(513u16, off as u32), (514, jpeg.len() as u32)] {
            f.extend_from_slice(&tag.to_le_bytes());
            f.extend_from_slice(&[4, 0, 1, 0, 0, 0]);
            f.extend_from_slice(&v.to_le_bytes());
        }
        f.extend_from_slice(&[0, 0, 0, 0]);
        f.extend_from_slice(&jpeg);
        assert_eq!(probe(&f), Some(RawFormat::OtherTiff));
        assert!(matches!(decode(&f), Err(RawError::Unsupported(_))));
        assert_eq!(embedded_preview(&f), Some(jpeg));
        // no pointer and no sub-IFDs: just a broken TIFF
        let g = write(&[IfdBuilder::new().with(t::MAKE, Value::Ascii("KODAK".into()))]);
        assert_eq!(probe(&g), None);
    }

    /// A GoPro GPR: a DNG whose one tile is a VC-5 stream (Compression 9). The full decode reads it and agrees with
    /// the header probe; a tile that isn't VC-5 fails with a reason that names the format.
    #[test]
    fn gopro_vc5_dng_decodes() {
        let gpr = |tile: Vec<u8>, pattern: [u8; 4]| {
            let mut ifd = IfdBuilder::new();
            ifd.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![0]));
            ifd.set(t::IMAGE_WIDTH, Value::Long(vec![64]));
            ifd.set(t::IMAGE_LENGTH, Value::Long(vec![48]));
            ifd.set(t::BITS_PER_SAMPLE, Value::Short(vec![16]));
            ifd.set(t::SAMPLES_PER_PIXEL, Value::Short(vec![1]));
            ifd.set(t::PHOTOMETRIC, Value::Short(vec![32803]));
            ifd.set(t::COMPRESSION, Value::Short(vec![9]));
            ifd.set(t::DNG_VERSION, Value::Byte(vec![1, 4, 0, 0]));
            ifd.set(t::CFA_REPEAT_PATTERN_DIM, Value::Short(vec![2, 2]));
            ifd.set(t::CFA_PATTERN_EP, Value::Byte(pattern.to_vec()));
            ifd.set(t::WHITE_LEVEL, Value::Short(vec![16383]));
            ifd.set_image(ImageData::Tiles { tile_width: 64, tile_height: 48, tiles: vec![tile] });
            write(&[ifd])
        };
        let bytes = gpr(crate::vc5::synthetic_stream(64, 48, [4000, 8192, 8192, 8192], 0), [0, 1, 1, 2]);
        assert_eq!(probe(&bytes), Some(RawFormat::Dng));
        let img = decode(&bytes).unwrap();
        let RawData::U16(samples) = &img.data else { panic!("integer samples expected") };
        assert_eq!((img.width, img.height, samples.len()), (64, 48, 64 * 48));
        assert!(samples.iter().all(|&v| v == samples[0] && v > 0));
        assert_eq!(img.info(), probe_info(&bytes).unwrap());
        let Err(RawError::Corrupt(why)) = decode(&gpr(vec![0x5a; 400], [0, 1, 1, 2])) else { panic!("expected Corrupt") };
        assert!(why.contains("VC-5"), "{why}");
        // a layout GoPro's SDK doesn't write
        let bytes = gpr(crate::vc5::synthetic_stream(64, 48, [4000, 8192, 8192, 8192], 0), [2, 1, 1, 0]);
        assert!(matches!(decode(&bytes), Err(RawError::Unsupported(why)) if why.contains("GoPro VC-5")));
        // the header probe refuses what the decode refuses (it used to describe such a file as an editable raw whose first
        // render then failed)
        assert!(matches!(probe_info(&bytes), Err(RawError::Unsupported(why)) if why.contains("GoPro VC-5")), "{:?}", probe_info(&bytes));
    }

    /// A VC-5 DNG's tile layout is judged the same by the probe and the decode: a tile that is not the whole image, or
    /// several tiles, or a tile outside the file.
    #[test]
    fn the_vc5_probe_and_decode_refuse_the_same_tile_layouts() {
        let stream = crate::vc5::synthetic_stream(64, 48, [4000, 8192, 8192, 8192], 0);
        let gpr = |tile_w: u32, tile_h: u32, tiles: Vec<Vec<u8>>| {
            let mut ifd = IfdBuilder::new();
            ifd.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![0]));
            ifd.set(t::IMAGE_WIDTH, Value::Long(vec![64]));
            ifd.set(t::IMAGE_LENGTH, Value::Long(vec![48]));
            ifd.set(t::BITS_PER_SAMPLE, Value::Short(vec![16]));
            ifd.set(t::SAMPLES_PER_PIXEL, Value::Short(vec![1]));
            ifd.set(t::PHOTOMETRIC, Value::Short(vec![32803]));
            ifd.set(t::COMPRESSION, Value::Short(vec![9]));
            ifd.set(t::DNG_VERSION, Value::Byte(vec![1, 4, 0, 0]));
            ifd.set(t::CFA_REPEAT_PATTERN_DIM, Value::Short(vec![2, 2]));
            ifd.set(t::CFA_PATTERN_EP, Value::Byte(vec![0, 1, 1, 2]));
            ifd.set_image(ImageData::Tiles { tile_width: tile_w, tile_height: tile_h, tiles });
            write(&[ifd])
        };
        let same = |bytes: &[u8], what: &str, ok: bool| {
            let (full, header) = (decode(bytes), probe_info(bytes));
            assert_eq!(full.is_ok(), ok, "{what}: decode {:?}", full.as_ref().err());
            assert_eq!(header.is_ok(), ok, "{what}: probe {:?}", header.as_ref().err());
            if let (Err(a), Err(b)) = (full, header) {
                assert_eq!(std::mem::discriminant(&a), std::mem::discriminant(&b), "{what}: {a:?} against {b:?}");
            }
        };
        same(&gpr(64, 48, vec![stream.clone()]), "one whole tile", true);
        same(&gpr(32, 48, vec![stream.clone(), stream.clone()]), "two tiles", false);
        same(&gpr(32, 24, vec![stream.clone()]), "a tile smaller than the image (4 tiles declared, one given)", false);
        // a larger tile than the image holds the image too: the one-tile rule is about the tile covering it
        same(&gpr(64, 64, vec![stream]), "a taller tile than the image", true);
    }

    /// A LinearRaw DNG in the layout of Lightroom's merges: a `w` × `h` main image (samples 1000) with a default
    /// crop, and reduced copies (samples 2000 + their width) of the given sizes beside it.
    fn linear_dng_with_copies(w: u32, h: u32, copies: &[(u32, u32)], main_tags: &[(u16, Value)]) -> Vec<u8> {
        let linear = |subfile: u32, w: u32, h: u32, sample: u16| {
            let mut ifd = IfdBuilder::new();
            ifd.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![subfile]));
            ifd.set(t::IMAGE_WIDTH, Value::Long(vec![w]));
            ifd.set(t::IMAGE_LENGTH, Value::Long(vec![h]));
            ifd.set(t::BITS_PER_SAMPLE, Value::Short(vec![16, 16, 16]));
            ifd.set(t::SAMPLES_PER_PIXEL, Value::Short(vec![3]));
            ifd.set(t::PHOTOMETRIC, Value::Short(vec![t::photometric::LINEAR_RAW]));
            ifd.set(t::COMPRESSION, Value::Short(vec![1]));
            ifd.set(t::WHITE_LEVEL, Value::Long(vec![32768]));
            let samples: Vec<u8> = std::iter::repeat_n(sample.to_le_bytes(), (w * h * 3) as usize).flatten().collect();
            ifd.set_image(ImageData::Strips { rows_per_strip: h, strips: vec![samples] });
            ifd
        };
        let mut main = linear(0, w, h, 1000);
        main.set(t::BLACK_LEVEL, Value::Short(vec![100]));
        main.set(t::DEFAULT_CROP_ORIGIN, Value::Long(vec![4, 2]));
        main.set(t::DEFAULT_CROP_SIZE, Value::Long(vec![w - 8, h - 4]));
        for (tag, v) in main_tags {
            main.set(*tag, v.clone());
        }
        let mut ifd0 = rgb_ifd(4, 2);
        ifd0.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![1]));
        ifd0.set(t::DNG_VERSION, Value::Byte(vec![1, 7, 0, 0]));
        ifd0.set(t::MAKE, Value::Ascii("DJI".into()));
        ifd0.set(t::COLOR_MATRIX_1, Value::SRational(vec![(1, 1), (0, 1), (0, 1), (0, 1), (1, 1), (0, 1), (0, 1), (0, 1), (1, 1)]));
        ifd0.add_sub_ifd(main);
        for &(cw, ch) in copies {
            ifd0.add_sub_ifd(linear(1, cw, ch, 2000 + cw as u16));
        }
        write(&[ifd0])
    }

    /// A thumbnail of a Lightroom merge decodes the smallest reduced copy of its raw image that covers it, with the
    /// main image's levels and its crop scaled; nothing covers it, or the main image has full-size opcodes: `None`.
    #[test]
    fn reduced_copies_of_a_linear_raw_dng_decode_at_their_size() {
        let file = linear_dng_with_copies(64, 32, &[(32, 16), (16, 8)], &[]);
        let full = decode(&file).unwrap();
        assert_eq!((full.width, full.height, full.crop), (64, 32, Rect::new(4, 2, 56, 28)));
        // a 12 px picture: the 16 px copy (its crop is 14 px long)
        let small = decode_reduced(&file, 12).unwrap().expect("a copy covers 12 px");
        assert_eq!((small.width, small.height), (16, 8));
        assert_eq!(small.crop, Rect::new(1, 1, 14, 7));
        let RawData::U16(v) = &small.data else { panic!("16-bit samples") };
        assert!(v.iter().all(|&s| s == 2016), "the 16 px copy's samples");
        assert_eq!((small.white.clone(), small.black.values.clone()), (vec![32768.0], vec![100.0]), "its own white, the main black");
        assert_eq!((small.metadata.width, small.metadata.height), (Some(56), Some(28)), "the developed size is the photo's");
        // 20 px: the 32 px copy (28 px); 40 px: none covers it
        assert_eq!(decode_reduced(&file, 20).unwrap().map(|r| r.width), Some(32));
        assert!(decode_reduced(&file, 40).unwrap().is_none());
        // a different aspect ratio is not a copy of the image
        assert!(decode_reduced(&linear_dng_with_copies(64, 32, &[(16, 16)], &[]), 8).unwrap().is_none());
        // opcodes are in full-size pixels
        let opcodes = linear_dng_with_copies(64, 32, &[(16, 8)], &[(t::OPCODE_LIST_3, Value::Undefined(vec![0, 0, 0, 0]))]);
        assert!(decode_reduced(&opcodes, 8).unwrap().is_none());
        // not a DNG
        assert!(decode_reduced(&write(&[rgb_ifd(16, 8)]), 8).unwrap().is_none());
    }

    /// Compression 99 (not a registered TIFF value; Leaf MOS tiles) marks a raw even without a CFA tag.
    #[test]
    fn private_compression_99_is_a_raw() {
        let mut ifd = rgb_ifd(16, 12);
        ifd.set(t::COMPRESSION, Value::Short(vec![99]));
        assert_eq!(probe(&write(&[ifd])), Some(RawFormat::OtherTiff));
    }

    /// Issue #1275: an uncompressed Leaf MOS (Aptus 22) is a full-size 16-bit grey IFD0 with no Make tag; only Leaf's
    /// data block (`0x8606`) says it is a raw. It must not import as a greyscale image of its mosaic. The same IFD
    /// without the block, or an RGB image carrying it, stays an ordinary image.
    #[test]
    fn uncompressed_leaf_mos_is_a_raw() {
        let mosaic = |leaf_data: bool| {
            let mut ifd = IfdBuilder::new();
            ifd.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![0]));
            ifd.set(t::IMAGE_WIDTH, Value::Long(vec![16]));
            ifd.set(t::IMAGE_LENGTH, Value::Long(vec![12]));
            ifd.set(t::BITS_PER_SAMPLE, Value::Short(vec![16]));
            ifd.set(t::SAMPLES_PER_PIXEL, Value::Short(vec![1]));
            ifd.set(t::PHOTOMETRIC, Value::Short(vec![t::photometric::BLACK_IS_ZERO]));
            ifd.set(t::COMPRESSION, Value::Short(vec![1]));
            ifd.set_image(ImageData::Tiles { tile_width: 16, tile_height: 12, tiles: vec![vec![0x40; 16 * 12 * 2]] });
            if leaf_data {
                ifd.set(LEAF_DATA, Value::Undefined(b"PKTS\0\0\0\x01".to_vec()));
            }
            ifd
        };
        let bytes = TiffWriter::new(lcc_tiff::ByteOrder::Big, false).write(&[mosaic(true)]).unwrap();
        assert_eq!(probe(&bytes), Some(RawFormat::OtherTiff));
        assert!(matches!(decode(&bytes), Err(RawError::Unsupported(_))));
        assert!(matches!(probe_info(&bytes), Err(RawError::Unsupported(_))));
        assert_eq!(probe(&write(&[mosaic(false)])), None, "a 16-bit grey TIFF");
        let mut rgb = rgb_ifd(16, 12);
        rgb.set(LEAF_DATA, Value::Undefined(b"PKTS\0\0\0\x01".to_vec()));
        assert_eq!(probe(&write(&[rgb])), None, "a rendered RGB image that kept the block");
    }

    /// Issue #1275: a Hasselblad Lunar is a Sony NEX-7 ARW under Make HASSELBLAD. Sony's raw coding (compression 32767
    /// or the tone-curve tag `0x7010`) sends it to the ARW reader; a Hasselblad file without it does not go there.
    #[test]
    fn hasselblad_make_with_sony_raw_coding_is_arw() {
        let file = |make: &str, compression: u16, tone_curve: bool| {
            let mut raw = IfdBuilder::new();
            raw.set(t::IMAGE_WIDTH, Value::Long(vec![64]));
            raw.set(t::IMAGE_LENGTH, Value::Long(vec![2]));
            raw.set(t::BITS_PER_SAMPLE, Value::Short(vec![12]));
            raw.set(t::COMPRESSION, Value::Short(vec![compression]));
            raw.set(t::PHOTOMETRIC, Value::Short(vec![t::photometric::CFA]));
            if tone_curve {
                raw.set(0x7010, Value::Short(vec![8000, 10400, 12900, 14100]));
            }
            raw.set_image(ImageData::Strips { rows_per_strip: 2, strips: vec![vec![0; 128]] });
            let mut ifd0 = rgb_ifd(4, 3);
            ifd0.set(t::MAKE, Value::Ascii(make.into()));
            ifd0.set(t::MODEL, Value::Ascii("Lunar".into()));
            ifd0.add_sub_ifd(raw);
            write(&[ifd0])
        };
        assert_eq!(probe(&file("HASSELBLAD", 32767, false)), Some(RawFormat::Arw));
        assert_eq!(probe(&file("Hasselblad", 1, true)), Some(RawFormat::Arw));
        let lunar = decode(&file("HASSELBLAD", 32767, true)).unwrap();
        assert_eq!((lunar.format, lunar.width, lunar.height, lunar.bits), (RawFormat::Arw, 64, 2, 14));
        // a Hasselblad CFA image in another coding is not an ARW
        assert_ne!(probe(&file("HASSELBLAD", 1, false)), Some(RawFormat::Arw));
        assert_ne!(probe(&file("HASSELBLAD", 7, false)), Some(RawFormat::Arw));
    }

    /// 8 x 6 samples, 16 bits, value `1000 + 100 y + x`.
    fn cfa_samples() -> Vec<u16> {
        (0..48u16).map(|i| 1000 + 100 * (i / 8) + i % 8).collect()
    }

    /// A small raw in the layout of the Hasselblad 3FR/FFF family: IFD0 is a reduced RGB image with the
    /// colour tags, a SubIFD holds the full-resolution CFA image (no `CFAPattern`, DNG-style levels and
    /// crop). `strip` is the CFA image's data and `compression` its coding.
    fn plain_cfa_tiff(compression: u16, strip: Vec<u8>, pattern: Option<[u8; 4]>) -> Vec<u8> {
        let mut raw = IfdBuilder::new();
        raw.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![0]));
        raw.set(t::IMAGE_WIDTH, Value::Long(vec![8]));
        raw.set(t::IMAGE_LENGTH, Value::Long(vec![6]));
        raw.set(t::BITS_PER_SAMPLE, Value::Short(vec![16]));
        raw.set(t::SAMPLES_PER_PIXEL, Value::Short(vec![1]));
        raw.set(t::PHOTOMETRIC, Value::Short(vec![t::photometric::CFA]));
        raw.set(t::COMPRESSION, Value::Short(vec![compression]));
        raw.set(t::BLACK_LEVEL, Value::Rational(vec![(256, 1)]));
        raw.set(t::WHITE_LEVEL, Value::Long(vec![60000]));
        raw.set(t::DEFAULT_CROP_ORIGIN, Value::Short(vec![2, 2]));
        raw.set(t::DEFAULT_CROP_SIZE, Value::Short(vec![4, 2]));
        if let Some(p) = pattern {
            raw.set(t::CFA_REPEAT_PATTERN_DIM, Value::Short(vec![2, 2]));
            raw.set(t::CFA_PATTERN_EP, Value::Byte(p.to_vec()));
        }
        raw.set_image(ImageData::Strips { rows_per_strip: 6, strips: vec![strip] });
        let mut ifd0 = rgb_ifd(4, 3);
        ifd0.set(t::MAKE, Value::Ascii("Hasselblad".into()));
        ifd0.set(t::COLOR_MATRIX_1, Value::SRational(vec![(5, 10), (-1, 10), (0, 10), (-5, 10), (12, 10), (3, 10), (-1, 10), (2, 10), (6, 10)]));
        ifd0.set(t::AS_SHOT_NEUTRAL, Value::Rational(vec![(2, 5), (1, 1), (3, 5)]));
        ifd0.add_sub_ifd(raw);
        write(&[ifd0])
    }

    fn le_words(v: &[u16]) -> Vec<u8> {
        v.iter().flat_map(|x| x.to_le_bytes()).collect()
    }

    /// Known answer: samples, black and white level, crop and colour come from the file's own tags; the
    /// layout it does not state is RGGB.
    #[test]
    fn uncompressed_cfa_tiff_without_a_dng_version_decodes() {
        let bytes = plain_cfa_tiff(1, le_words(&cfa_samples()), None);
        assert_eq!(probe(&bytes), Some(RawFormat::CfaTiff));
        let r = decode(&bytes).unwrap();
        assert_eq!((r.format, r.width, r.height, r.bits), (RawFormat::CfaTiff, 8, 6, 16));
        assert_eq!(r.data, RawData::U16(cfa_samples()));
        assert_eq!(r.cfa.as_ref().unwrap().name(), "RGGB");
        assert_eq!((r.black.mean(), r.white.clone()), (256.0, vec![60000.0]));
        assert_eq!(r.crop, Rect::new(2, 2, 4, 2));
        assert!(color::has_matrix(&r.color));
        assert_eq!(r.color.as_shot_neutral, Some([0.4, 1.0, 0.6]));
        // headers only: the same description without samples
        let i = probe_info(&bytes).unwrap();
        assert_eq!((i.format, i.cfa.as_ref().map(Cfa::name), i.crop), (RawFormat::CfaTiff, Some("RGGB".to_string()), Rect::new(2, 2, 4, 2)));
    }

    /// Without DNG's white-balance tag the file is left alone (a Kodak or Sinar TIFF with a CFA IFD, say).
    #[test]
    fn cfa_tiff_without_a_white_balance_tag_is_not_claimed() {
        let mut raw = IfdBuilder::new();
        raw.set(t::IMAGE_WIDTH, Value::Long(vec![8]));
        raw.set(t::IMAGE_LENGTH, Value::Long(vec![6]));
        raw.set(t::BITS_PER_SAMPLE, Value::Short(vec![16]));
        raw.set(t::SAMPLES_PER_PIXEL, Value::Short(vec![1]));
        raw.set(t::PHOTOMETRIC, Value::Short(vec![t::photometric::CFA]));
        raw.set(t::COMPRESSION, Value::Short(vec![1]));
        raw.set_image(ImageData::Strips { rows_per_strip: 6, strips: vec![le_words(&cfa_samples())] });
        let mut ifd0 = rgb_ifd(4, 3);
        ifd0.add_sub_ifd(raw);
        assert_eq!(probe(&write(&[ifd0])), Some(RawFormat::OtherTiff));
    }

    /// A stated `CFAPattern` wins over the RGGB default.
    #[test]
    fn cfa_tiff_keeps_a_stated_pattern() {
        let bytes = plain_cfa_tiff(1, le_words(&cfa_samples()), Some([2, 1, 1, 0]));
        assert_eq!(decode(&bytes).unwrap().cfa.unwrap().name(), "BGGR");
    }

    /// The lossless-JPEG coding of the same layout goes through the lossless decoder (one strip for the
    /// whole image, as the 3FR/FFF files have it).
    #[test]
    fn lossless_jpeg_cfa_tiff_decodes() {
        let strip = ljpeg::encode(&cfa_samples(), 8, 6, 1, 16, 1, 0);
        let bytes = plain_cfa_tiff(7, strip, None);
        assert_eq!(probe(&bytes), Some(RawFormat::CfaTiff));
        let r = decode(&bytes).unwrap();
        assert_eq!(r.data, RawData::U16(cfa_samples()));
        assert_eq!(r.cfa.unwrap().name(), "RGGB");
    }

    /// Hasselblad's own lossless-JPEG coding (selection value 8, as in FFF and most compressed 3FR files) of the
    /// same layout decodes: the file is read like the uncompressed one.
    #[test]
    fn selection_value_8_cfa_tiff_decodes() {
        let strip = ljpeg::tests::encode_hasselblad(&cfa_samples(), 8, 6);
        let bytes = plain_cfa_tiff(7, strip, None);
        assert_eq!(probe(&bytes), Some(RawFormat::CfaTiff));
        let r = decode(&bytes).unwrap();
        assert_eq!((r.format, r.width, r.height), (RawFormat::CfaTiff, 8, 6));
        assert_eq!(r.data, RawData::U16(cfa_samples()));
        assert_eq!(r.cfa.unwrap().name(), "RGGB");
        assert_eq!(probe_info(&bytes).unwrap().format, RawFormat::CfaTiff);
    }

    /// A lossless-JPEG scan whose predictor selection value is neither 0 to 7 (T.81) nor 8 (Hasselblad) is not a
    /// coding the lossless decoder knows: the file stays an undecodable raw, with that as the reason, and keeps the
    /// stand-in preview an unsupported container gets.
    #[test]
    fn cfa_tiff_with_an_unknown_predictor_stays_undecodable() {
        let mut strip = ljpeg::encode(&cfa_samples(), 8, 6, 1, 16, 1, 0);
        let sos = strip.windows(2).position(|w| w == [0xff, 0xda]).unwrap();
        let ss = sos + 2 + 2 + 1 + 2;
        assert_eq!(strip[ss], 1, "selection value byte");
        strip[ss] = 9;
        assert!(matches!(ljpeg::decode(&strip, 1 << 20), Err(RawError::Unsupported(w)) if w.contains("selection value 9")));
        let bytes = plain_cfa_tiff(7, strip, None);
        assert_eq!(probe(&bytes), Some(RawFormat::OtherTiff));
        assert!(!RawFormat::OtherTiff.is_supported());
        let Err(RawError::Unsupported(why)) = decode(&bytes) else { panic!("expected Unsupported") };
        assert!(why.contains("lossless JPEG") && why.contains("selection value 9"), "{why}");
    }

    /// Other codings of a CFA IFD (here Deflate) are not claimed by the plain reader.
    #[test]
    fn cfa_tiff_with_another_coding_is_not_claimed() {
        let bytes = plain_cfa_tiff(8, vec![0; 96], None);
        assert_eq!(probe(&bytes), Some(RawFormat::OtherTiff));
    }

    /// A Samsung-branded body whose maker note has a Pentax layout is read by the Pentax reader; another
    /// Samsung file stays with the Samsung format.
    #[test]
    fn samsung_make_with_a_pentax_maker_note_is_pef() {
        let with_note = |note: &[u8], cfa: bool| {
            let mut ifd = rgb_ifd(16, 12);
            if cfa {
                ifd.set(t::PHOTOMETRIC, Value::Short(vec![t::photometric::CFA]));
            }
            ifd.set(t::MAKE, Value::Ascii("SAMSUNG TECHWIN".into()));
            let mut exif = IfdBuilder::new();
            exif.set(t::MAKER_NOTE, Value::Undefined(note.to_vec()));
            ifd.set_child(t::EXIF_IFD, exif);
            write(&[ifd])
        };
        assert_eq!(probe(&with_note(b"AOC\0MM\0\x01\0\0\0\0\0\0", true)), Some(RawFormat::Pef));
        assert_eq!(probe(&with_note(b"PENTAX \0MM\0\0\0\0\0\0\0", true)), Some(RawFormat::Pef));
        assert_eq!(probe(&with_note(b"STMN100\0\0\0\0\0\0\0\0\0", true)), Some(RawFormat::Srw));
        // without raw evidence (an RGB image from such a body) neither reader claims it (#281)
        assert_eq!(probe(&with_note(b"AOC\0MM\0\x01\0\0\0\0\0\0", false)), None);
        assert_eq!(probe(&with_note(b"STMN100\0\0\0\0\0\0\0\0\0", false)), None);
    }

    #[test]
    fn probe_rejects_junk() {
        assert_eq!(probe(b""), None);
        assert_eq!(probe(b"hello world, not a raw"), None);
        assert_eq!(probe(b"\0\0\0\x18ftypcrx \0\0\0\x01"), Some(RawFormat::Cr3));
        assert_eq!(probe(b"FUJIFILMCCD-RAW 0201"), Some(RawFormat::Raf));
        assert!(decode(b"FUJIFILMCCD-RAW 0201").is_err());
        assert_eq!(decode(b"junk"), Err(RawError::NotRaw));
    }

    fn in_tree_layouts() -> Vec<(&'static str, Cfa)> {
        let mut v: Vec<(&'static str, Cfa)> = ["RGGB", "BGGR", "GRBG", "GBRG"].into_iter().filter_map(|n| Cfa::bayer(n).map(|c| (n, c))).collect();
        v.push(("X-Trans", Cfa::xtrans()));
        v
    }

    /// `color_at_signed` is `color_at` wherever both are defined.
    #[test]
    fn color_at_signed_equals_color_at_in_range() {
        for (name, cfa) in in_tree_layouts() {
            for y in 0..3 * cfa.height {
                for x in 0..3 * cfa.width {
                    assert_eq!(cfa.color_at_signed(x as isize, y as isize), cfa.color_at(x, y), "{name} ({x}, {y})");
                }
            }
        }
    }

    /// Negative coordinates continue the pattern to the left and above (known answers on RGGB), and any shift by whole
    /// periods, however far, changes nothing, on every layout.
    #[test]
    fn color_at_signed_is_periodic_for_negative_and_far_coordinates() {
        let rggb = Cfa::bayer("RGGB").expect("RGGB");
        // RGGB: row 0 is R G, row 1 is G B; one pixel left of R(0,0) is G, one up is G, one diagonal up-left is B
        assert_eq!(rggb.color_at_signed(-1, 0), 1);
        assert_eq!(rggb.color_at_signed(0, -1), 1);
        assert_eq!(rggb.color_at_signed(-1, -1), 2);
        assert_eq!(rggb.color_at_signed(-2, -2), 0);
        assert_eq!(rggb.color_at_signed(-3, -2), 1);
        for (name, cfa) in in_tree_layouts() {
            let (pw, ph) = (cfa.width as isize, cfa.height as isize);
            for y in -3 * ph..3 * ph {
                for x in -3 * pw..3 * pw {
                    let here = cfa.color_at_signed(x, y);
                    for (kx, ky) in [(-1isize, 0isize), (0, -1), (1, 1), (-7, 5), (1 << 40, -(1 << 41)), (isize::MAX / pw - 4, isize::MIN / ph + 4)] {
                        assert_eq!(cfa.color_at_signed(x + kx * pw, y + ky * ph), here, "{name} ({x}, {y}) shifted by ({kx}, {ky}) periods");
                    }
                    let (rx, ry) = (x.rem_euclid(pw) as usize, y.rem_euclid(ph) as usize);
                    assert_eq!(here, cfa.pattern[ry * cfa.width + rx], "{name} ({x}, {y})");
                }
            }
            // the extremes of the type are ordinary positions, not a panic or a wrap
            for (x, y) in [(isize::MIN, isize::MIN), (isize::MAX, isize::MAX), (isize::MIN, isize::MAX), (isize::MAX, isize::MIN)] {
                assert!(cfa.color_at_signed(x, y) <= 2, "{name} ({x}, {y})");
            }
        }
    }

    /// Bayer is a checkerboard of greens: all four real orders, and nothing else. Every other arrangement of one red,
    /// one blue and two greens in a 2 × 2 cell has its greens in a row or a column, which no Bayer demosaic reads
    /// correctly. The same colours in other counts, other sizes, short patterns and colour 3 are no Bayer either.
    #[test]
    fn is_bayer_is_a_checkerboard_of_greens() {
        let cell = |p: &[u8]| Cfa { width: 2, height: 2, pattern: p.to_vec() };
        for name in ["RGGB", "BGGR", "GRBG", "GBRG"] {
            assert!(Cfa::bayer(name).expect(name).is_bayer(), "{name}");
        }
        // every placement of {R, G, G, B} in the cell: 12, of which exactly the 4 with the greens diagonal are Bayer
        let (mut bayer, mut all) = (0, 0);
        for a in 0..3u8 {
            for b in 0..3u8 {
                for c in 0..3u8 {
                    for d in 0..3u8 {
                        let mut counts = [0; 3];
                        [a, b, c, d].iter().for_each(|&v| counts[v as usize] += 1);
                        if counts != [1, 2, 1] {
                            continue;
                        }
                        all += 1;
                        let diagonal = (a == 1 && d == 1) || (b == 1 && c == 1);
                        assert_eq!(cell(&[a, b, c, d]).is_bayer(), diagonal, "{a}{b}{c}{d}");
                        bayer += usize::from(diagonal);
                    }
                }
            }
        }
        assert_eq!((all, bayer), (12, 4));
        // the stripe layouts by name: greens in a column (RGBG, BGRG) and in a row (RBGG, GGRB, ...)
        for p in [[0u8, 1, 2, 1], [2, 1, 0, 1], [1, 0, 1, 2], [1, 2, 1, 0], [0, 2, 1, 1], [2, 0, 1, 1], [1, 1, 0, 2], [1, 1, 2, 0]] {
            assert!(!cell(&p).is_bayer(), "{p:?}");
        }
        // wrong colour counts, a fourth colour, wrong sizes, a pattern that is not width × height long
        for p in [[0u8, 0, 1, 2], [1, 1, 1, 1], [0, 1, 1, 3], [0, 1, 3, 2]] {
            assert!(!cell(&p).is_bayer(), "{p:?}");
        }
        assert!(!Cfa::xtrans().is_bayer());
        assert!(!Cfa { width: 2, height: 2, pattern: vec![0, 1, 1] }.is_bayer());
        assert!(!Cfa { width: 2, height: 2, pattern: vec![0, 1, 1, 2, 1] }.is_bayer());
        assert!(!Cfa { width: 4, height: 1, pattern: vec![0, 1, 1, 2] }.is_bayer());
        assert!(!Cfa { width: 1, height: 4, pattern: vec![0, 1, 1, 2] }.is_bayer());
        assert!(!Cfa { width: 0, height: 0, pattern: vec![] }.is_bayer());
        // shifting a Bayer pattern (a crop to an odd offset) keeps it Bayer; shifting a stripe keeps it a stripe
        for name in ["RGGB", "BGGR", "GRBG", "GBRG"] {
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1), (3, 5)] {
                assert!(Cfa::bayer(name).expect(name).shifted(dx, dy).is_bayer(), "{name} {dx},{dy}");
            }
        }
        assert!(!cell(&[0, 1, 2, 1]).shifted(1, 1).is_bayer());
    }
}

#[cfg(test)]
mod checked_arithmetic_tests {
    use super::*;

    /// The shared "claimed samples against coded bytes" bound: `bytes * per_byte + free` samples are allowed, one more
    /// is not, and a hostile count or byte count cannot wrap the comparison.
    /// The bit form is exact at its ceiling (8 / 6 samples a byte: 8 samples need 6 bytes, not 5), at a few sizes and
    /// rates, and refuses exactly what the per-byte form does where the rate is a whole number a byte.
    #[test]
    fn implausible_for_bits_is_exact_at_the_ceiling() {
        // 6 bits a sample: 4 samples per 3 bytes
        for bytes in [0u64, 1, 2, 3, 6, 7, 1000, 1 << 30] {
            let at = bytes * 4 / 3; // the most samples `bytes` hold at 6 bits each
            assert!(!implausible_for_bits(at, bytes, 6), "{bytes} bytes: {at} samples is the ceiling");
            assert!(implausible_for_bits(at + 1, bytes, 6), "{bytes} bytes: one over");
            assert!(at == 0 || !implausible_for_bits(at - 1, bytes, 6), "{bytes} bytes: one under");
        }
        assert!(!implausible_for_bits(8, 6, 6) && implausible_for_bits(8, 5, 6), "8 samples: 6 bytes yes, 5 no");
        assert!(!implausible_for_bits(0, 0, 6) && implausible_for_bits(1, 0, 6), "nothing from nothing; a sample from no bytes");
        assert!(!implausible_for_bits(2, 1, 3) && implausible_for_bits(3, 1, 3), "3 bits a sample: 8/3 a byte, 2 fit in one, not 3");
        assert!(!implausible_for_bits(8, 3, 3) && implausible_for_bits(9, 3, 3), "...and 8 in 3 bytes, not 9");
        // a whole number a byte agrees with the per-byte form with no free allowance (1 bit a sample = 8 a byte)
        for (samples, bytes) in [(0u64, 0u64), (8, 1), (9, 1), (800, 100), (801, 100), (u64::MAX, 1)] {
            assert_eq!(implausible_for_bits(samples, bytes, 1), implausible_for_bytes(samples, bytes, 8, 0), "{samples} in {bytes}");
        }
        // saturating: a hostile count cannot wrap into plausibility
        assert!(implausible_for_bits(u64::MAX, 1 << 40, 6) && implausible_for_bits(u64::MAX / 2, 1, 6));
        assert!(!implausible_for_bits(u64::MAX, u64::MAX, 1), "all the bytes there are");
        let refuse = || RawError::Corrupt("short".into());
        assert_eq!(check_samples_fit_bits(8, 6, 6, refuse), Ok(()));
        assert_eq!(check_samples_fit_bits(8, 5, 6, refuse), Err(RawError::Corrupt("short".into())));
    }

    #[test]
    fn implausible_for_bytes_is_exact_at_the_allowance() {
        let (per_byte, free) = (7u64, 100u64);
        let allowed = 10 * per_byte + free;
        assert!(!implausible_for_bytes(allowed, 10, per_byte, free), "exactly the allowance");
        assert!(implausible_for_bytes(allowed + 1, 10, per_byte, free), "one over");
        assert!(!implausible_for_bytes(allowed - 1, 10, per_byte, free), "one under");
        assert!(!implausible_for_bytes(free, 0, per_byte, free) && implausible_for_bytes(free + 1, 0, per_byte, free), "no bytes: the free part");
        assert!(!implausible_for_bytes(0, 0, 0, 0), "nothing from nothing");
        assert!(implausible_for_bytes(1, 0, 0, 0), "a sample from no bytes and no allowance");
        // saturation: u64::MAX bytes at any rate allow every count, and u64::MAX samples are refused from few bytes
        assert!(!implausible_for_bytes(u64::MAX, u64::MAX, 2, 0));
        assert!(implausible_for_bytes(u64::MAX, 1, per_byte, free));
        // the wrapper hands back the codec's own error, and only when the helper says so
        let err = || RawError::Corrupt("mine".into());
        assert_eq!(check_samples_fit_bytes(allowed, 10, per_byte, free, err), Ok(()));
        assert_eq!(check_samples_fit_bytes(allowed + 1, 10, per_byte, free, err), Err(RawError::Corrupt("mine".into())));
    }

    #[test]
    fn checked_pixel_count_accepts_up_to_the_cap_and_rejects_wraps() {
        // 65536 × 65536 = 2^32 wraps to 0 on wasm32 usize; u64 math keeps it exact.
        assert_eq!(checked_pixel_count(65536, 65536), None);
        assert_eq!(checked_pixel_count(65536, 65537), None);
        // u32::MAX × 2 wraps on 32-bit usize.
        assert_eq!(checked_pixel_count(u64::from(u32::MAX), 2), None);
        // inputs wider than a 32-bit usize reach the gate untruncated (2^40 × 2^40 overflows u64).
        assert_eq!(checked_pixel_count(1 << 40, 1 << 40), None);
        // over the cap (whichever pointer width this is built for) rejected, and at it accepted
        let cap = MAX_SAMPLES as u64;
        assert_eq!(checked_pixel_count(cap + 1, 1), None);
        assert_eq!(checked_pixel_count(1, cap + 1), None);
        assert_eq!(checked_pixel_count(cap, 1), Some(cap));
        assert_eq!(checked_pixel_count(1, cap), Some(cap));
        assert_eq!(checked_pixel_count(1 << 13, cap >> 13), Some(cap));
        assert_eq!(checked_pixel_count(1 << 13, (cap >> 13) + 1), None);
        assert_eq!(checked_pixel_count(0, 1), None, "an empty picture is none");
        // checked pixel count small accepted
        {
            assert_eq!(checked_pixel_count(100, 100), Some(10_000));
            assert_eq!(checked_pixel_count(1, 1), Some(1));
            assert_eq!(checked_pixel_count(0, 100), None);
            assert_eq!(checked_pixel_count(100, 0), None);
        }
    }
}
