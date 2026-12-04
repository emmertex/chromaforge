//! DNG raw-image digests: Library ▸ Validate DNG Files.
//!
//! A DNG can carry an MD5 of its raw pixels (`NewRawImageDigest`, DNG 1.4; `RawImageDigest`, 1.0). Recomputing it from the
//! decoded pixels and comparing tells whether the raw data survived a copy, a sync or a disk: a damaged tile decodes to
//! different samples, and the digest no longer matches. The digest is a property of the samples, not of the compressed
//! bytes, so it holds across lossless recompression too.
//!
//! - `RawImageDigest` (tag 50972; DNG specification): the MD5 of all samples in row-column order, each zero-padded to 16
//!   bits (8- and 16-bit data), little-endian, the samples of a pixel interleaved as stored.
//! - `NewRawImageDigest` (tag 51111): the specification only says the algorithm is "documented in the DNG SDK source", which
//!   was not read. It was found by black-box comparison against a camera-written DNG (a Leica M, lossless JPEG,
//!   16-bit CFA, 256 x 256 tiles), whose stored digest equals the MD5 of the concatenated MD5 digests of the image's
//!   256 x 256 tiles, taken left to right, top to bottom, each tile (clipped at the right and bottom edges) hashed as
//!   its rows of 16-bit little-endian samples. Only that one file could be compared, so the tile size is held as 256, with
//!   the file's own tiling also accepted when it differs, and a mismatch counts as damage only for the layout the
//!   comparison covered (one sample per pixel, more than 8 bits); any other layout is reported as unverifiable.
//!
//! Never panics on malformed input: a file that cannot be parsed or decoded is reported, not unwound.

use lcc_hash::{Md5, Md5Digest};
use lcc_tiff::tags as t;
use lcc_tiff::{Tiff, TiffError};

use crate::tiffraw::{Packing, read_image};
use crate::{RawData, RawError};

/// `RawImageDigest` (DNG 1.0).
pub const RAW_IMAGE_DIGEST: u16 = 50972;
/// `NewRawImageDigest` (DNG 1.4).
pub const NEW_RAW_IMAGE_DIGEST: u16 = 51111;
/// The tile size of [`new_raw_image_digest`] the one real file compared against used.
const DIGEST_TILE: usize = 256;

/// Which stored digest a file was checked against.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DigestKind {
    NewRawImage,
    RawImage,
}

/// The outcome for one file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DngCheck {
    /// The raw data hashes to a stored digest.
    Intact(DigestKind),
    /// The stored digest does not match the raw data, or the raw data (or the file structure) cannot be read at all.
    Damaged(String),
    /// Nothing to compare against, or a layout this check does not cover: not a verdict either way.
    Unverifiable(String),
}

/// What one IFD says about a digest tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stored {
    Absent,
    /// The tag is there but is not a 16-byte MD5 (`len` bytes): damage to the tag, not a raw-data verdict.
    Malformed {
        len: usize,
    },
    Valid([u8; 16]),
}

fn stored(ifd: &lcc_tiff::Ifd, tag: u16) -> Stored {
    match ifd.bytes(tag) {
        None => Stored::Absent,
        Some(b) => <[u8; 16]>::try_from(b).map_or(Stored::Malformed { len: b.len() }, Stored::Valid),
    }
}

/// The digest `tag` in the first of `ifds` that carries a well-formed one, else the first malformed one, else absent.
fn stored_in(ifds: [&lcc_tiff::Ifd; 2], tag: u16) -> Stored {
    let all = ifds.map(|i| stored(i, tag));
    all.iter()
        .find(|s| matches!(s, Stored::Valid(_)))
        .or_else(|| all.iter().find(|s| matches!(s, Stored::Malformed { .. })))
        .copied()
        .unwrap_or(Stored::Absent)
}

fn feed(samples: &[u16], md5: &mut Md5) {
    let mut buf = Vec::with_capacity(samples.len().min(1 << 15) * 2);
    for chunk in samples.chunks(1 << 15) {
        buf.clear();
        for s in chunk {
            buf.extend_from_slice(&s.to_le_bytes());
        }
        md5.update(&buf);
    }
}

