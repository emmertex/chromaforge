//! The Exif block of a TIFF export (FX-188). A TIFF file has no Exif blob: its IFD0 holds the block's IFD0 tags (make,
//! model, artist, copyright, description, date, orientation) and points at an Exif IFD (capture settings, lens) and a
//! GPS IFD of its own. The block an encoder is given (`EncodeMeta::exif`, as `lcc_meta::write_exif` writes it) is
//! read with `lcc-tiff` and its entries are written again where the `tiff` encoder puts them.
//!
//! What a block's IFDs carry, and where each goes:
//! - IFD0 entries: into the image's IFD0, except the pointer tags (the file gets its own) and the image layout,
//!   resolution, ICC profile and XMP ([`NOT_COPIED`]: the encoder writes the file's).
//! - Exif IFD (34665) and GPS IFD (34853): written as directories of their own, pointed at from IFD0. Every entry is
//!   copied as typed; a maker note goes as its bytes (`write_exif` writes none).
//! - Interoperability IFD (40965), SubIFDs (330) and later IFDs (a thumbnail): left out, as are IFD-typed values.
//!   `write_exif` writes none of them; their offsets point into the block, not the file.

use crate::{Error, Result};
use lcc_tiff::{Value, tags as t};
use std::io::{Seek, Write};
use tiff::encoder::{DirectoryEncoder, TiffEncoder, TiffKind};
use tiff::tags::{Tag, Type};

/// The tags of the block's IFD0 that are not copied: the pointers (the file gets its own), and the image layout,
/// resolution, profile and XMP, which the encoder writes for the file (a block taken from a whole TIFF file would
/// otherwise describe that file's image).
const NOT_COPIED: [u16; 27] = [
    t::EXIF_IFD,
    t::GPS_IFD,
    t::INTEROP_IFD,
    t::SUB_IFDS,
    t::NEW_SUBFILE_TYPE,
    t::IMAGE_WIDTH,
    t::IMAGE_LENGTH,
    t::BITS_PER_SAMPLE,
    t::COMPRESSION,
    t::PHOTOMETRIC,
    t::STRIP_OFFSETS,
    t::SAMPLES_PER_PIXEL,
    t::ROWS_PER_STRIP,
    t::STRIP_BYTE_COUNTS,
    t::PLANAR_CONFIGURATION,
    t::PREDICTOR,
    t::TILE_WIDTH,
    t::TILE_LENGTH,
    t::TILE_OFFSETS,
    t::TILE_BYTE_COUNTS,
    t::EXTRA_SAMPLES,
    t::SAMPLE_FORMAT,
    t::X_RESOLUTION,
    t::Y_RESOLUTION,
    t::RESOLUTION_UNIT,
    t::XMP,
    t::ICC_PROFILE,
];

/// An Exif block's entries, sorted for a TIFF file.
pub(crate) struct TiffExif {
    /// IFD0's own tags, written into the image's IFD0.
    ifd0: Vec<(u16, Value)>,
    exif: Vec<(u16, Value)>,
    gps: Vec<(u16, Value)>,
}

/// Where [`TiffExif::write_directories`] put the Exif and GPS IFDs.
pub(crate) struct Pointers {
    exif: Option<u32>,
    gps: Option<u32>,
}

impl TiffExif {
    /// Read `block` (a TIFF stream, with or without the `Exif\0\0` prefix). A block that doesn't read is an error: the
    /// file is not written without the metadata it was asked to carry.
    pub(crate) fn parse(block: &[u8]) -> Result<Self> {
        let block = block.strip_prefix(b"Exif\0\0").unwrap_or(block);
        let tiff = lcc_tiff::Tiff::parse(block).map_err(|e| Error::Encode(format!("TIFF: the Exif metadata does not read ({e})")))?;
        let Some(ifd0) = tiff.ifds.first() else {
            return Err(Error::Encode("TIFF: the Exif metadata has no IFD".into()));
        };
        let entries = |ifd: &lcc_tiff::Ifd, skip: &[u16]| -> Vec<(u16, Value)> {
            // an IFD-typed value is an offset into the block, meaningless in the file
            ifd.entries
                .iter()
                .filter(|e| !skip.contains(&e.tag) && !matches!(e.value, Value::Ifd(_) | Value::Ifd8(_)))
                .map(|e| (e.tag, e.value.clone()))
                .collect()
        };
        let pointers = [t::EXIF_IFD, t::GPS_IFD, t::INTEROP_IFD, t::SUB_IFDS];
        Ok(Self {
            ifd0: entries(ifd0, &NOT_COPIED),
            exif: ifd0.exif.as_deref().map(|i| entries(i, &pointers)).unwrap_or_default(),
            gps: ifd0.gps.as_deref().map(|i| entries(i, &pointers)).unwrap_or_default(),
        })
    }

