//! Photoshop layer data embedded in TIFFs (tags 37724 `ImageSourceData` and 34377).
//!
//! 37724: `"Adobe Photoshop Document Data Block\0"` (or `V0002\0` for PSB 8-byte lengths) +
//! 4-byte-padded tagged blocks (`Layr`/`Lr16`/`Lr32`, `LMsk`, etc.).
//! 34377: PSD image resources (`8BIM` blocks, no section length).
//!
//! Intel (`II`) TIFFs reverse signatures/keys (`MIB8`, `ryaL`) and store integers/doubles LE,
//! while pixel samples stay BE and RLE row counts follow container order (per `psdtags`).
//! Unknown LE blocks keep `MIB8`/`46B8` verbatim for round-trip; saving to the opposite order
//! drops them with a warning.

use crate::descriptor::MAX_DEPTH;
use crate::error::{PsdError, Result};
use crate::file::{GlobalLayerMask, LayerInfoPlacement, PsdFile};
use crate::header::{Header, Version};
use crate::image_data::ImageData;
use crate::io::{Reader, WriteExt};
use crate::layer::{LayerInfo, LayerMask, mask_parameter_bytes};
use crate::resources::ImageResource;
use crate::tagged::{TaggedBlock, read_blocks_with, uses_long_length};

/// The byte order of a TIFF container (and so of the Photoshop data inside it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ByteOrder {
    /// Motorola order (`MM`); the PSD byte order.
    #[default]
    Big,
    /// Intel order (`II`).
    Little,
}

impl ByteOrder {
    fn is_little(self) -> bool {
        matches!(self, ByteOrder::Little)
    }
}

/// Header string of 37724 data with PSD-sized (4-byte) lengths.
pub const SIGNATURE: &[u8; 36] = b"Adobe Photoshop Document Data Block\0";
/// Header string of 37724 data with PSB-sized (8-byte) lengths for the long keys.
pub const SIGNATURE_PSB: &[u8; 36] = b"Adobe Photoshop Document Data V0002\0";

/// The layer-info block key Photoshop uses for a bit depth.
pub fn layer_info_key(depth: u16) -> [u8; 4] {
    match depth {
        16 => *b"Lr16",
        32 => *b"Lr32",
        _ => *b"Layr",
    }
}

/// The contents of an `ImageSourceData` tag, in the big-endian PSD model.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ImageSourceData {
    /// PSD (4-byte lengths) or PSB (8-byte lengths for the long keys).
    pub version: Version,
    /// The byte order the data was read in (what [`Self::to_bytes`] should normally write back).
    pub byte_order: ByteOrder,
    /// The layers, from the `Layr` / `Lr16` / `Lr32` block.
    pub layer_info: Option<LayerInfo>,
    /// Which key held the layer info (`Layr` when there was none).
    pub layer_info_key: [u8; 4],
    /// The `LMsk` block.
    pub global_layer_mask: Option<GlobalLayerMask>,
    /// Every other block, in stored order.
    pub global_blocks: Vec<TaggedBlock>,
    /// Bytes after the last block that do not form a block.
    pub trailing: Vec<u8>,
}

impl Default for ImageSourceData {
    fn default() -> Self {
        ImageSourceData {
            version: Version::Psd,
            byte_order: ByteOrder::Big,
            layer_info: None,
            layer_info_key: *b"Layr",
            global_layer_mask: None,
            global_blocks: Vec::new(),
            trailing: Vec::new(),
        }
    }
}

fn block_order(rest: &[u8]) -> Result<ByteOrder> {
    match rest.get(..4) {
        None | Some(b"8BIM") | Some(b"8B64") => Ok(ByteOrder::Big),
        Some(b"MIB8") | Some(b"46B8") => Ok(ByteOrder::Little),
        Some(other) => Err(PsdError::InvalidSignature {
            expected: "8BIM or MIB8 (Photoshop image source data block)",
            found: [other[0], other[1], other[2], other[3]],
        }),
    }
}

impl ImageSourceData {
    /// Parses tag 37724; returns data and warnings for dropped unconvertible blocks.
    pub fn from_bytes(data: &[u8]) -> Result<(Self, Vec<String>)> {
        let (version, rest) = match data.get(..36) {
            Some(s) if s == SIGNATURE => (Version::Psd, &data[36..]),
            Some(s) if s == SIGNATURE_PSB => (Version::Psb, &data[36..]),
            _ => return Err(PsdError::invalid("not Photoshop image source data (missing \"Adobe Photoshop Document Data Block\")")),
        };
        let byte_order = block_order(rest)?;
        let mut warnings = Vec::new();
        let big;
        let rest = if byte_order.is_little() {
            let (b, w) = transcode::transcode_blocks(rest, version, ByteOrder::Little, ByteOrder::Big)?;
            warnings = w;
            big = b;
            &big[..]
        } else {
            rest
        };
        // Blocks in a TIFF are padded to 4 (`to_bytes` writes them that way), so the padding
        // that follows a block before opaque trailing bytes is read to a multiple of 4 too: with
        // 2 the rest of it would be taken as trailing data and written out again, growing the
        // data by up to 2 bytes on every parse and write.
        let (mut blocks, trailing) = read_blocks_with(&mut Reader::new(rest), version, 4, |_, _, _, _, _| false)?;
        // Zero padding is the canonical default here, as even-length padding is in a PSD.
        for b in &mut blocks {
            if b.padding.as_ref().is_some_and(|p| p.len() <= 3 && p.iter().all(|&x| x == 0)) {
                b.padding = None;
            }
        }
        // A block kept in little-endian layout (marker signature) was not converted, so it is
        // not parsed as the big-endian model: it stays a global block, written back as it was.
        let is_layer_info = |b: &TaggedBlock| !b.is_foreign_order() && matches!(&b.key, b"Layr" | b"Lr16" | b"Lr32");
        let is_mask = |b: &TaggedBlock| !b.is_foreign_order() && &b.key == b"LMsk";
        let mut layer_info = None;
        let mut layer_info_key = *b"Layr";
        if let Some(i) = blocks.iter().position(is_layer_info) {
            let b = blocks.remove(i);
            layer_info = Some(LayerInfo::read_body(&b.data, version)?);
            layer_info_key = b.key;
        }
        let global_layer_mask = blocks.iter().position(is_mask).map(|i| GlobalLayerMask { data: blocks.remove(i).data });
        // The model holds one layer info and one mask; a second of either stays a global block
        // (written after them, so the stored order is not kept), and the caller is told.
        if layer_info.is_some() && blocks.iter().any(is_layer_info) {
            warnings.push(
                "more than one layer-info block (Layr, Lr16 or Lr32): the first is the layer info, the others are kept as global blocks".to_string(),
            );
        }
        if global_layer_mask.is_some() && blocks.iter().any(is_mask) {
            warnings.push("more than one LMsk block: the first is the global layer mask, the others are kept as global blocks".to_string());
        }
        Ok((ImageSourceData { version, byte_order, layer_info, layer_info_key, global_layer_mask, global_blocks: blocks, trailing }, warnings))
    }

    /// Serializes the data in `order`. Returns the bytes and warnings about blocks that were
    /// dropped because they could not be converted to a little-endian layout.
    pub fn to_bytes(&self, order: ByteOrder) -> Result<(Vec<u8>, Vec<String>)> {
        let version = self.version;
        let mut body = Vec::new();
        if let Some(info) = &self.layer_info {
            // Pad to 4 without cloning the layers (and all their pixel data) just to set `padding`.
            let pad = info.pad_len(version, 4)?;
            let mut data = Vec::new();
            data.try_reserve(info.channel_data_len().saturating_add(pad))
                .map_err(|_| PsdError::LimitExceeded("not enough memory for the layer data"))?;
            info.write_unpadded(&mut data, version)?;
            data.resize(data.len() + pad, 0);
            padded_block(self.layer_info_key, data).write(&mut body, version, 4)?;
        }
        // Blocks without explicit padding are padded to 4 as they are written (alignment 4), so
        // the global mask and blocks are written from the model, without a copy of their data.
        // The signature stays (a foreign-order marker included).
        if let Some(m) = &self.global_layer_mask {
            TaggedBlock::write_parts(&mut body, *b"8BIM", *b"LMsk", &m.data, None, version, 4)?;
        }
        for b in &self.global_blocks {
            b.write(&mut body, version, 4)?;
        }
        body.put(&self.trailing);
        let (body, warnings) =
            if order.is_little() { transcode::transcode_blocks(&body, version, ByteOrder::Big, ByteOrder::Little)? } else { (body, Vec::new()) };
        let mut out = Vec::with_capacity(36 + body.len());
        out.put(if version.is_psb() { SIGNATURE_PSB } else { SIGNATURE });
        out.put(&body);
        Ok((out, warnings))
    }

    /// The layers, global mask and global blocks of a PSD as image source data (byte order Big).
    pub fn from_psd(file: &PsdFile) -> Self {
        let key = match &file.layer_info_placement {
            LayerInfoPlacement::GlobalBlock { key, .. } => *key,
            LayerInfoPlacement::Section => layer_info_key(file.header.depth),
        };
        ImageSourceData {
            version: file.header.version,
            byte_order: ByteOrder::Big,
            layer_info: file.layer_info.clone(),
            layer_info_key: key,
            global_layer_mask: file.global_layer_mask.clone(),
            global_blocks: file.global_blocks.clone(),
            trailing: file.layer_mask_trailing.clone(),
        }
    }

    /// Assembles a PSD model from this data plus the parts a TIFF stores natively: the header
    /// (dimensions, depth, colour mode, channel count), the image resources (tag 34377) and the
    /// merged image (the TIFF's pixels).
    ///
    /// A block kept in little-endian layout ([`TaggedBlock::is_foreign_order`]) cannot go into a
    /// PSD: it is dropped, and the returned warnings say so. Layers were encoded for
    /// [`Self::version`], so a header of the other version is an error.
    pub fn into_psd(mut self, header: Header, resources: Vec<ImageResource>, image_data: ImageData) -> Result<(PsdFile, Vec<String>)> {
        if self.layer_info.is_some() && header.version != self.version {
            return Err(PsdError::invalid(format!("the layers are {:?} data and the header says {:?}", self.version, header.version)));
        }
        let mut dropped = 0usize;
        let mut keep = |blocks: &mut Vec<TaggedBlock>| {
            let before = blocks.len();
            blocks.retain(|b| !b.is_foreign_order());
            dropped += before - blocks.len();
        };
        keep(&mut self.global_blocks);
        for layer in self.layer_info.iter_mut().flat_map(|i| &mut i.layers) {
            keep(&mut layer.blocks);
        }
        let warnings = (dropped > 0)
            .then(|| format!("{dropped} little-endian block(s) of unknown layout dropped: a PSD cannot hold them"))
            .into_iter()
            .collect();
        let placement = if matches!(&self.layer_info_key, b"Lr16" | b"Lr32") && self.layer_info.is_some() {
            LayerInfoPlacement::GlobalBlock { index: 0, signature: *b"8BIM", key: self.layer_info_key, padding: None }
        } else {
            LayerInfoPlacement::Section
        };
        let file = PsdFile {
            header,
            color_mode_data: Vec::new(),
            resources,
            layer_info: self.layer_info,
            layer_info_placement: placement,
            section_layer_info: None,
            global_layer_mask: self.global_layer_mask,
            global_blocks: self.global_blocks,
            layer_mask_trailing: self.trailing,
            image_data,
        };
        Ok((file, warnings))
    }
}

/// A block padded to a multiple of 4, as Photoshop writes them in TIFFs.
fn padded_block(key: [u8; 4], data: Vec<u8>) -> TaggedBlock {
    let pad = (4 - data.len() % 4) % 4;
    TaggedBlock { signature: *b"8BIM", key, data, padding: Some(vec![0; pad]) }
}

/// Parses a 34377 tag (image resources). Little-endian resource blocks (`MIB8`) are converted;
/// resource payloads other than the typed numeric ones are kept as stored.
pub fn resources_from_bytes(data: &[u8]) -> Result<(Vec<ImageResource>, Vec<String>)> {
    let order = block_order(data)?;
    let mut warnings = Vec::new();
    let big;
    let data = if order.is_little() {
        let (b, w) = transcode::transcode_resources(data, ByteOrder::Little, ByteOrder::Big)?;
        warnings = w;
        big = b;
        &big[..]
    } else {
        data
    };
    let mut r = Reader::new(data);
    let mut out = Vec::new();
    while !r.is_empty() {
        // Photoshop pads the tag to an even length; fewer than 12 trailing bytes, all zero, are
        // that padding (a resource is at least 12 bytes), not a resource.
        if r.remaining() < 12 && r.peek_rest().iter().all(|&b| b == 0) {
            break;
        }
        out.push(ImageResource::read(&mut r)?);
    }
    Ok((out, warnings))
}

/// Serializes image resources for a 34377 tag (big-endian, which every reader expects).
pub fn resources_to_bytes(resources: &[ImageResource]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    for r in resources {
        r.write(&mut out)?;
    }
    Ok(out)
}

/// Field-by-field byte-order conversion of Photoshop structures.
///
/// Every function reads one structure in the source order and writes it in the target order,
/// so output lengths equal input lengths and every length field stays valid. Layouts follow the
/// Adobe PSD specification; the walker only needs to know where the integers, doubles and
/// four-character keys are, not what they mean.
pub mod transcode {
    use super::*;

    /// Converts the tagged blocks after the 37724 header string from `from` to `to`.
    pub fn transcode_blocks(data: &[u8], version: Version, from: ByteOrder, to: ByteOrder) -> Result<(Vec<u8>, Vec<String>)> {
        let mut t = Tx::new(data, version, from, to);
        t.blocks()?;
        Ok(t.finish())
    }

    /// Converts a layer-info body (the data of a `Layr` / `Lr16` / `Lr32` block) between orders.
    pub fn transcode_layer_info(data: &[u8], version: Version, from: ByteOrder, to: ByteOrder) -> Result<(Vec<u8>, Vec<String>)> {
        let mut t = Tx::new(data, version, from, to);
        t.layer_info()?;
        Ok(t.finish())
    }

    /// Converts image-resource blocks (a 34377 tag) between orders.
    pub fn transcode_resources(data: &[u8], from: ByteOrder, to: ByteOrder) -> Result<(Vec<u8>, Vec<String>)> {
        let mut t = Tx::new(data, Version::Psd, from, to);
        t.resources()?;
        Ok(t.finish())
    }

    /// A block signature as stored in `little` or big-endian data. Big-endian data (the model)
    /// also carries the `MIB8` / `46B8` markers of blocks kept from a little-endian file.
    fn is_sig(b: &[u8], little: bool) -> bool {
        if little {
            b.starts_with(b"MIB8") || b.starts_with(b"46B8")
        } else {
            b.starts_with(b"8BIM") || b.starts_with(b"8B64") || TaggedBlock::is_foreign_order_signature(b)
        }
    }

    /// The rows of a rectangle (what an RLE count table spans), or `None` for an inverted one:
    /// a count table with no known size cannot be converted, and that is an error where one is
    /// met (`channel_data`), not a table silently copied as it is.
    type Rows = Option<usize>;

    fn height(top: i32, bottom: i32) -> Rows {
        usize::try_from(bottom.saturating_sub(top)).ok()
    }

    /// Per layer record: the channel (id, length) list and the heights of the layer, mask and
    /// real-mask rects.
    type RecordShape = (Vec<(i16, u64)>, [Rows; 3]);