/// `RawImageDigest` of decoded samples. Floating-point data is hashed as 32-bit little-endian floats.
pub fn raw_image_digest(data: &RawData) -> Md5Digest {
    let mut md5 = Md5::new();
    match data {
        RawData::U16(v) => feed(v, &mut md5),
        RawData::F32(v) => {
            for chunk in v.chunks(1 << 14) {
                let buf: Vec<u8> = chunk.iter().flat_map(|s| s.to_le_bytes()).collect();
                md5.update(&buf);
            }
        }
    }
    md5.finish()
}

/// `NewRawImageDigest` of `width x height` pixels of `cpp` samples each: the MD5 of the MD5s of the `tile x tile` tiles
/// (see the module docs). `None` when the dimensions do not fit `samples` or a tile is empty.
pub fn new_raw_image_digest(samples: &[u16], width: usize, height: usize, cpp: usize, tile_w: usize, tile_h: usize) -> Option<Md5Digest> {
    if width == 0 || height == 0 || cpp == 0 || tile_w == 0 || tile_h == 0 || width.checked_mul(height)?.checked_mul(cpp)? != samples.len() {
        return None;
    }
    let mut outer = Md5::new();
    for ty in (0..height).step_by(tile_h) {
        for tx in (0..width).step_by(tile_w) {
            let mut tile = Md5::new();
            for y in ty..ty.saturating_add(tile_h).min(height) {
                let from = (y * width + tx) * cpp;
                let to = (y * width + tx.saturating_add(tile_w).min(width)) * cpp;
                feed(samples.get(from..to)?, &mut tile);
            }
            outer.update(&tile.finish().0);
        }
    }
    Some(outer.finish())
}

/// A mismatch of `NewRawImageDigest` is damage only for a layout that was compared against a real file: one sample per pixel
/// and more than this many bits (see the module docs); any other layout is reported as unverifiable.
const NEW_DIGEST_TRUSTED_ABOVE_BITS: u16 = 8;

/// Whether a `NewRawImageDigest` mismatch is trusted to mean damage for `cpp` samples per pixel of `bits` bits.
fn new_digest_is_trusted(cpp: usize, bits: u16) -> bool {
    cpp == 1 && bits > NEW_DIGEST_TRUSTED_ABOVE_BITS
}

/// The verdict for a read that failed: a layout or size this decoder does not handle (`Unsupported`, `Limit`) says nothing
/// about the file and is unverifiable; everything else (truncated or inconsistent data) is damage.
fn unreadable(what: &str, e: RawError) -> DngCheck {
    match e {
        RawError::Unsupported(_) | RawError::Limit(_) | RawError::Tiff(TiffError::Limit(_)) => DngCheck::Unverifiable(format!("{what}: {e}")),
        _ => DngCheck::Damaged(format!("{what}: {e}")),
    }
}