    /// Write the Exif and GPS IFDs (those with entries) as directories outside the image chain; returns where they
    /// are, for [`Self::write_ifd0`].
    pub(crate) fn write_directories<W: Write + Seek, K: TiffKind<OffsetType = u32>>(&self, enc: &mut TiffEncoder<W, K>) -> Result<Pointers> {
        let mut dir = |entries: &[(u16, Value)]| -> Result<Option<u32>> {
            if entries.is_empty() {
                return Ok(None);
            }
            let mut d = enc.extra_directory().map_err(tiff_error)?;
            put(&mut d, entries)?;
            Ok(Some(d.finish_with_offsets().map_err(tiff_error)?.offset))
        };
        Ok(Pointers { exif: dir(&self.exif)?, gps: dir(&self.gps)? })
    }

    /// Write IFD0's tags and the pointers to the directories [`Self::write_directories`] wrote into the image's IFD.
    pub(crate) fn write_ifd0<W: Write + Seek, K: TiffKind>(&self, ifd: &mut DirectoryEncoder<'_, W, K>, at: &Pointers) -> Result<()> {
        put(ifd, &self.ifd0)?;
        for (tag, offset) in [(Tag::ExifDirectory, at.exif), (Tag::GpsDirectory, at.gps)] {
            if let Some(offset) = offset {
                ifd.write_tag(tag, offset).map_err(tiff_error)?;
            }
        }
        Ok(())
    }
}

fn tiff_error(e: tiff::TiffError) -> Error {
    Error::Encode(format!("TIFF: {e}"))
}

/// Write `entries` into `dir` as they are typed in the block.
fn put<W: Write + Seek, K: TiffKind>(dir: &mut DirectoryEncoder<'_, W, K>, entries: &[(u16, Value)]) -> Result<()> {
    for (tag, value) in entries {
        let (ty, bytes) = native(value).ok_or_else(|| Error::Encode(format!("TIFF: Exif tag {tag} has a type a classic TIFF can't hold")))?;
        let entry = dir.write_entry_bytes(ty, &bytes).map_err(tiff_error)?;
        dir.extend_from(&tiff::Directory::from_iter([(Tag::from_u16_exhaustive(*tag), entry)]));
    }
    Ok(())
}

/// `value` as the `tiff` encoder's field type and bytes, in the byte order it writes (the machine's own). Text keeps its
/// bytes as they are (UTF-8 where the user typed more than ASCII, as the JPEG's block does), NUL-terminated. `None`
/// for the 64-bit and IFD types, which a classic TIFF's Exif has none of.
fn native(value: &Value) -> Option<(Type, Vec<u8>)> {
    fn ne<T: Copy, const N: usize>(v: &[T], bytes: impl Fn(T) -> [u8; N]) -> Vec<u8> {
        v.iter().flat_map(|&x| bytes(x)).collect()
    }
    Some(match value {
        Value::Byte(v) => (Type::BYTE, v.clone()),
        Value::Undefined(v) => (Type::UNDEFINED, v.clone()),
        Value::SByte(v) => (Type::SBYTE, ne(v, i8::to_ne_bytes)),
        Value::Ascii(s) => (Type::ASCII, s.bytes().chain([0]).collect()),
        Value::Short(v) => (Type::SHORT, ne(v, u16::to_ne_bytes)),
        Value::SShort(v) => (Type::SSHORT, ne(v, i16::to_ne_bytes)),
        Value::Long(v) => (Type::LONG, ne(v, u32::to_ne_bytes)),
        Value::SLong(v) => (Type::SLONG, ne(v, i32::to_ne_bytes)),
        Value::Rational(v) => (Type::RATIONAL, v.iter().flat_map(|&(n, d)| [n.to_ne_bytes(), d.to_ne_bytes()]).flatten().collect()),
        Value::SRational(v) => (Type::SRATIONAL, v.iter().flat_map(|&(n, d)| [n.to_ne_bytes(), d.to_ne_bytes()]).flatten().collect()),
        Value::Float(v) => (Type::FLOAT, ne(v, f32::to_ne_bytes)),
        Value::Double(v) => (Type::DOUBLE, ne(v, f64::to_ne_bytes)),
        Value::Ifd(_) | Value::Long8(_) | Value::SLong8(_) | Value::Ifd8(_) => return None,
    })
}