    struct Tx<'a> {
        r: Reader<'a>,
        out: Vec<u8>,
        from: ByteOrder,
        to: ByteOrder,
        version: Version,
        warnings: Vec<String>,
        /// Tagged-block nesting: how many blocks enclose the structure being walked (a layer-info
        /// block holds layer records, which hold blocks again). Descriptor nesting is not counted
        /// here: it is a parameter of the descriptor functions, as in `descriptor.rs`.
        depth: usize,
    }

    macro_rules! copy_int {
        ($name:ident, $ty:ty) => {
            fn $name(&mut self) -> Result<$ty> {
                let v = self.r.$name()?;
                self.out.extend_from_slice(&if self.to.is_little() { v.to_le_bytes() } else { v.to_be_bytes() });
                Ok(v)
            }
        };
    }

    impl<'a> Tx<'a> {
        fn new(data: &'a [u8], version: Version, from: ByteOrder, to: ByteOrder) -> Self {
            let r = if from.is_little() { Reader::new_little(data) } else { Reader::new(data) };
            Tx { r, out: Vec::with_capacity(data.len()), from, to, version, warnings: Vec::new(), depth: 0 }
        }

        fn finish(self) -> (Vec<u8>, Vec<String>) {
            (self.out, self.warnings)
        }

        /// A walker over `data` (a nested structure) that writes into this walker's output: it
        /// takes the buffer, so a nested structure is written once, not copied up per level. Hand
        /// the buffer back with [`Self::adopt`] before returning, error or not.
        fn nested<'b>(&mut self, data: &'b [u8], depth: usize) -> Tx<'b> {
            let r = if self.from.is_little() { Reader::new_little(data) } else { Reader::new(data) };
            Tx { r, out: std::mem::take(&mut self.out), from: self.from, to: self.to, version: self.version, warnings: Vec::new(), depth }
        }

        /// Takes the output buffer back from a [`Self::nested`] walker.
        fn adopt(&mut self, child: &mut Tx<'_>) {
            self.out = std::mem::take(&mut child.out);
        }

        fn same_order(&self) -> bool {
            self.from == self.to
        }

        fn remaining(&self) -> usize {
            self.r.remaining()
        }

        copy_int!(u16, u16);
        copy_int!(i16, i16);
        copy_int!(u32, u32);
        copy_int!(i32, i32);
        copy_int!(u64, u64);
        copy_int!(i64, i64);
        copy_int!(f64, f64);

        fn u8(&mut self) -> Result<u8> {
            let v = self.r.u8()?;
            self.out.push(v);
            Ok(v)
        }

        fn f32(&mut self) -> Result<()> {
            let b = self.r.array::<4>()?;
            let v = if self.from.is_little() { f32::from_le_bytes(b) } else { f32::from_be_bytes(b) };
            self.out.extend_from_slice(&if self.to.is_little() { v.to_le_bytes() } else { v.to_be_bytes() });
            Ok(())
        }

        /// Bytes copied as they are.
        fn raw(&mut self, n: usize) -> Result<()> {
            let b = self.r.bytes(n)?;
            self.out.extend_from_slice(b);
            Ok(())
        }

        fn rest(&mut self) -> Result<()> {
            let n = self.remaining();
            self.raw(n)
        }

        /// The next four bytes as a canonical key, without consuming them.
        fn peek_key(&self) -> Option<[u8; 4]> {
            let mut k: [u8; 4] = self.r.peek_rest().get(..4)?.try_into().ok()?;
            if self.from.is_little() {
                k.reverse();
            }
            Some(k)
        }

        /// Copies the rest as stored, for a structure whose layout is not known: its numbers
        /// are not converted, so a conversion between orders says so.
        fn copy_unknown_layout(&mut self, what: &str) -> Result<()> {
            if !self.same_order() {
                self.warnings.push(format!("{what}: {} bytes of unknown layout copied without byte-order conversion", self.remaining()));
            }
            self.rest()
        }

        /// A four-character signature or key: stored reversed in little-endian data. Returns the
        /// canonical (big-endian) spelling.
        fn key(&mut self) -> Result<[u8; 4]> {
            let mut k = self.r.array::<4>()?;
            if self.from.is_little() {
                k.reverse();
            }
            let mut w = k;
            if self.to.is_little() {
                w.reverse();
            }
            self.out.extend_from_slice(&w);
            Ok(k)
        }

        fn len(&mut self, long: bool) -> Result<u64> {
            if long { self.u64() } else { Ok(u64::from(self.u32()?)) }
        }

        fn u16s(&mut self, n: usize) -> Result<()> {
            for _ in 0..n {
                self.u16()?;
            }
            Ok(())
        }

        /// Up to `n` `u16`s: a block shorter than its full layout keeps what it has.
        fn u16s_upto(&mut self, n: usize) -> Result<()> {
            for _ in 0..n {
                if self.remaining() < 2 {
                    break;
                }
                self.u16()?;
            }
            Ok(())
        }

        fn i32s(&mut self, n: usize) -> Result<()> {
            for _ in 0..n {
                self.i32()?;
            }
            Ok(())
        }

        fn f64s(&mut self, n: usize) -> Result<()> {
            for _ in 0..n {
                self.f64()?;
            }
            Ok(())
        }

        /// `u16`s to the end (a lone odd byte is copied).
        fn u16s_to_end(&mut self) -> Result<()> {
            while self.remaining() >= 2 {
                self.u16()?;
            }
            self.rest()
        }

        fn u32s_to_end(&mut self) -> Result<()> {
            while self.remaining() >= 4 {
                self.u32()?;
            }
            self.rest()
        }

        /// A Photoshop Unicode string: u32 count + UTF-16 units.
        fn unicode(&mut self) -> Result<()> {
            let n = self.u32()?;
            self.r.check_count(u64::from(n), 2)?;
            self.u16s(n as usize)
        }

        /// A Pascal string padded to `align`.
        fn pascal(&mut self, align: usize) -> Result<()> {
            let n = usize::from(self.u8()?);
            self.raw(n)?;
            let total = 1 + n;
            self.raw((align - total % align) % align)
        }

        /// Transcodes the next `len` bytes with `f`; whatever `f` leaves is copied verbatim.
        fn region(&mut self, len: u64, f: impl FnOnce(&mut Tx<'_>) -> Result<()>) -> Result<()> {
            let data = self.r.bytes_u64(len)?;
            let start = self.out.len();
            let mut child = self.nested(data, self.depth);
            let res = f(&mut child).and_then(|()| child.rest());
            self.adopt(&mut child);
            res?;
            if self.out.len() - start != data.len() {
                return Err(PsdError::invalid("byte-order conversion changed a structure's length"));
            }
            self.warnings.append(&mut child.warnings);
            Ok(())
        }

        /// Reads a length field (4 bytes, or 8 when `long`), transcodes that many bytes with `f`
        /// and writes the length of the result: blocks dropped inside shrink the field.
        fn sized_region(&mut self, long: bool, f: impl FnOnce(&mut Tx<'_>) -> Result<()>) -> Result<()> {
            self.sized_region_counting(long, false, f)
        }

        /// [`Self::sized_region`] for a u32 length that counts its own 4 bytes.
        fn sized_region_inclusive(&mut self, f: impl FnOnce(&mut Tx<'_>) -> Result<()>) -> Result<()> {
            self.sized_region_counting(false, true, f)
        }

        fn sized_region_counting(&mut self, long: bool, inclusive: bool, f: impl FnOnce(&mut Tx<'_>) -> Result<()>) -> Result<()> {
            let mut len = self.r.len_field(long)?;
            let at = self.out.len();
            self.out.extend_from_slice(if long { &[0u8; 8] } else { &[0u8; 4] });
            if inclusive {
                len = len.checked_sub(4).ok_or_else(|| PsdError::invalid("length shorter than its own field"))?;
            }
            let data = self.r.bytes_u64(len)?;
            let start = self.out.len();
            let mut child = self.nested(data, self.depth);
            let res = f(&mut child).and_then(|()| child.rest());
            self.adopt(&mut child);
            res?;
            self.warnings.append(&mut child.warnings);
            self.patch_len(at, long, (self.out.len() - start) as u64 + if inclusive { 4 } else { 0 })?;
            Ok(())
        }

        /// Tries `f` on the rest of the data; it counts as a match only when at most three
        /// trailing zero bytes are left. On a miss nothing is consumed or written.
        fn attempt(&mut self, f: impl FnOnce(&mut Tx<'_>) -> Result<()>) -> bool {
            let (reader, written) = (self.r.clone(), self.out.len());
            let ok = f(self).is_ok() && self.remaining() <= 3 && self.r.peek_rest().iter().all(|&b| b == 0);
            if !ok {
                self.r = reader;
                self.out.truncate(written);
            }
            ok
        }

        /// Blocks whose layout is not known by key are very often a versioned descriptor,
        /// optionally behind a u32 version (every Photoshop block introduced since CS6 is):
        /// recognized by parsing to the end.
        fn descriptor_shaped(&mut self) -> bool {
            self.attempt(|t| t.versioned_descriptor())
                || self.attempt(|t| {
                    t.u32()?;
                    t.versioned_descriptor()
                })
        }

        /// Writes `n` into the length placeholder at `at`. A placeholder that is not there is an
        /// error, not a silent zero length (every caller writes it just before).
        fn patch_len(&mut self, at: usize, long: bool, n: u64) -> Result<()> {
            let (wide, narrow);
            let bytes: &[u8] = if long {
                wide = if self.to.is_little() { n.to_le_bytes() } else { n.to_be_bytes() };
                &wide
            } else {
                let n = u32::try_from(n).map_err(|_| PsdError::LimitExceeded("structure too large for a 32-bit length"))?;
                narrow = if self.to.is_little() { n.to_le_bytes() } else { n.to_be_bytes() };
                &narrow
            };
            let slot = at
                .checked_add(bytes.len())
                .and_then(|end| self.out.get_mut(at..end))
                .ok_or_else(|| PsdError::invalid("a length field to patch is missing from the output"))?;
            slot.copy_from_slice(bytes);
            Ok(())
        }

        /// An RLE row-count table (`rows` entries of 2 bytes, 4 when `long`).
        fn rle_counts(&mut self, rows: usize, long: bool) -> Result<()> {
            for _ in 0..rows {
                if long {
                    if self.remaining() < 4 {
                        break;
                    }
                    self.u32()?;
                } else {
                    if self.remaining() < 2 {
                        break;
                    }
                    self.u16()?;
                }
            }
            Ok(())
        }

        /// Encoded channel data for a plane of `rows` rows: the compression field, then the RLE
        /// row counts (container order; 4 bytes each in a PSB or when `long_counts`) and the
        /// samples (always big-endian: copied).
        fn channel_data(&mut self, rows: Rows, long_counts: bool) -> Result<()> {
            let compression = self.u16()?;
            if compression == 1 {
                let rows = rows.ok_or_else(|| PsdError::invalid("RLE channel data for a rectangle with a negative height"))?;
                self.rle_counts(rows, long_counts || self.version.is_psb())?;
            }
            self.rest()
        }

        // ---- image resources (34377) ----

        fn resources(&mut self) -> Result<()> {
            while self.remaining() >= 12 && is_sig(self.r.peek_rest(), self.from.is_little()) {
                self.key()?;
                let id = self.u16()?;
                self.pascal(2)?;
                let odd = self.r.clone().u32()? % 2 == 1;
                self.sized_region(false, |t| t.resource_data(id))?;
                if odd && self.remaining() > 0 {
                    self.raw(1)?;
                }
            }
            self.rest()
        }

        /// Typed numeric resources; every other payload is a byte blob (ICC, XMP, EXIF, …) or
        /// unknown and is copied as stored.
        fn resource_data(&mut self, id: u16) -> Result<()> {
            match id {
                // Resolution info: fixed 16.16 h res, u16 unit, u16 width unit, then the same for v.
                1005 => {
                    self.u32()?;
                    self.u16()?;
                    self.u16()?;
                    self.u32()?;
                    self.u16()?;
                    self.u16()?;
                }
                // Layer state (u16 target), layer group info (u16 per layer).
                1024 | 1026 => self.u16s_to_end()?,
                // Global angle / altitude.
                1037 | 1049 => {
                    self.u32()?;
                }
                // Layer selection ids: u16 count + u32 ids.
                1069 => {
                    self.u16()?;
                    self.u32s_to_end()?;
                }
                // Version info: u32 version, u8 has real merged data, two Unicode strings, u32.
                1057 => {
                    self.u32()?;
                    self.u8()?;
                    self.unicode()?;
                    self.unicode()?;
                    self.u32()?;
                }
                // Grid and guides: u32 version, 2 × u32 grid, u32 count, (u32 location, u8 direction)…
                1032 => {
                    self.u32()?;
                    self.u32()?;
                    self.u32()?;
                    let n = self.u32()?;
                    for _ in 0..n {
                        if self.remaining() < 5 {
                            break;
                        }
                        self.u32()?;
                        self.u8()?;
                    }
                }
                // Path resources: 26-byte records.
                2000..=2997 | 2999 => self.path_records()?,
                _ => {}
            }
            Ok(())
        }

        // ---- tagged blocks ----

        /// Tagged blocks to the end; bytes that do not form a block are copied.
        fn blocks(&mut self) -> Result<()> {
            loop {
                let rest = self.r.peek_rest();
                if rest.len() < 12 || !is_sig(rest, self.from.is_little()) {
                    return self.rest();
                }
                self.block()?;
            }
        }

        fn block(&mut self) -> Result<()> {
            let before = self.out.len();
            // A `MIB8` / `46B8` marker in big-endian data: a block kept verbatim from a
            // little-endian file. Written back as it was into little-endian output (its `8BIM`
            // signature reversed, as every signature there), copied as is otherwise.
            if !self.from.is_little() && TaggedBlock::is_foreign_order_signature(self.r.peek_rest()) {
                let sig = self.r.array::<4>()?;
                let mut key = self.r.array::<4>()?;
                // Only reached with `from == Big`: the key is canonical here whatever the
                // target order. `TaggedBlock::write` sizes the length field from that same key.
                // Reversing it for the target order before the check
                // asked about a key `PSB_LONG_KEYS` never contains, so a PSB long key's 8-byte
                // length was read as 4 and every later block was copied unconverted.
                let long = uses_long_length(self.version, &key);
                let len = self.r.len_field(long)?;
                let data = self.r.bytes_u64(len)?;
                if self.to.is_little() {
                    key.reverse();
                }
                self.out.extend_from_slice(&sig);
                self.out.extend_from_slice(&key);
                let n = self.out.len();
                self.out.extend_from_slice(if long { &[0u8; 8] } else { &[0u8; 4] });
                self.patch_len(n, long, len)?;
                self.out.extend_from_slice(data);
                let rest = self.r.peek_rest();
                let pad = (0..=3usize).find(|&k| k == rest.len() || (k < rest.len() && is_sig(&rest[k..], self.from.is_little()))).unwrap_or(0);
                let pad_bytes = self.r.bytes(pad)?;
                self.out.extend_from_slice(pad_bytes);
                return Ok(());
            }
            let sig_at = self.out.len();
            let sig = self.key()?;
            let key = self.key()?;
            let long = uses_long_length(self.version, &key);
            let len = self.r.len_field(long)?;
            let len_at = self.out.len();
            self.out.extend_from_slice(if long { &[0u8; 8] } else { &[0u8; 4] });
            let data = self.r.bytes_u64(len)?;
            // The body is transcoded straight into this output, after the length placeholder.
            let data_at = self.out.len();
            let mut child = self.nested(data, self.depth + 1);
            let handled = if child.depth > MAX_DEPTH {
                Err(PsdError::LimitExceeded("tagged block nesting too deep"))
            } else if data.is_empty() {
                Ok(true)
            } else {
                child.block_body(&key)
            };
            let rest = if matches!(handled, Ok(true)) { child.rest() } else { Ok(()) };
            self.adopt(&mut child);
            rest?;
            if !matches!(handled, Ok(true)) {
                // A body that was not transcoded leaves nothing: it is copied as stored or dropped.
                self.out.truncate(data_at);
            }
            // Padding: the smallest k in 0..=3 after which the next block (or the end) starts.
            let rest = self.r.peek_rest();
            let pad = (0..=3usize).find(|&k| k == rest.len() || (k < rest.len() && is_sig(&rest[k..], self.from.is_little()))).unwrap_or(0);
            let pad_bytes = self.r.bytes(pad)?;
            match handled {
                Ok(true) => {
                    self.warnings.append(&mut child.warnings);
                    self.patch_len(len_at, long, (self.out.len() - data_at) as u64)?;
                    self.out.extend_from_slice(pad_bytes);
                }
                Ok(false) if self.same_order() => {
                    self.patch_len(len_at, long, data.len() as u64)?;
                    self.out.extend_from_slice(data);
                    self.out.extend_from_slice(pad_bytes);
                }
                // Little-endian in, big-endian model: keep the bytes as they are, marked.
                Ok(false) if self.from.is_little() => self.keep_as_stored(sig_at, len_at, long, &sig, data, pad_bytes)?,
                Ok(false) => {
                    self.out.truncate(before);
                    self.warnings.push(format!(
                        "{} block ({} bytes) dropped: its layout is unknown and cannot be converted to the file's byte order",
                        String::from_utf8_lossy(&key),
                        data.len()
                    ));
                }
                Err(e) if self.same_order() => return Err(PsdError::invalid(format!("{} block: {e}", String::from_utf8_lossy(&key)))),
                Err(e) if self.from.is_little() => {
                    self.keep_as_stored(sig_at, len_at, long, &sig, data, pad_bytes)?;
                    self.warnings.push(format!(
                        "{} block ({} bytes) kept as stored, in little-endian layout: {e}",
                        String::from_utf8_lossy(&key),
                        data.len()
                    ));
                }
                Err(e) => {
                    self.out.truncate(before);
                    self.warnings.push(format!("{} block ({} bytes) dropped: {e}", String::from_utf8_lossy(&key), data.len()));
                }
            }
            Ok(())
        }

        /// Writes a block of little-endian data whose layout is unknown as it was stored: its
        /// signature (already written at `sig_at`, canonical) becomes the `MIB8` / `46B8` marker,
        /// its length field (a placeholder at `len_at`) is patched, then the data and padding.
        fn keep_as_stored(&mut self, sig_at: usize, len_at: usize, long: bool, sig: &[u8; 4], data: &[u8], pad: &[u8]) -> Result<()> {
            let marker: &[u8; 4] = if sig == b"8B64" { b"46B8" } else { b"MIB8" };
            let slot = sig_at
                .checked_add(4)
                .and_then(|end| self.out.get_mut(sig_at..end))
                .ok_or_else(|| PsdError::invalid("a block signature to mark is missing from the output"))?;
            slot.copy_from_slice(marker);
            self.patch_len(len_at, long, data.len() as u64)?;
            self.out.extend_from_slice(data);
            self.out.extend_from_slice(pad);
            Ok(())
        }

        /// Transcodes a block's data by key. `Ok(false)` for keys without a known layout.
        fn block_body(&mut self, key: &[u8; 4]) -> Result<bool> {
            match key {
                b"Layr" | b"Lr16" | b"Lr32" => self.layer_info()?,
                b"luni" => self.unicode()?,
                b"lsct" | b"lsdk" => {
                    self.u32()?;
                    if self.remaining() >= 8 {
                        self.key()?;
                        self.key()?;
                    }
                    if self.remaining() >= 4 {
                        self.u32()?;
                    }
                }
                // lyvr layer version, sn2P and vowv (shape and vector flags).
                b"lyid" | b"lspf" | b"lyvr" | b"sn2P" | b"vowv" => {
                    self.u32()?;
                }
                // Text-engine global data: a textual structure, no byte order.
                b"Txt2" => self.rest()?,
                b"lnsr" => {
                    self.key()?;
                }
                // Advanced Blending flags and fill opacity: one byte, then padding (Adobe spec,
                // "Additional Layer Information"; `lmgm`/`vmgm` = layer/vector mask hides effects).
                b"clbl" | b"infx" | b"knko" | b"tsly" | b"lmgm" | b"vmgm" | b"iOpa" => {
                    self.u8()?;
                }
                b"lclr" => self.u16s_upto(4)?,
                b"fxrp" => {
                    while self.remaining() >= 8 {
                        self.f64()?;
                    }
                }
                b"brst" => self.u32s_to_end()?,
                b"LMsk" => self.u16s_upto(6)?,
                b"FMsk" => self.u16s_to_end()?,
                b"shmd" => self.metadata_setting()?,
                // Effects (lfxs: the effects as applied to a group), content credentials (CAI).
                b"lfx2" | b"lmfx" | b"lfxs" | b"CAI " => {
                    self.u32()?;
                    self.versioned_descriptor()?;
                }
                b"SoCo" | b"GdFl" | b"PtFl" | b"vstk" | b"blwh" | b"vibA" | b"CgEd" | b"artb" | b"artd" | b"cinf" | b"cust" | b"PxSD" | b"GenI"
                | b"OCIO" | b"extn" | b"pths" => {
                    self.versioned_descriptor()?;
                }
                // Color Lookup: u16 version, then the descriptor.
                b"clrL" => {
                    self.u16()?;
                    self.versioned_descriptor()?;
                }
                b"lnk2" | b"lnk3" | b"lnkD" | b"lnkE" => self.linked_layers()?,
                b"Anno" => self.annotations()?,
                b"vogk" => {
                    self.u32()?;
                    self.versioned_descriptor()?;
                }
                b"vscg" => {
                    self.key()?;
                    self.versioned_descriptor()?;
                }
                b"SoLd" | b"SoLE" => {
                    self.key()?;
                    self.u32()?;
                    self.versioned_descriptor()?;
                }
                b"PlLd" => {
                    self.key()?;
                    self.u32()?;
                    self.pascal(1)?;
                    for _ in 0..4 {
                        self.u32()?;
                    }
                    self.f64s(8)?;
                    self.u32()?;
                    self.versioned_descriptor()?;
                }
                // Type: version, transform, text version + descriptor, warp version + descriptor,
                // and the bounds as four 32-bit values (the specification says doubles; Photoshop
                // writes 16 bytes).
                b"TySh" => {
                    self.u16()?;
                    self.f64s(6)?;
                    self.u16()?;
                    self.versioned_descriptor()?;
                    self.u16()?;
                    self.versioned_descriptor()?;
                    self.i32s(4)?;
                }
                b"vmsk" | b"vsms" => {
                    self.u32()?;
                    self.u32()?;
                    self.path_records()?;
                }
                b"Patt" | b"Pat2" | b"Pat3" => {
                    while self.remaining() >= 4 {
                        let len = self.r.clone().u32()?;
                        if len == 0 {
                            self.u32()?;
                            continue;
                        }
                        self.sized_region(false, Tx::pattern)?;
                        // Each pattern is padded to a multiple of 4.
                        let pad = ((4 - len % 4) % 4) as usize;
                        self.raw(pad.min(self.remaining()))?;
                    }
                }
                b"FEid" | b"FXid" => self.filter_effects()?,
                b"lrFX" => self.legacy_effects()?,
                b"levl" => {
                    self.u16()?;
                    for _ in 0..29 * 5 {
                        if self.remaining() < 2 {
                            break;
                        }
                        self.u16()?;
                    }
                    // The extension: `Lvls` and its records. Anything else is not walked as if it were.
                    if self.remaining() >= 4 && self.peek_key() != Some(*b"Lvls") {
                        self.copy_unknown_layout("levl extension")?;
                    } else {
                        if self.remaining() >= 4 {
                            self.key()?;
                        }
                        self.u16s_to_end()?;
                    }
                }
                b"curv" => self.curves()?,
                b"hue2" => {
                    self.u16()?;
                    self.u8()?;
                    self.u8()?;
                    self.u16s_to_end()?;
                }
                b"brit" => self.u16s_upto(3)?,
                b"thrs" | b"post" => {
                    self.u16()?;
                }
                b"nvrt" => {}
                b"expA" => {
                    self.u16()?;
                    for _ in 0..3 {
                        self.f32()?;
                    }
                }
                b"blnc" => self.u16s_upto(9)?,
                b"mixr" | b"selc" => self.u16s_to_end()?,
                b"phfl" => match self.u16()? {
                    2 => {
                        self.u16s(5)?;
                        self.u32()?;
                        self.u8()?;
                    }
                    3 => {
                        for _ in 0..4 {
                            self.u32()?;
                        }
                        self.u8()?;
                    }
                    v => return Err(PsdError::Unsupported(format!("photo filter version {v}"))),
                },
                b"grdm" => self.gradient_map()?,
                _ if !self.same_order() => return Ok(self.descriptor_shaped()),
                _ => return Ok(false),
            }
            Ok(true)
        }

        /// `lnk2` / `lnk3` / `lnkD` / `lnkE` (linked and embedded smart-object files): items of
        /// u64 length + data, each padded to 4. Item: type (`liFD` embedded, `liFE` external,
        /// `liFA` alias), version 1–7, Pascal uuid, Unicode name, file type and creator keys, u64
        /// data length, open-descriptor flag (+ descriptor), per-type fields, the file bytes for
        /// `liFD`, then the fields later versions added.
        fn linked_layers(&mut self) -> Result<()> {
            while self.remaining() >= 8 {
                let len = self.r.clone().u64()?;
                self.sized_region(true, |t| {
                    let kind = t.key()?;
                    let version = t.u32()?;
                    t.pascal(1)?;
                    t.unicode()?;
                    t.key()?;
                    t.key()?;
                    let data_len = t.u64()?;
                    if t.u8()? != 0 {
                        t.versioned_descriptor()?;
                    }
                    if &kind == b"liFE" && version > 3 {
                        t.i32()?;
                        for _ in 0..4 {
                            t.u8()?;
                        }
                        t.f64()?;
                    }
                    if &kind == b"liFE" {
                        t.u64()?;
                    }
                    if &kind == b"liFA" {
                        t.raw(8)?;
                    }
                    let data_len = usize::try_from(data_len).map_err(|_| PsdError::LimitExceeded("linked file length"))?;
                    if &kind == b"liFD" {
                        t.raw(data_len)?;
                    }
                    if version >= 5 {
                        t.unicode()?;
                    }
                    if version >= 6 {
                        t.f64()?;
                    }
                    if version >= 7 {
                        t.u8()?;
                    }
                    if &kind == b"liFE" && version == 2 {
                        t.raw(data_len)?;
                    }
                    Ok(())
                })?;
                let pad = ((4 - len % 4) % 4) as usize;
                self.raw(pad.min(self.remaining()))?;
            }
            Ok(())
        }

        /// `Anno`: u16 major, u16 minor, u32 count, then per annotation a self-counting u32
        /// length, type key, open and flags bytes, u16 optional blocks, icon and popup rects, a
        /// colour, three even-padded Pascal strings, and a self-counting data block (key, u32
        /// size, text with its own byte-order mark).
        fn annotations(&mut self) -> Result<()> {
            self.u16()?;
            self.u16()?;
            let n = self.u32()?;
            for _ in 0..n {
                if self.remaining() < 4 {
                    break;
                }
                self.sized_region_inclusive(|t| {
                    t.key()?;
                    t.u8()?;
                    t.u8()?;
                    t.u16()?;
                    t.i32s(8)?;
                    t.u16s(5)?;
                    t.pascal(2)?;
                    t.pascal(2)?;
                    t.pascal(2)?;
                    t.sized_region_inclusive(|d| {
                        d.key()?;
                        d.u32()?;
                        Ok(())
                    })
                })?;
            }
            Ok(())
        }

        // ---- layer info ----

        fn layer_info(&mut self) -> Result<()> {
            let count = self.i16()?;
            let n = usize::from(count.unsigned_abs());
            self.r.check_count(n as u64, 34)?;
            // Per layer: the channel ids and lengths, and the heights of the layer, mask and
            // real-mask rects (what each channel's RLE count table spans).
            let mut records: Vec<RecordShape> = Vec::with_capacity(n);
            for _ in 0..n {
                let top = self.i32()?;
                self.i32()?;
                let bottom = self.i32()?;
                self.i32()?;
                let nch = self.u16()?;
                if nch > crate::layer::MAX_LAYER_CHANNELS {
                    return Err(PsdError::LimitExceeded("too many channels in layer"));
                }
                let mut chans = Vec::with_capacity(usize::from(nch));
                let psb = self.version.is_psb();
                for _ in 0..nch {
                    let id = self.i16()?;
                    let len = self.len(psb)?;
                    chans.push((id, len));
                }
                let sig = self.key()?;
                if &sig != b"8BIM" {
                    return Err(PsdError::InvalidSignature { expected: "8BIM (layer blend mode)", found: sig });
                }
                self.key()?;
                for _ in 0..4 {
                    self.u8()?;
                }
                let layer_rows = height(top, bottom);
                let mut mask_heights = (None, None);
                self.sized_region(false, |t| {
                    let mut mh = (None, None);
                    t.sized_region(false, |m| {
                        mh = m.mask()?;
                        Ok(())
                    })?;
                    mask_heights = mh;
                    // Blending ranges are bytes (black low/high, white low/high per channel), so
                    // Photoshop stores them in the same order in either byte order: an Intel-order
                    // layered TIFF holds the default ranges as `00 00 ff ff`. Swapping them as u32s
                    // turned every range into `ff ff 00 00`, which hides every pixel of the layer.
                    t.sized_region(false, |x| x.rest())?;
                    t.pascal(4)?;
                    t.blocks()
                })?;
                // The rectangle each channel's pixels cover, as `LayerRecord::channel_rect`: a
                // missing mask (or real mask) falls back to the next one out.
                let (mask_rows, real_rows) = mask_heights;
                records.push((chans, [layer_rows, mask_rows.unwrap_or(layer_rows), real_rows.or(mask_rows).unwrap_or(layer_rows)]));
            }
            for (chans, heights) in &records {
                for &(id, len) in chans {
                    if len == 0 {
                        continue;
                    }
                    if len == 1 {
                        return Err(PsdError::invalid("channel data length 1"));
                    }
                    let rows = match id {
                        -2 => heights[1],
                        -3 => heights[2],
                        _ => heights[0],
                    };
                    self.region(len, |t| t.channel_data(rows, false))?;
                }
            }
            self.rest()
        }

        /// A layer mask record. Returns the rows of the mask and real-mask rects, `None` for a
        /// rect the record does not have.
        fn mask(&mut self) -> Result<(Option<Rows>, Option<Rows>)> {
            let whole = self.r.peek_rest();
            if whole.is_empty() {
                return Ok((None, None));
            }
            let top = self.i32()?;
            self.i32()?;
            let bottom = self.i32()?;
            self.i32()?;
            self.u8()?;
            let flags = self.u8()?;
            let mut real_h = None;
            if self.remaining() <= 2 {
                return Ok((Some(height(top, bottom)), None));
            }
            let has_parameters = flags & LayerMask::FLAG_PARAMETERS != 0;
            // The helper only looks at lengths and the parameter-flags byte, so it reads the
            // same in either order.
            let real_first = has_parameters && LayerMask::real_before_parameters(whole);
            let mut read_real = |t: &mut Tx<'_>| -> Result<()> {
                if t.remaining() >= 18 {
                    t.u8()?;
                    t.u8()?;
                    let rt = t.i32()?;
                    t.i32()?;
                    let rb = t.i32()?;
                    t.i32()?;
                    real_h = Some(height(rt, rb));
                }
                Ok(())
            };
            if real_first {
                read_real(self)?;
            }
            if has_parameters {
                let pf = self.u8()?;
                let need = mask_parameter_bytes(pf);
                if need > self.remaining() {
                    return Err(PsdError::UnexpectedEof { offset: self.r.pos(), needed: need - self.remaining() });
                }
                if pf & 1 != 0 {
                    self.u8()?;
                }
                if pf & 2 != 0 {
                    self.f64()?;
                }
                if pf & 4 != 0 {
                    self.u8()?;
                }
                if pf & 8 != 0 {
                    self.f64()?;
                }
            }
            if !real_first {
                read_real(self)?;
            }
            Ok((Some(height(top, bottom)), real_h))
        }

        // ---- descriptors ----

        /// Descriptor version 16, the only layout `VersionedDescriptor::read` knows: another
        /// version may lay its fields out differently, so it is not walked as if it were 16.
        fn versioned_descriptor(&mut self) -> Result<()> {
            let version = self.u32()?;
            if version != 16 {
                return Err(PsdError::invalid(format!("descriptor version {version}, expected 16")));
            }
            self.descriptor(0)
        }

        // The descriptor walk mirrors `descriptor.rs` (`read_descriptor`, `read_value`) step for
        // step, nesting accounting included: a nested descriptor costs one level and so does a
        // list, and the same inputs are accepted or refused by both
        // (`tests_parity`). The depth is a parameter, so an early `?` cannot leave it raised.
        fn descriptor(&mut self, depth: usize) -> Result<()> {
            if depth > MAX_DEPTH {
                return Err(PsdError::LimitExceeded("descriptor nesting too deep"));
            }
            self.unicode()?;
            self.id()?;
            let n = self.u32()?;
            self.r.check_count(u64::from(n), 10)?;
            for _ in 0..n {
                self.id()?;
                self.value(depth + 1)?;
            }
            Ok(())
        }

        fn id(&mut self) -> Result<()> {
            let n = self.u32()?;
            if n == 0 {
                self.key()?;
            } else {
                self.raw(usize::try_from(n).map_err(|_| PsdError::LimitExceeded("id length"))?)?;
            }
            Ok(())
        }

        fn class(&mut self) -> Result<()> {
            self.unicode()?;
            self.id()
        }

        fn value(&mut self, depth: usize) -> Result<()> {
            if depth > MAX_DEPTH {
                return Err(PsdError::LimitExceeded("descriptor nesting too deep"));
            }
            let ty = self.key()?;
            match &ty {
                b"obj " => {
                    let n = self.u32()?;
                    self.r.check_count(u64::from(n), 8)?;
                    for _ in 0..n {
                        self.reference_item()?;
                    }
                }
                b"Objc" | b"GlbO" => self.descriptor(depth)?,
                b"VlLs" => {
                    let n = self.u32()?;
                    self.r.check_count(u64::from(n), 4)?;
                    for _ in 0..n {
                        self.value(depth + 1)?;
                    }
                }
                b"doub" => {
                    self.f64()?;
                }
                b"UntF" => {
                    self.key()?;
                    self.f64()?;
                }
                b"UnFl" => {
                    self.key()?;
                    let n = self.u32()?;
                    self.r.check_count(u64::from(n), 8)?;
                    self.f64s(n as usize)?;
                }
                b"TEXT" => self.unicode()?,
                b"enum" => {
                    self.id()?;
                    self.id()?;
                }
                b"long" => {
                    self.i32()?;
                }
                b"comp" => {
                    self.i64()?;
                }
                b"bool" => {
                    self.u8()?;
                }
                b"type" | b"GlbC" => self.class()?,
                b"alis" | b"Pth " | b"tdta" => {
                    let n = self.u32()?;
                    self.raw(usize::try_from(n).map_err(|_| PsdError::LimitExceeded("descriptor data length"))?)?;
                }
                b"ObAr" => {
                    self.u32()?;
                    self.descriptor(depth)?;
                }
                other => return Err(PsdError::Unsupported(format!("descriptor OSType {:?}", String::from_utf8_lossy(other)))),
            }
            Ok(())
        }

        fn reference_item(&mut self) -> Result<()> {
            let ty = self.key()?;
            match &ty {
                b"prop" => {
                    self.class()?;
                    self.id()?;
                }
                b"Clss" => self.class()?,
                b"Enmr" => {
                    self.class()?;
                    self.id()?;
                    self.id()?;
                }
                b"rele" => {
                    self.class()?;
                    self.i32()?;
                }
                // A class and a u32 (`ReferenceItem::Identifier` / `Index` in descriptor.rs).
                b"Idnt" | b"indx" => {
                    self.class()?;
                    self.u32()?;
                }
                b"name" => {
                    self.class()?;
                    self.unicode()?;
                }
                other => return Err(PsdError::Unsupported(format!("reference item type {:?}", String::from_utf8_lossy(other)))),
            }
            Ok(())
        }

        // ---- other block layouts ----

        /// `shmd`: u32 count, then per item signature, key, copy flag, 3 bytes, u32 length, data.
        /// An item whose layout is unknown is dropped on its own (and the count patched) rather
        /// than taking the whole block with it.
        fn metadata_setting(&mut self) -> Result<()> {
            let n = self.r.u32()?;
            self.r.check_count(u64::from(n), 16)?;
            let count_at = self.out.len();
            self.out.extend_from_slice(&[0; 4]);
            let mut kept = 0u32;
            for _ in 0..n {
                let before = self.out.len();
                self.key()?;
                let key = self.key()?;
                self.u8()?;
                self.raw(3)?;
                let same = self.same_order();
                let res = self.sized_region(false, |t| match &key {
                    b"cmls" | b"mlst" | b"cust" | b"tmln" | b"sgrp" | b"cinf" => t.versioned_descriptor(),
                    // mdyn (dynamic metadata) is one u32.
                    b"mdyn" => t.u32s_to_end(),
                    _ if same => Ok(()),
                    _ if t.descriptor_shaped() => Ok(()),
                    _ => Err(PsdError::Unsupported(format!("metadata item {:?}", String::from_utf8_lossy(&key)))),
                });
                match res {
                    Ok(()) => kept += 1,
                    Err(e) if same => return Err(e),
                    Err(e) => {
                        self.out.truncate(before);
                        self.warnings.push(format!("shmd item {} dropped: {e}", String::from_utf8_lossy(&key)));
                    }
                }
            }
            self.patch_len(count_at, false, u64::from(kept))
        }

        /// 26-byte path records: a u16 selector then, for knots, six fixed-point coordinates.
        fn path_records(&mut self) -> Result<()> {
            while self.remaining() >= 26 {
                let selector = self.u16()?;
                match selector {
                    1 | 2 | 4 | 5 => self.i32s(6)?,
                    // Length records: knot count, path operation, then fields Photoshop writes as
                    // 16-bit values (zero in practice).
                    0 | 3 => self.u16s(12)?,
                    // Clipboard: four fixed-point coordinates and a resolution.
                    7 => {
                        self.i32s(5)?;
                        self.raw(4)?;
                    }
                    8 => {
                        self.u16()?;
                        self.raw(22)?;
                    }
                    _ => self.raw(24)?,
                }
            }
            Ok(())
        }

        /// One pattern of a `Patt` block (the data after its u32 length).
        fn pattern(t: &mut Tx<'_>) -> Result<()> {
            // The versions `patterns.rs` reads: another one may lay its fields out differently.
            let version = t.u32()?;
            if version != crate::patterns::PATTERN_VERSION {
                return Err(PsdError::invalid(format!("pattern version {version}")));
            }
            let mode = t.u32()?;
            t.u16()?;
            t.u16()?;
            t.unicode()?;
            t.pascal(1)?;
            if mode == 2 {
                t.raw(768)?;
                // Some writers follow the palette with 4 extra bytes before the array list version.
                let next_is_version = t.r.clone().u32().is_ok_and(|v| v == crate::patterns::ARRAY_LIST_VERSION);
                if !next_is_version && t.remaining() >= 4 {
                    t.raw(4)?;
                }
            }
            let lists = t.u32()?;
            if lists != crate::patterns::ARRAY_LIST_VERSION {
                return Err(PsdError::invalid(format!("virtual memory array list version {lists}")));
            }
            t.sized_region(false, |v| {
                v.i32s(4)?;
                let count = v.u32()?;
                for _ in 0..count.saturating_add(2) {
                    if v.remaining() < 4 {
                        break;
                    }
                    if v.u32()? == 0 {
                        continue;
                    }
                    if v.r.clone().u32()? == 0 {
                        v.u32()?;
                        continue;
                    }
                    v.sized_region(false, |c| {
                        c.u32()?;
                        let ct = c.i32()?;
                        c.i32()?;
                        let cb = c.i32()?;
                        c.i32()?;
                        c.u16()?;
                        let comp = c.u8()?;
                        if comp == 1 {
                            // A pattern's counts are 2 bytes whatever the file's version.
                            let rows = height(ct, cb).ok_or_else(|| PsdError::invalid("RLE pattern channel with a negative height"))?;
                            c.rle_counts(rows, false)?;
                        }
                        Ok(())
                    })?;
                }
                Ok(())
            })
        }

        /// `FEid` / `FXid`: version, u64 length, items with per-channel planes (4-byte RLE counts).
        fn filter_effects(&mut self) -> Result<()> {
            // The versions `FilterEffects::parse` accepts: another one may lay its fields out
            // differently.
            let version = self.u32()?;
            if !(1..=3).contains(&version) {
                return Err(PsdError::invalid(format!("filter effects version {version}")));
            }
            // one section per smart object, each padded to 4, as `FilterEffects::parse` reads them
            loop {
                let len = self.r.clone().u64()?;
                self.sized_region(true, |t| {
                    while !t.r.is_empty() {
                        t.pascal(1)?;
                        t.u32()?;
                        t.sized_region(true, |it| {
                            let top = it.i32()?;
                            it.i32()?;
                            let bottom = it.i32()?;
                            it.i32()?;
                            let rect_h = height(top, bottom);
                            it.u32()?;
                            let max = it.u32()?;
                            if max > crate::filter_effects::MAX_SLOTS {
                                return Err(PsdError::LimitExceeded("filter effects: too many channels"));
                            }
                            for _ in 0..max.saturating_add(2) {
                                if it.u32()? != 0 {
                                    it.effects_plane(rect_h)?;
                                }
                            }
                            Ok(())
                        })?;
                        if !t.r.is_empty() && t.u8()? != 0 {
                            let top = t.i32()?;
                            t.i32()?;
                            let bottom = t.i32()?;
                            t.i32()?;
                            t.effects_plane(height(top, bottom))?;
                        }
                    }
                    Ok(())
                })?;
                let pad = ((4 - len % 4) % 4).min(self.remaining() as u64);
                self.raw(pad as usize)?;
                let rest = self.r.peek_rest();
                // what is left is the zero padding of the block, copied by the caller
                if rest.iter().all(|&b| b == 0) && rest.len() <= 3 {
                    return Ok(());
                }
                if rest.len() < 8 {
                    return Err(PsdError::invalid(format!("filter effects: {} unexpected bytes after the data", rest.len())));
                }
            }
        }

        fn effects_plane(&mut self, rows: Rows) -> Result<()> {
            self.sized_region(true, |p| p.channel_data(rows, true))
        }

        /// `lrFX`: version, count, then effects (`cmnS`, `dsdw`, `isdw`, `oglw`, `iglw`, `bevl`,
        /// `sofi`), each a signature, key, u32 size and fixed fields.
        fn legacy_effects(&mut self) -> Result<()> {
            self.u16()?;
            let n = self.u16()?;
            for _ in 0..n {
                if self.remaining() < 12 {
                    break;
                }
                self.key()?;
                let key = self.key()?;
                self.sized_region(false, |t| {
                    // A colour: u16 space + 4 × u16 components.
                    let colour = |t: &mut Tx<'_>| t.u16s(5);
                    let blend = |t: &mut Tx<'_>| -> Result<()> {
                        t.key()?;
                        t.key()?;
                        Ok(())
                    };
                    match &key {
                        b"cmnS" => {
                            t.u32()?;
                            t.u8()?;
                            t.u16()?;
                        }
                        b"dsdw" | b"isdw" => {
                            t.u32()?;
                            t.i32s(4)?;
                            colour(t)?;
                            blend(t)?;
                            t.u8()?;
                            t.u8()?;
                            t.u8()?;
                            if t.remaining() >= 10 {
                                colour(t)?;
                            }
                        }
                        b"oglw" => {
                            t.u32()?;
                            t.i32s(2)?;
                            colour(t)?;
                            blend(t)?;
                            t.u8()?;
                            t.u8()?;
                            if t.remaining() >= 10 {
                                colour(t)?;
                            }
                        }
                        b"iglw" => {
                            t.u32()?;
                            t.i32s(2)?;
                            colour(t)?;
                            blend(t)?;
                            t.u8()?;
                            t.u8()?;
                            if t.remaining() >= 11 {
                                t.u8()?;
                                colour(t)?;
                            }
                        }
                        b"bevl" => {
                            t.u32()?;
                            t.i32s(3)?;
                            blend(t)?;
                            blend(t)?;
                            colour(t)?;
                            colour(t)?;
                            for _ in 0..6 {
                                t.u8()?;
                            }
                            if t.remaining() >= 20 {
                                colour(t)?;
                                colour(t)?;
                            }
                        }
                        b"sofi" => {
                            t.u32()?;
                            blend(t)?;
                            colour(t)?;
                            t.u8()?;
                            t.u8()?;
                            if t.remaining() >= 10 {
                                colour(t)?;
                            }
                        }
                        // The seven keys the format defines are handled above.
                        _ => t.copy_unknown_layout(&format!("lrFX effect {}", String::from_utf8_lossy(&key)))?,
                    }
                    Ok(())
                })?;
            }
            Ok(())
        }

        /// `curv`: pad byte, version, channel bitmap, per set bit a point list; then an optional
        /// `Crv ` extension with per-channel point lists.
        fn curves(&mut self) -> Result<()> {
            self.u8()?;
            self.u16()?;
            let bits = self.u32()?;
            for bit in 0..32 {
                if bits & (1 << bit) == 0 {
                    continue;
                }
                if self.remaining() < 2 {
                    break;
                }
                let n = self.u16()?;
                self.u16s(usize::from(n) * 2)?;
            }
            if self.remaining() >= 10 && self.peek_key() != Some(*b"Crv ") {
                self.copy_unknown_layout("curv extension")?;
            } else if self.remaining() >= 10 {
                self.key()?;
                self.u16()?;
                let n = self.u32()?;
                for _ in 0..n {
                    if self.remaining() < 4 {
                        break;
                    }
                    self.u16()?;
                    let pts = self.u16()?;
                    self.u16s(usize::from(pts) * 2)?;
                }
            }
            Ok(())
        }

        /// `grdm`: version, reverse, dither, [method key], name, colour stops, transparency
        /// stops, then the noise-gradient fields (a u32 seed among u16s).
        fn gradient_map(&mut self) -> Result<()> {
            let version = self.u16()?;
            self.u8()?;
            self.u8()?;
            if version == 3 {
                self.key()?;
            }
            self.unicode()?;
            let n = self.u16()?;
            for _ in 0..n {
                if self.remaining() < 20 {
                    break;
                }
                self.u32()?;
                self.u32()?;
                self.u16s(6)?;
            }
            let nt = self.u16()?;
            for _ in 0..nt {
                if self.remaining() < 10 {
                    break;
                }
                self.u32()?;
                self.u32()?;
                self.u16()?;
            }
            // expansion, interpolation, length, mode, u32 seed, then u16 fields.
            for _ in 0..4 {
                if self.remaining() < 2 {
                    return Ok(());
                }
                self.u16()?;
            }
            if self.remaining() >= 4 {
                self.u32()?;
            }
            self.u16s_to_end()
        }
    }

    /// The transcoder is a second reader of the structures `descriptor.rs`, `layer.rs`,
    /// `filter_effects.rs` and `patterns.rs` parse. These tests feed both the same valid and hostile bytes and
    /// require the same verdict (accepted or refused, and the kind of refusal), so a limit or a
    /// layout fixed in one reader cannot silently stay wrong in the other.
    #[cfg(test)]
    mod tests_parity {
        use super::*;
        use crate::descriptor::{Class, Descriptor, Id, ReferenceItem, UnicodeString, Value, VersionedDescriptor};

        /// The kind of an error, without its message (which differs between the readers).
        fn kind(e: &PsdError) -> &'static str {
            match e {
                PsdError::UnexpectedEof { .. } => "eof",
                PsdError::InvalidSignature { .. } => "signature",
                PsdError::UnsupportedVersion(_) => "version",
                PsdError::LimitExceeded(_) => "limit",
                PsdError::Invalid(_) => "invalid",
                PsdError::Decompress(_) => "decompress",
                PsdError::Unsupported(_) => "unsupported",
                PsdError::Cancelled => "cancelled",
            }
        }

        /// Runs `ours` on `data` (same byte order in and out) next to `real`, and checks that
        /// they agree. Returns whether both accepted.
        ///
        /// `real` is the bytes the reader consumed, when it reports that.
        fn agree(what: &str, data: &[u8], real: Result<Option<usize>>, ours: impl FnOnce(&mut Tx<'_>) -> Result<()>) -> bool {
            let mut t = Tx::new(data, Version::Psd, ByteOrder::Big, ByteOrder::Big);
            let ours = ours(&mut t).map(|()| t.r.pos());
            match (&real, &ours) {
                (Ok(a), Ok(b)) => {
                    if let Some(a) = a {
                        assert_eq!(a, b, "{what}: the readers consumed different lengths");
                    }
                    assert_eq!(t.out, data[..*b], "{what}: a same-order transcode must copy its input");
                    true
                }
                (Err(a), Err(b)) => {
                    assert_eq!(kind(a), kind(b), "{what}: refused for different reasons: {a} / {b}");
                    false
                }
                _ => panic!("{what}: the readers disagree: {real:?} / {ours:?}"),
            }
        }

        fn descriptor_agrees(what: &str, data: &[u8]) -> bool {
            agree(what, data, VersionedDescriptor::parse_prefix(data).map(|(_, n)| Some(n)), |t| t.versioned_descriptor())
        }

        fn bytes(d: Descriptor) -> Vec<u8> {
            VersionedDescriptor::new(d).to_bytes()
        }

        /// `k` nested descriptors, the innermost empty.
        fn nested_descriptors(k: usize) -> Descriptor {
            let mut d = Descriptor::new("innr");
            for _ in 1..k {
                d = Descriptor::new("null").with("in  ", Value::Descriptor(d));
            }
            d
        }

        /// One descriptor holding `m` nested lists around an integer.
        fn nested_lists(m: usize) -> Descriptor {
            let mut v = Value::Integer(1);
            for _ in 0..m {
                v = Value::List(vec![v]);
            }
            Descriptor::new("null").with("list", v)
        }

        fn class(name: &str) -> Class {
            Class { name: UnicodeString::new(name), class_id: Id::new("Lyr ") }
        }

        /// A descriptor with one value of every type and every reference item.
        fn every_value() -> Descriptor {
            let reference = vec![
                ReferenceItem::Property { class: class("a"), key: Id::new("Nm  ") },
                ReferenceItem::Class(class("b")),
                ReferenceItem::Enumerated { class: class("c"), type_id: Id::new("Ordn"), value: Id::new("Trgt") },
                ReferenceItem::Offset { class: class("d"), offset: -1 },
                ReferenceItem::Identifier { class: class("layer name"), id: 7 },
                ReferenceItem::Index { class: class("e"), index: 3 },
                ReferenceItem::Name { class: class("f"), name: UnicodeString::new("name") },
            ];
            Descriptor::new("null")
                .with("refs", Value::Reference(reference))
                .with("objc", Value::Descriptor(Descriptor::new("innr").with("long", Value::Integer(-5))))
                .with("glbo", Value::GlobalObject(Descriptor::new("glob")))
                .with("list", Value::List(vec![Value::Integer(1), Value::Double(2.5), Value::Boolean(true)]))
                .with("doub", Value::Double(0.25))
                .with("untf", Value::UnitFloat { unit: *b"#Prc", value: 50.0 })
                .with("unfl", Value::UnitFloats { unit: *b"#Prc", values: vec![1.0, 2.0] })
                .with("text", Value::Text(UnicodeString::new_nul("hello")))
                .with("enum", Value::Enumerated { type_id: Id::new("BlnM"), value: Id::new("Mltp") })
                .with("comp", Value::LargeInteger(-9))
                .with("type", Value::Class(class("g")))
                .with("glbc", Value::GlobalClass(class("h")))
                .with("alis", Value::Alias(vec![1, 2, 3]))
                .with("Pth ", Value::Path(vec![4, 5]))
                .with("tdta", Value::RawData(vec![6]))
        }

        #[test]
        fn a_descriptor_with_every_value_type_is_read_alike() {
            let data = bytes(every_value());
            assert!(descriptor_agrees("every value type", &data));
        }

        /// Only version 16 is read, by both: the versions below it as well as above.
        #[test]
        fn a_descriptor_of_another_version_is_refused_alike() {
            let data = bytes(every_value());
            for version in [0u32, 15, 17] {
                let mut other = data.clone();
                other[..4].copy_from_slice(&version.to_be_bytes());
                assert!(!descriptor_agrees(&format!("version {version}"), &other), "{version} was accepted");
            }
        }

        /// Regression: `Idnt` and `indx` were read as a bare `u32`, without the class before it.
        #[test]
        fn identifier_and_index_references_carry_a_class() {
            for item in [ReferenceItem::Identifier { class: class("layer name"), id: 7 }, ReferenceItem::Index { class: class("x"), index: 2 }] {
                let data = bytes(Descriptor::new("null").with("refs", Value::Reference(vec![item.clone(), ReferenceItem::Class(class("next"))])));
                assert!(descriptor_agrees(&format!("{item:?}"), &data));
            }
        }

        #[test]
        fn every_truncation_and_every_flipped_byte_is_judged_alike() {
            let data = bytes(every_value());
            for cut in 0..data.len() {
                assert!(!descriptor_agrees(&format!("cut at {cut}"), &data[..cut]), "a truncated descriptor was accepted at {cut}");
            }
            for at in 0..data.len() {
                for flip in [0xff, 0x80, 0x01] {
                    let mut d = data.clone();
                    d[at] ^= flip;
                    descriptor_agrees(&format!("byte {at} ^ {flip:#x}"), &d);
                }
            }
        }

        /// Counts that claim far more than the data holds are refused before anything is read,
        /// by both readers (the allocation caps).
        #[test]
        fn counts_larger_than_the_data_are_refused_alike() {
            // Version, empty name, class `null`: the item count follows.
            let head = || {
                let mut v = Vec::new();
                v.extend_from_slice(&16u32.to_be_bytes());
                v.extend_from_slice(&0u32.to_be_bytes());
                v.extend_from_slice(&0u32.to_be_bytes());
                v.extend_from_slice(b"null");
                v
            };
            // Item count of the descriptor itself.
            let mut data = head();
            data.extend_from_slice(&u32::MAX.to_be_bytes());
            assert!(!descriptor_agrees("item count", &data));
            // A value of each counted type, behind a one-item descriptor.
            for (ty, extra) in [
                (&b"VlLs"[..], vec![]),
                (b"obj ", vec![]),
                (b"UnFl", b"#Prc".to_vec()),
                (b"TEXT", vec![]),
                (b"alis", vec![]),
                (b"Pth ", vec![]),
                (b"tdta", vec![]),
            ] {
                let mut data = head();
                data.extend_from_slice(&1u32.to_be_bytes());
                data.extend_from_slice(&0u32.to_be_bytes());
                data.extend_from_slice(b"key ");
                data.extend_from_slice(ty);
                data.extend_from_slice(&extra);
                data.extend_from_slice(&u32::MAX.to_be_bytes());
                assert!(!descriptor_agrees(&format!("{}", String::from_utf8_lossy(ty)), &data), "{}", String::from_utf8_lossy(ty));
            }
        }

        #[test]
        fn an_unknown_value_or_reference_type_is_refused_alike() {
            let mut data = bytes(Descriptor::new("null"));
            let n = data.len();
            data[n - 1] = 1;
            data.extend_from_slice(&[0, 0, 0, 0, b'k', b'e', b'y', b' ']);
            data.extend_from_slice(b"????");
            assert!(!descriptor_agrees("unknown value type", &data));
            let mut with_ref = data[..n].to_vec();
            with_ref[n - 1] = 1;
            with_ref.extend_from_slice(&[0, 0, 0, 0, b'k', b'e', b'y', b' ']);
            with_ref.extend_from_slice(b"obj ");
            with_ref.extend_from_slice(&1u32.to_be_bytes());
            with_ref.extend_from_slice(b"????");
            assert!(!descriptor_agrees("unknown reference type", &with_ref));
        }

        /// The deepest nesting each reader accepts, found by trying: they must be the same, and
        /// it is pinned at both sides of the boundary (a descriptor in a descriptor costs one
        /// level, as does a list in a list).
        #[test]
        fn the_nesting_limit_is_the_same_and_pinned() {
            let deepest = |build: &dyn Fn(usize) -> Descriptor, max: usize| {
                (1..=max).take_while(|&k| descriptor_agrees(&format!("nesting {k}"), &bytes(build(k)))).last().unwrap_or(0)
            };
            // The descriptor at nesting k sits at depth k - 1, and an empty one may sit at 64.
            let descriptors = deepest(&nested_descriptors, 80);
            assert_eq!(descriptors, MAX_DEPTH + 1);
            // Past the limit both readers must still agree (and both refuse).
            for k in descriptors + 1..=descriptors + 40 {
                assert!(!descriptor_agrees(&format!("nesting {k}"), &bytes(nested_descriptors(k))));
            }
            // A list in a list costs one level each: an integer at depth 1 + m must be at most 64.
            let lists = deepest(&nested_lists, 90);
            assert_eq!(lists, MAX_DEPTH - 1);
            for m in lists + 1..=lists + 40 {
                assert!(!descriptor_agrees(&format!("lists {m}"), &bytes(nested_lists(m))));
            }
            // An empty descriptor at the end of `m` lists sits at depth m + 1.
            let in_lists = |m: usize| {
                let mut v = Value::Descriptor(Descriptor::new("innr"));
                for _ in 0..m {
                    v = Value::List(vec![v]);
                }
                Descriptor::new("null").with("list", v)
            };
            let in_lists_max = deepest(&in_lists, 90);
            assert_eq!(in_lists_max, MAX_DEPTH - 1);
            assert!(!descriptor_agrees("a descriptor at depth 65", &bytes(in_lists(MAX_DEPTH))));
        }

        /// The depth is a parameter now: a failed probe cannot leave it raised, so the second
        /// probe of an unknown block sees the full budget. A descriptor at the limit behind a
        /// version prefix (found only by the second probe) converts.
        #[test]
        fn a_failed_first_probe_does_not_spend_the_nesting_budget() {
            let mut data = 3u32.to_be_bytes().to_vec();
            data.extend(bytes(nested_descriptors(MAX_DEPTH + 1)));
            let mut t = Tx::new(&data, Version::Psd, ByteOrder::Big, ByteOrder::Little);
            assert!(t.descriptor_shaped(), "the descriptor at the limit must be recognised after the version prefix");
            assert_eq!(t.remaining(), 0);
        }

        /// A length field that is not in the output is an error, not a zero length reported as
        /// success; one that is there is written in the target order and width.
        #[test]
        fn patching_a_missing_length_field_is_an_error() {
            for (long, width) in [(false, 4usize), (true, 8)] {
                for to in [ByteOrder::Big, ByteOrder::Little] {
                    let mut t = Tx::new(&[], Version::Psd, ByteOrder::Big, to);
                    t.out.extend(std::iter::repeat_n(0xee, width - 1));
                    assert!(t.patch_len(0, long, 5).is_err(), "one byte short ({width})");
                    assert!(t.patch_len(1, long, 5).is_err());
                    assert!(t.patch_len(usize::MAX, long, 5).is_err(), "no overflow");
                    t.out.push(0xee);
                    t.patch_len(0, long, 5).unwrap();
                    let mut expected = vec![0u8; width];
                    expected[if to.is_little() { 0 } else { width - 1 }] = 5;
                    assert_eq!(t.out, expected);
                    assert!(t.patch_len(1, long, 5).is_err(), "the field must fit entirely");
                }
            }
            let mut t = Tx::new(&[], Version::Psd, ByteOrder::Big, ByteOrder::Big);
            t.out.extend([0; 4]);
            assert!(t.patch_len(0, false, u64::from(u32::MAX)).is_ok());
            assert!(matches!(t.patch_len(0, false, u64::from(u32::MAX) + 1), Err(PsdError::LimitExceeded(_))));
        }

        // ---- layer info ----

        /// A tagged block (PSD lengths), padded to 4.
        fn block(key: &[u8; 4], data: &[u8]) -> Vec<u8> {
            let mut v = b"8BIM".to_vec();
            v.extend_from_slice(key);
            v.extend_from_slice(&(data.len() as u32).to_be_bytes());
            v.extend_from_slice(data);
            v.resize(v.len().next_multiple_of(4), 0);
            v
        }

        /// A layer-info body holding one empty layer with `nch` channels (each of length 0) and
        /// `blocks` as its additional tagged blocks.
        fn layer_info_body(nch: u16, blocks: &[u8]) -> Vec<u8> {
            let mut v = 1i16.to_be_bytes().to_vec();
            v.extend_from_slice(&[0; 16]); // rect
            v.extend_from_slice(&nch.to_be_bytes());
            for id in 0..nch {
                v.extend_from_slice(&id.to_be_bytes());
                v.extend_from_slice(&0u32.to_be_bytes());
            }
            v.extend_from_slice(b"8BIMnorm");
            v.extend_from_slice(&[255, 0, 0, 0]);
            let mut extra = vec![0; 8]; // no mask, no blending ranges
            extra.extend_from_slice(&[0; 4]); // empty layer name, padded to 4
            extra.extend_from_slice(blocks);
            v.extend_from_slice(&(extra.len() as u32).to_be_bytes());
            v.extend_from_slice(&extra);
            v
        }

        fn layer_info_agrees(what: &str, data: &[u8]) -> bool {
            agree(what, data, LayerInfo::read_body(data, Version::Psd).map(|_| Some(data.len())), |t| t.layer_info())
        }

        /// The channel cap is the one in `layer.rs` (`MAX_LAYER_CHANNELS`), on the right side
        /// of the boundary in both readers: at it is accepted, one above is a limit error.
        #[test]
        fn the_channel_count_cap_is_the_same_and_pinned() {
            let cap = usize::from(crate::layer::MAX_LAYER_CHANNELS);
            for nch in [0, 1, cap - 1, cap] {
                assert!(layer_info_agrees(&format!("{nch} channels"), &layer_info_body(nch as u16, &[])), "{nch} channels must be accepted");
            }
            for nch in [cap + 1, cap + 2, 1000, usize::from(u16::MAX)] {
                let data = layer_info_body(nch as u16, &[]);
                assert!(!layer_info_agrees(&format!("{nch} channels"), &data), "{nch} channels must be refused");
                let err = LayerInfo::read_body(&data, Version::Psd).unwrap_err();
                assert!(matches!(err, PsdError::LimitExceeded(_)), "{err}");
                let mut t = Tx::new(&data, Version::Psd, ByteOrder::Big, ByteOrder::Big);
                assert!(matches!(t.layer_info(), Err(PsdError::LimitExceeded("too many channels in layer"))));
            }
        }

        /// A layer count that claims more records than the data can hold is refused up front.
        #[test]
        fn a_layer_count_larger_than_the_data_is_refused_alike() {
            for count in [i16::MAX, i16::MIN, 2, -2] {
                let mut data = layer_info_body(0, &[]);
                data[..2].copy_from_slice(&count.to_be_bytes());
                assert!(!layer_info_agrees(&format!("count {count}"), &data), "count {count}");
            }
        }

        /// A generated layered file: every truncation of its layer info is judged alike.
        #[test]
        fn every_truncation_of_a_real_layer_info_is_judged_alike() {
            for depth in [8, 16] {
                let file = crate::testgen::layered(Version::Psd, crate::header::ColorMode::Rgb, depth, crate::compression::Compression::Rle);
                let mut body = Vec::new();
                file.layer_info.as_ref().unwrap().write_unpadded(&mut body, Version::Psd).unwrap();
                assert!(layer_info_agrees("whole", &body));
                for cut in 0..body.len() {
                    // The cuts that land in trailing blocks (which both readers keep as opaque
                    // bytes) are accepted by both; every other cut is refused by both.
                    layer_info_agrees(&format!("depth {depth}, cut at {cut} of {}", body.len()), &body[..cut]);
                }
                for at in (0..body.len()).step_by(3) {
                    let mut flipped = body.clone();
                    flipped[at] ^= 0xff;
                    // A flipped byte may leave a structure valid (a sample byte) or not.
                    let real = LayerInfo::read_body(&flipped, Version::Psd).is_ok();
                    let mut t = Tx::new(&flipped, Version::Psd, ByteOrder::Big, ByteOrder::Big);
                    let ours = t.layer_info().is_ok();
                    // The transcoder also needs the layout of the layer's mask and blocks to
                    // convert them, so it may refuse what the reader (which keeps those as
                    // opaque bytes) accepts; it must never accept what the reader refuses.
                    assert!(!ours || real, "depth {depth}, byte {at} flipped: the transcoder accepted what the reader refuses");
                }
            }
        }

        // ---- tagged-block nesting ----

        /// `levels` layer-info blocks, each inside the one before (a layer's additional blocks
        /// hold the next), as a run of tagged blocks.
        fn nested_layer_blocks(levels: usize) -> Vec<u8> {
            let mut body = layer_info_body(0, &[]);
            for _ in 1..levels {
                body = layer_info_body(0, &block(b"Layr", &body));
            }
            block(b"Layr", &body)
        }

        /// The nesting cap of the transcoder (`MAX_DEPTH` tagged blocks inside tagged blocks).
        /// `layer.rs` keeps nested blocks as opaque bytes, so only the transcoder walks them, and
        /// only its own cap stops a crafted file from recursing without bound.
        #[test]
        fn the_tagged_block_nesting_cap_is_pinned_at_its_boundary() {
            let (ok, too_deep) = (MAX_DEPTH, MAX_DEPTH + 1);
            for to in [ByteOrder::Big, ByteOrder::Little] {
                let data = nested_layer_blocks(ok);
                let (out, warnings) = transcode_blocks(&data, Version::Psd, ByteOrder::Big, to).unwrap();
                assert!(warnings.is_empty(), "{ok} levels, to {to:?}: {warnings:?}");
                assert_eq!(out.len(), data.len());
                if to == ByteOrder::Big {
                    assert_eq!(out, data, "a same-order transcode is the identity");
                }
            }
            // One level deeper: a same-order walk refuses the block, a walk into the other order
            // drops the innermost block with a warning and keeps the rest.
            let data = nested_layer_blocks(too_deep);
            let err = transcode_blocks(&data, Version::Psd, ByteOrder::Big, ByteOrder::Big).unwrap_err();
            assert!(err.to_string().contains("tagged block nesting too deep"), "{err}");
            let (_, warnings) = transcode_blocks(&data, Version::Psd, ByteOrder::Big, ByteOrder::Little).unwrap();
            assert_eq!(warnings.len(), 1, "{warnings:?}");
            assert!(warnings[0].starts_with("Layr block") && warnings[0].contains("tagged block nesting too deep"), "{}", warnings[0]);
            // Far deeper still: an error or a warning, never unbounded recursion.
            let data = nested_layer_blocks(5000);
            assert!(transcode_blocks(&data, Version::Psd, ByteOrder::Big, ByteOrder::Big).is_err());
            let (_, warnings) = transcode_blocks(&data, Version::Psd, ByteOrder::Big, ByteOrder::Little).unwrap();
            assert_eq!(warnings.len(), 1);
        }

        // ---- filter effects ----

        /// A `FEid` body with one item whose `max` channel count is as given, followed by the
        /// `slots` empty slots that count promises (the item id has 3 characters, so the
        /// section needs no padding).
        fn filter_effects_body(version: u32, max: u32, slots: u32) -> Vec<u8> {
            let mut item = vec![0; 16]; // rect
            item.extend_from_slice(&8u32.to_be_bytes()); // depth
            item.extend_from_slice(&max.to_be_bytes());
            item.extend(std::iter::repeat_n(0u8, 4 * slots as usize));
            let mut section = vec![3, b'x', b'x', b'x'];
            section.extend_from_slice(&1u32.to_be_bytes()); // item version
            section.extend_from_slice(&(item.len() as u64).to_be_bytes());
            section.extend_from_slice(&item);
            let mut v = version.to_be_bytes().to_vec();
            v.extend_from_slice(&(section.len() as u64).to_be_bytes());
            v.extend_from_slice(&section);
            v
        }

        /// `body` is one pattern record, without the length a `Patt` block puts before it.
        fn pattern_agrees(what: &str, body: &[u8]) -> bool {
            let mut block = (body.len() as u32).to_be_bytes().to_vec();
            block.extend_from_slice(body);
            agree(what, body, crate::patterns::parse_pattern_block(&block).map(|_| None), Tx::pattern)
        }

        /// Only pattern version 1 and array list version 3 are read, by both: the transcoder used
        /// to convert the others without a warning.
        #[test]
        fn a_pattern_of_another_version_is_refused_alike() {
            let plane: Vec<u8> = (0..16u8).collect();
            let pattern = crate::patterns::PsdPattern {
                mode: 3,
                width: 4,
                height: 4,
                name: "dots".into(),
                id: "abc".into(),
                palette: None,
                depth: 8,
                channels: vec![plane.clone(), plane.clone(), plane],
                alpha: None,
            };
            let block = crate::patterns::write_pattern_block(std::slice::from_ref(&pattern)).unwrap();
            let len = u32::from_be_bytes(block[..4].try_into().unwrap()) as usize;
            let body = &block[4..4 + len];
            assert!(pattern_agrees("as written", body));
            // The image mode (offset 4) is also 3, so the array list version is searched for past the fixed header.
            let lists = 12 + body[12..].windows(4).position(|w| w == [0, 0, 0, 3]).unwrap();
            for (at, others) in [(0, [0u32, 2, 3]), (lists, [0u32, 2, 4])] {
                for version in others {
                    let mut other = body.to_vec();
                    other[at..at + 4].copy_from_slice(&version.to_be_bytes());
                    assert!(!pattern_agrees(&format!("version {version} at {at}"), &other), "{version} at {at} was accepted");
                }
            }
        }

        fn filter_effects_agrees(what: &str, data: &[u8]) -> bool {
            agree(what, data, crate::filter_effects::FilterEffects::parse(data).map(|_| None), |t| t.filter_effects())
        }

        /// The slot cap is the one in `filter_effects.rs` (`MAX_SLOTS`): at it accepted, above it
        /// a limit error in both readers, however large the count (the loop bound `max + 2`
        /// would overflow a `u32` for the largest ones).
        #[test]
        fn the_filter_effects_slot_cap_is_the_same_and_pinned() {
            let cap = crate::filter_effects::MAX_SLOTS;
            for max in [0, 1, cap - 1, cap] {
                assert!(filter_effects_agrees(&format!("max {max}"), &filter_effects_body(1, max, max + 2)), "max {max} must be accepted");
            }
            for max in [cap + 1, cap + 2, 1000, u32::MAX - 4, u32::MAX - 2, u32::MAX - 1, u32::MAX] {
                let data = filter_effects_body(1, max, 0);
                assert!(!filter_effects_agrees(&format!("max {max}"), &data), "max {max} must be refused");
                assert!(matches!(crate::filter_effects::FilterEffects::parse(&data), Err(PsdError::LimitExceeded(_))), "max {max}");
                let mut t = Tx::new(&data, Version::Psd, ByteOrder::Big, ByteOrder::Big);
                assert!(matches!(t.filter_effects(), Err(PsdError::LimitExceeded("filter effects: too many channels"))), "max {max}");
            }
        }

        /// A slot count the data cannot satisfy (within the cap) is a truncation error in both.
        #[test]
        fn filter_effects_with_missing_slots_and_bad_versions_are_judged_alike() {
            assert!(!filter_effects_agrees("missing slots", &filter_effects_body(1, 3, 2)));
            for version in [0, 1, 2, 3, 4, 5, u32::MAX] {
                let accepted = filter_effects_agrees(&format!("version {version}"), &filter_effects_body(version, 1, 3));
                assert_eq!(accepted, (1..=3).contains(&version), "version {version}");
            }
            let data = filter_effects_body(1, 2, 4);
            for cut in 0..data.len() {
                assert!(!filter_effects_agrees(&format!("cut at {cut}"), &data[..cut]), "cut at {cut}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::transcode::*;
    use super::*;
    use crate::compression::Compression;
    use crate::descriptor::{Descriptor, Id, UnicodeString, Value, VersionedDescriptor};
    use crate::header::ColorMode;
    use crate::testgen;

    /// Keys the generator plants that the comparisons leave out. `zOdd` and `zNop` have an
    /// unknown layout: the little-endian path drops them with a warning. `Txt2` is converted
    /// (its text-engine data has no byte order and is copied as it is) but is left out too, so
    /// a regression in its handling is pinned on its own by
    /// `text_engine_data_is_copied_as_it_is`.
    const UNKNOWN: [&[u8; 4]; 3] = [b"zOdd", b"zNop", b"Txt2"];

    /// `d` without the blocks a little-endian round trip drops, and without the layer-info
    /// padding (which follows the body length, so it changes when blocks are dropped).
    fn known(d: &ImageSourceData) -> ImageSourceData {
        let mut d = d.clone();
        d.byte_order = ByteOrder::Big;
        d.global_blocks.retain(|b| !UNKNOWN.contains(&&b.key));
        if d.layer_info.is_none() {
            d.layer_info_key = *b"Layr";
        }
        if let Some(info) = &mut d.layer_info {
            info.padding = None;
            for l in &mut info.layers {
                l.blocks.retain(|b| !UNKNOWN.contains(&&b.key));
            }
        }
        d
    }

    fn roundtrip(d: &ImageSourceData) -> ImageSourceData {
        let (big, w) = d.to_bytes(ByteOrder::Big).unwrap();
        assert!(w.is_empty(), "{w:?}");
        let (little, w) = d.to_bytes(ByteOrder::Little).unwrap();
        assert!(w.iter().all(|w| UNKNOWN.iter().any(|k| w.starts_with(std::str::from_utf8(*k).unwrap()))), "{w:?}");
        if w.is_empty() {
            assert_eq!(big.len(), little.len());
        }
        if big.len() > 36 {
            assert_ne!(big, little);
            assert!(little[36..].starts_with(b"MIB8"));
        }
        let (back_big, w) = ImageSourceData::from_bytes(&big).unwrap();
        assert!(w.is_empty(), "{w:?}");
        let (back_little, w) = ImageSourceData::from_bytes(&little).unwrap();
        assert!(w.is_empty(), "{w:?}");
        if little.len() > 36 {
            assert_eq!(back_little.byte_order, ByteOrder::Little);
        }
        assert_eq!(known(&back_little), known(&back_big));
        // The little-endian bytes are a fixed point (from the second generation on when blocks
        // were dropped, since the layer-info padding then follows the shorter body).
        let (little2, _) = back_little.to_bytes(ByteOrder::Little).unwrap();
        let little3 = ImageSourceData::from_bytes(&little2).unwrap().0.to_bytes(ByteOrder::Little).unwrap().0;
        assert_eq!(little3, little2);
        back_big
    }

    #[test]
    fn generated_files_survive_both_orders() {
        for case in testgen::all_cases() {
            let d = ImageSourceData::from_psd(&case.file);
            let back = roundtrip(&d);
            assert_eq!(back.version, d.version, "{}", case.name);
            assert_eq!(known(&back), known(&d), "{}", case.name);
            // Nothing but the planted unknown blocks is lost on the little-endian path.
            let (little, _) = d.to_bytes(ByteOrder::Little).unwrap();
            let (back, _) = ImageSourceData::from_bytes(&little).unwrap();
            assert_eq!(known(&back), known(&d), "{}", case.name);
        }
    }

    #[test]
    fn same_order_transcoding_is_the_identity() {
        for case in testgen::all_cases() {
            let d = ImageSourceData::from_psd(&case.file);
            let (big, _) = d.to_bytes(ByteOrder::Big).unwrap();
            let (same, w) = transcode_blocks(&big[36..], d.version, ByteOrder::Big, ByteOrder::Big).unwrap();
            assert!(w.is_empty());
            assert_eq!(same, big[36..].to_vec(), "{}", case.name);
        }
    }

    fn sample_layers() -> ImageSourceData {
        let file = testgen::layered(Version::Psd, ColorMode::Rgb, 8, Compression::Rle);
        ImageSourceData::from_psd(&file)
    }

    #[test]
    fn signature_selects_the_version() {
        let mut d = sample_layers();
        let (b, _) = d.to_bytes(ByteOrder::Big).unwrap();
        assert!(b.starts_with(SIGNATURE));
        d.version = Version::Psb;
        let (b, _) = d.to_bytes(ByteOrder::Big).unwrap();
        assert!(b.starts_with(SIGNATURE_PSB));
        assert_eq!(ImageSourceData::from_bytes(&b).unwrap().0.version, Version::Psb);
        roundtrip(&d);
    }

    #[test]
    fn layer_key_follows_depth() {
        assert_eq!(layer_info_key(8), *b"Layr");
        assert_eq!(layer_info_key(16), *b"Lr16");
        assert_eq!(layer_info_key(32), *b"Lr32");
        for (depth, comp) in [(16, Compression::ZipPrediction), (32, Compression::ZipPrediction), (16, Compression::Rle)] {
            let file = testgen::layered(Version::Psd, ColorMode::Rgb, depth, comp);
            let d = ImageSourceData::from_psd(&file);
            assert_eq!(d.layer_info_key, layer_info_key(depth));
            let back = roundtrip(&d);
            assert_eq!(back.layer_info_key, d.layer_info_key);
            // The 16/32-bit model goes back into a PSD as a global block, like Photoshop's.
            let psd = back.into_psd(file.header.clone(), file.resources.clone(), file.image_data.clone()).unwrap().0;
            assert!(matches!(psd.layer_info_placement, LayerInfoPlacement::GlobalBlock { .. }));
            let again = PsdFile::from_bytes(&psd.to_bytes().unwrap()).unwrap();
            assert_eq!(known(&ImageSourceData::from_psd(&again)).layer_info, known(&d).layer_info);
            let (little, _) = d.to_bytes(ByteOrder::Little).unwrap();
            let (back, _) = ImageSourceData::from_bytes(&little).unwrap();
            assert_eq!(known(&back).layer_info, known(&d).layer_info, "depth {depth}");
        }
    }

    #[test]
    fn blocks_are_padded_to_four() {
        let d = sample_layers();
        let (b, _) = d.to_bytes(ByteOrder::Big).unwrap();
        let mut at = 36;
        while at < b.len() {
            assert_eq!(&b[at..at + 4], b"8BIM");
            let len = u32::from_be_bytes(b[at + 8..at + 12].try_into().unwrap()) as usize;
            at += 12 + len;
            at += (4 - at % 4) % 4;
        }
        assert_eq!(at, b.len());
    }

    fn block_rt(key: [u8; 4], data: Vec<u8>) -> (Vec<u8>, Vec<u8>) {
        let d = ImageSourceData { global_blocks: vec![TaggedBlock::new(key, data.clone())], ..Default::default() };
        let (big, _) = d.to_bytes(ByteOrder::Big).unwrap();
        let (little, w) = d.to_bytes(ByteOrder::Little).unwrap();
        assert!(w.is_empty(), "{w:?}");
        let (back, w) = ImageSourceData::from_bytes(&little).unwrap();
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(back.global_blocks[0].data, data);
        assert_eq!(back.to_bytes(ByteOrder::Big).unwrap().0, big);
        (big, little)
    }

    #[test]
    fn descriptor_blocks_swap_keys_and_numbers() {
        let mut desc = Descriptor::new("null");
        desc.items.push((Id::new("Opct"), Value::UnitFloat { unit: *b"#Prc", value: 75.5 }));
        desc.items.push((Id::new("Nm  "), Value::Text(UnicodeString::new_nul("Drop Shadow"))));
        desc.items.push((Id::new("enab"), Value::Boolean(true)));
        desc.items.push((Id::new("Md  "), Value::Enumerated { type_id: Id::new("BlnM"), value: Id::new("Mltp") }));
        desc.items.push((Id::new("list"), Value::List(vec![Value::Integer(-3), Value::Double(1.5), Value::LargeInteger(7)])));
        desc.items.push((Id::new("longKeyName"), Value::Descriptor(Descriptor::new("innr"))));
        let mut data = 0u32.to_be_bytes().to_vec();
        data.extend(VersionedDescriptor::new(desc).to_bytes());
        let (big, little) = block_rt(*b"lfx2", data);
        // Keys are reversed and the version field swapped in the little-endian bytes.
        assert!(little[36..].starts_with(b"MIB82xfl"));
        let body_at = 48;
        assert_eq!(&little[body_at..body_at + 4], &[0, 0, 0, 0]);
        assert_eq!(&little[body_at + 4..body_at + 8], &[16, 0, 0, 0]);
        assert_eq!(&big[body_at + 4..body_at + 8], &[0, 0, 0, 16]);
        assert!(little.windows(4).any(|w| w == b"crP#"), "unit key reversed");
        assert!(little.windows(11).any(|w| w == b"longKeyName"), "string ids are not reversed");
    }

    /// `Idnt` / `indx` reference items carry a class before the u32: they used to be walked
    /// out of step, which dropped (or kept unconverted) every block holding one.
    #[test]
    fn reference_identifier_and_index_items_convert() {
        use crate::descriptor::{Class, ReferenceItem};
        let class = |n: &str| Class { name: UnicodeString::new(n), class_id: Id::new("Lyr ") };
        let refs = vec![
            ReferenceItem::Identifier { class: class("layer"), id: 0x0102_0304 },
            ReferenceItem::Index { class: class("x"), index: 0x0506_0708 },
            ReferenceItem::Name { class: class("n"), name: UnicodeString::new("after") },
        ];
        let desc = Descriptor::new("null").with("null", Value::Reference(refs));
        let (_, little) = block_rt(*b"SoCo", VersionedDescriptor::new(desc).to_bytes());
        assert!(little.windows(4).any(|w| w == [4, 3, 2, 1]), "the identifier is swapped");
        assert!(little.windows(4).any(|w| w == [8, 7, 6, 5]), "the index is swapped");
    }

    #[test]
    fn text_engine_data_is_copied_as_it_is() {
        let data = vec![0, 1, 2, 3, 4, 5, 6, 7, 8];
        let (big, little) = block_rt(*b"Txt2", data.clone());
        assert_eq!(&big[48..48 + data.len()], &data[..]);
        assert_eq!(&little[48..48 + data.len()], &data[..], "no byte of it is swapped");
    }

    /// A block whose data does not end on a multiple of 4, followed by bytes that are not a
    /// block: they used to take only one of the three padding bytes, leave the rest in
    /// `trailing` and write it again, so the data grew on every parse and write.
    #[test]
    fn opaque_trailing_bytes_after_a_block_do_not_grow_the_data() {
        for order in [ByteOrder::Big, ByteOrder::Little] {
            for data_len in 1..=8usize {
                for trailing_len in [4usize, 7, 13] {
                    let d = ImageSourceData {
                        global_blocks: vec![TaggedBlock::new(*b"FMsk", (1..=data_len as u8).map(|b| b * 2).collect())],
                        trailing: (1..=trailing_len as u8).map(|b| 0xa0 + b).collect(),
                        ..Default::default()
                    };
                    let (bytes, w) = d.to_bytes(order).unwrap();
                    assert!(w.is_empty(), "{w:?}");
                    let (back, w) = ImageSourceData::from_bytes(&bytes).unwrap();
                    assert!(w.is_empty(), "{w:?}");
                    let ctx = format!("{order:?}, data {data_len}, trailing {trailing_len}");
                    assert_eq!(back.trailing, d.trailing, "{ctx}");
                    assert_eq!(back.global_blocks, d.global_blocks, "{ctx}");
                    assert_eq!(back.to_bytes(order).unwrap().0, bytes, "{ctx}: a second write changes the bytes");
                }
            }
        }
    }

    /// Only the first layer-info block and the first `LMsk` are the model's; a second of either
    /// is kept as a global block and reported, not dropped or reordered silently.
    #[test]
    fn a_duplicate_layer_info_or_mask_block_is_reported() {
        let mut d = sample_layers();
        d.global_layer_mask = Some(GlobalLayerMask { data: vec![0; 14] });
        d.global_blocks.push(TaggedBlock::new(d.layer_info_key, vec![0, 0, 0, 0]));
        let (bytes, _) = d.to_bytes(ByteOrder::Big).unwrap();
        let (back, w) = ImageSourceData::from_bytes(&bytes).unwrap();
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].starts_with("more than one layer-info block"), "{}", w[0]);
        assert_eq!(
            back.layer_info,
            d.layer_info.as_ref().map(|i| LayerInfo { padding: back.layer_info.as_ref().and_then(|b| b.padding.clone()), ..i.clone() })
        );
        assert!(back.global_blocks.iter().any(|b| b.key == d.layer_info_key), "the second one stays");
        d.global_blocks.push(TaggedBlock::new(*b"LMsk", vec![0; 14]));
        let (bytes, _) = d.to_bytes(ByteOrder::Big).unwrap();
        let (_, w) = ImageSourceData::from_bytes(&bytes).unwrap();
        assert_eq!(w.len(), 2, "{w:?}");
        assert!(w[1].starts_with("more than one LMsk block"), "{}", w[1]);
        // Without a duplicate there is nothing to say.
        let (bytes, _) = sample_layers().to_bytes(ByteOrder::Big).unwrap();
        assert!(ImageSourceData::from_bytes(&bytes).unwrap().1.is_empty());
    }

    /// A layer-info block that cannot be converted is kept as stored (little-endian) with a
    /// warning. It must not then be parsed as if it were big-endian, which failed the whole tag
    /// and lost every other block with it.
    #[test]
    fn an_unconvertible_little_endian_layer_info_is_kept_not_parsed() {
        let d = sample_layers();
        let (mut little, _) = d.to_bytes(ByteOrder::Little).unwrap();
        // The first layer record's blend-mode signature (`8BIM`, reversed) is the second marker.
        let at = little.windows(4).enumerate().filter(|(_, w)| *w == b"MIB8").nth(1).unwrap().0;
        little[at..at + 4].copy_from_slice(b"XXXX");
        let (back, w) = ImageSourceData::from_bytes(&little).unwrap();
        assert_eq!(w.iter().filter(|w| w.starts_with("Layr block") && w.contains("kept as stored")).count(), 1, "{w:?}");
        assert!(back.layer_info.is_none());
        let kept = back.global_blocks.iter().find(|b| &b.key == b"Layr").expect("the layer info is kept");
        assert!(kept.is_foreign_order());
        // The blocks after it were converted and are still there, and a little-endian write
        // restores the layer info exactly as it was stored.
        assert!(back.global_blocks.iter().any(|b| &b.key == b"Patt"));
        assert!(back.global_blocks.iter().any(|b| &b.key == b"FMsk"));
        // A little-endian write puts the mask before the kept block, so the bytes are not the
        // original's, but the model they parse back to is the same, with the layer info's
        // stored bytes unchanged.
        let (again, w) = back.to_bytes(ByteOrder::Little).unwrap();
        assert!(w.is_empty(), "{w:?}");
        let (back_again, w) = ImageSourceData::from_bytes(&again).unwrap();
        assert_eq!(w.len(), 1, "the block still cannot be converted: {w:?}");
        assert_eq!(back_again.global_blocks, back.global_blocks);
        assert_eq!(back_again.global_layer_mask, back.global_layer_mask);
    }

    /// A one-layer, one-channel layer-info body (PSD): the layer's rows are `top..bottom`, the
    /// channel has id `id`, and its data is a compression field followed by `data`.
    fn one_channel_layer(top: i32, bottom: i32, id: i16, compression: u16, data: &[u8]) -> Vec<u8> {
        let mut v = 1i16.to_be_bytes().to_vec();
        for n in [top, 0, bottom, 4] {
            v.put_i32(n);
        }
        v.put_u16(1);
        v.put_i16(id);
        v.put_u32(2 + data.len() as u32);
        v.put(b"8BIMnorm");
        v.put(&[255, 0, 0, 0]);
        v.put_u32(12); // extra data: no mask, no blending ranges, an empty name
        v.put_u32(0);
        v.put_u32(0);
        v.put_u32(0);
        v.put_u16(compression);
        v.put(data);
        v
    }

    /// An RLE count table whose size is not known (an inverted rectangle) cannot be converted:
    /// that is an error, where it used to be a table copied as it was.
    #[test]
    fn an_rle_channel_in_an_inverted_rect_is_refused_not_copied() {
        let table_and_row = [0, 3, 1, 2, 3];
        // Two rows: the count table has two entries.
        let rle = [&[0u8, 3, 0, 3][..], &[1, 2, 3, 1, 2, 3]].concat();
        let good = one_channel_layer(0, 2, 0, 1, &rle);
        let (little, w) = transcode_layer_info(&good, Version::Psd, ByteOrder::Big, ByteOrder::Little).unwrap();
        assert!(w.is_empty());
        assert!(little.windows(4).any(|x| x == [3, 0, 3, 0]), "the count table is swapped");
        for (top, bottom) in [(5, 2), (0, -1), (i32::MAX, i32::MIN)] {
            let bad = one_channel_layer(top, bottom, 0, 1, &table_and_row);
            let err = transcode_layer_info(&bad, Version::Psd, ByteOrder::Big, ByteOrder::Little).unwrap_err();
            assert!(err.to_string().contains("negative height"), "{top}..{bottom}: {err}");
            // Raw data needs no row count: an inverted rect is no reason to refuse it.
            let raw = one_channel_layer(top, bottom, 0, 0, &table_and_row);
            assert!(transcode_layer_info(&raw, Version::Psd, ByteOrder::Big, ByteOrder::Little).is_ok(), "{top}..{bottom}");
        }
    }

    /// A mask channel of a layer with no mask record covers the layer's rectangle, as
    /// `LayerRecord::channel_rect` says: its count table is swapped like any other.
    #[test]
    fn a_mask_channel_without_a_mask_record_uses_the_layer_rows() {
        let rle = [&[0u8, 3, 0, 3][..], &[1, 2, 3, 1, 2, 3]].concat();
        for id in [-2i16, -3] {
            let data = one_channel_layer(0, 2, id, 1, &rle);
            let (little, w) = transcode_layer_info(&data, Version::Psd, ByteOrder::Big, ByteOrder::Little).unwrap();
            assert!(w.is_empty());
            assert!(little.windows(4).any(|x| x == [3, 0, 3, 0]), "channel {id}: the count table is swapped");
        }
    }

    /// A real-mask channel (-3) of a layer whose mask record has no real-mask rectangle covers the
    /// mask's rows, not the layer's: the count table has that many entries.
    #[test]
    fn a_real_mask_channel_without_a_real_rect_uses_the_mask_rows() {
        // the layer has 2 rows, its mask 3
        let rle = [&[0u8, 3, 0, 3, 0, 3][..], &[1, 2, 3, 1, 2, 3, 1, 2, 3]].concat();
        let mut data = one_channel_layer(0, 2, -3, 1, &rle);
        // replace the empty extra data (its length and three zero words) with a 20-byte mask record
        let extra = 12u32.to_be_bytes();
        let at = data.windows(4).position(|w| w == extra).unwrap();
        let mut record = Vec::new();
        record.put_u32(32);
        record.put_u32(20);
        for n in [0i32, 0, 3, 4] {
            record.put_i32(n);
        }
        record.put(&[0, 0, 0, 0]);
        record.put_u32(0);
        record.put_u32(0);
        data.splice(at..at + 16, record);
        let (little, w) = transcode_layer_info(&data, Version::Psd, ByteOrder::Big, ByteOrder::Little).unwrap();
        assert!(w.is_empty(), "{w:?}");
        assert!(little.windows(6).any(|x| x == [3, 0, 3, 0, 3, 0]), "all three counts are swapped");
    }

    /// An `LMsk` block kept in little-endian layout is not read as the model's global layer mask.
    #[test]
    fn a_foreign_order_mask_block_is_kept_not_parsed() {
        let mut d = sample_layers();
        // no real mask, so the foreign block is the only candidate
        d.global_layer_mask = None;
        let mut foreign = TaggedBlock::new(*b"LMsk", vec![0; 14]);
        foreign.signature = *b"MIB8";
        d.global_blocks.push(foreign.clone());
        let (bytes, _) = d.to_bytes(ByteOrder::Big).unwrap();
        let (back, _) = ImageSourceData::from_bytes(&bytes).unwrap();
        assert_eq!(back.global_layer_mask, None);
        assert!(back.global_blocks.iter().any(|b| &b.key == b"LMsk" && b.is_foreign_order()), "{:?}", back.global_blocks);
    }

    /// Bytes after the fixed fields of `levl` / `curv` that do not start with the extension's
    /// key are not walked as that extension (their numbers would be swapped at the wrong
    /// places): they are copied as stored and the conversion says so.
    #[test]
    fn an_unknown_extension_of_levels_or_curves_is_copied_and_reported() {
        let tail = [1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10];
        let mut lv = vec![0, 2];
        lv.extend(std::iter::repeat_n(0u8, 29 * 5 * 2));
        lv.put(b"Zzzz");
        lv.put(&tail);
        let mut cv = vec![0u8, 0, 1];
        cv.put_u32(0);
        cv.put(b"Zzzz");
        cv.put(&tail);
        for (key, data, what) in [(*b"levl", lv, "levl extension"), (*b"curv", cv, "curv extension")] {
            let d = ImageSourceData { global_blocks: vec![TaggedBlock::new(key, data.clone())], ..Default::default() };
            let (little, w) = d.to_bytes(ByteOrder::Little).unwrap();
            assert_eq!(w.len(), 1, "{what}: {w:?}");
            assert!(w[0].starts_with(what), "{}", w[0]);
            assert!(little.windows(tail.len()).any(|x| x == tail), "{what}: the bytes are copied as they were");
            assert!(little.windows(4).any(|x| x == b"Zzzz"), "{what}: the unknown key is not reversed");
            // A big-endian write needs no conversion and says nothing.
            assert!(d.to_bytes(ByteOrder::Big).unwrap().1.is_empty());
        }
    }

    /// An effect key the format does not define cannot be converted: it is reported, not
    /// silently left in the wrong byte order.
    #[test]
    fn an_unknown_legacy_effect_is_copied_and_reported() {
        let mut fx = Vec::new();
        fx.put_u16(0);
        fx.put_u16(1);
        fx.put(b"8BIMzzzz");
        fx.put_u32(6);
        fx.put(&[1, 2, 3, 4, 5, 6]);
        let d = ImageSourceData { global_blocks: vec![TaggedBlock::new(*b"lrFX", fx)], ..Default::default() };
        let (little, w) = d.to_bytes(ByteOrder::Little).unwrap();
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].starts_with("lrFX effect zzzz: 6 bytes"), "{}", w[0]);
        assert!(little.windows(6).any(|x| x == [1, 2, 3, 4, 5, 6]));
        assert!(d.to_bytes(ByteOrder::Big).unwrap().1.is_empty());
    }

    /// An indexed-colour pattern (mode 2): the 768-byte palette, with and without the 4 extra
    /// bytes some writers put after it (the transcoder guesses it from what follows, as
    /// `patterns.rs` does).
    #[test]
    fn indexed_pattern_blocks_convert_with_and_without_extra_palette_bytes() {
        let plane: Vec<u8> = (0..16u8).collect();
        let p = crate::patterns::PsdPattern {
            mode: 2,
            width: 4,
            height: 4,
            name: "idx".into(),
            id: "abc".into(),
            palette: Some((0..=255u8).flat_map(|i| [i, 255 - i, i / 2]).collect()),
            depth: 8,
            channels: vec![plane],
            alpha: None,
        };
        let plain = crate::patterns::write_pattern_block(std::slice::from_ref(&p)).unwrap();
        // The palette ends before the array-list version (3): splice 4 other bytes in there.
        let at = plain.windows(4).position(|w| w == [0, 0, 0, 3]).unwrap();
        let mut extra = plain.clone();
        extra.splice(at..at, [9, 9, 9, 9]);
        let len = u32::from_be_bytes(extra[..4].try_into().unwrap()) + 4;
        extra[..4].copy_from_slice(&len.to_be_bytes());
        for (name, data) in [("plain", plain), ("extra bytes", extra)] {
            let parsed = crate::patterns::parse_pattern_block(&data).unwrap_or_else(|e| panic!("{name}: {e}"));
            let (_, little) = block_rt(*b"Patt", data.clone());
            let d = ImageSourceData { global_blocks: vec![TaggedBlock::new(*b"Patt", data)], ..Default::default() };
            let (back, w) = ImageSourceData::from_bytes(&little).unwrap();
            assert!(w.is_empty(), "{name}: {w:?}");
            assert_eq!(crate::patterns::parse_pattern_block(&back.global_blocks[0].data).unwrap(), parsed, "{name}");
            assert_eq!(d.to_bytes(ByteOrder::Little).unwrap().1.len(), 0, "{name}");
        }
    }

    #[test]
    fn type_block_layout() {
        let mut data = Vec::new();
        data.put_u16(1);
        for v in [1.0, 0.0, 0.0, 1.0, 12.5, -3.0] {
            data.put_f64(v);
        }
        data.put_u16(50);
        data.extend(VersionedDescriptor::new(Descriptor::new("TxLr")).to_bytes());
        data.put_u16(1);
        data.extend(VersionedDescriptor::new(Descriptor::new("warp")).to_bytes());
        for v in [0.0, 0.0, 100.0, 20.0] {
            data.put_f64(v);
        }
        let (_, little) = block_rt(*b"TySh", data);
        assert!(little[48..].starts_with(&[1, 0]));
        assert_eq!(&little[50..58], &1.0f64.to_le_bytes());
    }

    #[test]
    fn legacy_effects_and_adjustments() {
        // lrFX with a drop shadow and a solid fill.
        let mut fx = Vec::new();
        fx.put_u16(0);
        fx.put_u16(3);
        fx.put(b"8BIMcmnS");
        fx.put_u32(7);
        fx.put_u32(0);
        fx.put_u8(1);
        fx.put_u16(0);
        fx.put(b"8BIMdsdw");
        let mut sh = Vec::new();
        sh.put_u32(2);
        for v in [5 << 16, 75 << 16, 120 << 16, 7 << 16] {
            sh.put_i32(v);
        }
        for _ in 0..5 {
            sh.put_u16(0);
        }
        sh.put(b"8BIMmul ");
        sh.put_u8(1);
        sh.put_u8(1);
        sh.put_u8(191);
        sh.put_u16(0);
        sh.put_u16(0x1234);
        sh.put_u16(0);
        sh.put_u16(0);
        sh.put_u16(0);
        fx.put_u32(sh.len() as u32);
        fx.put(&sh);
        fx.put(b"8BIMsofi");
        let mut so = Vec::new();
        so.put_u32(2);
        so.put(b"8BIMnorm");
        so.put_u16(0);
        so.put_u16(0xffff);
        so.put_u16(0);
        so.put_u16(0);
        so.put_u16(0);
        so.put_u8(255);
        so.put_u8(1);
        so.put_u16(0);
        so.put_u16(0xffff);
        so.put_u16(0);
        so.put_u16(0);
        so.put_u16(0);
        fx.put_u32(so.len() as u32);
        fx.put(&so);
        let (_, little) = block_rt(*b"lrFX", fx);
        assert!(little.windows(8).any(|w| w == b"MIB8wdsd"), "effect keys reversed");
        assert!(little.windows(2).any(|w| w == [0x34, 0x12]), "colour component swapped");

        // levl: version + 29 records + the Lvls extension.
        let mut lv = Vec::new();
        lv.put_u16(2);
        for i in 0..29 * 5 {
            lv.put_u16(i as u16);
        }
        lv.put(b"Lvls");
        lv.put_u16(3);
        lv.put_u16(33);
        for i in 0..4 * 5 {
            lv.put_u16(1000 + i as u16);
        }
        let (_, little) = block_rt(*b"levl", lv);
        assert!(little.windows(4).any(|w| w == b"slvL"));

        // curv with the Crv extension.
        let mut cv = vec![0u8];
        cv.put_u16(1);
        cv.put_u32(0b101);
        cv.put_u16(2);
        cv.put_u16(0);
        cv.put_u16(0);
        cv.put_u16(255);
        cv.put_u16(255);
        cv.put_u16(1);
        cv.put_u16(128);
        cv.put_u16(100);
        cv.put(b"Crv ");
        cv.put_u16(4);
        cv.put_u32(1);
        cv.put_u16(2);
        cv.put_u16(1);
        cv.put_u16(7);
        cv.put_u16(9);
        block_rt(*b"curv", cv);

        for (key, data) in [
            (*b"hue2", vec![0, 2, 0, 0, 0, 10, 0, 20, 0, 30, 0, 40, 0, 50, 0, 60]),
            (*b"brit", vec![0, 10, 0, 20, 0, 30, 1, 0]),
            (*b"thrs", vec![0, 128, 0, 0]),
            (*b"post", vec![0, 4, 0, 0]),
            (*b"nvrt", vec![]),
            (
                *b"expA",
                [1u16.to_be_bytes().to_vec(), 0.5f32.to_be_bytes().to_vec(), 0.0f32.to_be_bytes().to_vec(), 1.0f32.to_be_bytes().to_vec()].concat(),
            ),
            (*b"blnc", vec![0; 20]),
            (*b"mixr", vec![0, 1, 0, 0, 0, 100, 0, 0, 0, 0, 0, 0, 0, 0]),
            (*b"selc", vec![0, 1, 0, 0, 0, 5, 0, 6, 0, 7, 0, 8]),
            (*b"phfl", vec![0, 3, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 25, 1, 0]),
            (*b"phfl", vec![0, 2, 0, 0, 1, 0, 2, 0, 3, 0, 4, 0, 0, 0, 25, 1, 0]),
            (*b"lclr", vec![0, 1, 0, 0, 0, 0, 0, 0]),
            (*b"fxrp", [1.5f64.to_be_bytes().to_vec(), 2.5f64.to_be_bytes().to_vec()].concat()),
            (*b"brst", vec![0, 0, 0, 1, 0, 0, 0, 2]),
            (*b"FMsk", vec![0, 0, 255, 255, 0, 0, 0, 0, 0, 0, 0, 50]),
            (*b"lsct", [3u32.to_be_bytes().to_vec(), b"8BIMpass".to_vec()].concat()),
            (*b"lspf", vec![0, 0, 0, 5]),
            (*b"lnsr", b"layr".to_vec()),
            (*b"knko", vec![1, 0, 0, 0]),
            (*b"knko", vec![2, 0, 0, 0]),
            (*b"infx", vec![1, 0, 0, 0]),
            (*b"clbl", vec![0, 0, 0, 0]),
            (*b"tsly", vec![0, 0, 0, 0]),
            (*b"lmgm", vec![1, 0, 0, 0]),
            (*b"vmgm", vec![1, 0, 0, 0]),
            (*b"iOpa", vec![128, 0, 0, 0]),
        ] {
            let (big, little) = block_rt(key, data.clone());
            if data.len() >= 2 && key != *b"nvrt" {
                assert_ne!(big, little, "{}", String::from_utf8_lossy(&key));
            }
        }
    }

    #[test]
    fn global_layer_mask_block() {
        let d = ImageSourceData {
            global_layer_mask: Some(GlobalLayerMask { data: vec![0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 50, 128, 0] }),
            ..Default::default()
        };
        let (little, w) = d.to_bytes(ByteOrder::Little).unwrap();
        assert!(w.is_empty());
        assert!(little[36..].starts_with(b"MIB8ksML"));
        let (back, _) = ImageSourceData::from_bytes(&little).unwrap();
        assert_eq!(back.global_layer_mask, d.global_layer_mask);
        assert_eq!(back.global_layer_mask.unwrap().opacity(), Some(50));
    }

    #[test]
    fn gradient_map_layout() {
        let mut g = Vec::new();
        g.put_u16(3);
        g.put_u8(0);
        g.put_u8(1);
        g.put(b"Lnr ");
        g.put_u32(2);
        g.put_u16(u16::from(b'a'));
        g.put_u16(0);
        g.put_u16(2);
        for (loc, mid) in [(0u32, 50u32), (4096, 50)] {
            g.put_u32(loc);
            g.put_u32(mid);
            g.put_u16(0);
            g.put_u16(0x1111);
            g.put_u16(0x2222);
            g.put_u16(0x3333);
            g.put_u16(0);
            g.put_u16(0);
        }
        g.put_u16(2);
        for loc in [0u32, 4096] {
            g.put_u32(loc);
            g.put_u32(50);
            g.put_u16(100);
        }
        g.put_u16(2);
        g.put_u16(1);
        g.put_u16(32);
        g.put_u16(0);
        g.put_u32(0xdead_beef);
        for _ in 0..12 {
            g.put_u16(0);
        }
        let (_, little) = block_rt(*b"grdm", g);
        assert!(little.windows(4).any(|w| w == 0xdead_beefu32.to_le_bytes()));
        assert!(little.windows(4).any(|w| w == b" rnL"));
    }

    #[test]
    fn vector_mask_records() {
        let mut v = Vec::new();
        v.put_u32(3);
        v.put_u32(0);
        // Closed length record, then two linked knots.
        v.put_u16(0);
        v.put_u16(2);
        v.put_i16(1);
        v.put(&[0; 20]);
        for sel in [1u16, 1] {
            v.put_u16(sel);
            for i in 0..6 {
                v.put_i32((i + 1) * 0x0010_0000);
            }
        }
        let (_, little) = block_rt(*b"vmsk", v);
        assert!(little.windows(4).any(|w| w == [0, 0, 0x10, 0]), "fixed-point coordinate swapped");
    }

    #[test]
    fn pattern_block() {
        let plane: Vec<u8> = (0..16u8).collect();
        let p = crate::patterns::PsdPattern {
            mode: 3,
            width: 4,
            height: 4,
            name: "dots".into(),
            id: "abc".into(),
            palette: None,
            depth: 8,
            channels: vec![plane.clone(), plane.clone(), plane.clone()],
            alpha: Some(plane),
        };
        let data = crate::patterns::write_pattern_block(std::slice::from_ref(&p)).unwrap();
        block_rt(*b"Patt", data.clone());
        // Little-endian pattern data parses back into the same pattern.
        let d = ImageSourceData { global_blocks: vec![TaggedBlock::new(*b"Patt", data)], ..Default::default() };
        let (little, _) = d.to_bytes(ByteOrder::Little).unwrap();
        let (back, _) = ImageSourceData::from_bytes(&little).unwrap();
        assert_eq!(crate::patterns::parse_pattern_block(&back.global_blocks[0].data).unwrap(), vec![p]);
    }

    #[test]
    fn filter_effects_block() {
        use crate::filter_effects::{EffectsPlane, FilterEffects, FilterEffectsItem};
        let plane = EffectsPlane::encode(Compression::Rle, &[1, 2, 3, 4, 5, 6], 3, 2, 8).unwrap();
        let mask = EffectsPlane::encode(Compression::Raw, &[9; 6], 3, 2, 8).unwrap();
        let rect = crate::layer::Rect { top: 0, left: 0, bottom: 2, right: 3 };
        let fx = FilterEffects {
            version: 1,
            items: vec![FilterEffectsItem {
                id: "x".into(),
                version: 1,
                rect,
                depth: 8,
                max_channels: 1,
                slots: vec![Some(plane.clone()), None, Some(plane)],
                mask: Some((rect, mask)),
            }],
        };
        let data = fx.to_bytes();
        block_rt(*b"FEid", data.clone());
        let d = ImageSourceData { global_blocks: vec![TaggedBlock::new(*b"FEid", data)], ..Default::default() };
        let (little, _) = d.to_bytes(ByteOrder::Little).unwrap();
        let (back, _) = ImageSourceData::from_bytes(&little).unwrap();
        assert_eq!(FilterEffects::parse(&back.global_blocks[0].data).unwrap(), fx);
    }

    /// Every smart object's section is converted, not only the first. A round trip alone cannot
    /// tell: what is left unconverted comes back unchanged.
    #[test]
    fn every_filter_effects_section_is_converted() {
        use crate::filter_effects::{EffectsPlane, FilterEffects, FilterEffectsItem};
        let plane = EffectsPlane::encode(Compression::Rle, &[1, 2, 3, 4, 5, 6], 3, 2, 8).unwrap();
        let rect = crate::layer::Rect { top: 0, left: 0, bottom: 2, right: 3 };
        let item =
            FilterEffectsItem { id: "x".into(), version: 1, rect, depth: 8, max_channels: 1, slots: vec![Some(plane), None, None], mask: None };
        // the block's data as it is in a little-endian TIFF: after the header, signature and key
        let little = |items: usize| {
            let fx = FilterEffects { version: 1, items: vec![item.clone(); items] };
            let d = ImageSourceData { global_blocks: vec![TaggedBlock::new(*b"FEid", fx.to_bytes())], ..Default::default() };
            let (out, _) = d.to_bytes(ByteOrder::Little).unwrap();
            let len = u32::from_le_bytes(out[44..48].try_into().unwrap()) as usize;
            out[48..48 + len].to_vec()
        };
        let one = little(1);
        assert_eq!(little(3)[4..], one[4..].repeat(3));
    }

    #[test]
    fn metadata_setting_items() {
        let desc = VersionedDescriptor::new(Descriptor::new("null")).to_bytes();
        let items = vec![crate::metadata::MetadataItem::new(*b"cmls", desc)];
        block_rt(*b"shmd", crate::metadata::write_shmd(&items));
        // An unknown item cannot be converted: it is dropped on its own, the rest stays.
        let items = vec![
            crate::metadata::MetadataItem::new(*b"zzzz", vec![1, 2, 3, 4, 5, 6, 7, 8]),
            crate::metadata::MetadataItem::new(*b"mdyn", vec![0, 0, 0, 1]),
            crate::metadata::MetadataItem::new(*b"cmls", VersionedDescriptor::new(Descriptor::new("null")).to_bytes()),
        ];
        let d = ImageSourceData { global_blocks: vec![TaggedBlock::new(*b"shmd", crate::metadata::write_shmd(&items))], ..Default::default() };
        let (little, w) = d.to_bytes(ByteOrder::Little).unwrap();
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].starts_with("shmd item zzzz dropped"), "{}", w[0]);
        let (back, w) = ImageSourceData::from_bytes(&little).unwrap();
        assert!(w.is_empty());
        let back_items = crate::metadata::parse_shmd(&back.global_blocks[0].data).unwrap();
        assert_eq!(back_items, items[1..].to_vec());
    }

    #[test]
    fn unknown_descriptor_shaped_blocks_are_converted() {
        // A key the transcoder has never heard of, holding a versioned descriptor (as every
        // block Photoshop added since CS6 does): converted, not dropped.
        let mut desc = Descriptor::new("null");
        desc.items.push((Id::new("Nm  "), Value::Text(UnicodeString::new_nul("x"))));
        let data = VersionedDescriptor::new(desc.clone()).to_bytes();
        block_rt(*b"Qqqq", data);
        let mut with_version = 3u32.to_be_bytes().to_vec();
        with_version.extend(VersionedDescriptor::new(desc).to_bytes());
        block_rt(*b"Qqqq", with_version);
        // Empty data needs no conversion either.
        block_rt(*b"Mt32", Vec::new());
    }

    #[test]
    fn linked_layer_items() {
        // One embedded file (liFD, version 7) as photocraft-io writes it.
        let mut item = Vec::new();
        item.put(b"liFD");
        item.put_u32(7);
        item.put_u8(4);
        item.put(b"uuid");
        let units: Vec<u16> = "a.png\0".encode_utf16().collect();
        item.put_u32(units.len() as u32);
        for u in units {
            item.put_u16(u);
        }
        item.put(b"png ");
        item.put(b"8BIM");
        let bytes = [0x89, b'P', b'N', b'G', 1, 2, 3];
        item.put_u64(bytes.len() as u64);
        item.put_u8(0);
        item.put(&bytes);
        item.put_u32(0);
        item.put_f64(0.0);
        item.put_u8(0);
        let mut data = (item.len() as u64).to_be_bytes().to_vec();
        data.put(&item);
        while !data.len().is_multiple_of(4) {
            data.push(0);
        }
        let (_, little) = block_rt(*b"lnk2", data);
        assert!(little.windows(4).any(|w| w == b"DFil"), "item type key reversed");
        assert!(little.windows(7).any(|w| w == bytes), "file bytes untouched");
    }

    #[test]
    fn annotation_block() {
        let mut a = Vec::new();
        a.put_u16(2);
        a.put_u16(1);
        a.put_u32(1);
        let mut item = Vec::new();
        item.put(b"txtA");
        item.put_u8(0);
        item.put_u8(1);
        item.put_u16(0);
        for v in [10, 20, 30, 40, 50, 60, 70, 80] {
            item.put_i32(v);
        }
        item.put_u16(0);
        for v in [0xffff, 0, 0, 0] {
            item.put_u16(v);
        }
        for s in [&b"me"[..], b"note", b"2026"] {
            item.put_u8(s.len() as u8);
            item.put(s);
            if (1 + s.len()) % 2 == 1 {
                item.put_u8(0);
            }
        }
        let text = [0xfe, 0xff, 0, b'h', 0, b'i'];
        let mut d = Vec::new();
        d.put(b"txtC");
        d.put_u32(text.len() as u32);
        d.put(&text);
        item.put_u32(d.len() as u32 + 4);
        item.put(&d);
        a.put_u32(item.len() as u32 + 4);
        a.put(&item);
        let (_, little) = block_rt(*b"Anno", a);
        assert!(little.windows(4).any(|w| w == b"Atxt"));
        assert!(little.windows(6).any(|w| w == text), "text kept as stored");
    }

    #[test]
    fn unknown_blocks_kept_in_big_dropped_in_little() {
        let mut d = sample_layers();
        d.global_blocks.push(TaggedBlock::new(*b"Zzzz", vec![1, 2, 3, 4, 5]));
        let (big, w) = d.to_bytes(ByteOrder::Big).unwrap();
        assert!(w.is_empty());
        let (back, w) = ImageSourceData::from_bytes(&big).unwrap();
        assert!(w.is_empty());
        assert_eq!(back.global_blocks, d.global_blocks);
        // Big-endian data of unknown layout cannot go into a little-endian file.
        let (little, w) = d.to_bytes(ByteOrder::Little).unwrap();
        assert_eq!(w.iter().filter(|w| w.starts_with("Zzzz block (5 bytes) dropped")).count(), 1, "{w:?}");
        let (back, w) = ImageSourceData::from_bytes(&little).unwrap();
        assert!(w.is_empty());
        assert_eq!(back.global_blocks.iter().map(|b| b.key).collect::<Vec<_>>(), vec![*b"Patt", *b"FMsk"]);
        assert_eq!(known(&back).layer_info, known(&d).layer_info);
    }

    #[test]
    fn unknown_blocks_from_a_little_endian_file_are_kept_with_their_byte_order() {
        let d = sample_layers();
        let (little, _) = d.to_bytes(ByteOrder::Little).unwrap();
        // A little-endian file with a block of unknown layout, among known ones.
        let mut raw = little.clone();
        raw.extend_from_slice(b"MIB8zzzZ");
        raw.extend_from_slice(&6u32.to_le_bytes());
        raw.extend_from_slice(&[9, 8, 7, 6, 5, 4, 0, 0]);
        raw.extend_from_slice(b"MIB8diyl");
        raw.extend_from_slice(&4u32.to_le_bytes());
        raw.extend_from_slice(&7u32.to_le_bytes());
        let (back, w) = ImageSourceData::from_bytes(&raw).unwrap();
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(known(&back).layer_info, known(&d).layer_info);
        let kept = back.global_blocks.iter().find(|b| &b.key == b"Zzzz").expect("kept");
        assert!(kept.is_foreign_order());
        assert_eq!(kept.signature, *b"MIB8");
        assert_eq!(kept.data, [9, 8, 7, 6, 5, 4]);
        // The known block after it was still converted.
        assert_eq!(back.global_blocks.iter().find(|b| &b.key == b"lyid").unwrap().data, 7u32.to_be_bytes());
        // Written back to a little-endian TIFF, the bytes are exactly what was read.
        let (again, w) = back.to_bytes(ByteOrder::Little).unwrap();
        assert!(w.is_empty(), "{w:?}");
        let tail = &raw[raw.len() - 18 - 16..];
        assert!(again.windows(tail.len()).any(|x| x == tail), "foreign-order block restored verbatim");
        assert_eq!(ImageSourceData::from_bytes(&again).unwrap().0.global_blocks, back.global_blocks);
        // The big-endian (PSD) model keeps the marker, so a PSD writer can tell it apart.
        let (big, _) = back.to_bytes(ByteOrder::Big).unwrap();
        assert!(big.windows(8).any(|x| x == b"MIB8Zzzz"));
        assert_eq!(ImageSourceData::from_bytes(&big).unwrap().0.global_blocks, back.global_blocks);
    }

    /// A PSB keeps `Mt16`/`Mt32`/`Mtrn`/`Alph` blocks of unknown layout verbatim, and their
    /// length field is 8 bytes (a PSB long key). Writing them into a little-endian TIFF must
    /// read that width; the old code looked the key up after reversing it for the target
    /// order, which never matches `PSB_LONG_KEYS`.
    #[test]
    fn psb_foreign_order_long_key_roundtrips() {
        let d = ImageSourceData {
            version: Version::Psb,
            byte_order: ByteOrder::Little,
            global_blocks: vec![TaggedBlock { signature: *b"MIB8", key: *b"Mt16", data: vec![9, 8, 7, 6, 5, 4], padding: None }],
            ..Default::default()
        };
        let (little, w) = d.to_bytes(ByteOrder::Little).unwrap();
        assert!(w.is_empty(), "{w:?}");
        let (back, w) = ImageSourceData::from_bytes(&little).unwrap();
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(back.global_blocks, d.global_blocks, "the 8-byte length and the bytes survive");
    }

    #[test]
    fn rle_counts_follow_the_container_and_samples_do_not() {
        let file = testgen::layered(Version::Psd, ColorMode::Rgb, 16, Compression::Rle);
        let d = ImageSourceData::from_psd(&file);
        let (big, _) = d.to_bytes(ByteOrder::Big).unwrap();
        let (little, _) = d.to_bytes(ByteOrder::Little).unwrap();
        let (back, _) = ImageSourceData::from_bytes(&little).unwrap();
        let d = known(&d);
        let (a, b) = (d.layer_info.as_ref().unwrap(), back.layer_info.as_ref().unwrap());
        for (la, lb) in a.layers.iter().zip(&b.layers) {
            for (ca, cb) in la.channels.iter().zip(&lb.channels) {
                assert_eq!(ca, cb);
                let (w, h) = la.channel_rect(ca.id).size().unwrap();
                assert_eq!(ca.decode(w, h, 16, Version::Psd).unwrap(), cb.decode(w, h, 16, Version::Psd).unwrap());
            }
        }
        // The encoded samples (after the count table) are identical bytes in both files, while
        // the count table itself is swapped.
        let (rec, ch) = a
            .layers
            .iter()
            .flat_map(|l| l.channels.iter().filter(|c| c.id >= -1 && c.compression == Some(Compression::Rle)).map(move |c| (l, c)))
            .find(|(l, c)| l.rect.height() > 1 && c.data.len() > l.rect.height() as usize * 2 + 8)
            .unwrap();
        let table = rec.rect.height() as usize * 2;
        let samples = &ch.data[table..];
        assert!(big.windows(samples.len()).any(|w| w == samples));
        assert!(little.windows(samples.len()).any(|w| w == samples));
        let counts = &ch.data[..table];
        let swapped: Vec<u8> = counts.chunks(2).flat_map(|c| [c[1], c[0]]).collect();
        assert!(little.windows(table + samples.len()).any(|w| w[..table] == swapped[..] && w[table..] == *samples));
    }

    #[test]
    fn blending_ranges_are_bytes_in_either_order() {
        let mut file = testgen::layered(Version::Psd, ColorMode::Rgb, 8, Compression::Rle);
        let ranges: Vec<u8> = [0u8, 0, 255, 255].repeat(10);
        let marked: Vec<u8> = (1u8..=40).collect();
        for (i, l) in file.layer_info.as_mut().unwrap().layers.iter_mut().enumerate() {
            l.blending_ranges.data = if i == 0 { marked.clone() } else { ranges.clone() };
        }
        let d = ImageSourceData::from_psd(&file);
        let (little, _) = d.to_bytes(ByteOrder::Little).unwrap();
        // Written verbatim (what Photoshop writes in an `II` TIFF), not swapped per u32.
        assert!(little.windows(marked.len()).any(|w| w == marked));
        let (back, _) = ImageSourceData::from_bytes(&little).unwrap();
        for (a, b) in d.layer_info.as_ref().unwrap().layers.iter().zip(&back.layer_info.as_ref().unwrap().layers) {
            assert_eq!(a.blending_ranges, b.blending_ranges);
        }
    }

    #[test]
    fn psb_sized_data_uses_long_lengths_and_counts() {
        let file = testgen::layered(Version::Psb, ColorMode::Cmyk, 8, Compression::Rle);
        let d = ImageSourceData::from_psd(&file);
        assert_eq!(d.version, Version::Psb);
        let back = roundtrip(&d);
        assert_eq!(back.layer_info, d.layer_info);
        let (little, _) = d.to_bytes(ByteOrder::Little).unwrap();
        assert!(little[36..].starts_with(b"MIB8"));
        let (back, _) = ImageSourceData::from_bytes(&little).unwrap();
        assert_eq!(known(&back).layer_info, known(&d).layer_info);
    }

    #[test]
    fn resources_both_orders() {
        let res = vec![
            ImageResource::new(1005, vec![0, 72, 0, 0, 0, 1, 0, 1, 0, 72, 0, 0, 0, 1, 0, 1]),
            ImageResource::new(1037, vec![0, 0, 0, 120]),
            ImageResource::new(1039, vec![1, 2, 3]),
            ImageResource { signature: *b"8BIM", id: 1026, name: b"grp".to_vec(), data: vec![0, 1, 0, 1, 0, 0] },
        ];
        let big = resources_to_bytes(&res).unwrap();
        let (back, w) = resources_from_bytes(&big).unwrap();
        assert!(w.is_empty());
        assert_eq!(back, res);
        let (little, w) = transcode_resources(&big, ByteOrder::Big, ByteOrder::Little).unwrap();
        assert!(w.is_empty());
        assert!(little.starts_with(b"MIB8"));
        assert_eq!(little.len(), big.len());
        assert_eq!(&little[4..6], &[0xed, 3]);
        let (back, w) = resources_from_bytes(&little).unwrap();
        assert!(w.is_empty());
        assert_eq!(back, res);
        // The ICC blob is untouched by the swap.
        assert!(little.windows(3).any(|w| w == [1, 2, 3]));
        // An odd trailing pad byte is tolerated.
        let mut padded = big.clone();
        padded.push(0);
        assert_eq!(resources_from_bytes(&padded).unwrap().0, res);
    }

    #[test]
    fn malformed_input_errors_without_panicking() {
        assert!(ImageSourceData::from_bytes(b"").is_err());
        assert!(ImageSourceData::from_bytes(b"Adobe Photoshop Document Data Block").is_err());
        let mut bad = SIGNATURE.to_vec();
        bad.extend_from_slice(b"XXXXLayr");
        assert!(ImageSourceData::from_bytes(&bad).is_err());
        let d = sample_layers();
        for order in [ByteOrder::Big, ByteOrder::Little] {
            let (bytes, _) = d.to_bytes(order).unwrap();
            for cut in (0..bytes.len()).step_by(7).chain(bytes.len().saturating_sub(8)..bytes.len()) {
                let _ = ImageSourceData::from_bytes(&bytes[..cut]);
            }
            // Bit flips in the structure (not the signature).
            for i in (36..bytes.len()).step_by(13) {
                let mut b = bytes.clone();
                b[i] ^= 0x5a;
                let _ = ImageSourceData::from_bytes(&b);
            }
        }
        // A block that claims more data than exists.
        let mut huge = SIGNATURE.to_vec();
        huge.extend_from_slice(b"8BIMluni");
        huge.extend_from_slice(&u32::MAX.to_be_bytes());
        assert!(ImageSourceData::from_bytes(&huge).is_err());
        assert!(resources_from_bytes(b"8BIM\x03\xed\x00").is_err());
    }

    /// `malformed_input_errors_without_panicking` only runs the parser; this pins what it must
    /// answer. A block cut short is an error in either byte order, a header cut short is too,
    /// and whatever a corrupted file still parses to is a model its own writer can write and
    /// its own reader can read again.
    #[test]
    fn damaged_data_is_an_error_or_a_model_that_writes_and_reads_again() {
        let d = sample_layers();
        for order in [ByteOrder::Big, ByteOrder::Little] {
            let (bytes, _) = d.to_bytes(order).unwrap();
            for cut in 0..36 {
                assert!(ImageSourceData::from_bytes(&bytes[..cut]).is_err(), "{order:?}: the header cut at {cut}");
            }
            let len =
                bytes[44..48].try_into().map(|b: [u8; 4]| if order.is_little() { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) }).unwrap();
            let first_block_end = 48 + len as usize;
            assert!(first_block_end < bytes.len(), "the sample has more than one block");
            for cut in 48..first_block_end {
                assert!(ImageSourceData::from_bytes(&bytes[..cut]).is_err(), "{order:?}: the first block cut at {cut} of {first_block_end}");
            }
            // A cut that leaves whole blocks is a valid, shorter file.
            assert!(ImageSourceData::from_bytes(&bytes[..first_block_end]).is_ok());
            for at in (36..bytes.len()).step_by(11) {
                for flip in [0xff, 0x80, 0x01] {
                    let mut damaged = bytes.clone();
                    damaged[at] ^= flip;
                    let Ok((model, _)) = ImageSourceData::from_bytes(&damaged) else { continue };
                    let Ok((again, _)) = model.to_bytes(model.byte_order) else { continue };
                    assert!(ImageSourceData::from_bytes(&again).is_ok(), "{order:?}: byte {at} ^ {flip:#x}: the model's own bytes do not parse");
                }
            }
        }
    }

    #[test]
    fn into_psd_roundtrips_through_the_psd_writer() {
        let file = testgen::layered(Version::Psd, ColorMode::Grayscale, 8, Compression::Zip);
        let d = ImageSourceData::from_psd(&file);
        let (little, _) = d.to_bytes(ByteOrder::Little).unwrap();
        let (back, _) = ImageSourceData::from_bytes(&little).unwrap();
        let psd = back.into_psd(file.header.clone(), file.resources.clone(), file.image_data.clone()).unwrap().0;
        let bytes = psd.to_bytes().unwrap();
        let again = PsdFile::from_bytes(&bytes).unwrap();
        let expected = known(&ImageSourceData::from_psd(&file));
        assert_eq!(known(&ImageSourceData::from_psd(&again)).layer_info, expected.layer_info);
        assert_eq!(again.global_blocks, expected.global_blocks);
        assert_eq!(again.layer_tree().len(), file.layer_tree().len());
    }

    /// A PSD takes neither a little-endian block nor channel data of the other version.
    #[test]
    fn into_psd_drops_what_a_psd_cannot_take() {
        let file = testgen::layered(Version::Psd, ColorMode::Grayscale, 8, Compression::Rle);
        let mut d = ImageSourceData::from_psd(&file);
        let foreign = TaggedBlock { signature: *b"MIB8", key: *b"abcd", data: vec![1, 2, 3, 4], padding: None };
        d.global_blocks.push(foreign.clone());
        d.layer_info.as_mut().unwrap().layers[0].blocks.push(foreign);
        let mut other = file.header.clone();
        other.version = Version::Psb;
        assert!(d.clone().into_psd(other, Vec::new(), file.image_data.clone()).is_err(), "PSD layers under a PSB header");
        let (psd, warnings) = d.into_psd(file.header.clone(), Vec::new(), file.image_data.clone()).unwrap();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].starts_with("2 "), "{warnings:?}");
        assert!(psd.global_blocks.iter().all(|b| !b.is_foreign_order()));
        assert!(psd.layers().iter().flat_map(|l| &l.blocks).all(|b| !b.is_foreign_order()));
    }

    /// Global blocks are padded as they are written, not on a copy: the bytes are those of the
    /// former path (each block cloned with explicit padding to 4, written with `write_blocks`).
    #[test]
    fn global_blocks_written_without_copies_keep_their_bytes() {
        for version in [Version::Psd, Version::Psb] {
            let mut d =
                ImageSourceData { version, global_layer_mask: Some(GlobalLayerMask { data: vec![0, 1, 0, 2, 0, 3, 0, 4, 9] }), ..Default::default() };
            for n in 0..8u8 {
                d.global_blocks.push(TaggedBlock::new(*b"FMsk", (0..n).collect()));
            }
            let mut explicit = TaggedBlock::new(*b"FMsk", vec![1, 2, 3]);
            explicit.padding = Some(vec![]);
            d.global_blocks.push(explicit);
            let mut odd = TaggedBlock::new(*b"FMsk", vec![1, 2]);
            odd.padding = Some(vec![0, 0, 0, 0, 0]);
            d.global_blocks.push(odd);
            let mut copies = vec![padded_block(*b"LMsk", d.global_layer_mask.as_ref().unwrap().data.clone())];
            for b in &d.global_blocks {
                let mut b = b.clone();
                if b.padding.is_none() {
                    b.padding = Some(vec![0; (4 - b.data.len() % 4) % 4]);
                }
                copies.push(b);
            }
            let mut body = Vec::new();
            crate::tagged::write_blocks(&mut body, &copies, version, 2).unwrap();
            let signature = if version.is_psb() { SIGNATURE_PSB } else { SIGNATURE };
            assert_eq!(d.to_bytes(ByteOrder::Big).unwrap().0, [signature, &body[..]].concat());
            let (little, _) = transcode_blocks(&body, version, ByteOrder::Big, ByteOrder::Little).unwrap();
            assert_eq!(d.to_bytes(ByteOrder::Little).unwrap().0, [signature, &little[..]].concat());
        }
    }

    /// Nested structures are transcoded into one shared buffer. A block whose body fails
    /// part-way leaves no partial bytes: dropped on the way out (with the enclosing lengths
    /// patched as if it had never been there), or kept exactly as stored on the way in.
    #[test]
    fn a_nested_block_that_fails_part_way_leaves_nothing_behind() {
        let clean = sample_layers();
        let mut fx = Vec::new();
        fx.put_u32(0);
        fx.extend_from_slice(&VersionedDescriptor::new(Descriptor::new("null").with("Opct", Value::Double(1.0))).to_bytes());
        // A whole number of 4-byte units, so dropping it cannot change any padding.
        fx.resize(fx.len().next_multiple_of(4), 0);
        let mut d = clean.clone();
        d.layer_info.as_mut().unwrap().layers[0].blocks.insert(0, TaggedBlock::new(*b"lfx2", fx.clone()));
        let (mut little, w) = d.to_bytes(ByteOrder::Little).unwrap();
        assert!(!w.iter().any(|w| w.starts_with("lfx2")), "{w:?}");
        // An unknown value type after the descriptor's header: parsing fails part-way.
        let at = little.windows(4).position(|w| w == b"buod").unwrap();
        little[at..at + 4].copy_from_slice(b"????");
        let (back, w) = ImageSourceData::from_bytes(&little).unwrap();
        assert_eq!(w.iter().filter(|w| w.starts_with("lfx2 block")).count(), 1, "{w:?}");
        let kept = &back.layer_info.as_ref().unwrap().layers[0].blocks[0];
        assert!(kept.is_foreign_order());
        let stored = little.windows(4).position(|w| w == b"2xfl").unwrap() + 8;
        assert_eq!(kept.data, little[stored..stored + fx.len()]);
        // Big-endian data that fails part-way cannot go into a little-endian file: dropped.
        let mut big_bad = d.clone();
        let mut broken = fx.clone();
        let at = broken.windows(4).position(|w| w == b"doub").unwrap();
        broken[at..at + 4].copy_from_slice(b"????");
        big_bad.layer_info.as_mut().unwrap().layers[0].blocks[0].data = broken;
        let (little, w) = big_bad.to_bytes(ByteOrder::Little).unwrap();
        assert_eq!(w.iter().filter(|w| w.starts_with("lfx2 block")).count(), 1, "{w:?}");
        assert_eq!(little, clean.to_bytes(ByteOrder::Little).unwrap().0);
    }
}