/// Check one file's raw data against the digest it carries.
pub fn check_dng(bytes: &[u8]) -> DngCheck {
    let tiff = match Tiff::parse(bytes) {
        Ok(t) => t,
        Err(e) => return DngCheck::Damaged(format!("not a readable TIFF/DNG: {e}")),
    };
    let Some(ifd0) = tiff.ifds.first() else { return DngCheck::Damaged("no image directory".into()) };
    if !ifd0.contains(t::DNG_VERSION) {
        return DngCheck::Unverifiable("not a DNG (no DNGVersion)".into());
    }
    let Some(raw) = crate::dng::raw_ifd(&tiff) else { return DngCheck::Damaged("no full-resolution raw image".into()) };
    // the digests live in IFD 0 (also the raw IFD, for a DNG whose raw data is the main image)
    let (new_tag, old_tag) = (stored_in([ifd0, raw], NEW_RAW_IMAGE_DIGEST), stored_in([ifd0, raw], RAW_IMAGE_DIGEST));
    let valid = |s: Stored| match s {
        Stored::Valid(d) => Some(d),
        _ => None,
    };
    let (new, old) = (valid(new_tag), valid(old_tag));
    if new.is_none() && old.is_none() {
        let malformed = [new_tag, old_tag].into_iter().find_map(|s| match s {
            Stored::Malformed { len } => Some(len),
            _ => None,
        });
        return DngCheck::Unverifiable(match malformed {
            Some(len) => format!("the raw-image digest tag is malformed ({len} bytes, not 16)"),
            None => "the file carries no raw-image digest".into(),
        });
    }
    // the layout the decoder reads (the understated-strip repair included): the digest is of those samples
    let info = match crate::dng::raw_image_info(bytes, raw) {
        Ok(i) => i,
        Err(e) => return unreadable("raw image description unreadable", e),
    };
    // layouts whose stored samples are not what the digest was taken over: lossy compression keeps a decoded
    // approximation (a DCT stream in compression 7 as well: Blackmagic's lossy CinemaDNG), floating-point data may be half
    // precision, and an interleaved raster is a permutation. (VC-5, GoPro GPR, is read by the DNG decoder alone: the read
    // below says `Unsupported`, which is unverifiable too.)
    if matches!(info.compression, t::compression::LOSSY_JPEG | t::compression::JPEG_XL) {
        return DngCheck::Unverifiable("lossy compression: the original samples are not stored".into());
    }
    if info.compression == t::compression::JPEG
        && info
            .chunks(bytes.len() as u64)
            .first()
            .and_then(|c| lcc_tiff::image::chunk_bytes(bytes, c))
            .is_some_and(|src| crate::tiffraw::jpeg_coding(src) == crate::tiffraw::JpegCoding::Dct)
    {
        return DngCheck::Unverifiable("lossy compression: the original samples are not stored (DCT JPEG)".into());
    }
    if info.sample_format == 3 {
        return DngCheck::Unverifiable("floating-point raw data".into());
    }
    let (rows, cols) = crate::dng::interleave_factors(raw);
    if rows > 1 || cols > 1 {
        return DngCheck::Unverifiable("interleaved raw data".into());
    }
    let data = match read_image(bytes, &info, tiff.order, Packing::Msb) {
        Ok(d) => d,
        Err(e) => return unreadable("raw data unreadable", e),
    };
    let RawData::U16(samples) = &data else { return DngCheck::Unverifiable("floating-point raw data".into()) };
    let (w, h, cpp) = (info.width as usize, info.height as usize, info.samples_per_pixel.max(1) as usize);

    let mut damaged = None;
    let mut unsure = None;
    if let Some(want) = new {
        let (tw, th) = match info.layout {
            lcc_tiff::image::Layout::Tiles { tile_width, tile_height } => (tile_width as usize, tile_height as usize),
            _ => (DIGEST_TILE, DIGEST_TILE),
        };
        let mut tilings = vec![(DIGEST_TILE, DIGEST_TILE)];
        if (tw, th) != (DIGEST_TILE, DIGEST_TILE) {
            tilings.push((tw, th));
        }
        let mut got = None;
        for (a, b) in tilings {
            let d = new_raw_image_digest(samples, w, h, cpp, a, b);
            if d.is_some_and(|d| d.0 == want) {
                return DngCheck::Intact(DigestKind::NewRawImage);
            }
            got = got.or(d);
        }
        match got {
            // only the layout compared against real files is trusted to call a mismatch damage
            Some(got) if new_digest_is_trusted(cpp, info.bits()) => {
                damaged = Some(format!("raw data does not match its NewRawImageDigest (stored {}, computed {got})", Md5Digest(want)));
            }
            Some(_) => unsure = Some("the NewRawImageDigest of this layout (several samples per pixel or 8-bit) is not checked".to_string()),
            None => unsure = Some("the NewRawImageDigest could not be computed for this layout".to_string()),
        }
    }
    if let Some(want) = old {
        let got = raw_image_digest(&data);
        // a match of the older digest, the one defined by the specification itself, is proof the samples are the ones
        // written, whatever a mismatching NewRawImageDigest (an inferred algorithm) said
        if got.0 == want {
            return DngCheck::Intact(DigestKind::RawImage);
        }
        damaged = damaged.or_else(|| Some(format!("raw data does not match its RawImageDigest (stored {}, computed {got})", Md5Digest(want))));
    }
    match (damaged, unsure) {
        (Some(why), _) => DngCheck::Damaged(why),
        (None, why) => DngCheck::Unverifiable(why.unwrap_or_else(|| "no digest could be compared".into())),
    }
}
